//! Notification sounds: maps a `NotifyEvent` to a sound file (wav/mp3/ogg/flac) and plays it, unless
//! we are Busy or the message belongs to the chat that is open on screen. Missing files and a missing
//! audio device are never errors: the app just stays quiet.

use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc,
    },
    time::Duration,
};

use lancer_core::{model::{ChatId, Status}, notify::NotifyEvent};
use rodio::{buffer::SamplesBuffer, Decoder, OutputStream, OutputStreamHandle, Source};

/// Should this event make a sound right now? `focused` is the chat the user is looking at
/// (None when the window is hidden).
pub fn should_play(ev: &NotifyEvent, status: Status, focused: Option<&ChatId>) -> bool {
    if status == Status::Busy {
        return false;
    }
    match ev {
        NotifyEvent::MessageReceived { from } => focused != Some(&ChatId::Direct(from.clone())),
        NotifyEvent::GroupChatMessageReceived { group, .. } => focused != Some(&ChatId::GroupChat(*group)),
        _ => true,
    }
}

/// Every sound the app can make. File names (without extension) come from `file_stem`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    NewMessage,
    NewFile,
    FileDone,
    Nudge,
    RingIn,
    RingOut,
    MicOn,
    MicOff,
    SpeakerOn,
    SpeakerOff,
    CamOn,
    CamOff,
    MutedTalk,
}

/// File name without extension, looked up in `resources/sounds/`.
pub fn file_stem(s: Sound) -> &'static str {
    match s {
        Sound::NewMessage => "newmessage",
        Sound::NewFile => "newfile",
        Sound::FileDone => "filedone",
        Sound::Nudge => "nudge",
        Sound::RingIn => "ring_in",
        Sound::RingOut => "ring_out",
        Sound::MicOn => "mic_on",
        Sound::MicOff => "mic_off",
        Sound::SpeakerOn => "speaker_on",
        Sound::SpeakerOff => "speaker_off",
        Sound::CamOn => "cam_on",
        Sound::CamOff => "cam_off",
        Sound::MutedTalk => "muted_talk",
    }
}

/// Which sound an event makes. PeerOnline, CallEnded and FileFailed are silent.
pub fn for_event(ev: &NotifyEvent) -> Option<Sound> {
    match ev {
        NotifyEvent::MessageReceived { .. } | NotifyEvent::GroupChatMessageReceived { .. } => Some(Sound::NewMessage),
        NotifyEvent::FileOffer { .. } => Some(Sound::NewFile),
        NotifyEvent::FileComplete { .. } => Some(Sound::FileDone),
        NotifyEvent::IncomingCall { .. } => Some(Sound::RingIn),
        NotifyEvent::Nudge { .. } => Some(Sound::Nudge),
        NotifyEvent::PeerOnline { .. } | NotifyEvent::CallEnded { .. } | NotifyEvent::FileFailed { .. } => None,
    }
}

/// Accepted file extensions, in lookup order.
pub const EXTENSIONS: [&str; 4] = ["wav", "mp3", "ogg", "flac"];

/// Folders searched for sound files, best first.
pub fn sound_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = std::env::var_os("LANCER_SOUNDS") {
        dirs.push(PathBuf::from(d));
    }
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        dirs.push(exe_dir.join("resources").join("sounds"));
    }
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("resources").join("sounds"));
    dirs
}

/// First existing `<stem>.<ext>` (any of `EXTENSIONS`) in `dirs`; earlier folders win.
pub fn find_sound(dirs: &[PathBuf], stem: &str) -> Option<PathBuf> {
    dirs.iter()
        .flat_map(|d| EXTENSIONS.iter().map(move |e| d.join(format!("{stem}.{e}"))))
        .find(|p| p.is_file())
}

/// Keeps bursts apart: a multi-file send or a flood after reconnecting is one sound, not a pile.
/// `NewFile` / `FileDone` pass at most once per 2 s, `NewMessage` once per 0.5 s; the rest always pass.
#[derive(Default)]
pub struct Throttle {
    last: Vec<(Sound, std::time::Instant)>,
}

impl Throttle {
    /// The shortest gap between two plays of `sound` (None = unlimited).
    pub fn window(sound: Sound) -> Option<std::time::Duration> {
        match sound {
            Sound::NewFile | Sound::FileDone => Some(std::time::Duration::from_secs(2)),
            Sound::NewMessage => Some(std::time::Duration::from_millis(500)),
            _ => None,
        }
    }

