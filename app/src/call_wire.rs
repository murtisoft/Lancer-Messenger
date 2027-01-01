//! Wires the call buttons and sidebar toggles, and starts or ends calls on the user's behalf.

use std::{cell::RefCell, rc::Rc, time::Duration};
use slint::ComponentHandle;
use lancer_core::{audio::util::TalkWhileMuted, call::CallState, engine::Engine, identity::UserId, model::ChatId};
use crate::{i18n::tr_args, capture::poll_capture, capture::poll_opening, capture::stop_source, capture::switch_source, call_cues::toggle_cue, call_cues::Toggle as CueToggle, chat_model::format_time, chat_model::Line, sound::Sound, App, MainWindow};

/// Voice button, Accept, Decline/Cancel, call bar buttons. Returns the "talking while muted"
/// timer: the caller must keep it alive (dropping it stops the hint).
pub(crate) fn wire(ui: &MainWindow, app: &Rc<RefCell<App>>, engine: &Engine) -> slint::Timer {
    ui.on_call_voice({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let selected = app.borrow().selected.clone();
            let peer = match selected {
                Some(ChatId::Direct(peer)) => peer,
                Some(ChatId::GroupChat(group)) => return join_group_call(&app, &engine, group, false),
                None => return,
            };
            ring(&app, &engine, peer, false);
        }
    });
    // Video button: in a direct chat ring with video (our camera opens when the call starts); in a group
    // chat join (or start) the group call with our camera on.
    ui.on_call_video({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let selected = app.borrow().selected.clone(); // (a borrow kept in the `if let` would clash with `ring`)
            match selected {
                Some(ChatId::Direct(peer)) => ring(&app, &engine, peer, true),
                Some(ChatId::GroupChat(group)) => join_group_call(&app, &engine, group, true),
                None => {}
            }
        }
    });
    ui.on_call_camera_clicked({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let Some(ui) = app.borrow().ui.upgrade() else { return };
            if ui.get_call_camera_on() {
                stop_source(&app, &engine);
                return;
            }
            let choice = app.borrow().cam_choice; // the source chosen in the settings
            switch_source(&app, &engine, choice);
        }
    });
    ui.on_call_accept({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            app.borrow_mut().ensure_audio();
            app.borrow_mut().open_call_chat(); // the call's chat comes to the front
            let engine = engine.clone();
            let _ = slint::spawn_local(async move { engine.accept_call().await });
        }
    });
    // `hangup` declines a ringing-in call and cancels a ringing-out one; it also ends an active call.
    ui.on_call_decline({
        let (app, engine) = (app.clone(), engine.clone());
        move || hang_up(&app, &engine)
    });
    ui.on_call_hangup({
        let (app, engine) = (app.clone(), engine.clone());
        move || hang_up(&app, &engine)
    });
    ui.on_call_mute_clicked({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let Some(ui) = app.borrow().ui.upgrade() else { return };
            let on = !ui.get_call_muted();
            ui.set_call_muted(on);
            ui.set_mic_off(on);
            engine.set_call_muted(on);
            let a = app.borrow();
            if let Some(s) = toggle_cue(CueToggle::Mic, on, a.mic_present()) {
                a.cue(s);
            }
        }
    });
    ui.on_call_speaker_clicked({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let Some(ui) = app.borrow().ui.upgrade() else { return };
            let on = !ui.get_call_deafened();
            ui.set_call_deafened(on);
            ui.set_speaker_off(on);
            engine.set_call_deafened(on);
            let a = app.borrow();
            if let Some(s) = toggle_cue(CueToggle::Speaker, on, a.speaker_present()) {
                a.cue(s);
            }
        }
    });

    // Sidebar toggles: in a call they press the matching call button; outside calls they only keep
    // the state (`start_bar` applies it when the next call starts).
    ui.on_mic_off_changed({
        let (weak, app) = (ui.as_weak(), app.clone());
        move |off| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_call_active() {
                test_cue(&ui, &app, toggle_cue(CueToggle::Mic, off, true));
            } else if ui.get_call_muted() != off {
                ui.invoke_call_mute_clicked();
            }
        }
    });
    ui.on_speaker_off_changed({
        let (weak, app) = (ui.as_weak(), app.clone());
        move |off| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_call_active() {
                test_cue(&ui, &app, toggle_cue(CueToggle::Speaker, off, true));
            } else if ui.get_call_deafened() != off {
                ui.invoke_call_speaker_clicked();
            }
        }
    });
    ui.on_camera_off_changed({
        let (weak, app, engine) = (ui.as_weak(), app.clone(), engine.clone());
        move |off| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_call_active() {
                test_cue(&ui, &app, Some(if off { Sound::CamOff } else { Sound::CamOn }));
                return;
            }
            let video_on = ui.get_call_camera_on() || ui.get_call_sharing();
            if video_on == off {
                if ui.get_call_sharing() {
                    stop_source(&app, &engine); // a screen is the source
                } else {
                    ui.invoke_call_camera_clicked();
                }
            }
        }
    });

    // (The settings mic test, which mutes us in the call, is wired in `mic_settings.rs`.)

    // "You are talking while muted" hint: while the mic is silenced in a call, look at the mic level every 100 ms.
    let timer = slint::Timer::default();
    let (weak, app, engine) = (ui.as_weak(), app.clone(), engine.clone());
    let mut detector = TalkWhileMuted::default();
    let mut ticks = 0u32;
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
        let Some(ui) = weak.upgrade() else { return };
        ticks += 1;
        poll_opening(&app, &engine);
        // At start-up and then every minute: memory use, in a call or not (the settings preview counts too).
        if ticks % 600 == 1 {
            let a = app.borrow();
            let preview = if ui.get_cam_testing() { a.cam_choice.key() } else { "off".to_string() };
            lancer_core::procstat::log("minute", &format!("call video: {}, preview: {preview}", a.video.source_name()));
        }
        if ticks % 10 == 0 {
            app.borrow_mut().poll_audio(); // devices unplugged / plugged in
            app.borrow_mut().poll_sound(); // sound output unplugged / changed; ringtone follows the settings
            poll_capture(&app, &engine);
        }
        // Nothing is sent: muted, a mic test running, or push to talk with the key up (voice activity: never).
        let silenced = ui.get_call_active() && {
            let a = app.borrow();
            ui.get_call_muted()
                || engine.call_mic_silenced()
                || (a.ptt.gate_closed() && a.keys.chord(crate::keybinds::Action::Mic).is_some())
        };
        if !silenced {
            detector.hush();
            return;
        }
        if detector.update(engine.call_mic_level(), 100) {
            app.borrow().cue(Sound::MutedTalk);
        }
    });
    timer
}

