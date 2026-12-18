//! Typing indicators in the engine: the state per chat, our own signal out, the peers' signals in.
//! The pure rules (expiry, throttle) are in `crate::typing`.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::time::sleep;
use uuid::Uuid;

use super::{Engine, Event, Inner};
use crate::{
    identity::UserId,
    model::ChatId,
    protocol::Packet,
    typing::{Typing, EXPIRE},
};

/// Who is typing in one chat, and the list last reported to the UI.
#[derive(Default)]
pub(super) struct Room {
    typing: Typing,
    shown: Vec<UserId>,
}

impl Engine {
    /// The text box of `chat` changed (`has_text`: it is not empty). Sends "typing" at the first keystroke and
    /// then at most every 3 s, and "stopped" once when the box is emptied. Live only, errors are ignored.
    pub async fn typing_input(&self, chat: ChatId, has_text: bool) {
        let signal = self.inner.typing_out.lock().unwrap().entry(chat.clone()).or_default().input_changed(has_text, Instant::now());
        if let Some(on) = signal {
            send_signal(&self.inner, &chat, on).await;
        }
    }

    /// Our message was sent, or the chat was closed: tell the others we stopped typing (if we had said so).
    pub async fn typing_stop(&self, chat: ChatId) {
        let signal = self.inner.typing_out.lock().unwrap().get_mut(&chat).and_then(|s| s.stop());
        if let Some(on) = signal {
            send_signal(&self.inner, &chat, on).await;
        }
    }
}

async fn send_signal(inner: &Inner, chat: &ChatId, on: bool) {
    let (targets, group) = match chat {
        ChatId::Direct(p) => (vec![p.clone()], None),
        ChatId::GroupChat(g) => {
            let Some(grp) = inner.groups.lock().unwrap().get(g) else { return };
            (grp.members.into_iter().filter(|m| *m != inner.my_id).collect::<Vec<_>>(), Some(*g))
        }
    };
    for m in &targets {
        let _ = inner.net.send(m, Packet::Typing { group, typing: on }).await;
    }
}

/// Change the typers of `chat`; returns the event when the list the UI shows is now different.
fn apply(inner: &Inner, chat: &ChatId, now: Instant, change: impl FnOnce(&mut Typing)) -> Option<Event> {
    let mut rooms = inner.typing_in.lock().unwrap();
    let room = rooms.entry(chat.clone()).or_default();
    change(&mut room.typing);
    let peers = room.typing.active(now);
    let changed = peers != room.shown;
    room.shown = peers.clone();
    if peers.is_empty() {
        room.typing.prune(now);
        if room.typing.is_empty() {
            rooms.remove(chat);
        }
    }
    changed.then(|| Event::Typing { chat: chat.clone(), peers })
}

/// A typing signal (`on`) or stop signal arrived from `from`; ignored unless it is a member of the group chat.
pub(super) fn handle(inner: &Arc<Inner>, from: UserId, group: Option<Uuid>, on: bool, out: &mut Vec<Event>) {
    let chat = match group {
        None => Some(ChatId::Direct(from.clone())),
        Some(g) => inner.groups.lock().unwrap().is_member(&g, &from).then_some(ChatId::GroupChat(g)),
    };
    let Some(chat) = chat else { return };
    let now = Instant::now();
    out.extend(apply(inner, &chat, now, |t| if on { t.note(from, now) } else { t.clear(&from) }));
    if on {
        expire_later(inner.clone(), chat);
    }
}

/// `peer` is no longer typing in `chat` (its message arrived).
pub(super) fn stopped(inner: &Inner, chat: ChatId, peer: &UserId, out: &mut Vec<Event>) {
    if !inner.typing_in.lock().unwrap().contains_key(&chat) {
        return;
    }
    out.extend(apply(inner, &chat, Instant::now(), |t| t.clear(peer)));
}

/// `peer` went offline: it is not typing anywhere.
pub(super) fn peer_gone(inner: &Inner, peer: &UserId, out: &mut Vec<Event>) {
    let chats: Vec<ChatId> = inner.typing_in.lock().unwrap().keys().cloned().collect();
    for chat in chats {
        stopped(inner, chat, peer, out);
    }
}

/// A peer that just stopped without a stop signal (closed the app, lost the link) disappears after the expiry time.
fn expire_later(inner: Arc<Inner>, chat: ChatId) {
    tokio::spawn(async move {
        sleep(EXPIRE + Duration::from_millis(200)).await;
        let now = Instant::now();
        let event = apply(&inner, &chat, now, |t| t.prune(now));
        if let Some(event) = event {
            let _ = inner.events.send(event).await;
        }
    });
}
