//! The net loop: connection events and incoming packets, and the group chat sync they trigger.

use super::*;

pub(super) async fn net_loop(inner: Arc<Inner>, mut rx: mpsc::Receiver<NetEvent>) {
    while let Some(mut ev) = rx.recv().await {
        // what a peer sent as its avatar is checked and converted before anything stores or shows it
        match &mut ev {
            NetEvent::Connected(p) => sanitize_avatar(p),
            NetEvent::Packet { packet: Packet::ProfileUpdate(p), .. } => sanitize_avatar(p),
            _ => {}
        }
        match &ev {
            NetEvent::Connected(p) => peer_profile_seen(&inner, p),
            NetEvent::Packet { from, packet: Packet::ProfileUpdate(p) } if p.id == *from => peer_profile_seen(&inner, p),
            _ => {}
        }
        let presence = inner.roster.lock().unwrap().handle(&ev);
        if let Some(p) = presence {
            if let PresenceEvent::Online(profile) = &p {
                let _ = inner.notify.send(NotifyEvent::PeerOnline { peer: profile.id.clone() });
            }
            if inner.events.send(Event::Presence(p)).await.is_err() {
                return;
            }
        }
        // a stealth peer that messages us shows itself to us
        if let NetEvent::Packet { from, packet: Packet::Text { group: None, .. } } = &ev {
            let revealed = inner.roster.lock().unwrap().reveal(from);
            if let Some(p) = revealed {
                if inner.events.send(Event::Presence(p)).await.is_err() {
                    return;
                }
            }
        }
        let mut out: Vec<Event> = Vec::new();
        match ev {
            NetEvent::Connected(peer) => {
                sync_group_chats(&inner, &peer.id).await;
                for group in shared_group_chat_ids(&inner, &peer.id) {
                    out.push(Event::GroupChatMemberJoined { group, member: peer.id.clone() });
                }
                flush_peer(&inner, &peer.id).await;
            }
            NetEvent::Disconnected(id) => {
                group_chat_member_gone(&inner, &id, &mut out);
                direct_peer_gone(&inner, &id, &mut out);
                typing::peer_gone(&inner, &id, &mut out);
                // going offline removes the peer from our group chats until it is invited again
                let changed = inner.groups.lock().unwrap().remove_offline(&inner.my_id, &id);
                for g in changed {
                    out.push(Event::GroupChatMemberLeft { group: g.id, member: id.clone() });
                    for m in g.members.iter().filter(|m| **m != inner.my_id) {
                        let _ = inner.net.send(m, group_chat_info(&g)).await;
                    }
                    out.push(Event::GroupChatUpdated(g));
                }
                files::fail_peer(&inner, &id, &mut out);
                calls::peer_gone(&inner, &id, &mut out).await;
                group_calls::peer_gone(&inner, &id, &mut out).await;
                redial_if_announced(&inner, id)
            }
            NetEvent::KeyChanged(id) => out.push(Event::KeyChanged { peer: id }),
            NetEvent::Packet { from, packet } => handle_packet(&inner, from, packet, &mut out).await,
        }
        for e in out {
            if inner.events.send(e).await.is_err() {
                return;
            }
        }
    }
}

pub(super) fn group_chat_info(g: &GroupChat) -> Packet {
    Packet::GroupInfo {
        id: g.id,
        name: g.name.clone(),
        version: g.version,
        members: g.members.clone(),
    }
}

/// Ids of the groups we and `peer` both belong to, in a stable order.
fn shared_group_chat_ids(inner: &Inner, peer: &UserId) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = inner.groups.lock().unwrap().shared_with(peer).into_iter().map(|g| g.id).collect();
    ids.sort();
    ids
}

/// On every (re)connect, give the peer our copy of the groups we share (newest version wins).
/// Both sides do it, so a peer that restarted and lost its in-memory groups gets them back.
async fn sync_group_chats(inner: &Arc<Inner>, peer: &UserId) {
    let (shared, dropped) = {
        let book = inner.groups.lock().unwrap();
        (book.shared_with(peer), book.dropped_for(peer))
    };
    // group chats we removed the peer from: our newer copy makes it drop its stale one
    for g in shared.into_iter().chain(dropped) {
        let _ = inner.net.send(peer, group_chat_info(&g)).await;
    }
}

