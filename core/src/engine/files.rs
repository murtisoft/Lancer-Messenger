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

/// Unanswered or running incoming transfers allowed per peer.
const MAX_INCOMING_PER_PEER: usize = 16;

/// `FileGroup` marks kept per peer (own outgoing group transfers are counted too).
const MAX_GROUP_MARKS_PER_PEER: usize = 64;

type Key = (UserId, Uuid);

/// Outgoing transfers streaming at the same time; accepted ones beyond that wait for a free slot.
pub(super) const MAX_RUNNING_SENDS: usize = 8;

/// Which waiting send starts next: nothing if `limit` are running, else the one accepted first.
/// Items are `(key, running, queued position)`; a position means "accepted, waiting". Pure.
pub(super) fn next_queued<K: Clone>(items: &[(K, bool, Option<u64>)], limit: usize) -> Option<K> {
    if items.iter().filter(|i| i.1).count() >= limit {
        return None;
    }
    items.iter().filter_map(|(k, _, q)| q.map(|q| (q, k))).min_by_key(|(q, _)| *q).map(|(_, k)| k.clone())
}

/// How many waiting sends were accepted before the one at position `mine`. Pure.
pub(super) fn queue_ahead(queued: impl Iterator<Item = Option<u64>>, mine: u64) -> u32 {
    queued.flatten().filter(|q| *q < mine).count() as u32
}

/// Start waiting sends while slots are free. Call after anything that may have freed one.
pub(super) fn pump(inner: &Arc<Inner>, files: &mut Files) {
    loop {
        let items: Vec<(Key, bool, Option<u64>)> = files.out.iter().map(|(k, o)| (k.clone(), o.task.is_some(), o.queued)).collect();
        let Some(key) = next_queued(&items, MAX_RUNNING_SENDS) else { return };
        let Some(o) = files.out.get_mut(&key) else { return };
        o.queued = None;
        let path = o.path.clone();
        o.task = Some(tokio::spawn(send_loop(inner.clone(), key, path)).abort_handle());
    }
}

struct Sink {
    file: File,
    part: PathBuf,
    dest: PathBuf,
}

impl Sink {
    /// Close and delete the partial file.
    fn discard(self) {
        drop(self.file);
        let _ = std::fs::remove_file(&self.part);
    }
}

struct OutFile {
    xfer: OutgoingTransfer,
    path: PathBuf,
    last_pct: u64,
    task: Option<AbortHandle>,
    /// Accepted but waiting for a free send slot (lower = earlier).
    queued: Option<u64>,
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
    /// Transfers that belong to a group chat share: they are not saved in the direct chat's history.
    grouped: std::collections::HashSet<Key>,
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

/// Create `<dir>/<name>.part`, picking `name (1).ext`, `name (2).ext`... if the name is taken.
fn create_sink(dir: &Path, name: &str) -> Result<Sink> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 0..10_000u32 {
        let candidate = if n == 0 { name.to_string() } else { format!("{stem} ({n}){ext}") };
        let dest = dir.join(&candidate);
        let part = dir.join(format!("{candidate}.part"));
        if dest.exists() {
            continue;
        }
        match OpenOptions::new().write(true).create_new(true).open(&part) {
            Ok(file) => return Ok(Sink { file, part, dest }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("cannot create {}", part.display())),
        }
    }
    anyhow::bail!("no free file name for {name}")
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

/// Pictures bigger than this are not read for a preview.
const MAX_PREVIEW_SOURCE: u64 = 64 * 1024 * 1024;

/// The picture of a finished file for the history page: the picture itself, or the first frame of a video,
/// as `history_image::from_picture` makes it; made off the async threads.
async fn history_picture(path: &Path) -> Option<Vec<u8>> {
    use crate::preview::{media_kind, video_preview, MediaKind};
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let name = path.file_name()?.to_str()?.to_string();
        let bytes = match media_kind(&name)? {
            MediaKind::Image => {
                if std::fs::metadata(&path).ok()?.len() > MAX_PREVIEW_SOURCE {
                    return None;
                }
                std::fs::read(&path).ok()?
            }
            MediaKind::Video => video_preview(&path)?,
        };
        crate::history_image::from_picture(&bytes)
    })
    .await
    .ok()
    .flatten()
}

/// Save a finished transfer as a card in the peer's history (best effort, in the background so the
/// packet loop never waits for a picture to be converted).
fn save_file_line(inner: &Arc<Inner>, peer: UserId, id: Uuid, path: PathBuf, size: u64, incoming: bool) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let status = if incoming { format!("Saved to {}", path.display()) } else { "Sent".to_string() };
    save_card(inner, (peer, id), name, Some(path), size, incoming, status);
}

/// A transfer that ended without a file (declined, failed, cancelled): what its card needs.
struct Ended {
    name: String,
    size: u64,
    /// The file on our disk (a send), for the picture of the card.
    path: Option<PathBuf>,
    incoming: bool,
}

