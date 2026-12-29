//! Settings page, camera part: the video-source dropdown (kept in step with plugged and unplugged
//! screens and cameras) and the 16:9 preview of the chosen source. The preview runs only while the
//! settings page is open (in a call with our video on it shows the call's own picture instead: a
//! camera cannot be opened twice, and choosing a source then swaps the call's source live). A source
//! that vanished falls back to `Still image`; one that cannot be opened leaves the preview blank and
//! shows the error. Cameras and screens open in the background (`Opening`).

use std::{cell::RefCell, rc::Rc, sync::mpsc, time::Duration};

use lancer_core::{engine::Engine, video::{
    camera::CameraCapture,
    devices::{build_device_list, effective, list_devices, selection, Choice, DeviceEntry, SourceWatcher},
    screen::ScreenCapture,
    slot::FrameSlot,
    sources::VideoSource,
    still::StillCapture,
}};
use slint::{ComponentHandle, Image, ModelRc, SharedString, Timer, VecModel};

use crate::{calls::{self, Capture, Pending}, still_avatar::Look, video_view, App, MainWindow, Pane};

const TICK: Duration = Duration::from_millis(250);
/// The preview is small: 10 pictures a second, at most 640x360, and screens are grabbed 5 times a second.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(100);
const PREVIEW_FIT: (u32, u32) = (640, 360);
const PREVIEW_FPS: u32 = 5;

/// Device look every 8 ticks (about 2 s).
const DEVICE_TICKS: u32 = 8;

fn preview_pump(slot: FrameSlot, weak: slint::Weak<MainWindow>) -> Timer {
    video_view::pump_small(slot, PREVIEW_INTERVAL, Some(PREVIEW_FIT), show_in(weak))
}

struct State {
    watcher: SourceWatcher,
    model: Rc<VecModel<SharedString>>,
    /// The source the user chose (kept even while it is unplugged, so it comes back).
    chosen: Choice,
    slot: FrameSlot,
    running: Option<(Choice, Capture)>,
    /// The source being opened (then `running` is empty).
    opening: Option<(Choice, Pending)>,
    /// The Test button is on: only then is a camera (or screen) opened for the preview.
    testing: bool,
    /// The source that could not be opened and why; it is not retried until something changes.
    failed: Option<(Choice, String)>,
    /// What the running still picture was drawn from.
    look: Option<Look>,
    ticks: u32,
    /// A device look running on a worker thread (listing cameras can be slow).
    pending: Option<mpsc::Receiver<Vec<DeviceEntry>>>,
    /// Shows the call's own picture while a call sends video.
    mirror: Option<Timer>,
    /// Keeps the slot-to-image timer alive.
    _view: Timer,
}

impl State {
    fn show_list(&self, ui: &MainWindow) {
        let list = self.watcher.list();
        self.model.set_vec(list.iter().map(|e| SharedString::from(e.name.as_str())).collect::<Vec<_>>());
        ui.set_cam_device(selection(Some(self.chosen), list) as i32);
    }

    fn show_error(&self, ui: &MainWindow) {
        let text = self.failed.as_ref().map_or("", |(_, e)| e.as_str());
        ui.set_cam_error(text.into());
        if self.failed.is_some() {
            ui.set_cam_preview_has(false);
        }
    }

    fn stop(&mut self) {
        self.failed = None;
        let was_opening = self.opening.take().is_some();
        if self.running.take().is_some() || was_opening {
            self.slot.clear(); // the view timer then hides the picture
        }
    }

    /// Open the source that is really used for `chosen`.
    fn start(&mut self, look: Look) {
        self.stop();
        let want = effective(Some(self.chosen), self.watcher.list());
        tracing::info!("camera preview: opening {want:?}");
        self.slot.clear();
        let opening = match want {
            Choice::Still => {
                let still = StillCapture::start(look.frame(), self.slot.clone());
                self.look = Some(look);
                return self.opened(want, Ok(Capture::Still(still)));
            }
            Choice::Source(VideoSource::Camera(i)) => CameraCapture::open(i, self.slot.clone()).map(Pending::Camera),
            Choice::Source(VideoSource::Screen(s)) => ScreenCapture::open(s, self.slot.clone(), PREVIEW_FPS).map(Pending::Screen),
        };
        match opening {
            Ok(pending) => self.opening = Some((want, pending)),
            Err(e) => self.opened(want, Err(format!("{e:#}"))),
        }
    }

    /// Take over a source that finished opening.
    fn finish_opening(&mut self) {
        let Some((want, pending)) = self.opening.as_mut() else { return };
        let want = *want;
        let Some(result) = pending.poll() else { return };
        self.opening = None;
        self.opened(want, result);
    }

    /// Keep the running source; on failure remember the error.
    fn opened(&mut self, want: Choice, result: Result<Capture, String>) {
        match result {
            Ok(r) => self.running = Some((want, r)),
            Err(e) => {
                lancer_core::debuglog::warn(format!("camera preview: {e}"));
                self.failed = Some((want, e));
            }
        }
    }
}

