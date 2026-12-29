//! VP8 encoder and decoder over `I420` pictures (libvpx via `vpx_sys`). Raw FFI stays in this file.
//! Encoder: CBR, realtime, keyframe every 2 s or on request. One encoder per sender; one decoder per remote peer.

use std::os::raw::c_int;
use std::ptr;

use vpx_sys::*;

use super::frame::MAX_DIMENSION;
use super::i420::I420;

pub const VIDEO_FPS: u32 = 30;
pub const VIDEO_KBPS: u32 = 2000;
/// Longest gap between keyframes, in frames (2 s).
pub const KEYFRAME_INTERVAL: u32 = 2 * VIDEO_FPS;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CodecError {
    #[error("libvpx {what} failed: {code}")]
    Vpx { what: &'static str, code: String },
    #[error("picture is {got_w}x{got_h}, the encoder runs at {want_w}x{want_h}")]
    Size { got_w: u32, got_h: u32, want_w: u32, want_h: u32 },
    #[error("decoder produced an unusable picture ({0})")]
    BadPicture(String),
}

fn ok(what: &'static str, e: vpx_codec_err_t) -> Result<(), CodecError> {
    if e == vpx_codec_err_t::VPX_CODEC_OK {
        Ok(())
    } else {
        Err(CodecError::Vpx { what, code: format!("{e:?}") })
    }
}

/// The bindings can come from another libvpx release than the installed library (`VPX_VERSION` in
/// `.cargo/config.toml`), and libvpx then answers ABI_MISMATCH for the compiled-in ABI number.
/// Retry with the neighbouring numbers; the structs used here are the same across these releases.
fn with_abi(base: c_int, mut init: impl FnMut(c_int) -> vpx_codec_err_t) -> vpx_codec_err_t {
    let mismatch = vpx_codec_err_t::VPX_CODEC_ABI_MISMATCH;
    let mut e = init(base);
    for d in 1..=16 {
        if e != mismatch {
            break;
        }
        e = init(base + d);
        if e != mismatch {
            break;
        }
        e = init(base - d);
    }
    e
}

/// One compressed frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

pub struct Encoder {
    ctx: vpx_codec_ctx,
    width: u32,
    height: u32,
    pts: i64,
}

// The context is only touched through `&mut self`, and libvpx contexts may move between threads.
unsafe impl Send for Encoder {}

impl Encoder {
    /// `width` and `height` must be even and within the frame limit.
    pub fn new(width: u32, height: u32) -> Result<Encoder, CodecError> {
        if width < 2 || height < 2 || width % 2 != 0 || height % 2 != 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err(CodecError::Size { got_w: width, got_h: height, want_w: 2, want_h: 2 });
        }
        unsafe {
            let iface = vpx_codec_vp8_cx();
            let mut cfg = vpx_codec_enc_cfg::default();
            ok("config_default", vpx_codec_enc_config_default(iface, &mut cfg, 0))?;
            cfg.g_w = width;
            cfg.g_h = height;
            cfg.g_timebase = vpx_rational { num: 1, den: VIDEO_FPS as c_int };
            cfg.g_threads = 4;
            cfg.g_lag_in_frames = 0;
            cfg.rc_end_usage = vpx_rc_mode::VPX_CBR;
            cfg.rc_target_bitrate = VIDEO_KBPS;
            cfg.kf_mode = vpx_kf_mode::VPX_KF_AUTO;
            cfg.kf_max_dist = KEYFRAME_INTERVAL;
            let mut ctx = vpx_codec_ctx::default();
            ok("enc_init", with_abi(VPX_ENCODER_ABI_VERSION as c_int, |v| vpx_codec_enc_init_ver(&mut ctx, iface, &cfg, 0, v)))?;
            let mut enc = Encoder { ctx, width, height, pts: 0 };
            ok("cpuused", vpx_codec_control_(&mut enc.ctx, vp8e_enc_control_id::VP8E_SET_CPUUSED as c_int, 8 as c_int))?;
            Ok(enc)
        }
    }

    /// Encode one picture. `force_key` makes it a keyframe. `None` = the rate control dropped the frame.
    pub fn encode(&mut self, pic: &I420, force_key: bool) -> Result<Option<EncodedFrame>, CodecError> {
        if (pic.width, pic.height) != (self.width, self.height) {
            return Err(CodecError::Size { got_w: pic.width, got_h: pic.height, want_w: self.width, want_h: self.height });
        }
        let cw = pic.width.div_ceil(2) as c_int;
        unsafe {
            let mut img = std::mem::zeroed::<vpx_image_t>();
            img.fmt = vpx_img_fmt::VPX_IMG_FMT_I420;
            img.w = pic.width;
            img.h = pic.height;
            img.d_w = pic.width;
            img.d_h = pic.height;
            img.bit_depth = 8;
            img.x_chroma_shift = 1;
            img.y_chroma_shift = 1;
            img.bps = 12;
            img.planes = [pic.y.as_ptr() as *mut u8, pic.u.as_ptr() as *mut u8, pic.v.as_ptr() as *mut u8, ptr::null_mut()];
            img.stride = [pic.width as c_int, cw, cw, 0];
            let flags = if force_key { VPX_EFLAG_FORCE_KF as vpx_enc_frame_flags_t } else { 0 };
            ok("encode", vpx_codec_encode(&mut self.ctx, &img, self.pts, 1, flags, VPX_DL_REALTIME as _))?;
            self.pts += 1;
            let mut iter: vpx_codec_iter_t = ptr::null();
            loop {
                let pkt = vpx_codec_get_cx_data(&mut self.ctx, &mut iter);
                if pkt.is_null() {
                    return Ok(None);
                }
                if (*pkt).kind == vpx_codec_cx_pkt_kind::VPX_CODEC_CX_FRAME_PKT {
                    let f = (*pkt).data.frame;
                    let data = std::slice::from_raw_parts(f.buf as *const u8, f.sz as usize).to_vec();
                    return Ok(Some(EncodedFrame { data, keyframe: f.flags & VPX_FRAME_IS_KEY != 0 }));
                }
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            vpx_codec_destroy(&mut self.ctx);
        }
    }
}

pub struct Decoder {
    ctx: vpx_codec_ctx,
    vp8: bool,
}

unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Decoder, CodecError> {
        unsafe { Self::open(vpx_codec_vp8_dx(), true) }
    }

    /// A VP9 decoder (only the previews of video files use it; calls send VP8).
    pub fn new_vp9() -> Result<Decoder, CodecError> {
        unsafe { Self::open(vpx_codec_vp9_dx(), false) }
    }

    unsafe fn open(iface: *const vpx_codec_iface_t, vp8: bool) -> Result<Decoder, CodecError> {
        let mut ctx = vpx_codec_ctx::default();
        ok("dec_init", with_abi(VPX_DECODER_ABI_VERSION as c_int, |v| vpx_codec_dec_init_ver(&mut ctx, iface, ptr::null(), 0, v)))?;
        Ok(Decoder { ctx, vp8 })
    }

    /// Decode one compressed frame. `None` = the stream produced no picture (e.g. waiting for a keyframe).
    /// An error means the data was corrupt: the caller asks for a keyframe.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<I420>, CodecError> {
        if self.vp8 {
            check_vp8_size(data)?; // before libvpx allocates buffers of that size
        }
        unsafe {
            ok("decode", vpx_codec_decode(&mut self.ctx, data.as_ptr(), data.len() as _, ptr::null_mut(), 0))?;
            let mut iter: vpx_codec_iter_t = ptr::null();
            let img = vpx_codec_get_frame(&mut self.ctx, &mut iter);
            if img.is_null() {
                return Ok(None);
            }
            let img = &*img;
            let (w, h) = (img.d_w, img.d_h);
            if img.fmt != vpx_img_fmt::VPX_IMG_FMT_I420 || w == 0 || h == 0 || w > MAX_DIMENSION || h > MAX_DIMENSION {
                return Err(CodecError::BadPicture(format!("{:?} {w}x{h}", img.fmt)));
            }
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            Ok(Some(I420 {
                width: w,
                height: h,
                y: copy_plane(img.planes[0], img.stride[0], w, h),
                u: copy_plane(img.planes[1], img.stride[1], cw, ch),
                v: copy_plane(img.planes[2], img.stride[2], cw, ch),
            }))
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            vpx_codec_destroy(&mut self.ctx);
        }
    }
}