    /// May `sound` play at `now`? A sound that passes starts its own window.
    pub fn allow(&mut self, sound: Sound, now: std::time::Instant) -> bool {
        let Some(window) = Self::window(sound) else { return true };
        match self.last.iter_mut().find(|(s, _)| *s == sound) {
            Some((_, at)) if now.saturating_duration_since(*at) < window => false,
            Some((_, at)) => {
                *at = now;
                true
            }
            None => {
                self.last.push((sound, now));
                true
            }
        }
    }
}

pub struct Player {
    // The stream must stay alive for the handle to work.
    _stream: OutputStream,
    handle: OutputStreamHandle,
    dirs: Vec<PathBuf>,
    /// 0.0 ..= 1.0, set from the settings slider.
    pub volume: f32,
    /// The ringtone that is looping now, if any (see `start_loop`).
    looping: RefCell<Option<(Sound, Arc<LoopControl>)>>,
    /// The default output device when the stream was opened (a change means the stream is stale).
    opened_on: Option<String>,
    /// A play failed: the stream is probably dead (device unplugged).
    failed: Cell<bool>,
}

/// Shared with the looping source on the audio thread.
struct LoopControl {
    stop: AtomicBool,
    /// An `f32` as bits.
    volume: AtomicU32,
}

/// Name of the system's default output device now (None: there is none).
pub fn default_output_name() -> Option<String> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    rodio::cpal::default_host().default_output_device().and_then(|d| d.name().ok())
}

impl Player {
    /// None when there is no audio device.
    pub fn open() -> Option<Player> {
        match OutputStream::try_default() {
            Ok((stream, handle)) => Some(Player {
                _stream: stream,
                handle,
                dirs: sound_dirs(),
                volume: 1.0,
                looping: RefCell::new(None),
                opened_on: default_output_name(),
                failed: Cell::new(false),
            }),
            Err(e) => {
                tracing::debug!("no audio output, sounds disabled: {e}"); // retried every second (`App::poll_sound`)
                None
            }
        }
    }

    /// The output device changed or went away, or a play failed: open the player again.
    pub fn needs_reopen(&self) -> bool {
        self.failed.get() || default_output_name() != self.opened_on
    }