impl InFile {
    fn ended(&self) -> Ended {
        Ended { name: self.xfer.name().to_string(), size: self.xfer.size(), path: None, incoming: true }
    }
}

impl OutFile {
    fn ended(&self) -> Ended {
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        Ended { name, size: std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0), path: Some(self.path.clone()), incoming: false }
    }
}

/// Save the card of a transfer that ended without a file, with its state (`Declined`, `Failed: <reason>`).
/// Transfers of a group chat share (`grouped`) are not saved in the direct chat.
fn save_ended(inner: &Arc<Inner>, key: &Key, grouped: bool, e: Ended, status: String) {
    if !grouped {
        save_card(inner, key.clone(), e.name, e.path, e.size, e.incoming, status);
    }
}

fn save_card(inner: &Arc<Inner>, key: Key, name: String, picture_of: Option<PathBuf>, size: u64, incoming: bool, status: String) {
    if inner.history.is_none() {
        return;
    }
    let inner = inner.clone();
    tokio::spawn(async move {
        let Some(history) = &inner.history else { return };
        let (peer, id) = key;
        let picture = match &picture_of {
            Some(p) => history_picture(p).await,
            None => None,
        };
        let me = inner.net.profile();
        let (from, sender) = if incoming { (peer.clone(), name_of(&inner, &peer)) } else { (me.id.clone(), me.shown_name().to_string()) };
        let entry = crate::history::FileEntry { id, from, time: chrono::Local::now(), name, size, picture, status };
        if let Err(e) = history.append_file(&crate::model::ChatId::Direct(peer.clone()), &name_of(&inner, &peer), &entry, &sender, !incoming) {
            crate::debuglog::warn(format!("saving file history failed: {e:#}"));
        }
    });
}

