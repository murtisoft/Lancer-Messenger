//! Callback wiring for `run()`, one `wire_*` function per area: each sets the initial UI state it owns and
//! connects its callbacks to the shared `App`.

use std::{cell::RefCell, rc::Rc};

use slint::ComponentHandle;
use lancer_core::{engine::Engine, model::ChatId, notify::NotifyEvent};

#[cfg(not(target_os = "android"))]
use crate::drop;
#[cfg(not(target_os = "android"))]
use crate::sending::paste_clipboard;
use crate::{
    app_picker::PickMode,
    calls,
    chat_model::clean_text,
    file_open,
    i18n::{self, tr},
    links, platform,
    sending::{answer_file, commit, use_picked},
    settings::Settings,
    view_data::core_status,
    App, MainWindow, Pane, Tr,
};

/// New group chat, picker page, create/invite, leave.
pub(crate) fn wire_group_chats(ui: &MainWindow, app: &Rc<RefCell<App>>, engine: &Engine) {
    ui.on_new_group_chat({
        let app = app.clone();
        move || app.borrow_mut().open_group_chat_picker()
    });
    ui.on_picker_toggled({
        let app = app.clone();
        move |i| {
            if i >= 0 {
                app.borrow_mut().picker_toggled(i as usize);
            }
        }
    });
    ui.on_picker_create({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let Some((mode, members, picker, ticket)) = app.borrow_mut().begin_check() else { return };
            let name = match mode {
                PickMode::New => Some(engine.next_group_chat_name()),
                PickMode::Invite(_) => None,
            };
            let (app, engine) = (app.clone(), engine.clone());
            let _ = slint::spawn_local(async move {
                let res = match (&mode, name) {
                    (PickMode::Invite(id), _) => engine.add_group_chat_members_checked(*id, members).await,
                    (PickMode::New, name) => engine.create_group_chat_checked(name.unwrap_or_default(), members).await,
                };
                match res {
                    Ok(c) => app.borrow_mut().group_chat_checked(&mode, ticket, picker, c.group, c.dropped),
                    Err(e) => {
                        tracing::warn!("group chat check failed: {e:#}");
                        app.borrow_mut().check_failed(picker, &mode, ticket);
                    }
                }
            });
        }
    });
    ui.on_leave_group_chat({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let Some(ChatId::GroupChat(id)) = app.borrow().selected.clone() else { return };
            let (app, engine) = (app.clone(), engine.clone());
            let _ = slint::spawn_local(async move {
                match engine.leave_group_chat(id).await {
                    Ok(()) => app.borrow_mut().group_chat_left(id),
                    Err(e) => tracing::warn!("leave group chat failed: {e:#}"),
                }
            });
        }
    });
    ui.on_invite({
        let app = app.clone();
        move || app.borrow_mut().open_invite_picker()
    });
}

/// Switch the language and have the `.slint` side look its strings up again.
fn apply_language(ui: &MainWindow, code: &str) {
    i18n::apply(code);
    platform::set_notification_labels(
        &tr("Messages"),
        &tr("Calls"),
        &tr("Running in background"),
        &tr("Lancer is running"),
    );
    platform::set_close_label(&tr("Close"));
    platform::set_again_label(&tr("Press Back again to exit."));
    platform::set_stopped_label(&tr("Stopped. You won't receive any more messages."));
    let global = ui.global::<Tr>();
    global.set_revision(global.get_revision().wrapping_add(1));
}

/// Language dropdown entries: the system default, then every bundled language by its own name.
fn language_model() -> slint::ModelRc<slint::SharedString> {
    let mut names = vec![slint::SharedString::from(tr("System default"))];
    names.extend(i18n::available().iter().map(|c| slint::SharedString::from(i18n::language_name(c))));
    slint::ModelRc::new(slint::VecModel::from(names))
}

/// Dropdown index of a saved language: 0 = system default (also for a language that is no longer bundled).
fn language_index(code: &str) -> i32 {
    i18n::available().iter().position(|c| *c == code).map_or(0, |p| p as i32 + 1)
}

