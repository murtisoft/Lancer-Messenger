//! Picture sources (camera, screen, still image) and the video state of a call.

use std::{cell::RefCell, rc::Rc};

use lancer_core::{
    engine::Engine,
    identity::UserId,
    video::{
        camera::CameraCapture,
        devices::Choice,
        screen::{ScreenCapture, DEFAULT_FPS},
        slot::FrameSlot,
        sources::VideoSource,
        still::StillCapture,
        Opening,
    },
};
use slint::VecModel;

use crate::{
    calls::{refresh_any, set_video},
    i18n::{tr, tr_args},
    sound::Sound,
    still_avatar::Look,
    App, CallTile,
};

/// A running picture source for a call or the settings preview. It writes into a `FrameSlot`;
/// dropping it stops it.
pub(crate) enum Capture {
    Camera(CameraCapture),
    Screen(ScreenCapture),
    /// The still image (black picture with our avatar); counts as a camera.
    Still(StillCapture),
}

impl Capture {
    /// False once it ended by itself.
    pub(crate) fn alive(&self) -> bool {
        match self {
            Capture::Camera(c) => c.is_running(),
            Capture::Screen(s) => s.is_running(),
            Capture::Still(s) => s.is_running(),
        }
    }
}

/// A camera or screen that is still opening.
pub(crate) enum Pending {
    Camera(Opening<CameraCapture>),
    Screen(Opening<ScreenCapture>),
}

impl Pending {
    pub(crate) fn poll(&mut self) -> Option<Result<Capture, String>> {
        let done = match self {
            Pending::Camera(o) => o.poll()?.map(Capture::Camera),
            Pending::Screen(o) => o.poll()?.map(Capture::Screen),
        };
        Some(done.map_err(|e| format!("{e:#}")))
    }
}

pub(crate) struct Waiting {
    pub(crate) source: Pending,
    /// Our video was off when this was asked for: its start gets the sound.
    pub(crate) video_was_off: bool,
}

/// What `start_capture` did.
pub(crate) enum Started {
    /// The picture runs; `fell_back`: the still image replaced a source that cannot be opened.
    Now { fell_back: bool },
    /// Still opening; `poll_opening` finishes it.
    Opening,
}

/// Video state of the UI during a call (lives in `App`).
#[derive(Default)]
pub(crate) struct VideoUi {
    pub(crate) capture: Option<Capture>,
    /// The source being opened (then `capture` is empty).
    pub(crate) waiting: Option<Waiting>,
    /// The call grid: the tile model shown in the window and the timers feeding its tiles (~15 fps).
    pub(crate) tiles: Option<Rc<VecModel<CallTile>>>,
    pub(crate) tile_views: Vec<slint::Timer>,
    /// Who each row of `tiles` shows, so a rebuild can keep the pictures that are still live.
    pub(crate) tile_ids: Vec<UserId>,
}

impl VideoUi {
    /// Our video is running or about to.
    pub(crate) fn is_on(&self) -> bool {
        self.capture.is_some() || self.waiting.is_some()
    }

    pub(crate) fn camera_on(&self) -> bool {
        matches!(self.capture, Some(Capture::Camera(_) | Capture::Still(_))) || matches!(self.waiting, Some(Waiting { source: Pending::Camera(_), .. }))
    }

    pub(crate) fn sharing(&self) -> bool {
        matches!(self.capture, Some(Capture::Screen(_))) || matches!(self.waiting, Some(Waiting { source: Pending::Screen(_), .. }))
    }

    /// What we send, for the debug log.
    pub(crate) fn source_name(&self) -> &'static str {
        match &self.capture {
            Some(Capture::Still(_)) => "still",
            _ if self.sharing() => "screen",
            _ if self.camera_on() => "camera",
            _ => "none",
        }
    }

    /// Log memory use together with what is being sent.
    pub(crate) fn log_stats(&self, event: &str) {
        lancer_core::procstat::log(event, &format!("call video: {}", self.source_name()));
    }

    /// No picture has gone out since the video was last off.
    pub(crate) fn was_off(&self) -> bool {
        self.waiting.as_ref().map_or(self.capture.is_none(), |w| w.video_was_off)
    }
}

impl App {
    /// Start grabbing `choice` into the engine's outgoing slot (stops the previous source first).
    /// A camera or screen opens in the background. One that cannot be opened (camera busy or
    /// unplugged) is replaced by the still image.
    fn start_capture(&mut self, choice: Choice) -> Result<Started, String> {
        let video_was_off = self.video.was_off();
        self.video.waiting = None;
        self.video.capture = None;
        let slot = self.capture_slot().ok_or_else(|| tr("group video needs the audio devices"))?;
        slot.clear();
        let opening = match choice {
            Choice::Still => {
                self.start_still(slot);
                return Ok(Started::Now { fell_back: false });
            }
            Choice::Source(VideoSource::Camera(index)) => CameraCapture::open(index, slot.clone()).map(Pending::Camera),
            Choice::Source(VideoSource::Screen(screen)) => ScreenCapture::open(screen, slot.clone(), DEFAULT_FPS).map(Pending::Screen),
        };
        match opening {
            Ok(source) => {
                self.video.waiting = Some(Waiting { source, video_was_off });
                Ok(Started::Opening)
            }
            Err(e) => {
                self.fall_back(slot, &format!("{e:#}"));
                Ok(Started::Now { fell_back: true })
            }
        }
    }