/// The preview of the file at `path` (a picture, or an H.264 video), made off the async threads.
async fn make_preview(path: &Path) -> Option<Vec<u8>> {
    use crate::preview::{image_preview, media_kind, video_preview, MediaKind};
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let name = path.file_name()?.to_str()?.to_string();
        match media_kind(&name)? {
            MediaKind::Image => {
                if std::fs::metadata(&path).ok()?.len() > MAX_PREVIEW_SOURCE {
                    return None;
                }
                image_preview(&std::fs::read(&path).ok()?)
            }
            MediaKind::Video => video_preview(&path),
        }
    })
    .await
    .ok()
    .flatten()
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
        self.inner.files.lock().unwrap().shares.insert(share, s);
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

    /// Send the offer of an already hashed file to `to` and register the transfer.
    async fn offer_file(&self, to: &UserId, path: &Path, info: &(u64, [u8; 32], String), group: Option<Uuid>) -> Result<Uuid> {
        let (size, sha, name) = info.clone();
        let id = Uuid::new_v4();
        let xfer = OutgoingTransfer::new(id, name, size, sha);
        let offer = xfer.offer();
        let key = (to.clone(), id);
        self.inner.files.lock().unwrap().out.insert(key.clone(), OutFile { xfer, path: path.to_path_buf(), last_pct: u64::MAX, task: None, queued: None });
        if group.is_some() {
            self.inner.files.lock().unwrap().grouped.insert(key.clone());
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

/// Route one incoming file packet.
pub(super) async fn handle(inner: &Arc<Inner>, from: UserId, packet: Packet, out: &mut Vec<Event>) {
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
            if files.grouped.iter().filter(|(p, _)| *p == from).count() >= MAX_GROUP_MARKS_PER_PEER {
                return; // a peer cannot make us remember endless marks
            }
            files.grouped.insert((from.clone(), id));
            out.push(Event::FileGroup { from: from.clone(), id, group });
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
            let size = entry.xfer.size();
            let result = entry.xfer.on_done().map_err(|e| e.to_string()).and_then(|()| {
                let sink = entry.sink.take().ok_or_else(|| "no file open".to_string())?;
                let Sink { file, part, dest } = sink;
                let synced = file.sync_all().map_err(|e| format!("cannot write file: {e}"));
                drop(file);
                match synced.and_then(|()| std::fs::rename(&part, &dest).map_err(|e| format!("cannot save file: {e}"))) {
                    Ok(()) => Ok(dest),
                    Err(e) => {
                        let _ = std::fs::remove_file(&part);
                        Err(e)
                    }
                }
            });
            match result {
                Ok(path) => {
                    files.inc.remove(&key);
                    let grouped = files.grouped.remove(&key);
                    notify(inner, NotifyEvent::FileComplete { peer: from.clone() });
                    if !grouped {
                        save_file_line(inner, from.clone(), id, path.clone(), size, true);
                    }
                    out.push(Event::FileCompleted { peer: from.clone(), id, incoming: true, path });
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
    pump(inner, &mut files);
}

/// Stream the file to the peer, then report the outcome.
async fn send_loop(inner: Arc<Inner>, key: Key, path: PathBuf) {
    let result = send_data(&inner, &key, &path).await;
    let (peer, id) = key.clone();
    let event = match result {
        Ok(()) => {
            let grouped = {
                let mut files = inner.files.lock().unwrap();
                files.out.remove(&key);
                let grouped = files.grouped.remove(&key);
                pump(&inner, &mut files);
                grouped
            };
            notify(&inner, NotifyEvent::FileComplete { peer: peer.clone() });
            if !grouped {
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                save_file_line(&inner, peer.clone(), id, path.clone(), size, false);
            }
            Event::FileCompleted { peer, id, incoming: false, path }
        }
        Err(e) => {
            // Already removed means it was cancelled; the canceller reports it.
            let removed = {
                let mut files = inner.files.lock().unwrap();
                files.out.remove(&key).map(|o| (o.ended(), files.grouped.remove(&key)))
            };
            let Some((ended, grouped)) = removed else { return };
            save_ended(&inner, &key, grouped, ended, format!("Failed: {e:#}"));
            pump(&inner, &mut inner.files.lock().unwrap());
            let _ = inner.net.send(&peer, Packet::FileCancel { id }).await;
            crate::debuglog::warn(format!("file send failed ({peer}): {e:#}"));
            notify(&inner, NotifyEvent::FileFailed { peer: peer.clone() });
            Event::FileFailed { peer, id, incoming: false, reason: format!("{e:#}") }
        }
    };
    let _ = inner.events.send(event).await;
}

async fn send_data(inner: &Arc<Inner>, key: &Key, path: &Path) -> Result<()> {
    let mut file = tokio::fs::File::open(path).await.with_context(|| format!("cannot open {}", path.display()))?;
    let (peer, id) = key.clone();
    loop {
        let mut buf = vec![0u8; FILE_CHUNK_SIZE];
        let mut n = 0;
        while n < buf.len() {
            let read = file.read(&mut buf[n..]).await?;
            if read == 0 {
                break;
            }
            n += read;
        }
        if n == 0 {
            break;
        }
        buf.truncate(n);
        let (packet, progress) = {
            let mut files = inner.files.lock().unwrap();
            let o = files.out.get_mut(key).context("cancelled")?;
            let packet = o.xfer.chunk(buf)?;
            let (done, total) = o.xfer.progress();
            (packet, pct_changed(&mut o.last_pct, done, total).then_some((done, total)))
        };
        inner.net.send(&peer, packet).await?;
        if let Some((done, total)) = progress {
            let _ = inner.events.send(Event::FileProgress { peer: peer.clone(), id, done, total, incoming: false }).await;
        }
    }
    let packet = {
        let mut files = inner.files.lock().unwrap();
        files.out.get_mut(key).context("cancelled")?.xfer.finish()?
    };
    inner.net.send(&peer, packet).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(key, running, queue position)`
    type Item = (u32, bool, Option<u64>);

    #[test]
    fn nothing_waiting_means_nothing_to_start() {
        assert_eq!(next_queued::<u32>(&[], 8), None);
        let items: Vec<Item> = vec![(1, true, None), (2, true, None)];
        assert_eq!(next_queued(&items, 8), None);
    }

    #[test]
    fn free_slots_go_to_the_longest_waiting_send() {
        let items: Vec<Item> = vec![(1, true, None), (2, false, Some(7)), (3, false, Some(4)), (4, false, Some(9))];
        assert_eq!(next_queued(&items, 8), Some(3));
    }

    #[test]
    fn a_waiting_receiver_is_told_how_many_are_ahead() {
        let queued = [Some(1), None, Some(5), Some(3)];
        assert_eq!(queue_ahead(queued.into_iter(), 1), 0, "next in line");
        assert_eq!(queue_ahead(queued.into_iter(), 4), 2);
        assert_eq!(queue_ahead(queued.into_iter(), 6), 3, "running sends (None) do not count");
    }

    #[test]
    fn a_full_house_waits_and_a_finished_send_frees_a_slot() {
        let mut items: Vec<Item> = (0..8).map(|k| (k, true, None)).collect();
        items.push((100, false, Some(1)));
        items.push((101, false, Some(2)));
        assert_eq!(next_queued(&items, MAX_RUNNING_SENDS), None, "8 are running");
        items.remove(3); // one failed or finished: its entry is gone
        assert_eq!(next_queued(&items, MAX_RUNNING_SENDS), Some(100), "first accepted, first served");
        items.iter_mut().find(|i| i.0 == 100).unwrap().1 = true; // it started
        items.iter_mut().find(|i| i.0 == 100).unwrap().2 = None;
        assert_eq!(next_queued(&items, MAX_RUNNING_SENDS), None, "full again");
    }
}
