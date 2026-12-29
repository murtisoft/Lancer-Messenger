//! File transfer glue for the engine: disk I/O, packet routing by (peer, transfer id), progress
//! events and cleanup. The rules themselves live in `crate::transfer`.
//!
//! * Receiving writes to `<name>.part` in the download directory and renames it to the final,
//!   non-clashing name only after the sha256 matched; failures delete the `.part` file.
//! * Sending streams the file from disk in `FILE_CHUNK_SIZE` pieces; the whole file is hashed
//!   first (the offer carries the hash).
//! * Either side can cancel with `Packet::FileCancel`. A lost connection fails all its transfers.

use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use tokio::io::AsyncReadExt;

use super::*;
use crate::{
    protocol::FILE_CHUNK_SIZE,
    transfer::{hash_file, IncomingTransfer, OutgoingTransfer},
};

mod cards;
mod incoming;
mod sending;
mod sink;

pub(super) use incoming::handle;
use cards::{Ended, history_picture, make_preview, save_ended, save_file_line};
use sending::{pump, queue_ahead};
use sink::{Sink, create_sink, save_sink};

/// Unanswered or running incoming transfers allowed per peer.
const MAX_INCOMING_PER_PEER: usize = 16;

/// `FileGroup` marks kept per peer (own outgoing group transfers are counted too).
const MAX_GROUP_MARKS_PER_PEER: usize = 64;

type Key = (UserId, Uuid);

struct OutFile {
    xfer: OutgoingTransfer,
    path: PathBuf,
    last_pct: u64,
    task: Option<AbortHandle>,
    /// Accepted but waiting for a free send slot (lower = earlier).
    queued: Option<u64>,
    /// The peer got the offer (`FileOfferAck`) or already answered it: the ticks of the saved card.
    offer_acked: bool,
}

struct InFile {
    xfer: IncomingTransfer,
    last_pct: u64,
    sink: Option<Sink>,
}

#[derive(Default)]
pub(super) struct Files {
    out: HashMap<Key, OutFile>,
    inc: HashMap<Key, InFile>,
    next_seq: u64,
    /// Files shared with a group chat, by share id (see `crate::share`).
    shares: HashMap<Uuid, crate::share::Share>,
    /// Transfers that belong to a group chat share, with the group chat id. A received one is saved as a card
    /// in that group chat's history; our own sends are not saved per peer (the app saves one combined card).
    grouped: HashMap<Key, Uuid>,
    /// Combined cards of our own group sends already saved to the history (`Engine::save_group_card`).
    saved_cards: std::collections::HashSet<Uuid>,
}

fn pct(done: u64, total: u64) -> u64 {
    if total == 0 {
        100
    } else {
        done.saturating_mul(100) / total
    }
}

/// True when the whole-percent value changed since last time (keeps the event rate sane).
fn pct_changed(last: &mut u64, done: u64, total: u64) -> bool {
    let now = pct(done, total);
    if now == *last {
        return false;
    }
    *last = now;
    true
}

fn notify(inner: &Inner, ev: NotifyEvent) {
    let _ = inner.notify.send(ev);
}

/// Size, SHA-256 and display name of a file to send (reads the file once, off the async threads).
async fn hash_for_send(path: &Path) -> Result<(u64, [u8; 32], String)> {
    let p = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<(u64, [u8; 32], String)> {
        let (size, sha) = hash_file(&p).with_context(|| format!("cannot read {}", p.display()))?;
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        Ok((size, sha, name))
    })
    .await?
}

impl Engine {
    /// Offer a file to a connected peer. Returns the transfer id; progress and the outcome arrive
    /// as `Event::File*`. Files are not queued for offline peers.
    pub async fn send_file(&self, to: &UserId, path: &Path) -> Result<Uuid> {
        anyhow::ensure!(self.inner.net.is_connected(to), "not connected to {to}");
        // the preview is made while the file is hashed, so it can leave right behind the offer
        // (a video's first picture takes a while to decode)
        let (info, preview) = tokio::join!(hash_for_send(path), make_preview(path));
        let id = self.offer_file(to, path, &info?, None).await?;
        if let Some(webp) = preview {
            self.send_preview(to, id, webp).await;
        }
        Ok(id)
    }

    /// Send the preview of offer `id` to `to` (best effort; the transfer does not depend on it) and show it
    /// on our own card too: the local `Event::FilePreview` has the recipient as `from`.
    async fn send_preview(&self, to: &UserId, id: Uuid, webp: Vec<u8>) {
        let _ = self.inner.net.send(to, Packet::FilePreview { id, webp: webp.clone() }).await;
        let _ = self.inner.events.send(Event::FilePreview { from: to.clone(), id, webp }).await;
    }