/// Refuse a VP8 keyframe with an unusable size in its header (only keyframes set the size):
/// 3-byte frame tag (bit 0 clear = keyframe), start code, then 14-bit width and height.
fn check_vp8_size(data: &[u8]) -> Result<(), CodecError> {
    if data.first().map_or(true, |tag| tag & 1 != 0) {
        return Ok(());
    }
    let Some(&[0x9d, 0x01, 0x2a, w0, w1, h0, h1]) = data.get(3..10) else {
        return Err(CodecError::BadPicture("bad keyframe header".into()));
    };
    let (w, h) = (u32::from(u16::from_le_bytes([w0, w1]) & 0x3fff), u32::from(u16::from_le_bytes([h0, h1]) & 0x3fff));
    if w == 0 || h == 0 || w > MAX_DIMENSION || h > MAX_DIMENSION {
        return Err(CodecError::BadPicture(format!("keyframe of {w}x{h}")));
    }
    Ok(())
}

/// Copy a strided plane into a tightly packed buffer.
unsafe fn copy_plane(src: *const u8, stride: c_int, w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(w as usize * h as usize);
    for y in 0..h as usize {
        out.extend_from_slice(std::slice::from_raw_parts(src.offset(y as isize * stride as isize), w as usize));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::frame::Frame;

    #[test]
    fn encode_then_decode_and_keyframes() {
        let pic = I420::from_frame(&Frame::solid(320, 240, [20, 160, 40]).unwrap(), 320, 240);
        let mut enc = Encoder::new(320, 240).unwrap();
        let mut dec = Decoder::new().unwrap();
        let first = enc.encode(&pic, false).unwrap().expect("a frame");
        assert!(first.keyframe, "the first picture is a keyframe");
        let out = dec.decode(&first.data).unwrap().expect("a picture");
        assert_eq!((out.width, out.height), (320, 240));
        let c = out.to_frame().unwrap().pixel(160, 120).unwrap();
        assert!(c[1] > 120 && c[0] < 60, "{c:?}");
        let second = enc.encode(&pic, false).unwrap().expect("a frame");
        assert!(!second.keyframe);
        let forced = enc.encode(&pic, true).unwrap().expect("a frame");
        assert!(forced.keyframe, "force_key gives a keyframe");
    }

    #[test]
    fn bad_sizes_and_garbage_are_errors() {
        assert!(Encoder::new(3, 2).is_err());
        let mut enc = Encoder::new(64, 64).unwrap();
        assert!(enc.encode(&I420::black(32, 32), false).is_err());
        assert!(Decoder::new().unwrap().decode(&[1, 2, 3, 4, 5, 6, 7, 8]).is_err());
    }
}