/// Outside calls the sidebar toggles (and their hotkeys) sound only while the user is trying them
/// out: on the settings page or during a mic / camera test.
pub(crate) fn test_cue(ui: &MainWindow, app: &Rc<RefCell<App>>, sound: Option<Sound>) {
    let trying = ui.get_pane() == crate::Pane::Settings || ui.get_mic_testing() || ui.get_cam_preview_has();
    if let Some(sound) = sound.filter(|_| trying) {
        app.borrow().cue(sound);
    }
}

/// End whatever call there is: decline, cancel, hang up; the bar's Hang up also leaves a group call.
pub(crate) fn hang_up(app: &Rc<RefCell<App>>, engine: &Engine) {
    // one off sound, only for an active call (1:1 or group), not for declining or cancelling a ring
    let active = engine.group_call_id().is_some() || matches!(engine.call_state(), CallState::Active { .. });
    if active {
        app.borrow().play_hangup_cue();
    }
    let engine = engine.clone();
    let _ = slint::spawn_local(async move {
        engine.hangup().await;
        engine.leave_group_call().await;
    });
}

/// Join (or start) the group call of `group`, with our camera on if `video`; the bar appears on
/// `Event::GroupCallStarted` (`show_group_chat_bar` reads `video_on_join`).
pub(crate) fn join_group_call(app: &Rc<RefCell<App>>, engine: &Engine, group: uuid::Uuid, video: bool) {
    {
        let mut a = app.borrow_mut();
        a.video_on_join = video;
        a.ensure_audio();
    }
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        if let Err(e) = engine.join_group_call(group).await {
            let mut a = app.borrow_mut();
            a.video_on_join = false;
            a.release_idle_audio();
            let note = Line::system_note(tr_args("Call failed: {}", &[&e.to_string()]), format_time(chrono::Local::now()));
            a.add_line(ChatId::GroupChat(group), note);
        }
    });
}

/// Ring `peer` (with video or without); the overlay shows while it rings.
pub(crate) fn ring(app: &Rc<RefCell<App>>, engine: &Engine, peer: UserId, video: bool) {
    app.borrow_mut().ensure_audio();
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        match engine.start_call(&peer, video).await {
            // (the peer may have answered before we got here: then the bar is already up)
            Ok(_) if matches!(engine.call_state(), CallState::RingingOut { .. }) => app.borrow_mut().show_call(&peer, false, video),
            Ok(_) => {}
            Err(e) => {
                let note = Line::system_note(tr_args("Call failed: {}", &[&e.to_string()]), format_time(chrono::Local::now()));
                let mut a = app.borrow_mut();
                a.release_idle_audio();
                a.add_line(ChatId::Direct(peer), note);
            }
        }
    });
}