    /// Offer one file to several people (a group chat): the file is hashed once, every recipient gets its
    /// own offer, preview and transfer, and each streams the file on its own (at most 8 at a time, the rest wait
    /// for a free slot, see `pump`). One result per recipient, in the order given; a failure to reach one
    /// person does not affect the others.
    pub async fn send_file_to_many(&self, group: Option<Uuid>, to: &[UserId], path: &Path) -> Vec<(UserId, Result<Uuid>)> {
        let (info, preview) = tokio::join!(hash_for_send(path), make_preview(path)); // preview: made once, sent to everybody
        let info = match info {
            Ok(i) => i,
            Err(e) => {
                log_fail("file send failed (cannot read the file)", &e);
                let msg = format!("{e:#}");
                return to.iter().map(|p| (p.clone(), Err(anyhow::anyhow!(msg.clone())))).collect();
            }
        };
        let mut results = Vec::with_capacity(to.len());
        for peer in to {
            let r = if self.inner.net.is_connected(peer) { self.offer_file(peer, path, &info, group).await } else { Err(anyhow::anyhow!("not connected to {peer}")) };
            if let (Ok(id), Some(webp)) = (&r, &preview) {
                self.send_preview(peer, *id, webp.clone()).await;
            }
            results.push((peer.clone(), r));
        }
        results
    }

    /// Share one file with the members of a group chat: like `send_file_to_many`, and the whole share can
    /// be stopped with `stop_share` (it also ends when the app quits). Returns the share id and the
    /// per-recipient results.
    pub async fn share_file(&self, group: Uuid, to: &[UserId], path: &Path) -> (Uuid, Vec<(UserId, Result<Uuid>)>) {
        let results = self.send_file_to_many(Some(group), to, path).await;
        let share = Uuid::new_v4();
        let mut s = crate::share::Share::default();
        for (peer, r) in &results {
            if let Ok(id) = r {
                s.add(peer.clone(), *id);
            }
        }
        let mut files = self.inner.files.lock().unwrap();
        let Files { shares, out, .. } = &mut *files;
        // forget the shares that have nothing left to send or cancel
        shares.retain(|_, old| old.transfers().iter().any(|t| out.contains_key(t)));
        shares.insert(share, s);
        drop(files);
        (share, results)
    }

    /// Stop a shared file: every transfer of it that is still waiting or running is cancelled.
    pub async fn stop_share(&self, share: Uuid) -> Result<()> {
        let s = self.inner.files.lock().unwrap().shares.remove(&share).context("unknown share")?;
        for (peer, id) in s.transfers() {
            let _ = self.cancel_file(peer, *id).await; // already finished ones are simply not found
        }
        Ok(())
    }

    /// Save the combined card of a finished group send (one file shared with a group chat) in that group chat's
    /// history: `id` is the card's id, `status` its text (`Sent to 3 of 4`, `Declined by them`, `Failed: ...`),
    /// `ticks` the ticks of an outgoing card. Saved once per `id`; a repeat is ignored. Best effort, in the background.
    pub fn save_group_card(&self, group: Uuid, id: Uuid, name: String, size: u64, path: PathBuf, status: String, ticks: crate::delivery::Ticks) {
        if self.inner.history.is_none() || !self.inner.files.lock().unwrap().saved_cards.insert(id) {
            return;
        }
        let inner = self.inner.clone();
        tokio::spawn(async move {
            let Some(history) = &inner.history else { return };
            let chat = ChatId::GroupChat(group);
            let Some(title) = history_title(&inner, history, &chat) else { return };
            let picture = history_picture(&path).await;
            let me = inner.net.profile();
            let entry = crate::history::FileEntry { id, from: me.id.clone(), time: chrono::Local::now(), name, size, picture, status };
            if let Err(e) = history.append_file_ticks(&chat, &title, &entry, me.shown_name(), true, Some(ticks)) {
                crate::debuglog::warn(format!("saving group file history failed: {e:#}"));
            }
        });
    }

    /// Send the offer of an already hashed file to `to` and register the transfer.
    async fn offer_file(&self, to: &UserId, path: &Path, info: &(u64, [u8; 32], String), group: Option<Uuid>) -> Result<Uuid> {
        let (size, sha, name) = info.clone();
        let id = Uuid::new_v4();
        let xfer = OutgoingTransfer::new(id, name, size, sha);
        let offer = xfer.offer();
        let key = (to.clone(), id);
        self.inner.files.lock().unwrap().out.insert(key.clone(), OutFile { xfer, path: path.to_path_buf(), last_pct: u64::MAX, task: None, queued: None, offer_acked: false });
        if group.is_some() {
            self.inner.files.lock().unwrap().grouped.insert(key.clone(), group.unwrap_or_default());
        }
        if let Some(group) = group {
            let _ = self.inner.net.send(to, Packet::FileGroup { id, group }).await; // right before the offer
        }
        if let Err(e) = self.inner.net.send(to, offer).await {
            log_fail("file offer not sent", &e);
            let mut files = self.inner.files.lock().unwrap();
            files.out.remove(&key);
            files.grouped.remove(&key);
            return Err(e);
        }
        Ok(id)
    }

