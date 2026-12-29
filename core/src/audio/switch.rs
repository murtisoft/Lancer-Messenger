//! Live audio device swapping for calls. The call keeps one `MicHandle` / `SpeakerHandle` for its whole
//! life (encoder, mixer and jitter buffers hang on them); a `Switch` only replaces the cpal stream
//! behind the handle. A wanted device that is gone falls back to the default one, and with no device
//! at all the call goes on listen-only (mic: silence) or mute (speaker) until one appears.
//! Streams are not `Send`: keep the `Switch` on the thread that created it (the UI thread).

use anyhow::Result;

use super::{
    mic::{has_default_input, input_device_names, Mic, MicHandle},
    speaker::{has_default_output, output_device_names, Speaker, SpeakerHandle},
};

/// Which device to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Named(String),
    Default,
    Nothing,
}

/// The wanted device if it is there, else the default one, else nothing. Pure.
pub fn pick(wanted: Option<&str>, available: &[String], default_exists: bool) -> Choice {
    if let Some(w) = wanted {
        if available.iter().any(|a| a == w) {
            return Choice::Named(w.to_string());
        }
    }
    if default_exists {
        Choice::Default
    } else {
        Choice::Nothing
    }
}

/// Whether `Switch::poll` should (re)open a device. `in_use` is the name of the open device and whether
/// it failed (unplugged). Yes when: the device in use failed; there is none yet and something could be
/// opened; or the wanted device is listed again while another one (the fallback) is in use. Pure.
pub fn should_reopen(in_use: Option<(&str, bool)>, wanted: Option<&str>, available: &[String], default_exists: bool) -> bool {
    let wanted_listed = wanted.is_some_and(|w| available.iter().any(|a| a == w));
    match in_use {
        Some((name, failed)) => failed || (wanted_listed && wanted != Some(name)),
        None => default_exists || wanted_listed,
    }
}

/// What a `Switch` is doing now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Running on `name`; `fell_back` = it is not the device that was asked for.
    Active { name: String, fell_back: bool },
    /// No device: listen-only (mic) or silent (speaker).
    Nothing,
}

/// A cpal device kind (`Mic`, `Speaker`) a `Switch` can run.
pub trait Io: Sized {
    type Handle: Clone + Default;
    fn names() -> Vec<String>;
    fn has_default() -> bool;
    fn open(handle: Self::Handle, name: Option<&str>) -> Result<Self>;
    fn failed(&self) -> bool;
    fn name(&self) -> &str;
}

impl Io for Mic {
    type Handle = MicHandle;
    fn names() -> Vec<String> {
        input_device_names()
    }
    fn has_default() -> bool {
        has_default_input()
    }
    fn open(handle: MicHandle, name: Option<&str>) -> Result<Mic> {
        Mic::open_on(handle, name)
    }
    fn failed(&self) -> bool {
        self.has_failed()
    }
    fn name(&self) -> &str {
        &self.device_name
    }
}

impl Io for Speaker {
    type Handle = SpeakerHandle;
    fn names() -> Vec<String> {
        output_device_names()
    }
    fn has_default() -> bool {
        has_default_output()
    }
    fn open(handle: SpeakerHandle, name: Option<&str>) -> Result<Speaker> {
        Speaker::open_on(handle, name)
    }
    fn failed(&self) -> bool {
        self.has_failed()
    }
    fn name(&self) -> &str {
        &self.device_name
    }
}

pub struct Switch<D: Io> {
    handle: D::Handle,
    device: Option<D>,
    wanted: Option<String>,
    /// The device list as it was when the wanted device, though listed, failed to open. While the list
    /// stays like that the fallback is left alone.
    refused: Option<Vec<String>>,
    /// The last failure written to the debug log (`poll` retries every second: the same failure is logged once).
    last_error: Option<String>,
}

pub type MicSwitch = Switch<Mic>;
pub type SpeakerSwitch = Switch<Speaker>;

