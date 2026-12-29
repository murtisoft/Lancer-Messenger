//! What the user sends or answers, as free functions over the shared `App`: announcing a profile change,
//! offering a file to one person or a group chat, using a picked file or image, pasting from the clipboard
//! and answering file offers.

use std::{cell::RefCell, rc::Rc};

use lancer_core::{
    engine::Engine,
    identity::UserId,
    model::{ChatId, Profile},
};

#[cfg(not(target_os = "android"))]
use crate::clipboard;
use crate::{
    chat_model::{format_time, Line},
    i18n::tr,
    group_send::GroupSend,
    App,
};

/// Apply a profile change locally and announce it to peers.
pub(crate) fn commit(app: &Rc<RefCell<App>>, engine: &Engine, f: impl FnOnce(&mut Profile)) {
    let me = app.borrow_mut().update_profile(f);
    let engine = engine.clone();
    let _ = slint::spawn_local(async move {
        if let Err(e) = engine.set_profile(me).await {
            tracing::warn!("could not announce profile: {e:#}");
        }
    });
}

/// Offer `path` to `peer`; the `Preparing...` card `token` becomes the real card (progress UI follows from engine events).
fn send_path(app: &Rc<RefCell<App>>, engine: &Engine, peer: UserId, path: std::path::PathBuf, token: uuid::Uuid) {
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        match engine.send_file(&peer, &path).await {
            Ok(id) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                app.borrow_mut().file_offered(peer, id, name, size, path, token);
            }
            Err(e) => {
                tracing::warn!("could not send a file: {e:#}");
                app.borrow_mut().preparing_failed(&ChatId::Direct(peer), token, format!("{e:#}"));
            }
        }
    });
}

/// Offer `path` to everybody online in group chat `group` and show one combined card.
fn send_path_group(app: &Rc<RefCell<App>>, engine: &Engine, group: uuid::Uuid, path: std::path::PathBuf, token: uuid::Uuid) {
    let members: Vec<UserId> = {
        let a = app.borrow();
        engine
            .group_chats()
            .into_iter()
            .find(|g| g.id == group)
            .map(|g| g.members.into_iter().filter(|m| *m != a.me.id && a.online.contains_key(m)).collect())
            .unwrap_or_default()
    };
    if members.is_empty() {
        tracing::warn!("nobody is online in the group chat: file not sent");
        app.borrow_mut().preparing_failed(&ChatId::GroupChat(group), token, tr("nobody is online in this group chat"));
        return;
    }
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        let (share, results) = engine.share_file(group, &members, &path).await;
        let offers = results.into_iter().map(|(p, r)| (p, r.map_err(|e| format!("{e:#}")))).collect();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        app.borrow_mut().group_file_offered(GroupSend::new(group, name, size, path, offers), share, token);
    });
}

/// A file the person picked: an image becomes the avatar, anything else is offered to the open chat.
pub(crate) fn use_picked(app: &Rc<RefCell<App>>, engine: &Engine, image: bool, path: std::path::PathBuf) {
    if image {
        let note = |text: String| {
            if let Some(ui) = app.borrow().ui.upgrade() {
                ui.set_avatar_note(text.into());
            }
        };
        match std::fs::read(&path).map_err(anyhow::Error::from).and_then(|b| lancer_core::avatar::process(&b)) {
            Ok(png) => {
                note(String::new());
                commit(app, engine, |p| p.avatar = Some(png));
            }
            Err(e) => {
                tracing::warn!("could not use a file: {e:#}");
                note(tr("This file cannot be used as a picture."));
            }
        }
    } else {
        // its own statement: a borrow in the `if let` would still be held while `send_to_chat` borrows mutably
        let chat = app.borrow().selected.clone();
        if let Some(chat) = chat {
            if path.is_dir() {
                let note = Line::system_note(tr("Folders can't be sent"), format_time(chrono::Local::now()));
                app.borrow_mut().add_line(chat, note);
                return;
            }
            send_to_chat(app, engine, chat, path);
        }
    }
}

/// Send `path` to the open chat: one person, or everybody online in a group chat. Its card shows `Preparing...` at once.
fn send_to_chat(app: &Rc<RefCell<App>>, engine: &Engine, chat: ChatId, path: std::path::PathBuf) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let token = app.borrow_mut().file_preparing(chat.clone(), name);
    send_prepared(app, engine, chat, path, token);
}

/// Send `path` for the `Preparing...` card `token` of `chat`.
fn send_prepared(app: &Rc<RefCell<App>>, engine: &Engine, chat: ChatId, path: std::path::PathBuf, token: uuid::Uuid) {
    match chat {
        ChatId::Direct(peer) => send_path(app, engine, peer, path, token),
        ChatId::GroupChat(group) => send_path_group(app, engine, group, path, token),
    }
}

/// Ctrl+V in the message box. True when the clipboard held an image or files (they are sent in a
/// direct chat or a group chat); false for text/nothing, which the text box pastes itself.
#[cfg(not(target_os = "android"))]
pub(crate) fn paste_clipboard(app: &Rc<RefCell<App>>, engine: &Engine) -> bool {
    let clip = clipboard::read();
    if matches!(clip, clipboard::Clip::Text | clipboard::Clip::None) {
        return false;
    }
    let Some(chat) = app.borrow().selected.clone() else { return true };
    match clip {
        clipboard::Clip::Files(files) => {
            for path in files {
                send_to_chat(app, engine, chat.clone(), path);
            }
        }
        clipboard::Clip::Image { width, height, rgba } => {
            // the card shows `Preparing...` now; the PNG is written on a worker thread
            let now = chrono::Local::now();
            let cache = lancer_core::dirs::DataDirs::new(&app.borrow().dir).cache();
            let token = app.borrow_mut().file_preparing(chat.clone(), format!("{}.png", clipboard::snippet_stem(now)));
            let (app, engine) = (app.clone(), engine.clone());
            let _ = slint::spawn_local(async move {
                let saved = tokio::task::spawn_blocking(move || clipboard::save_snippet(&cache, now, width, height, rgba)).await;
                match saved {
                    Ok(Ok(path)) => send_prepared(&app, &engine, chat, path, token),
                    Ok(Err(e)) => {
                        lancer_core::debuglog::warn(format!("pasted image not saved: {e:#}"));
                        app.borrow_mut().preparing_failed(&chat, token, format!("{e:#}"));
                    }
                    Err(e) => app.borrow_mut().preparing_failed(&chat, token, format!("{e}")),
                }
            });
        }
        _ => {}
    }
    true
}

pub(crate) fn answer_file(app: &Rc<RefCell<App>>, engine: &Engine, id: &str, accept: bool) {
    let Ok(id) = id.parse::<uuid::Uuid>() else { return };
    let Some(peer) = app.borrow().transfers.find(id).map(|t| t.peer.clone()) else { return };
    app.borrow_mut().answer_offer(&peer, id, accept);
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        let result = if accept { engine.accept_file(&peer, id).await.map(|_| ()) } else { engine.reject_file(&peer, id).await };
        if let Err(e) = result {
            tracing::warn!("could not answer file offer: {e:#}");
            app.borrow_mut().offer_error(&peer, id, format!("{e:#}"));
        }
    });
}