    /// Accept an offered file. Returns the path it will be saved to once complete.
    pub async fn accept_file(&self, from: &UserId, id: Uuid) -> Result<PathBuf> {
        let key = (from.clone(), id);
        let (packet, dest) = {
            let mut files = self.inner.files.lock().unwrap();
            let entry = files.inc.get_mut(&key).context("unknown or finished file offer")?;
            let sink = create_sink(&self.inner.download_dir, entry.xfer.name()).inspect_err(|e| log_fail("cannot create the download file", e))?;
            match entry.xfer.accept() {
                Ok(packet) => {
                    let dest = sink.dest.clone();
                    entry.sink = Some(sink);
                    (packet, dest)
                }
                Err(e) => {
                    sink.discard();
                    return Err(e.into());
                }
            }
        };
        if let Err(e) = self.inner.net.send(from, packet).await {
            log_fail("file accept not sent", &e);
            let mut files = self.inner.files.lock().unwrap();
            files.grouped.remove(&key);
            if let Some(entry) = files.inc.remove(&key) {
                if let Some(s) = entry.sink {
                    s.discard();
                }
            }
            return Err(e);
        }
        Ok(dest)
    }

    /// Decline an offered file.
    pub async fn reject_file(&self, from: &UserId, id: Uuid) -> Result<()> {
        let key = (from.clone(), id);
        let (packet, ended, grouped) = {
            let mut files = self.inner.files.lock().unwrap();
            let mut entry = files.inc.remove(&key).context("unknown or finished file offer")?;
            (entry.xfer.reject()?, entry.ended(), files.grouped.remove(&key))
        };
        save_ended(&self.inner, &key, grouped, ended, "Declined".into());
        self.inner.net.send(from, packet).await
    }

    /// Cancel a running or offered transfer, sending or receiving.
    pub async fn cancel_file(&self, peer: &UserId, id: Uuid) -> Result<()> {
        let key = (peer.clone(), id);
        let (incoming, ended, grouped) = {
            let mut files = self.inner.files.lock().unwrap();
            let ended;
            let incoming = if let Some(o) = files.out.remove(&key) {
                ended = o.ended();
                if let Some(t) = o.task {
                    t.abort();
                }
                false
            } else if let Some(i) = files.inc.remove(&key) {
                ended = i.ended();
                if let Some(s) = i.sink {
                    s.discard();
                }
                true
            } else {
                anyhow::bail!("unknown or finished transfer");
            };
            let grouped = files.grouped.remove(&key);
            pump(&self.inner, &mut files); // the freed slot goes to the next waiting send
            (incoming, ended, grouped)
        };
        save_ended(&self.inner, &key, grouped, ended, "Failed: cancelled".into());
        let _ = self.inner.net.send(peer, Packet::FileCancel { id }).await;
        let _ = self
            .inner
            .events
            .send(Event::FileFailed { peer: peer.clone(), id, incoming, reason: "cancelled".into() })
            .await;
        Ok(())
    }
}

/// Debug log line for a failure that is returned to the caller; only the root cause (no file names or paths).
fn log_fail(what: &str, e: &anyhow::Error) {
    crate::debuglog::warn(format!("{what}: {}", e.root_cause()));
}

fn fail_in(inner: &Arc<Inner>, files: &mut Files, key: &Key, reason: &str, out: &mut Vec<Event>) {
    let grouped = files.grouped.remove(key);
    if let Some(entry) = files.inc.remove(key) {
        save_ended(inner, key, grouped, entry.ended(), format!("Failed: {reason}"));
        if let Some(s) = entry.sink {
            s.discard();
        }
        crate::debuglog::warn(format!("file receive failed ({}): {reason}", key.0));
        notify(inner, NotifyEvent::FileFailed { peer: key.0.clone() });
        out.push(Event::FileFailed { peer: key.0.clone(), id: key.1, incoming: true, reason: reason.to_string() });
    }
}

fn fail_out(inner: &Arc<Inner>, files: &mut Files, key: &Key, reason: &str, out: &mut Vec<Event>) {
    let grouped = files.grouped.remove(key);
    if let Some(entry) = files.out.remove(key) {
        save_ended(inner, key, grouped, entry.ended(), format!("Failed: {reason}"));
        if let Some(t) = entry.task {
            t.abort();
        }
        crate::debuglog::warn(format!("file send failed ({}): {reason}", key.0));
        notify(inner, NotifyEvent::FileFailed { peer: key.0.clone() });
        out.push(Event::FileFailed { peer: key.0.clone(), id: key.1, incoming: false, reason: reason.to_string() });
    }
}

/// The connection to `peer` is gone: every transfer with it fails.
pub(super) fn fail_peer(inner: &Arc<Inner>, peer: &UserId, out: &mut Vec<Event>) {
    let mut files = inner.files.lock().unwrap();
    let ids: Vec<Key> = files.out.keys().chain(files.inc.keys()).filter(|(p, _)| p == peer).cloned().collect();
    for key in ids {
        fail_in(inner, &mut files, &key, "connection lost", out);
        fail_out(inner, &mut files, &key, "connection lost", out);
    }
    // marks whose offer never arrived would otherwise fill the peer's limit for good
    files.grouped.retain(|(p, _), _| p != peer);
    pump(inner, &mut files);
}