    /// New volume (0.0 ..= 1.0), also for the ringtone that is looping now.
    pub fn set_volume(&mut self, v: f32) {
        self.volume = v;
        if let Some((_, control)) = &*self.looping.borrow() {
            control.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
    }

    /// The ringtone that loops now, if any.
    pub fn loop_sound(&self) -> Option<Sound> {
        self.looping.borrow().as_ref().map(|(s, _)| *s)
    }

    /// Play the sound for `ev` in the background (nothing for silent events).
    pub fn play(&self, ev: &NotifyEvent) {
        if let Some(s) = for_event(ev) {
            self.play_sound(s);
        }
    }

    /// The whole file, decoded before playback starts. It goes to the mixer directly (`play_raw`), not
    /// through a `Sink`: a sink starts as silence in another format, which can garble the first samples.
    fn decode(path: &Path) -> anyhow::Result<SamplesBuffer<f32>> {
        let source = Decoder::new(BufReader::new(File::open(path)?))?;
        let (channels, rate) = (source.channels(), source.sample_rate());
        let samples: Vec<f32> = source.convert_samples().collect();
        Ok(SamplesBuffer::new(channels, rate, samples))
    }

    /// Play one sound in the background; silently does nothing if the file is missing.
    pub fn play_sound(&self, sound: Sound) {
        let stem = file_stem(sound);
        let Some(path) = find_sound(&self.dirs, stem) else {
            tracing::debug!("no sound file {stem}");
            return;
        };
        let volume = self.volume.clamp(0.0, 1.0);
        let result = Self::decode(&path).and_then(|source| Ok(self.handle.play_raw(source.amplify(volume))?));
        if let Err(e) = result {
            self.failed.set(true);
            tracing::warn!("could not play {}: {e:#}", path.display());
        }
    }

    /// Loop `sound` (a ringtone) until `stop_loop`; replaces a running loop. Does nothing if the
    /// file is missing. The caller decides whether we may make noise (Busy).
    pub fn start_loop(&self, sound: Sound) {
        self.stop_loop();
        let Some(path) = find_sound(&self.dirs, file_stem(sound)) else { return };
        let volume = self.volume.clamp(0.0, 1.0);
        let control = Arc::new(LoopControl { stop: AtomicBool::new(false), volume: AtomicU32::new(volume.to_bits()) });
        let shared = control.clone();
        let result = Self::decode(&path).and_then(|source| {
            let looped = source.buffered().repeat_infinite().amplify(volume).stoppable();
            Ok(self.handle.play_raw(looped.periodic_access(Duration::from_millis(10), move |s| {
                if shared.stop.load(Ordering::Relaxed) {
                    s.stop();
                }
                s.inner_mut().set_factor(f32::from_bits(shared.volume.load(Ordering::Relaxed)));
            }))?)
        });
        match result {
            Ok(()) => *self.looping.borrow_mut() = Some((sound, control)),
            Err(e) => {
                self.failed.set(true);
                tracing::warn!("could not loop {}: {e:#}", path.display());
            }
        }
    }

    /// Stop the looping ringtone (no-op when none runs).
    pub fn stop_loop(&self) {
        if let Some((_, control)) = self.looping.borrow_mut().take() {
            control.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// A closed player must not leave a ringtone behind.
impl Drop for Player {
    fn drop(&mut self) {
        self.stop_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lancer_core::identity::UserId;
    use uuid::Uuid;

    fn u(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    #[test]
    fn busy_is_always_silent() {
        let ev = NotifyEvent::PeerOnline { peer: u("amy") };
        assert!(should_play(&ev, Status::Online, None));
        assert!(should_play(&ev, Status::Away, None));
        assert!(should_play(&ev, Status::Stealth, None));
        assert!(!should_play(&ev, Status::Busy, None));
        assert!(!should_play(&NotifyEvent::IncomingCall { from: u("amy") }, Status::Busy, None));
    }

    #[test]
    fn no_sound_for_the_open_chat_only() {
        let open = ChatId::Direct(u("amy"));
        let from_amy = NotifyEvent::MessageReceived { from: u("amy") };
        let from_bob = NotifyEvent::MessageReceived { from: u("bob") };
        assert!(!should_play(&from_amy, Status::Online, Some(&open)));
        assert!(should_play(&from_bob, Status::Online, Some(&open)));
        assert!(should_play(&from_amy, Status::Online, None)); // window hidden: still ring

        let g = Uuid::new_v4();
        let group_open = ChatId::GroupChat(g);
        let in_group = NotifyEvent::GroupChatMessageReceived { group: g, from: u("bob") };
        let other_group = NotifyEvent::GroupChatMessageReceived { group: Uuid::new_v4(), from: u("bob") };
        assert!(!should_play(&in_group, Status::Online, Some(&group_open)));
        assert!(should_play(&other_group, Status::Online, Some(&group_open)));
        // a direct chat with the same person does not silence group messages
        assert!(should_play(&in_group, Status::Online, Some(&ChatId::Direct(u("bob")))));
    }

    #[test]
    fn calls_and_files_ignore_the_open_chat() {
        let open = ChatId::Direct(u("amy"));
        assert!(should_play(&NotifyEvent::IncomingCall { from: u("amy") }, Status::Online, Some(&open)));
        assert!(should_play(&NotifyEvent::FileOffer { from: u("amy") }, Status::Online, Some(&open)));
    }

    #[test]
    fn find_sound_skips_missing_files_and_prefers_earlier_dirs() {
        let base = std::env::temp_dir().join(format!("lancer-sound-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("newmessage.wav"), b"x").unwrap();
        std::fs::write(a.join("newmessage.ogg"), b"x").unwrap();
        std::fs::write(b.join("nudge.flac"), b"x").unwrap();
        let dirs = vec![a.clone(), b.clone()];
        assert_eq!(find_sound(&dirs, "newmessage"), Some(a.join("newmessage.ogg")));
        assert_eq!(find_sound(&dirs, "nudge"), Some(b.join("nudge.flac")));
        assert_eq!(find_sound(&dirs, "filedone"), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stems_match_the_spec() {
        let all = [
            (Sound::NewMessage, "newmessage"), (Sound::NewFile, "newfile"), (Sound::FileDone, "filedone"),
            (Sound::Nudge, "nudge"), (Sound::RingIn, "ring_in"), (Sound::RingOut, "ring_out"),
            (Sound::MicOn, "mic_on"), (Sound::MicOff, "mic_off"), (Sound::SpeakerOn, "speaker_on"),
            (Sound::SpeakerOff, "speaker_off"), (Sound::CamOn, "cam_on"), (Sound::CamOff, "cam_off"),
            (Sound::MutedTalk, "muted_talk"),
        ];
        for (s, stem) in all {
            assert_eq!(file_stem(s), stem);
        }
    }

    #[test]
    fn events_map_to_sounds_and_some_are_silent() {
        let g = Uuid::nil();
        assert_eq!(for_event(&NotifyEvent::MessageReceived { from: u("a") }), Some(Sound::NewMessage));
        assert_eq!(for_event(&NotifyEvent::GroupChatMessageReceived { group: g, from: u("a") }), Some(Sound::NewMessage));
        assert_eq!(for_event(&NotifyEvent::FileOffer { from: u("a") }), Some(Sound::NewFile));
        assert_eq!(for_event(&NotifyEvent::FileComplete { peer: u("a") }), Some(Sound::FileDone));
        assert_eq!(for_event(&NotifyEvent::IncomingCall { from: u("a") }), Some(Sound::RingIn));
        assert_eq!(for_event(&NotifyEvent::Nudge { from: u("a") }), Some(Sound::Nudge));
        assert_eq!(for_event(&NotifyEvent::PeerOnline { peer: u("a") }), None);
        assert_eq!(for_event(&NotifyEvent::CallEnded { peer: u("a") }), None);
        assert_eq!(for_event(&NotifyEvent::FileFailed { peer: u("a") }), None);
    }

    #[test]
    fn extensions_are_tried_in_order_within_one_folder() {
        let d = std::env::temp_dir().join(format!("lancer-sound-ext-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("ring_in.flac"), b"x").unwrap();
        std::fs::write(d.join("ring_in.mp3"), b"x").unwrap();
        let dirs = vec![d.clone()];
        assert_eq!(find_sound(&dirs, "ring_in"), Some(d.join("ring_in.mp3")));
        std::fs::write(d.join("ring_in.wav"), b"x").unwrap();
        assert_eq!(find_sound(&dirs, "ring_in"), Some(d.join("ring_in.wav")));
        assert_eq!(find_sound(&dirs, "ring_in.txt"), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn throttle_limits_file_and_message_sounds_per_window() {
        use std::time::{Duration, Instant};
        let mut t = Throttle::default();
        let t0 = Instant::now();
        assert!(t.allow(Sound::NewFile, t0));
        assert!(!t.allow(Sound::NewFile, t0 + Duration::from_millis(1999)));
        assert!(t.allow(Sound::NewFile, t0 + Duration::from_secs(2)));
        assert!(t.allow(Sound::NewMessage, t0));
        assert!(!t.allow(Sound::NewMessage, t0 + Duration::from_millis(499)));
        assert!(t.allow(Sound::NewMessage, t0 + Duration::from_millis(500)));
        // FileDone has its own window, independent of NewFile
        assert!(t.allow(Sound::FileDone, t0 + Duration::from_millis(10)));
        assert!(!t.allow(Sound::FileDone, t0 + Duration::from_millis(20)));
    }

    #[test]
    fn throttle_never_limits_the_other_sounds() {
        use std::time::Instant;
        let mut t = Throttle::default();
        let now = Instant::now();
        for s in [Sound::Nudge, Sound::RingIn, Sound::RingOut, Sound::MicOn, Sound::CamOff, Sound::MutedTalk] {
            assert_eq!(Throttle::window(s), None);
            assert!(t.allow(s, now));
            assert!(t.allow(s, now));
        }
    }

    #[test]
    fn the_open_chat_only_silences_messages_while_its_pane_is_showing() {
        let amy = ChatId::Direct(u("amy"));
        let msg = NotifyEvent::MessageReceived { from: u("amy") };
        // pane showing: the caller passes the open chat -> silent
        assert!(!should_play(&msg, Status::Online, Some(&amy)));
        // Settings pane, hidden window: the caller passes None -> plays
        assert!(should_play(&msg, Status::Online, None));
        // other kinds of events are never silenced by the open chat
        assert!(should_play(&NotifyEvent::FileOffer { from: u("amy") }, Status::Online, Some(&amy)));
        assert!(should_play(&NotifyEvent::Nudge { from: u("amy") }, Status::Online, Some(&amy)));
    }
}