/// Sound, keep-running, volume and the saved mic mode and key bindings shown on the settings page.
pub(crate) fn wire_sound(ui: &MainWindow, app: &Rc<RefCell<App>>, saved: &Settings) {
    ui.set_sound_on(saved.sound);
    ui.set_android(cfg!(target_os = "android"));
    ui.set_keep_running(saved.keep_running);
    ui.global::<Tr>().on_lookup(|msgid, bundled, _| i18n::slint_text(&msgid, &bundled).into());
    ui.global::<Tr>().on_lookup_arg(|msgid, bundled, arg, _| i18n::slint_text_arg(&msgid, &bundled, &arg).into());
    apply_language(ui, &saved.language);
    ui.set_language_names(language_model());
    ui.set_language_index(language_index(&saved.language));
    ui.set_autostart(platform::autostart_enabled());
    ui.set_sound_volume(saved.volume);
    ui.set_mic_mode(saved.mic_mode);
    ui.set_key_mic(saved.keys.mic.clone().into());
    ui.set_key_speaker(saved.keys.speaker.clone().into());
    ui.set_key_camera(saved.keys.camera.clone().into());
    ui.on_sound_toggled({
        let app = app.clone();
        move |on| {
            let mut a = app.borrow_mut();
            a.sound_on = on;
            a.persist();
        }
    });
    ui.on_keep_running_toggled({
        let app = app.clone();
        move |on| {
            let mut a = app.borrow_mut();
            a.keep_running = on;
            a.persist();
            platform::set_keep_alive(on, false); // Android: start or stop the keep-alive service
        }
    });
    ui.on_language_chosen({
        let (app, weak) = (app.clone(), ui.as_weak());
        move |i| {
            let code = usize::try_from(i - 1).ok().and_then(|p| i18n::available().get(p).copied()).unwrap_or("");
            {
                let mut a = app.borrow_mut();
                a.language = code.to_string();
                a.persist();
            }
            if let Some(ui) = weak.upgrade() {
                apply_language(&ui, code);
                ui.set_language_names(language_model()); // the first entry is translated too
                ui.set_language_index(i);
            }
            app.borrow_mut().retranslate();
            calls::refresh_any(&app); // the video tiles
        }
    });
    ui.on_autostart_toggled({
        let weak = ui.as_weak();
        move |on| {
            if let Err(e) = platform::set_autostart(on) {
                tracing::warn!("start with the system: {e}");
                if let Some(ui) = weak.upgrade() {
                    ui.set_autostart(platform::autostart_enabled()); // show what the system really has
                }
            }
        }
    });
    ui.on_volume_changed({
        let app = app.clone();
        move |v| {
            let mut a = app.borrow_mut();
            a.volume = v.clamp(0.0, 1.0);
            let vol = a.volume;
            if let Some(p) = &mut a.sound {
                p.set_volume(vol);
            }
        }
    });
    ui.on_volume_released({
        let app = app.clone();
        move || {
            let a = app.borrow();
            a.persist(); // saved once per drag, not on every mouse move
            if a.sound_on {
                if let Some(p) = &a.sound {
                    p.play(&NotifyEvent::MessageReceived { from: a.me.id.clone() }); // preview
                }
            }
        }
    });
}

/// Tell the user in the open chat (where the clicked file card is) that something did not work.
fn note_in_open_chat(app: &Rc<RefCell<App>>, text: String) {
    // its own statement: a borrow in the `if let` would still be held while `note_local` borrows mutably
    let chat = app.borrow().selected.clone();
    if let Some(chat) = chat {
        app.borrow_mut().note_local(chat, text);
    }
}

/// Attach, drop, paste, links and the file-card buttons (open, show, accept, decline, cancel).
pub(crate) fn wire_files(ui: &MainWindow, app: &Rc<RefCell<App>>, engine: &Engine) {
    // 📎: pick a file and offer it to the person in the open chat, or everybody online in a group chat.
    ui.on_attach({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let chat = app.borrow().selected.clone();
            if chat.is_none() {
                return;
            }
            let (app, engine) = (app.clone(), engine.clone());
            platform::pick_file(false, move |path| {
                // never send it to a chat opened while the dialog was up
                if app.borrow().selected == chat {
                    use_picked(&app, &engine, false, path);
                }
            });
        }
    });
    // Files dropped onto the window are offered to the open chat, like the attach button.
    #[cfg(not(target_os = "android"))]
    drop::install(ui, {
        let (app, engine) = (app.clone(), engine.clone());
        move |path| use_picked(&app, &engine, false, path)
    });
    // Ctrl+V: an image or files on the clipboard are sent to the open direct chat; text pastes normally.
    #[cfg(not(target_os = "android"))]
    ui.on_paste({
        let (app, engine) = (app.clone(), engine.clone());
        move || paste_clipboard(&app, &engine)
    });
    #[cfg(target_os = "android")]
    ui.on_paste(|| false);
    // The context menu greys out "Paste" when the clipboard holds nothing (text, an image snippet or files): the
    // watcher reports every change, so the menu only shows the last answer. Without a watcher Paste stays enabled.
    #[cfg(not(target_os = "android"))]
    crate::clipboard_watch::start({
        let weak = ui.as_weak();
        move |has| {
            let _ = weak.upgrade_in_event_loop(move |ui| ui.set_can_paste(has));
        }
    });
    ui.on_open_link(|target| {
        if let Err(e) = links::open(&target) {
            tracing::warn!("cannot open a link: {e}");
        }
    });
    // The finished file of a transfer (received: the saved copy, sent: the source), opened or shown.
    ui.on_file_open({
        let app = app.clone();
        move |id| {
            let path = app.borrow().transfer_path(&id);
            if let Some(Err(e)) = path.as_deref().map(file_open::open) {
                tracing::warn!("cannot open the file: {e}");
                note_in_open_chat(&app, tr("Could not open the file. It may have been moved or deleted."));
            }
        }
    });
    ui.on_file_show({
        let app = app.clone();
        move |id| {
            let path = app.borrow().transfer_path(&id);
            if let Some(Err(e)) = path.as_deref().map(file_open::show_in_folder) {
                tracing::warn!("cannot show the file: {e}");
                note_in_open_chat(&app, tr("Could not show the file's folder."));
            }
        }
    });
    ui.on_file_accept({
        let (app, engine) = (app.clone(), engine.clone());
        move |id| answer_file(&app, &engine, &id, true)
    });
    ui.on_file_decline({
        let (app, engine) = (app.clone(), engine.clone());
        move |id| answer_file(&app, &engine, &id, false)
    });
    ui.on_file_cancel({
        let (app, engine) = (app.clone(), engine.clone());
        move |id| {
            let Ok(id) = id.parse::<uuid::Uuid>() else { return };
            let share = app.borrow().group_shares.get(&id).copied();
            if let Some(share) = share {
                // a group chat card: stop sharing; each transfer then reports `FileFailed("cancelled")`
                let engine = engine.clone();
                let _ = slint::spawn_local(async move {
                    if let Err(e) = engine.stop_share(share).await {
                        tracing::warn!("could not stop sharing: {e:#}");
                    }
                });
                return;
            }
            let Some(peer) = app.borrow().transfers.find(id).map(|t| t.peer.clone()) else { return };
            let engine = engine.clone();
            // The engine reports `FileFailed("cancelled")`, which turns the card into a failed one.
            let _ = slint::spawn_local(async move {
                if let Err(e) = engine.cancel_file(&peer, id).await {
                    tracing::warn!("could not cancel transfer: {e:#}");
                }
            });
        }
    });
}

