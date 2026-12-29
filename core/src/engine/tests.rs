//! Shared helpers of the engine tests; the tests are in `tests/`.

use super::*;
use std::{
    ops::Deref,
    path::{Path, PathBuf},
};
use tokio::time::timeout;

mod call_flow;
mod group_call_flow;
mod group_card_flow;
mod video_toggle;
mod typing_flow;
mod mesh_flow;
mod file_flow;
mod history_flow;
mod group_chat_flow;
mod messaging_flow;

/// A temp folder that is removed when dropped, also when the test fails. Declare it before the engines
/// that use it, so it outlives them.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        TempDir(std::env::temp_dir().join(format!("lancer-{tag}-{}", Uuid::new_v4())))
    }
}

impl Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn uid(n: &str) -> UserId {
    UserId(format!("{n}@t"))
}

fn profile(n: &str) -> Profile {
    Profile { id: uid(n), name: n.into(), avatar: None, status: Status::Online, role: None, display_name: String::new() }
}

async fn engine(n: &str, discovery: Option<DiscoveryConfig>) -> (Engine, mpsc::Receiver<Event>) {
    engine_h(n, discovery, None).await
}

async fn engine_h(
    n: &str,
    discovery: Option<DiscoveryConfig>,
    history: Option<History>,
) -> (Engine, mpsc::Receiver<Event>) {
    let identity = Identity::generate(uid(n)).unwrap();
    let mut cfg = EngineConfig::new(identity, profile(n), TrustStore::in_memory());
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.discovery = discovery;
    cfg.retry_after = Duration::from_millis(300);
    cfg.history = history;
    // own folder: files left by earlier runs would change the saved name to `x (1).bin`
    cfg.download_dir = std::env::temp_dir().join(format!("lancer-dl-{}", Uuid::new_v4()));
    Engine::start(cfg).await.unwrap()
}

async fn next(rx: &mut mpsc::Receiver<Event>) -> Event {
    timeout(Duration::from_secs(3), rx.recv()).await.expect("timed out").expect("closed")
}

async fn next_non_presence(rx: &mut mpsc::Receiver<Event>) -> Event {
    loop {
        match next(rx).await {
            Event::Presence(_) | Event::MessageStatus { .. } | Event::FileOfferAcked { .. } => continue,
            e => return e,
        }
    }
}

/// Wait for a `MessageStatus` of `id` with state `want` (other statuses and presence are skipped).
async fn expect_status(rx: &mut mpsc::Receiver<Event>, id: Uuid, want: Delivery) {
    loop {
        match next(rx).await {
            Event::MessageStatus { id: i, state, .. } if i == id && state == want => return,
            Event::MessageStatus { .. } | Event::Presence(_) => continue,
            e => panic!("unexpected {e:?}"),
        }
    }
}

async fn expect_online(rx: &mut mpsc::Receiver<Event>, who: &UserId) {
    loop {
        if let Event::Presence(PresenceEvent::Online(p)) = next(rx).await {
            assert_eq!(&p.id, who);
            return;
        }
    }
}

async fn linked_pair() -> ((Engine, mpsc::Receiver<Event>), (Engine, mpsc::Receiver<Event>)) {
    let (a, mut ra) = engine("amy", None).await;
    let (b, mut rb) = engine("bob", None).await;
    a.network().connect(b.network().local_addr()).await.unwrap();
    expect_online(&mut ra, &uid("bob")).await;
    expect_online(&mut rb, &uid("amy")).await;
    ((a, ra), (b, rb))
}

async fn next_note(rx: &mut broadcast::Receiver<NotifyEvent>) -> NotifyEvent {
    timeout(Duration::from_secs(3), rx.recv()).await.expect("timed out").expect("closed")
}

// ---------- group helpers ----------

async fn trio() -> [(Engine, mpsc::Receiver<Event>); 3] {
    let (a, mut ra) = engine("amy", None).await;
    let (b, mut rb) = engine("bob", None).await;
    let (c, mut rc) = engine("cy", None).await;
    a.network().connect(b.network().local_addr()).await.unwrap();
    a.network().connect(c.network().local_addr()).await.unwrap();
    b.network().connect(c.network().local_addr()).await.unwrap();
    // wait until everyone sees two peers online
    for (rx, n) in [(&mut ra, 2), (&mut rb, 2), (&mut rc, 2)] {
        let mut seen = 0;
        while seen < n {
            if let Event::Presence(PresenceEvent::Online(_)) = next(rx).await {
                seen += 1;
            }
        }
    }
    [(a, ra), (b, rb), (c, rc)]
}

async fn expect_no_event(rx: &mut mpsc::Receiver<Event>) {
    loop {
        match timeout(Duration::from_millis(300), rx.recv()).await {
            Err(_) => return,
            Ok(Some(Event::Presence(_) | Event::MessageStatus { .. })) => continue,
            Ok(e) => panic!("unexpected {e:?}"),
        }
    }
}