async fn handle_packet(inner: &Arc<Inner>, from: UserId, packet: Packet, out: &mut Vec<Event>) {
    match packet {
        Packet::Text { id, group, text } => {
            let chat = match group {
                None => Some(ChatId::Direct(from.clone())),
                Some(g) => inner.groups.lock().unwrap().is_member(&g, &from).then_some(ChatId::GroupChat(g)),
            };
            if let Some(chat) = chat {
                // Always ack (our earlier ack may have been lost), but show it only once.
                let _ = inner.net.send(&from, Packet::Ack { id }).await;
                let fresh = {
                    let mut seen = inner.seen.lock().unwrap();
                    // group messages are never re-sent, so only direct ones can be older than this run
                    if let (None, Some(history)) = (group, &inner.history) {
                        seen.load_saved(history, &from);
                    }
                    seen.first_time(&from, id)
                };
                if fresh {
                    let msg = Message::new(id, chat, from, text);
                    save_history(inner, &msg, false);
                    let note = match &msg.chat {
                        ChatId::Direct(_) => NotifyEvent::MessageReceived { from: msg.from.clone() },
                        ChatId::GroupChat(g) => NotifyEvent::GroupChatMessageReceived { group: *g, from: msg.from.clone() },
                    };
                    let _ = inner.notify.send(note);
                    typing::stopped(inner, msg.chat.clone(), &msg.from, out);
                    out.push(Event::Message(msg));
                }
            }
        }
        Packet::Ack { id } => {
            let result = inner.outbox.lock().unwrap().ack(&from, &id);
            match result {
                Ok(true) => {
                    out.push(Event::MessageStatus { chat: ChatId::Direct(from.clone()), id, state: Delivery::Delivered });
                }
                // not a direct message: maybe the ack of a group message, else a duplicate
                Ok(false) => {
                    let done = {
                        let mut acks = inner.group_chat_acks.lock().unwrap();
                        acks.get_mut(&id).and_then(|(group, wait)| wait.ack(&from).map(|state| (*group, state)))
                    };
                    if let Some((group, state)) = done {
                        inner.group_chat_acks.lock().unwrap().remove(&id);
                        out.push(Event::MessageStatus { chat: ChatId::GroupChat(group), id, state });
                    }
                }
                Err(e) => crate::debuglog::warn(format!("outbox ack failed: {e:#}")),
            }
        }
        Packet::GroupInfo { id, name, version, members } => {
            let outcome =
                inner.groups.lock().unwrap().apply_info(&inner.my_id, &from, id, name, version, members);
            match outcome {
                Ok(InfoOutcome::Created(g)) => {
                    // the sender of the first info is the host
                    inner.group_hosts.lock().unwrap().insert(g.id, from.clone());
                    out.push(Event::GroupChatCreated(g));
                }
                Ok(InfoOutcome::Updated(g)) => {
                    group_calls::drop_non_members(inner, &g, out).await;
                    out.push(Event::GroupChatUpdated(g));
                }
                Ok(InfoOutcome::Removed(id)) => {
                    inner.group_hosts.lock().unwrap().remove(&id);
                    // no longer a member: its call ends for us too
                    let engine = Engine { inner: inner.clone() };
                    if engine.group_call_id() == Some(id) {
                        engine.leave_group_call().await;
                    }
                    out.push(Event::GroupChatRemoved(id));
                }
                Ok(InfoOutcome::Tombstoned) => {
                    let _ = inner.net.send(&from, Packet::GroupLeave { id }).await;
                }
                Ok(InfoOutcome::Ignored) => {}
                Err(e) => crate::debuglog::warn(format!("group info failed: {e:#}")),
            }
        }
        Packet::GroupLeave { id } => {
            let result = inner.groups.lock().unwrap().apply_leave(&from, &id);
            match result {
                Ok(Some(g)) => {
                    out.push(Event::GroupChatMemberQuit { group: id, member: from.clone() });
                    out.push(Event::GroupChatUpdated(g));
                }
                Ok(None) => {}
                Err(e) => crate::debuglog::warn(format!("group leave failed: {e:#}")),
            }
        }
        Packet::Nudge { group } => {
            let chat = match group {
                None => Some(ChatId::Direct(from.clone())),
                Some(g) => inner.groups.lock().unwrap().is_member(&g, &from).then_some(ChatId::GroupChat(g)),
            };
            if let Some(chat) = chat {
                let pass = inner.nudge_in.lock().unwrap().entry(chat.clone()).or_default().try_pass(Instant::now());
                if pass {
                    let _ = inner.notify.send(NotifyEvent::Nudge { from: from.clone() });
                    out.push(Event::Nudge { chat, from });
                }
            }
        }
        Packet::Hello { .. } | Packet::ProfileUpdate(_) => {} // presence handles these
        Packet::MeshProbe { id, members } => mesh::handle_probe(inner, from, id, members),
        Packet::MeshReport { id, reached } => mesh::handle_report(inner, from, id, reached),
        Packet::Typing { group, typing: on } => typing::handle(inner, from, group, on, out),
        p @ (Packet::FileOffer { .. }
        | Packet::FileResponse { .. }
        | Packet::FileChunk { .. }
        | Packet::FileDone { .. }
        | Packet::FileCancel { .. }
        | Packet::FilePreview { .. }
        | Packet::FileQueued { .. }
        | Packet::FileOfferAck { .. }
        | Packet::FileGroup { .. }) => files::handle(inner, from, p, out).await,
        p @ (Packet::Call { .. } | Packet::CallKeys { .. } | Packet::CallVideoPort { .. } | Packet::KeyframeRequest { .. }) => calls::handle(inner, from, p, out).await,
        p @ (Packet::GroupCall { .. } | Packet::GroupCallKeys { .. } | Packet::GroupCallVideoPort { .. }) => group_calls::handle(inner, from, p, out).await,
    }
}
