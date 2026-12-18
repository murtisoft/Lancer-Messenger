//! Mixer for group calls: adds the decoded voices of several peers into one stream for the
//! speaker. Pure (plain slices, no device access). Sums can exceed full scale when people talk at
//! once, so the result goes through a soft limiter instead of hard clipping.

/// Below this level samples pass unchanged; above it they are bent smoothly towards +-1.0.
pub const KNEE: f32 = 0.8;

/// Soft limiter: identity for |x| <= `KNEE`, then a tanh curve that is continuous, rising, and never
/// reaches 1.0. Not-a-number and infinite input become silence.
pub fn soft_clip(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let a = x.abs();
    if a <= KNEE {
        return x;
    }
    let room = 1.0 - KNEE;
    (KNEE + room * ((a - KNEE) / room).tanh()).copysign(x)
}

/// Mix `streams` (f32, same layout - interleaved stereo works as is - sample rate and start) into `out`. `out` gets the length of the
/// longest stream; a shorter stream counts as silence after its end. No streams = empty output.
pub fn mix_into(streams: &[&[f32]], out: &mut Vec<f32>) {
    let len = streams.iter().map(|s| s.len()).max().unwrap_or(0);
    out.clear();
    out.resize(len, 0.0);
    for s in streams {
        for (o, &x) in out.iter_mut().zip(s.iter()) {
            *o += if x.is_finite() { x } else { 0.0 };
        }
    }
    for o in out.iter_mut() {
        *o = soft_clip(*o);
    }
}

pub fn mix(streams: &[&[f32]]) -> Vec<f32> {
    let mut out = Vec::new();
    mix_into(streams, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_clip_is_identity_up_to_the_knee() {
        for x in [0.0, 0.1, -0.5, KNEE, -KNEE] {
            assert_eq!(soft_clip(x), x);
        }
    }

    #[test]
    fn soft_clip_stays_within_full_scale_and_keeps_the_sign() {
        for x in [0.81, 1.0, 2.0, 10.0, 1000.0] {
            let y = soft_clip(x);
            assert!(y > KNEE && y <= 1.0 && y.is_finite(), "{x} -> {y}");
            assert_eq!(soft_clip(-x), -y, "odd symmetry");
        }
        assert!(soft_clip(2.0) < 1.0, "moderate overload stays below full scale");
    }

    #[test]
    fn soft_clip_is_continuous_at_the_knee_and_rising() {
        assert!((soft_clip(KNEE + 1e-4) - KNEE).abs() < 1e-3);
        let mut last = soft_clip(KNEE);
        for i in 1..50 {
            let y = soft_clip(KNEE + i as f32 * 0.1);
            assert!(y >= last, "not rising at step {i}");
            last = y;
        }
    }

    #[test]
    fn soft_clip_turns_non_finite_input_into_silence() {
        for x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(soft_clip(x), 0.0);
        }
    }

    #[test]
    fn mix_sums_quiet_streams_exactly() {
        let out = mix(&[&[0.1, 0.2, -0.3], &[0.2, -0.1, 0.1]]);
        let want = [0.3, 0.1, -0.2];
        assert!(out.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "{out:?}");
    }

    #[test]
    fn mix_limits_loud_overlap_instead_of_hard_clipping() {
        let out = mix(&[&[0.5; 4], &[0.5; 4], &[0.5; 4]]);
        assert!(out.iter().all(|&x| x > KNEE && x < 1.0), "{out:?}");
    }

    #[test]
    fn mix_length_is_the_longest_and_short_streams_end_in_silence() {
        let out = mix(&[&[0.1, 0.1], &[0.2, 0.2, 0.2, 0.2]]);
        assert_eq!(out.len(), 4);
        assert!((out[1] - 0.3).abs() < 1e-6 && (out[3] - 0.2).abs() < 1e-6);
    }

    #[test]
    fn mix_handles_no_streams_and_bad_samples_and_reuses_the_buffer() {
        assert!(mix(&[]).is_empty());
        assert_eq!(mix(&[&[f32::NAN, 0.5]]), vec![0.0, 0.5]);
        let mut buf = vec![9.0; 10];
        mix_into(&[&[0.25, 0.25]], &mut buf);
        assert_eq!(buf, vec![0.25, 0.25]);
    }

    #[test]
    fn eight_stereo_voices_keep_their_sides_and_stay_in_range() {
        // interleaved stereo: left +0.3, right -0.1, four frames
        let voice: Vec<f32> = (0..4).flat_map(|_| [0.3f32, -0.1]).collect();
        let refs: Vec<&[f32]> = (0..8).map(|_| voice.as_slice()).collect();
        let out = mix(&refs);
        assert_eq!(out.len(), voice.len());
        for f in out.chunks_exact(2) {
            assert!(f[0] > KNEE && f[0] <= 1.0, "left {}", f[0]); // 2.4 before limiting
            assert!((f[1] + 0.8).abs() < 1e-3, "right {}", f[1]);
        }
    }
}
