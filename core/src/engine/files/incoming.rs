//! Incoming file packets: offers, answers, the data of a download and its completion.

use super::*;

/// Route one incoming file packet.
pub(in crate::engine) async fn handle(inner: &Arc<Inner>, from: UserId, packet: Packet, out: &mut Vec<Event>) {
    let mut reply: Option<Packet> = None;
    match packet {
        Packet::FileOffer { id, name, size, sha256 } => {
            let mut files = inner.files.lock().unwrap();
            let key = (from.clone(), id);
            if files.inc.contains_key(&key) {
                return;
            }
            let from_peer = files.inc.keys().filter(|(p, _)| *p == from).count();
            let made = if from_peer >= MAX_INCOMING_PER_PEER {
                None
            } else {
                IncomingTransfer::new(id, &name, size, sha256, inner.max_file_size).ok()
            };
            match made {
                Some(xfer) => {
                    let name = xfer.name().to_string();
                    files.inc.insert(key, InFile { xfer, last_pct: u64::MAX, sink: None });
                    notify(inner, NotifyEvent::FileOffer { from: from.clone() });
                    out.push(Event::FileOffered { from: from.clone(), id, name, size });
                    reply = Some(Packet::FileOfferAck { id });
                }
                None => {
                    files.grouped.remove(&key); // its `FileGroup` mark is of no use now
                    reply = Some(Packet::FileResponse { id, accept: false }); // too large / too many
                }
            }
        }
        Packet::FilePreview { id, webp } => {
            // only for an offer we hold, and only a small, valid WebP: the peer is not trusted
            let known = inner.files.lock().unwrap().inc.contains_key(&(from.clone(), id));
            if known && crate::preview::is_valid(&webp) {
                out.push(Event::FilePreview { from: from.clone(), id, webp });
            }
        }
        Packet::FileResponse { id, accept } => {
            let mut files = inner.files.lock().unwrap();
            let key = (from.clone(), id);
            let seq = files.next_seq;
            files.next_seq += 1;
            let Some(o) = files.out.get_mut(&key) else { return };
            o.offer_acked = true;
            if o.task.is_some() || o.queued.is_some() {
                if !accept {
                    fail_out(inner, &mut files, &key, "cancelled by peer", out);
                }
                return;
            }
            match o.xfer.on_response(accept) {
                Ok(()) if accept => {
                    o.queued = Some(seq); // starts now, or when one of the running sends is done
                }
                Ok(()) => {
                    if let Some(f) = files.out.remove(&key) {
                        let grouped = files.grouped.remove(&key);
                        save_ended(inner, &key, grouped, f.ended(), "Declined by them".into());
                    }
                    out.push(Event::FileRejected { peer: from.clone(), id });
                }
                Err(e) => fail_out(inner, &mut files, &key, &e.to_string(), out),
            }
            pump(inner, &mut files);
            // still waiting after `pump`: tell the receiver, so it does not wonder what takes so long
            if let Some(q) = files.out.get(&key).and_then(|o| o.queued) {
                let ahead = queue_ahead(files.out.values().map(|o| o.queued), q);
                reply = Some(Packet::FileQueued { id, ahead });
            }
        }
        Packet::FileGroup { id, group } => {
            let mut files = inner.files.lock().unwrap();
            if files.grouped.keys().filter(|(p, _)| *p == from).count() >= MAX_GROUP_MARKS_PER_PEER {
                return; // a peer cannot make us remember endless marks
            }
            files.grouped.insert((from.clone(), id), group);
            out.push(Event::FileGroup { from: from.clone(), id, group });
        }
        Packet::FileOfferAck { id } => {
            // only for an offer of ours that is still running
            if let Some(o) = inner.files.lock().unwrap().out.get_mut(&(from.clone(), id)) {
                o.offer_acked = true;
                out.push(Event::FileOfferAcked { peer: from.clone(), id });
            }
        }
        Packet::FileQueued { id, ahead } => {
            // only for a request we accepted and are still receiving, and only once data has not started
            let files = inner.files.lock().unwrap();
            if let Some(e) = files.inc.get(&(from.clone(), id)) {
                if e.sink.is_some() && e.xfer.progress().0 == 0 {
                    out.push(Event::FileQueued { from: from.clone(), id, ahead });
                }
            }
        }
        Packet::FileChunk { id, seq, data } => {
            let mut files = inner.files.lock().unwrap();
            let key = (from.clone(), id);
            let Some(entry) = files.inc.get_mut(&key) else { return };
            let result = entry.xfer.on_chunk(seq, &data).map_err(|e| e.to_string()).and_then(|()| match &mut entry.sink {
                Some(sink) => sink.file.write_all(&data).map_err(|e| format!("cannot write file: {e}")),
                None => Err("no file open".to_string()),
            });
            match result {
                Ok(()) => {
                    let (done, total) = entry.xfer.progress();
                    if pct_changed(&mut entry.last_pct, done, total) {
                        out.push(Event::FileProgress { peer: from.clone(), id, done, total, incoming: true });
                    }
                }
                Err(reason) => {
                    fail_in(inner, &mut files, &key, &reason, out);
                    reply = Some(Packet::FileCancel { id });
                }
            }
        }
        Packet::FileDone { id } => {
            let mut files = inner.files.lock().unwrap();
            let key = (from.clone(), id);
            let Some(entry) = files.inc.get_mut(&key) else { return };
            let checked = entry.xfer.on_done().map_err(|e| e.to_string()).and_then(|()| entry.sink.take().ok_or_else(|| "no file open".to_string()));
            match checked {
                Ok(sink) => {
                    let ended = entry.ended();
                    files.inc.remove(&key);
                    let grouped = files.grouped.remove(&key);
                    // off the net loop: syncing a large file can take seconds
                    tokio::spawn(finish_receive(inner.clone(), key, sink, ended, grouped));
                }
                Err(reason) => {
                    fail_in(inner, &mut files, &key, &reason, out);
                    reply = Some(Packet::FileCancel { id });
                }
            }
        }
        Packet::FileCancel { id } => {
            let mut files = inner.files.lock().unwrap();
            let key = (from.clone(), id);
            if files.inc.contains_key(&key) {
                fail_in(inner, &mut files, &key, "cancelled by peer", out);
            } else if files.out.contains_key(&key) {
                fail_out(inner, &mut files, &key, "cancelled by peer", out);
            }
            pump(inner, &mut files);
        }
        _ => {}
    }
    if let Some(p) = reply {
        let _ = inner.net.send(&from, p).await;
    }
}

/// Save a completed download and report it. The transfer is already out of `Files`, so neither a
/// cancel nor a disconnect can fail a file whose data is all here.
async fn finish_receive(inner: Arc<Inner>, key: Key, sink: Sink, ended: Ended, grouped: Option<Uuid>) {
    let saved = tokio::task::spawn_blocking(move || save_sink(sink)).await.unwrap_or_else(|e| Err(format!("cannot save file: {e}")));
    let (peer, id) = key.clone();
    let event = match saved {
        Ok(path) => {
            notify(&inner, NotifyEvent::FileComplete { peer: peer.clone() });
            save_file_line(&inner, peer.clone(), id, path.clone(), ended.size, true, grouped);
            Event::FileCompleted { peer, id, incoming: true, path }
        }
        Err(reason) => {
            save_ended(&inner, &key, grouped, ended, format!("Failed: {reason}"));
            crate::debuglog::warn(format!("file receive failed ({peer}): {reason}"));
            notify(&inner, NotifyEvent::FileFailed { peer: peer.clone() });
            let _ = inner.net.send(&peer, Packet::FileCancel { id }).await;
            Event::FileFailed { peer, id, incoming: true, reason }
        }
    };
    let _ = inner.events.send(event).await;
}
