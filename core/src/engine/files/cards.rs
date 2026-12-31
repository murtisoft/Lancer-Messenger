//! The history card of a transfer: its pictures and the line saved in the chat log.

use super::*;

/// Pictures bigger than this are not read for a preview.
const MAX_PREVIEW_SOURCE: u64 = 64 * 1024 * 1024;

/// The picture of a finished file for the history page: the picture itself, or the first frame of a video,
/// as `history_image::from_picture` makes it; made off the async threads.
pub(super) async fn history_picture(path: &Path) -> Option<Vec<u8>> {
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
pub(super) fn save_file_line(inner: &Arc<Inner>, peer: UserId, id: Uuid, path: PathBuf, size: u64, incoming: bool, grouped: Option<Uuid>) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let status = if incoming { format!("Saved to {}", path.display()) } else { "Sent".to_string() };
    let Some(chat) = card_chat(inner, &peer, incoming, grouped) else { return };
    save_card(inner, chat, (peer, id), name, Some(path), size, incoming, true, status);
}

/// The chat whose history gets the card of a transfer with `peer`: the direct chat, or the group chat of its
/// share when we know that group chat and a received file's sender is a member (else the direct chat, where the
/// app shows it too). `None`: nothing to save (our own send of a share; the app saves its combined card).
fn card_chat(inner: &Inner, peer: &UserId, incoming: bool, grouped: Option<Uuid>) -> Option<ChatId> {
    let Some(group) = grouped else { return Some(ChatId::Direct(peer.clone())) };
    if !incoming {
        return None;
    }
    let known = inner.groups.lock().unwrap().get(&group).is_some_and(|g| g.members.contains(peer));
    Some(if known { ChatId::GroupChat(group) } else { ChatId::Direct(peer.clone()) })
}

/// A transfer that ended without a file (declined, failed, cancelled): what its card needs.
pub(super) struct Ended {
    pub(super) name: String,
    pub(super) size: u64,
    /// The file on our disk (a send), for the picture of the card.
    pub(super) path: Option<PathBuf>,
    pub(super) incoming: bool,
    /// A send: the peer got the offer (see `OutFile::offer_acked`).
    pub(super) offer_acked: bool,
}

impl InFile {
    pub(super) fn ended(&self) -> Ended {
        Ended { name: self.xfer.name().to_string(), size: self.xfer.size(), path: None, incoming: true, offer_acked: false }
    }
}

impl OutFile {
    pub(super) fn ended(&self) -> Ended {
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        Ended { name, size: std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0), path: Some(self.path.clone()), incoming: false, offer_acked: self.offer_acked }
    }
}

/// Save the card of a transfer that ended without a file, with its state (`Declined`, `Failed: <reason>`).
/// A received transfer of a group chat share (`grouped`) is saved in that group chat (`card_chat`).
pub(super) fn save_ended(inner: &Arc<Inner>, key: &Key, grouped: Option<Uuid>, e: Ended, status: String) {
    if let Some(chat) = card_chat(inner, &key.0, e.incoming, grouped) {
        save_card(inner, chat, key.clone(), e.name, e.path, e.size, e.incoming, e.offer_acked, status);
    }
}

/// `offer_acked`: a send whose offer got there; with it (or a finished or declined send) the card shows two grey
/// ticks, whatever came after; without it a failed send shows the red cross.
fn save_card(inner: &Arc<Inner>, chat: ChatId, key: Key, name: String, picture_of: Option<PathBuf>, size: u64, incoming: bool, offer_acked: bool, status: String) {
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
        use crate::delivery::{Tick, Ticks};
        let delivered = offer_acked || status_of_answered(&entry.status);
        let ticks = (!incoming).then_some(Ticks { sent: Tick::Ok, delivered: if delivered { Tick::Ok } else { Tick::Cross } });
        let Some(title) = history_title(&inner, history, &chat) else { return };
        if let Err(e) = history.append_file_ticks(&chat, &title, &entry, &sender, !incoming, ticks) {
            crate::debuglog::warn(format!("saving file history failed: {e:#}"));
        }
    });
}

/// Does this card status of a send mean the peer answered the offer (so it got there)?
fn status_of_answered(status: &str) -> bool {
    status == "Sent" || status.starts_with("Declined")
}

/// The preview of the file at `path` (a picture, or a VP8/VP9 video), made off the async threads.
pub(super) async fn make_preview(path: &Path) -> Option<Vec<u8>> {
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
