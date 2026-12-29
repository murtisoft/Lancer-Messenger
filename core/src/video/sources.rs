//! What can be sent as video: a camera, a monitor or a window. Each has a stable key
//! (`cam:0`, `mon:65537`, `win:1234`) that the settings can store.

use super::screen::ScreenSource;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VideoSource {
    Camera(u32),
    Screen(ScreenSource),
}

impl VideoSource {
    /// Stable text form: `cam:<index>`, `mon:<id>`, `win:<id>`.
    pub fn key(&self) -> String {
        match self {
            VideoSource::Camera(i) => format!("cam:{i}"),
            VideoSource::Screen(ScreenSource::Monitor(id)) => format!("mon:{id}"),
            VideoSource::Screen(ScreenSource::Window(id)) => format!("win:{id}"),
        }
    }

    pub fn from_key(key: &str) -> Option<VideoSource> {
        let (kind, num) = key.split_once(':')?;
        let n: u32 = num.parse().ok()?;
        match kind {
            "cam" => Some(VideoSource::Camera(n)),
            "mon" => Some(VideoSource::Screen(ScreenSource::Monitor(n))),
            "win" => Some(VideoSource::Screen(ScreenSource::Window(n))),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_stable_text_and_round_trip() {
        let sources = [
            (VideoSource::Camera(0), "cam:0"),
            (VideoSource::Screen(ScreenSource::Monitor(65537)), "mon:65537"),
            (VideoSource::Screen(ScreenSource::Window(1234)), "win:1234"),
        ];
        for (source, key) in sources {
            assert_eq!(source.key(), key);
            assert_eq!(VideoSource::from_key(key), Some(source));
        }
        for bad in ["", "cam", "cam:", "cam:x", "cam:-1", "foo:1", "cam:1:2", ":1", "CAM:1"] {
            assert_eq!(VideoSource::from_key(bad), None, "{bad:?}");
        }
    }
}