/// Puts a picture (or none) into the preview of the settings page.
fn show_in(weak: slint::Weak<MainWindow>) -> impl Fn(Option<Image>) + 'static {
    move |img| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_cam_preview_has(img.is_some());
        if let Some(img) = img {
            ui.set_cam_preview(img);
        }
    }
}

/// Wire the camera settings; keep the returned timer alive until the window closes.
pub(crate) fn wire(ui: &MainWindow, app: &Rc<RefCell<App>>, engine: &Engine) -> Timer {
    let slot = FrameSlot::new();
    let view = preview_pump(slot.clone(), ui.as_weak());
    let model = Rc::new(VecModel::<SharedString>::default());
    let state = Rc::new(RefCell::new(State {
        watcher: SourceWatcher::from_list(build_device_list(&[], &[])), // filled by the first look
        pending: None,
        model: model.clone(),
        chosen: app.borrow().cam_choice, // the saved source; the list shows it once it is available
        slot,
        running: None,
        opening: None,
        testing: false,
        failed: None,
        look: None,
        ticks: DEVICE_TICKS, // look at once when the page first opens
        mirror: None,
        _view: view,
    }));
    ui.set_cam_devices(ModelRc::from(model));
    state.borrow().show_list(ui);

    ui.on_cam_device_chosen({
        let (weak, state, app, engine) = (ui.as_weak(), state.clone(), app.clone(), engine.clone());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let choice = {
                let mut st = state.borrow_mut();
                let Some(entry) = usize::try_from(i).ok().and_then(|i| st.watcher.list().get(i).cloned()) else { return };
                st.chosen = entry.choice;
                st.failed = None; // choosing it again is how to retry; the next tick opens it
                st.show_error(&ui);
                if st.running.is_some() || st.opening.is_some() {
                    let look = Look::of(&app.borrow().me);
                    st.start(look);
                    st.show_error(&ui);
                }
                entry.choice
            };
            {
                let mut a = app.borrow_mut();
                a.cam_choice = choice;
                a.devices.cam_device = choice.key();
                a.persist();
            }
            // a call that sends video swaps to the new source on the fly
            if ui.get_call_active() && (ui.get_call_camera_on() || ui.get_call_sharing()) {
                calls::switch_source(&app, &engine, choice);
            }
        }
    });

    ui.on_cam_test_toggled({
        let (weak, state) = (ui.as_weak(), state.clone());
        move |on| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.testing = on;
            if !on {
                st.stop();
                st.mirror = None;
                ui.set_cam_preview_has(false);
                st.show_error(&ui);
            }
        }
    });

    let timer = Timer::default();
    let (weak, app) = (ui.as_weak(), app.clone());
    timer.start(slint::TimerMode::Repeated, TICK, move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = state.borrow_mut();
        if ui.get_pane() != Pane::Settings {
            st.stop();
            st.mirror = None;
            st.testing = false;
            ui.set_cam_testing(false);
            st.show_error(&ui);
            st.ticks = DEVICE_TICKS;
            return;
        }
        st.ticks += 1;
        if st.ticks >= DEVICE_TICKS && st.pending.is_none() {
            st.ticks = 0;
            let (tx, rx) = mpsc::channel();
            let _ = std::thread::Builder::new().name("devices".into()).spawn(move || {
                let _ = tx.send(list_devices());
            });
            st.pending = Some(rx);
        }
        let looked = match st.pending.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(list)) => Some(list),
            Some(Err(mpsc::TryRecvError::Empty)) => None,
            _ => {
                st.pending = None;
                None
            }
        };
        if let Some(list) = looked {
            st.pending = None;
            if st.watcher.update(list).is_some() {
                st.show_list(&ui);
            }
        }
        // In a call that sends video the preview mirrors the call's picture instead of opening a device.
        if st.testing && ui.get_call_active() && (ui.get_call_camera_on() || ui.get_call_sharing()) {
            if st.mirror.is_none() {
                if let Some(slot) = app.borrow().capture_slot() {
                    st.stop();
                    st.show_error(&ui);
                    st.mirror = Some(preview_pump(slot, weak.clone()));
                }
            }
            return;
        }
        if st.mirror.take().is_some() {
            ui.set_cam_preview_has(false);
        }
        st.finish_opening();
        let want = effective(Some(st.chosen), st.watcher.list());
        let failed = st.failed.as_ref().is_some_and(|(c, _)| *c == want);
        let mut restart = st.testing && !failed && st.opening.is_none() && st.running.as_ref().map_or(true, |(_, r)| !r.alive());
        // the source in use vanished (or the chosen one came back)
        restart |= st.running.as_ref().is_some_and(|(c, _)| *c != want);
        restart |= st.opening.as_ref().is_some_and(|(c, _)| *c != want);
        // the still picture follows a new avatar or name
        restart |= matches!(st.running, Some((Choice::Still, _))) && st.look.as_ref() != Some(&Look::of(&app.borrow().me));
        if restart {
            let look = Look::of(&app.borrow().me);
            st.start(look);
        }
        st.show_error(&ui);
    });
    timer
}
