//! Glue between the engine and what it keeps on disk: peer names, avatars and the chat history.

use super::*;

pub(super) fn name_of(inner: &Inner, id: &UserId) -> String {
    inner.names.lock().unwrap().get(id).cloned().unwrap_or_else(|| id.0.clone())
}

/// Keep only an avatar that decodes within the limits, as a 64x64 WebP (see `avatar::accept_received`).
pub(super) fn sanitize_avatar(p: &mut Profile) {
    let Some(bytes) = p.avatar.take() else { return };
    p.avatar = crate::avatar::accept_received(&bytes);
    if p.avatar.is_none() {
        crate::debuglog::warn(format!("avatar of {} refused ({} bytes)", p.id.0, bytes.len()));
    }
}

/// Save a peer's avatar into the avatar cache when it changed (errors are logged, never fatal).
/// Returns true when the cached avatar is now different.
fn cache_avatar(inner: &Inner, p: &Profile) -> bool {
    let (Some(dir), Some(bytes)) = (&inner.avatar_dir, &p.avatar) else { return false };
    match crate::avatar_cache::store_if_changed(dir, &p.id, p.shown_name(), bytes) {
        Ok(changed) => changed,
        Err(e) => {
            crate::debuglog::warn(format!("avatar cache failed: {e:#}"));
            false
        }
    }
}

/// A peer's profile arrived: remember its name, cache its avatar and, when the name or the avatar
/// differs from before, show the new ones on its saved lines.
pub(super) fn peer_profile_seen(inner: &Inner, p: &Profile) {
    let old = inner.names.lock().unwrap().insert(p.id.clone(), p.shown_name().to_string());
    let avatar_changed = cache_avatar(inner, p);
    // a first sight (no old name) leaves the saved lines as they are, unless the avatar came with it
    if old.as_deref().is_some_and(|o| o != p.shown_name()) || avatar_changed {
        update_history_sender(inner, &p.id, p.shown_name(), p.avatar.as_deref().filter(|_| avatar_changed));
    }
    // the names of the saved files follow on a change and on a first sight (it may have changed while we were closed)
    if old.as_deref() != Some(p.shown_name()) {
        if let Some(history) = &inner.history {
            history.sync_file_names(&ChatId::Direct(p.id.clone()), p.shown_name());
        }
        sync_group_file_names(inner, &p.id, p.shown_name());
    }
}

/// Rewrite the shown days of the history for a sender whose name or avatar changed (errors are logged).
pub(super) fn update_history_sender(inner: &Inner, id: &UserId, name: &str, avatar: Option<&[u8]>) {
    let Some(history) = &inner.history else { return };
    if let Err(e) = history.update_sender(id, name, avatar) {
        crate::debuglog::warn(format!("updating history failed: {e:#}"));
    }
}

/// For a group chat: tell the history its current name (which names the file) and return it.
/// `None` for a direct chat or a group we do not know.
pub(super) fn register_group(inner: &Inner, history: &History, chat: &ChatId) -> Option<String> {
    let ChatId::GroupChat(g) = chat else { return None };
    let name = inner.groups.lock().unwrap().get(g)?.name;
    history.set_group_name(*g, &name);
    let host = inner.group_hosts.lock().unwrap().get(g).cloned();
    if let Some(host) = host {
        let host_name = if host == inner.my_id { inner.net.profile().shown_name().to_string() } else { name_of(inner, &host) };
        history.set_group_host(*g, &host_name);
    }
    Some(name)
}

/// The group chats hosted by `host`.
pub(super) fn hosted_by(inner: &Inner, host: &UserId) -> Vec<Uuid> {
    inner.group_hosts.lock().unwrap().iter().filter(|(_, h)| *h == host).map(|(g, _)| *g).collect()
}

/// The group chats hosted by `host` have a new host name: rename their saved day files (errors are logged).
pub(super) fn sync_group_file_names(inner: &Inner, host: &UserId, name: &str) {
    let Some(history) = &inner.history else { return };
    for g in hosted_by(inner, host) {
        history.sync_file_names(&ChatId::GroupChat(g), name);
    }
}

/// The page title of a chat's history: the peer's name, or the group's (`None` for a group we do not know).
pub(super) fn history_title(inner: &Inner, history: &History, chat: &ChatId) -> Option<String> {
    match chat {
        ChatId::Direct(id) => Some(name_of(inner, id)),
        ChatId::GroupChat(_) => register_group(inner, history, chat),
    }
}

/// Append a message to its chat's history file (errors are logged, never fatal).
/// Group chats are saved too, in a file named after the group (`DDMMYY_group_<name>.html`).
pub(super) fn save_history(inner: &Inner, msg: &Message, outgoing: bool) {
    let Some(history) = &inner.history else { return };
    let Some(title) = history_title(inner, history, &msg.chat) else { return };
    let sender = if outgoing { inner.net.profile().shown_name().to_string() } else { name_of(inner, &msg.from) };
    if let Err(e) = history.append(&msg.chat, &title, msg, &sender, outgoing) {
        crate::debuglog::warn(format!("saving history failed: {e:#}"));
    }
}
