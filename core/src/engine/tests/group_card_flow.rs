//! Checkpoint 20.10.T: file cards of group chats in the history (received, our combined card, no double
//! save, a group chat we do not know). Two engines over loopback, each with its own history folder.
//! Run: `cargo test -p lancer-core group_card_flow`.

use super::*;
use crate::{
    delivery::{Tick, Ticks},
    history::History,
};

fn src_file(root: &TempDir, len: usize) -> PathBuf {
    std::fs::create_dir_all(root).unwrap();
    let p = root.join("x.bin");
    std::fs::write(&p, vec![7u8; len]).unwrap();
    p
}

/// The saved lines of `chat` once there are `want` of them (the card is written in the background).
async fn saved(e: &Engine, chat: &ChatId, want: usize) -> Vec<crate::history::StoredMessage> {
    for _ in 0..60 {
        let lines = e.load_history(chat, None).unwrap_or_default();
        if lines.len() >= want {
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    e.load_history(chat, None).unwrap_or_default()
}

async fn until_completed(rx: &mut mpsc::Receiver<Event>) {
    loop {
        match next(rx).await {
            Event::FileCompleted { .. } => return,
            Event::FileFailed { reason, .. } => panic!("transfer failed: {reason}"),
            _ => continue,
        }
    }
}

async fn offered_id(rx: &mut mpsc::Receiver<Event>) -> Uuid {
    loop {
        if let Event::FileOffered { id, .. } = next(rx).await {
            return id;
        }
    }
}

/// Like `engine_h`, with the history and the downloads inside `root`.
async fn member(n: &str, root: &TempDir) -> (Engine, mpsc::Receiver<Event>) {
    let identity = Identity::generate(uid(n)).unwrap();
    let mut cfg = EngineConfig::new(identity, profile(n), TrustStore::in_memory());
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.discovery = None;
    cfg.retry_after = Duration::from_millis(300);
    cfg.history = Some(History::new(root.join(n).join("ChatLogs")));
    cfg.download_dir = root.join(n).join("downloads");
    Engine::start(cfg).await.unwrap()
}

async fn pair(root: &TempDir) -> ((Engine, mpsc::Receiver<Event>), (Engine, mpsc::Receiver<Event>)) {
    let (a, mut ra) = member("amy", root).await;
    let (b, mut rb) = member("bob", root).await;
    a.network().connect(b.network().local_addr()).await.unwrap();
    expect_online(&mut ra, &uid("bob")).await;
    expect_online(&mut rb, &uid("amy")).await;
    ((a, ra), (b, rb))
}

#[tokio::test]
async fn group_cards_are_saved_in_the_group_history_once() {
    let root = TempDir::new("cards");
    let ((a, _ra), (b, mut rb)) = pair(&root).await;
    let g = a.create_group_chat("crew".into(), vec![uid("bob")]).await.unwrap().id;
    loop {
        if let Event::GroupChatCreated(_) = next(&mut rb).await {
            break;
        }
    }
    let src = src_file(&root, 4000);
    let (share, results) = a.share_file(g, &[uid("bob")], &src).await;
    results[0].1.as_ref().unwrap();
    let id = offered_id(&mut rb).await;
    b.accept_file(&uid("amy"), id).await.unwrap();
    until_completed(&mut rb).await;

    // received: one card in the group chat, none in the direct chat
    let lines = saved(&b, &ChatId::GroupChat(g), 1).await;
    assert_eq!(lines.len(), 1);
    let f = lines[0].file.as_ref().expect("a card");
    assert_eq!((f.name.as_str(), lines[0].outgoing), ("x.bin", false));
    assert!(f.status.starts_with("Saved to"), "{}", f.status);
    assert!(b.load_history(&ChatId::Direct(uid("amy")), None).unwrap_or_default().is_empty());

    // our combined card: saved on the first call, a repeat is ignored
    let ticks = Ticks { sent: Tick::Ok, delivered: Tick::Ok };
    for _ in 0..2 {
        a.save_group_card(g, share, "x.bin".into(), 4000, src.clone(), "Sent to 1 of 1".into(), ticks);
    }
    let mine = saved(&a, &ChatId::GroupChat(g), 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mine = if mine.len() == 1 { a.load_history(&ChatId::GroupChat(g), None).unwrap() } else { mine };
    assert_eq!(mine.len(), 1, "saved once");
    assert!(mine[0].outgoing && mine[0].file.is_some());
    assert_eq!(mine[0].ticks, Some(ticks));
    assert!(a.load_history(&ChatId::Direct(uid("bob")), None).unwrap_or_default().is_empty(), "our send is not saved per peer");
}

#[tokio::test]
async fn a_transfer_of_an_unknown_group_chat_goes_to_the_direct_chat() {
    let root = TempDir::new("cards");
    let ((a, _ra), (b, mut rb)) = pair(&root).await;
    let (id, data) = (Uuid::new_v4(), vec![5u8; 800]);
    let sha = crate::transfer::sha256(&data);
    a.network().send(&uid("bob"), Packet::FileGroup { id, group: Uuid::new_v4() }).await.unwrap();
    a.network().send(&uid("bob"), Packet::FileOffer { id, name: "y.bin".into(), size: 800, sha256: sha }).await.unwrap();
    let _ = offered_id(&mut rb).await;
    b.accept_file(&uid("amy"), id).await.unwrap();
    a.network().send(&uid("bob"), Packet::FileChunk { id, seq: 0, data }).await.unwrap();
    a.network().send(&uid("bob"), Packet::FileDone { id }).await.unwrap();
    until_completed(&mut rb).await;
    assert_eq!(saved(&b, &ChatId::Direct(uid("amy")), 1).await.len(), 1);
}