impl<D: Io> Switch<D> {
    /// Open `wanted` (`None` = default); the handle exists even when nothing could be opened.
    pub fn new(wanted: Option<String>) -> Switch<D> {
        let mut s = Switch { handle: D::Handle::default(), device: None, wanted, refused: None, last_error: None };
        s.reopen();
        s
    }

    /// Give this to the engine once; it stays valid across swaps.
    pub fn handle(&self) -> D::Handle {
        self.handle.clone()
    }

    /// Choose another device (`None` = default) and restart the stream.
    pub fn set_wanted(&mut self, wanted: Option<String>) -> Status {
        self.wanted = wanted;
        self.reopen()
    }

    /// Call about once a second: if the device failed (unplugged), there is none yet, or the wanted device
    /// is back after a fallback, try again (see `should_reopen`). `Some` only when something changed.
    pub fn poll(&mut self) -> Option<Status> {
        let in_use = self.device.as_ref().map(|d| (d.name().to_string(), d.failed()));
        // the common case, without listing the devices: the wanted (or any) device runs fine
        if matches!(&in_use, Some((name, false)) if self.wanted.as_deref().map_or(true, |w| w == name)) {
            return None;
        }
        let names = D::names();
        if self.refused.as_ref().is_some_and(|l| *l != names) {
            self.refused = None; // something was plugged or unplugged: worth another try
        }
        let failed = matches!(&in_use, Some((_, true)));
        if self.refused.is_some() && in_use.is_some() && !failed {
            return None;
        }
        if !should_reopen(in_use.as_ref().map(|(n, f)| (n.as_str(), *f)), self.wanted.as_deref(), &names, D::has_default()) {
            return None;
        }
        let before = self.status();
        let after = self.reopen();
        (failed || after != before).then_some(after)
    }

    pub fn status(&self) -> Status {
        match &self.device {
            Some(d) => Status::Active { name: d.name().to_string(), fell_back: self.wanted.as_deref().is_some_and(|w| w != d.name()) },
            None => Status::Nothing,
        }
    }

    /// Write `msg` to the debug log unless it is the failure logged last; says whether it was written.
    fn log_once(&mut self, msg: String) -> bool {
        if self.last_error.as_deref() == Some(msg.as_str()) {
            return false;
        }
        crate::debuglog::warn(&msg);
        self.last_error = Some(msg);
        true
    }