/// Settings page: open, avatar, status, group and display name.
pub(crate) fn wire_settings(ui: &MainWindow, app: &Rc<RefCell<App>>, engine: &Engine) {
    ui.on_open_settings({
        let app = app.clone();
        move || {
            let a = app.borrow();
            if let Some(ui) = a.ui.upgrade() {
                ui.set_my_role(a.me.role.clone().unwrap_or_default().into());
                ui.set_my_display_name(a.me.display_name.clone().into());
                ui.set_pane(Pane::Settings);
            }
        }
    });
    ui.on_pick_avatar({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let (app, engine) = (app.clone(), engine.clone());
            platform::pick_file(true, move |path| use_picked(&app, &engine, true, path));
        }
    });
    ui.on_status_chosen({
        let (app, engine) = (app.clone(), engine.clone());
        move |s| commit(&app, &engine, |p| p.status = core_status(s))
    });
    ui.on_settings_done({
        let (app, engine) = (app.clone(), engine.clone());
        move |role| {
            let role = clean_text(&role);
            if role != app.borrow().me.role {
                commit(&app, &engine, |p| p.role = role);
            }
        }
    });
    ui.on_display_name_done({
        let (app, engine) = (app.clone(), engine.clone());
        move |name| {
            let name = clean_text(&name).unwrap_or_default();
            if name != app.borrow().me.display_name {
                commit(&app, &engine, |p| p.display_name = name);
            }
        }
    });
}

/// The chat view: typing signal, nudge and send.
pub(crate) fn wire_chat(ui: &MainWindow, app: &Rc<RefCell<App>>, engine: &Engine) {
    ui.on_typing({
        let app = app.clone();
        let engine = engine.clone();
        move |has_text| {
            // also fires when a send empties the box, which sends the stop signal
            let Some(chat) = app.borrow().selected.clone() else { return };
            let engine = engine.clone();
            let _ = slint::spawn_local(async move { engine.typing_input(chat, has_text).await });
        }
    });
    ui.on_nudge({
        let app = app.clone();
        let engine = engine.clone();
        move || {
            let Some(chat) = app.borrow().selected.clone() else { return };
            let (app, engine) = (app.clone(), engine.clone());
            let _ = slint::spawn_local(async move {
                match engine.send_nudge(chat.clone()).await {
                    Ok(true) => app.borrow_mut().on_nudge_sent(chat),
                    Ok(false) => {} // still inside the cooldown
                    Err(e) => tracing::warn!("nudge failed: {e:#}"),
                }
            });
        }
    });
    ui.on_send({
        let app = app.clone();
        let engine = engine.clone();
        move |text| {
            let Some(chat) = app.borrow().selected.clone() else { return };
            let Some(text) = clean_text(&text) else { return };
            let (app, engine) = (app.clone(), engine.clone());
            let _ = slint::spawn_local(async move {
                // No RefCell borrow is held across an await.
                let kept = text.clone(); // shown again if the send fails: the box is already empty
                let sent = match &chat {
                    ChatId::Direct(id) => engine.send_text(id, text).await,
                    ChatId::GroupChat(g) => engine.send_group_chat_text(*g, text).await.map(|s| s.message),
                };
                match sent {
                    Ok(m) => app.borrow_mut().on_message(m),
                    Err(e) => {
                        tracing::warn!("send failed: {e:#}");
                        app.borrow_mut().note_local(chat, i18n::tr_args("Message not sent ({}): {}", &[&format!("{e:#}"), &kept]));
                    }
                }
            });
        }
    });
}
