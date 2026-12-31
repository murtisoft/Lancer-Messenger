//! Settings page, microphone part: the capture-device dropdown (kept in step with plugged and
//! unplugged devices) and the input-level bar fed by `MicTest` while the Test button is on.
//! The test mutes us in the current call (`Engine::set_mic_test`). Everything runs on the UI thread.

use std::{cell::RefCell, rc::Rc, time::Duration};

use lancer_core::{
    audio::{
        devices::{selection, wanted_device, DeviceWatcher},
        meter::MicTest,
        switch::Status,
    },
    engine::Engine,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{i18n::tr, App, MainWindow, Pane};

/// Level timer period (about 30 frames a second) and how many ticks make the ~2 s device look.
const TICK: Duration = Duration::from_millis(33);
const DEVICE_TICKS: u32 = 60;

struct State {
    watcher: DeviceWatcher,
    model: Rc<VecModel<SharedString>>,
    /// The entry the user chose (stays even while that device is unplugged, so it comes back).
    chosen: String,
    test: Option<MicTest>,
    ticks: u32,
}

impl State {
    /// Put the watcher's list into the dropdown model and select the chosen entry (0 if missing).
    fn show_list(&self, ui: &MainWindow) {
        let list = self.watcher.list();
        self.model.set_vec(list.iter().map(|d| SharedString::from(d.as_str())).collect::<Vec<_>>());
        ui.set_mic_device(selection(Some(&self.chosen), list) as i32);
    }

    /// Stop the test (if any) and let the UI and the call know.
    fn stop_test(&mut self, ui: &MainWindow, engine: &Engine) {
        if self.test.take().is_some() {
            engine.set_mic_test(false);
        }
        ui.set_mic_testing(false);
        ui.set_mic_level(0.0);
    }

    /// Open the chosen device for the level bar; on failure the test is switched off again.
    fn start_test(&mut self, ui: &MainWindow, engine: &Engine) {
        match MicTest::start(&self.chosen) {
            Ok(t) => {
                self.test = Some(t);
                engine.set_mic_test(true);
            }
            Err(e) => {
                lancer_core::debuglog::warn(format!("microphone test: {e:#}"));
                self.stop_test(ui, engine);
                ui.set_mic_note(tr("Could not open the microphone.").into());
            }
        }
    }
}

/// Wire the microphone settings; keep the returned timer alive until the window closes.
pub(crate) fn wire(ui: &MainWindow, app: &Rc<RefCell<App>>, engine: &Engine) -> slint::Timer {
    let watcher = DeviceWatcher::new();
    let model = Rc::new(VecModel::<SharedString>::default());
    let state = Rc::new(RefCell::new(State {
        watcher,
        model: model.clone(),
        chosen: app.borrow().devices.mic_device.clone(), // the saved choice; the list shows it once it is plugged in
        test: None,
        ticks: 0,
    }));
    ui.set_mic_devices(ModelRc::from(model));
    state.borrow().show_list(ui);

    ui.on_mic_device_chosen({
        let (weak, state, app, engine) = (ui.as_weak(), state.clone(), app.clone(), engine.clone());
        move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(entry) = usize::try_from(i).ok().and_then(|i| st.watcher.list().get(i).cloned()) else { return };
            st.chosen = entry;
            ui.set_mic_note(Default::default());
            {
                let mut a = app.borrow_mut();
                a.devices.mic_device = st.chosen.clone();
                a.persist();
            }
            // a call that already has its microphone switches to it on the fly
            if let Some((mic, _)) = app.borrow_mut().audio.as_mut() {
                match mic.set_wanted(wanted_device(&st.chosen)) {
                    Status::Active { fell_back: false, .. } => {}
                    Status::Active { .. } => ui.set_mic_note(tr("Could not use this device; another one is in use.").into()),
                    Status::Nothing => ui.set_mic_note(tr("Could not open the microphone.").into()),
                }
            }
            if st.test.is_some() {
                st.test = None; // close the old device first, then open the new one
                st.start_test(&ui, &engine);
            }
        }
    });

    ui.on_mic_test_toggled({
        let (weak, state, engine) = (ui.as_weak(), state.clone(), engine.clone());
        move |on| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            ui.set_mic_note(Default::default());
            if on {
                // Android asks on first use; if this attempt fails, Test works once it is granted.
                crate::platform::request_permission(crate::platform::Permission::Microphone);
                st.start_test(&ui, &engine);
            } else {
                st.stop_test(&ui, &engine);
            }
        }
    });

    let timer = slint::Timer::default();
    let (weak, engine) = (ui.as_weak(), engine.clone());
    timer.start(slint::TimerMode::Repeated, TICK, move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = state.borrow_mut();
        let open = ui.get_pane() == Pane::Settings;

        // A test only makes sense while the settings page is open and the device works.
        let failed = st.test.as_ref().is_some_and(|t| t.has_failed());
        if failed || (!open && st.test.is_some()) {
            st.stop_test(&ui, &engine);
        }
        if failed {
            ui.set_mic_note(tr("The microphone stopped working.").into());
        }
        if let Some(t) = st.test.as_mut() {
            ui.set_mic_level(t.level());
        }

        // Device list: look about every 2 s, only while the page is open.
        st.ticks += 1;
        if open && st.ticks >= DEVICE_TICKS {
            st.ticks = 0;
            if st.watcher.poll().is_some() {
                st.show_list(&ui);
            }
        }
    });
    timer
}