    fn reopen(&mut self) -> Status {
        self.device = None; // release the old stream first: some drivers allow only one
        self.refused = None;
        let names = D::names();
        let choice = pick(self.wanted.as_deref(), &names, D::has_default());
        let first = match &choice {
            Choice::Named(n) => D::open(self.handle.clone(), Some(n)),
            Choice::Default => D::open(self.handle.clone(), None),
            Choice::Nothing => Err(anyhow::anyhow!("no audio device")),
        };
        self.device = match (first, &choice) {
            (Ok(d), _) => {
                self.last_error = None;
                Some(d)
            }
            (Err(e), Choice::Named(n)) => {
                self.refused = Some(names);
                // one message for both outcomes, so that retrying does not log again and again
                match D::open(self.handle.clone(), None) {
                    Ok(d) => {
                        self.log_once(format!("audio device \"{n}\" failed ({e:#}), using the default one"));
                        Some(d)
                    }
                    Err(second) => {
                        self.log_once(format!("audio device \"{n}\" failed ({e:#}), the default one too: {second:#}"));
                        None
                    }
                }
            }
            (Err(e), Choice::Default) => {
                self.log_once(format!("the default audio device failed: {e:#}"));
                None
            }
            (Err(e), Choice::Nothing) => {
                tracing::debug!("no audio device: {e:#}");
                None
            }
        };
        self.status()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn wanted_device_wins_when_present() {
        assert_eq!(pick(Some("USB mic"), &names(&["Built-in", "USB mic"]), true), Choice::Named("USB mic".into()));
    }

    #[test]
    fn missing_device_falls_back_to_the_default() {
        assert_eq!(pick(Some("USB mic"), &names(&["Built-in"]), true), Choice::Default);
        assert_eq!(pick(None, &names(&["Built-in"]), true), Choice::Default);
    }

    #[test]
    fn no_device_at_all_means_nothing() {
        assert_eq!(pick(Some("USB mic"), &[], false), Choice::Nothing);
        assert_eq!(pick(None, &[], false), Choice::Nothing);
        // the wanted one still works without a system default
        assert_eq!(pick(Some("USB mic"), &names(&["USB mic"]), false), Choice::Named("USB mic".into()));
    }

    #[test]
    fn a_working_wanted_device_is_left_alone() {
        assert!(!should_reopen(Some(("USB mic", false)), Some("USB mic"), &names(&["Built-in", "USB mic"]), true));
        assert!(!should_reopen(Some(("Built-in", false)), None, &names(&["Built-in"]), true));
    }

    #[test]
    fn a_failed_device_is_reopened() {
        assert!(should_reopen(Some(("USB mic", true)), Some("USB mic"), &names(&["Built-in"]), true));
    }

    #[test]
    fn the_wanted_device_is_taken_back_when_it_is_listed_again() {
        assert!(should_reopen(Some(("Built-in", false)), Some("USB mic"), &names(&["Built-in", "USB mic"]), true));
        // still gone: stay on the fallback
        assert!(!should_reopen(Some(("Built-in", false)), Some("USB mic"), &names(&["Built-in"]), true));
    }

    #[test]
    fn without_a_device_it_tries_only_when_something_can_be_opened() {
        assert!(should_reopen(None, Some("USB mic"), &names(&["Built-in"]), true));
        assert!(!should_reopen(None, Some("USB mic"), &[], false));
        assert!(should_reopen(None, Some("USB mic"), &names(&["USB mic"]), false));
    }

    use std::cell::Cell;

    thread_local! {
        static OPENS: Cell<bool> = const { Cell::new(false) };
        /// Fake devices that are open right now.
        static LIVE: Cell<i32> = const { Cell::new(0) };
    }

    /// A fake device: opens only while `OPENS` is set; no device names, but a default one.
    struct Fake(String);

    impl Io for Fake {
        type Handle = ();
        fn names() -> Vec<String> {
            Vec::new()
        }
        fn has_default() -> bool {
            true
        }
        fn open(_: (), name: Option<&str>) -> Result<Fake> {
            if OPENS.get() {
                LIVE.set(LIVE.get() + 1);
                Ok(Fake(name.unwrap_or("default").to_string()))
            } else {
                anyhow::bail!("busy")
            }
        }
        fn failed(&self) -> bool {
            false
        }
        fn name(&self) -> &str {
            &self.0
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            LIVE.set(LIVE.get() - 1);
        }
    }

    #[test]
    fn dropping_the_switch_closes_the_device_and_a_swap_keeps_one_open() {
        OPENS.set(true);
        LIVE.set(0);
        let mut s = Switch::<Fake>::new(None);
        assert_eq!(LIVE.get(), 1);
        s.set_wanted(Some("other".into()));
        assert_eq!(LIVE.get(), 1, "the old device is closed by the swap");
        drop(s);
        assert_eq!(LIVE.get(), 0, "nothing stays open after the switch is dropped");
    }

    #[test]
    fn log_once_skips_a_repeated_failure() {
        OPENS.set(false);
        let mut s = Switch::<Fake>::new(None);
        assert!(!s.log_once("the default audio device failed: busy".into()), "already logged by `new`");
        assert!(s.log_once("something else".into()));
        assert!(!s.log_once("something else".into()));
    }

    #[test]
    fn a_failing_default_device_means_nothing_and_a_working_one_clears_the_error() {
        OPENS.set(false);
        let mut s = Switch::<Fake>::new(None);
        assert_eq!(s.status(), Status::Nothing);
        assert_eq!(s.last_error.as_deref(), Some("the default audio device failed: busy"));
        assert_eq!(s.set_wanted(None), Status::Nothing, "retrying keeps the same single error");
        OPENS.set(true);
        assert_eq!(s.set_wanted(None), Status::Active { name: "default".into(), fell_back: false });
        assert_eq!(s.last_error, None);
    }
}