    fn start_still(&mut self, slot: FrameSlot) {
        slot.clear();
        self.video.capture = Some(Capture::Still(StillCapture::start(Look::of(&self.me).frame(), slot)));
    }

    fn fall_back(&mut self, slot: FrameSlot, error: &str) {
        lancer_core::debuglog::warn(format!("video source: {error}; using the still image"));
        self.call_note(tr("Could not start the camera or screen share; showing the still image instead."));
        self.start_still(slot);
    }

    /// The source being opened, once it is done: `(video_was_off, fell_back or error)`.
    fn finish_opening(&mut self) -> Option<(bool, Result<bool, String>)> {
        let result = self.video.waiting.as_mut()?.source.poll()?;
        let video_was_off = self.video.waiting.take()?.video_was_off;
        let fell_back = match result {
            Ok(capture) => {
                self.video.capture = Some(capture);
                Ok(false)
            }
            Err(e) => match self.capture_slot() {
                Some(slot) => {
                    self.fall_back(slot, &e);
                    Ok(true)
                }
                None => Err(e),
            },
        };
        Some((video_was_off, fell_back))
    }

    /// Stop our outgoing picture, or cancel one being opened; says whether video had been on.
    fn stop_capture(&mut self) -> bool {
        let was_on = !self.video.was_off();
        self.video.waiting = None;
        self.video.capture = None;
        if let Some(slot) = self.capture_slot() {
            slot.clear();
        }
        if was_on {
            self.video.log_stats("video stop");
        }
        was_on
    }

    /// The call started with our video on (we rang with video): open the first camera.
    /// Says whether the picture already runs (the chosen still image); no sound here (`start_bar` plays it).
    /// A camera still opening gets its sound once it is there.
    pub(crate) fn start_default_camera(&mut self) -> bool {
        if self.video.waiting.is_some() {
            return false; // already opening
        }
        let started = match self.start_capture(self.cam_choice) {
            Ok(Started::Now { fell_back }) => !fell_back,
            Ok(Started::Opening) => false,
            Err(e) => {
                lancer_core::debuglog::warn(format!("video call without camera: {e}"));
                let engine = self.engine.clone();
                let _ = slint::spawn_local(async move { set_video(&engine, false).await });
                false
            }
        };
        self.video.log_stats("video start");
        self.refresh_video();
        started
    }
}

/// Send `choice` (camera, screen or window) from now on: start it, then tell the peer our video is on.
pub(crate) fn switch_source(app: &Rc<RefCell<App>>, engine: &Engine, choice: Choice) {
    let video_was_off = app.borrow().video.was_off();
    let started = app.borrow_mut().start_capture(choice);
    app.borrow().video.log_stats("video start");
    match started {
        Ok(Started::Opening) => refresh_any(app), // the buttons show it at once
        Ok(Started::Now { fell_back }) => announce(app, engine, video_was_off, Ok(fell_back)),
        Err(e) => announce(app, engine, video_was_off, Err(e)),
    }
}

/// Ten times a second: take over a camera or screen that finished opening.
pub(crate) fn poll_opening(app: &Rc<RefCell<App>>, engine: &Engine) {
    let done = app.borrow_mut().finish_opening();
    if let Some((video_was_off, fell_back)) = done {
        announce(app, engine, video_was_off, fell_back);
    }
}

/// Tell the others how starting a source went (`Ok`: whether it fell back to the still image).
fn announce(app: &Rc<RefCell<App>>, engine: &Engine, video_was_off: bool, started: Result<bool, String>) {
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        match started {
            Ok(fell_back) => {
                set_video(&engine, true).await;
                engine.force_video_keyframe(); // new source: everyone gets a keyframe at once
                // any source that really started, and only from "video off"
                if video_was_off && !fell_back {
                    app.borrow().cue(Sound::CamOn);
                }
            }
            Err(e) => {
                set_video(&engine, false).await;
                app.borrow_mut().call_note(tr_args("Video failed: {}", &[&e.to_string()]));
            }
        }
        refresh_any(&app);
    });
}

/// About once a second: notice a capture that ended by itself, so the others do not keep looking at
/// its last picture. A dead camera (unplugged, or taken by another app) is replaced by the still
/// image; a lost screen share (window closed, display gone) stops sharing.
pub(crate) fn poll_capture(app: &Rc<RefCell<App>>, engine: &Engine) {
    let (camera_died, screen_died) = match &app.borrow().video.capture {
        Some(Capture::Camera(c)) => (!c.is_running(), false),
        Some(Capture::Screen(s)) => (false, !s.is_running()),
        _ => (false, false),
    };
    if camera_died {
        lancer_core::debuglog::warn(format!("the camera stopped during the call; using the still image"));
        app.borrow_mut().call_note(tr("The camera stopped; showing the still image instead."));
        app.borrow().cue(Sound::CamOff);
        switch_source(app, engine, Choice::Still);
    } else if screen_died {
        app.borrow_mut().call_note(tr("Screen sharing stopped: the screen is no longer available."));
        stop_source(app, engine); // plays the cue
    }
}

/// Stop sending our video (camera off / stop sharing); the peer is told.
pub(crate) fn stop_source(app: &Rc<RefCell<App>>, engine: &Engine) {
    let was_on = app.borrow_mut().stop_capture();
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        set_video(&engine, false).await;
        if was_on {
            app.borrow().cue(Sound::CamOff);
        }
        refresh_any(&app);
    });
}
