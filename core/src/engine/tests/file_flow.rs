//! File transfer between two engines over loopback: offer, accept, reject, cancel, failures.

use super::*;

async fn engine_cfg(n: &str, tweak: impl FnOnce(&mut EngineConfig)) -> (Engine, mpsc::Receiver<Event>) {
    let identity = Identity::generate(uid(n)).unwrap();
    let mut cfg = EngineConfig::new(identity, profile(n), TrustStore::in_memory());
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.discovery = None;
    tweak(&mut cfg);
    Engine::start(cfg).await.unwrap()
}

fn tmp_dir(tag: &str) -> TempDir {
    let d = TempDir::new(&format!("files-{tag}"));
    std::fs::create_dir_all(&d).unwrap();
    d
}

async fn file_pair(
    download_dir: &Path,
    max: u64,
) -> ((Engine, mpsc::Receiver<Event>), (Engine, mpsc::Receiver<Event>)) {
    let (a, mut ra) = engine("amy", None).await;
    let (b, mut rb) = engine_cfg("bob", |c| {
        c.download_dir = download_dir.to_path_buf();
        c.max_file_size = max;
    })
    .await;
    a.network().connect(b.network().local_addr()).await.unwrap();
    expect_online(&mut ra, &uid("bob")).await;
    expect_online(&mut rb, &uid("amy")).await;
    ((a, ra), (b, rb))
}

/// Collect progress values until the transfer ends; returns them with the final event.
async fn until_file_end(rx: &mut mpsc::Receiver<Event>) -> (Vec<u64>, Event) {
    let mut done = Vec::new();
    loop {
        match next_non_presence(rx).await {
            Event::FileProgress { done: d, .. } => done.push(d),
            e => return (done, e),
        }
    }
}

#[tokio::test]
async fn file_goes_from_amy_to_bob_intact() {
    let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
    let ((a, mut ra), (b, mut rb)) = file_pair(&dl, crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
    let bytes: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let src = src_dir.join("report.bin");
    std::fs::write(&src, &bytes).unwrap();
    let mut notes = b.notifications();

    let id = a.send_file(&uid("bob"), &src).await.unwrap();
    let Event::FileOffered { from, id: offered, name, size } = next_non_presence(&mut rb).await else {
        panic!("expected an offer")
    };
    assert_eq!((from, offered, name.as_str(), size), (uid("amy"), id, "report.bin", 300_000));
    assert_eq!(next_note(&mut notes).await, NotifyEvent::FileOffer { from: uid("amy") });

    let dest = b.accept_file(&uid("amy"), id).await.unwrap();
    assert_eq!(dest, dl.join("report.bin"));
    let (progress, end) = until_file_end(&mut rb).await;
    let Event::FileCompleted { peer, incoming, path, .. } = end else { panic!("expected completion, got {end:?}") };
    assert_eq!((peer, incoming, path.as_path()), (uid("amy"), true, dest.as_path()));
    assert!(progress.windows(2).all(|w| w[0] < w[1]), "progress only goes forward");
    assert!(progress.len() <= 100, "at most one event per percent, got {}", progress.len());
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    assert!(!dl.join("report.bin.part").exists());
    assert_eq!(next_note(&mut notes).await, NotifyEvent::FileComplete { peer: uid("amy") });

    let (_, end) = until_file_end(&mut ra).await;
    assert!(matches!(end, Event::FileCompleted { incoming: false, .. }), "sender is told too: {end:?}");

    // a second file with the same name does not overwrite the first
    let id2 = a.send_file(&uid("bob"), &src).await.unwrap();
    let _ = next_non_presence(&mut rb).await;
    let dest2 = b.accept_file(&uid("amy"), id2).await.unwrap();
    assert_eq!(dest2, dl.join("report (1).bin"));
    let (_, end) = until_file_end(&mut rb).await;
    assert!(matches!(end, Event::FileCompleted { .. }));
    assert_eq!(std::fs::read(&dest2).unwrap(), bytes);
}

#[tokio::test]
async fn the_sender_hears_that_the_offer_got_there_before_any_answer() {
    let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
    let ((a, mut ra), (_b, mut rb)) = file_pair(&dl, crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
    let src = src_dir.join("note.txt");
    std::fs::write(&src, b"hi").unwrap();
    let id = a.send_file(&uid("bob"), &src).await.unwrap();
    loop {
        match next(&mut ra).await {
            Event::FileOfferAcked { peer, id: acked } => {
                assert_eq!((peer, acked), (uid("bob"), id));
                break;
            }
            Event::Presence(_) | Event::MessageStatus { .. } => continue,
            e => panic!("expected the ack of the offer, got {e:?}"),
        }
    }
    // bob has only been shown the offer, he did not answer it
    assert!(matches!(next_non_presence(&mut rb).await, Event::FileOffered { .. }));
}

#[tokio::test]
async fn empty_file_transfers() {
    let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
    let ((a, _ra), (b, mut rb)) = file_pair(&dl, crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
    let src = src_dir.join("empty.txt");
    std::fs::write(&src, b"").unwrap();
    let id = a.send_file(&uid("bob"), &src).await.unwrap();
    let _ = next_non_presence(&mut rb).await;
    let dest = b.accept_file(&uid("amy"), id).await.unwrap();
    let (_, end) = until_file_end(&mut rb).await;
    assert!(matches!(end, Event::FileCompleted { .. }), "{end:?}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"");
}

#[tokio::test]
async fn rejected_offer_creates_nothing() {
    let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
    let ((a, mut ra), (b, mut rb)) = file_pair(&dl, crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
    let src = src_dir.join("secret.txt");
    std::fs::write(&src, b"no thanks").unwrap();
    let id = a.send_file(&uid("bob"), &src).await.unwrap();
    let _ = next_non_presence(&mut rb).await;
    b.reject_file(&uid("amy"), id).await.unwrap();
    assert!(matches!(next_non_presence(&mut ra).await, Event::FileRejected { id: i, .. } if i == id));
    assert!(std::fs::read_dir(&dl).map(|mut d| d.next().is_none()).unwrap_or(true));
    assert!(b.accept_file(&uid("amy"), id).await.is_err(), "offer is gone after rejecting");
}

#[tokio::test]
async fn oversize_offer_is_declined_automatically() {
    let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
    let ((a, mut ra), (_b, mut rb)) = file_pair(&dl, 100).await;
    let src = src_dir.join("big.bin");
    std::fs::write(&src, vec![1u8; 1000]).unwrap();
    let id = a.send_file(&uid("bob"), &src).await.unwrap();
    assert!(matches!(next_non_presence(&mut ra).await, Event::FileRejected { id: i, .. } if i == id));
    assert!(timeout(Duration::from_millis(200), rb.recv()).await.is_err(), "bob is not even asked");
}

#[tokio::test]
async fn sending_to_nobody_or_a_directory_fails() {
    let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
    let (a, _ra) = engine("amy", None).await;
    let f = src_dir.join("x.txt");
    std::fs::write(&f, b"x").unwrap();
    assert!(a.send_file(&uid("ghost"), &f).await.is_err(), "not connected");
    let ((a, _ra), (_b, _rb)) = file_pair(&dl, 1 << 20).await;
    assert!(a.send_file(&uid("bob"), &src_dir).await.is_err(), "directories are not files");
    assert!(a.send_file(&uid("bob"), &src_dir.join("missing")).await.is_err());
}

#[tokio::test]
async fn receiver_cancel_removes_the_partial_file() {
    let dl = tmp_dir("dl");
    let ((a, _ra), (b, mut rb)) = file_pair(&dl, crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
    // Hand-driven sender so the cancel lands mid-transfer deterministically.
    let id = Uuid::new_v4();
    let data = vec![5u8; 1000];
    a.network()
        .send(&uid("bob"), Packet::FileOffer { id, name: "half.bin".into(), size: 2000, sha256: [0; 32] })
        .await
        .unwrap();
    let _ = next_non_presence(&mut rb).await;
    b.accept_file(&uid("amy"), id).await.unwrap();
    a.network().send(&uid("bob"), Packet::FileChunk { id, seq: 0, data: data.clone() }).await.unwrap();
    let Event::FileProgress { done, total, .. } = next_non_presence(&mut rb).await else { panic!() };
    assert_eq!((done, total), (1000, 2000));
    assert!(dl.join("half.bin.part").exists());

    b.cancel_file(&uid("amy"), id).await.unwrap();
    let Event::FileFailed { reason, incoming, .. } = next_non_presence(&mut rb).await else { panic!() };
    assert_eq!((reason.as_str(), incoming), ("cancelled", true));
    assert!(!dl.join("half.bin.part").exists() && !dl.join("half.bin").exists());

    // late chunks for a cancelled transfer are ignored
    a.network().send(&uid("bob"), Packet::FileChunk { id, seq: 1, data }).await.unwrap();
    assert!(timeout(Duration::from_millis(200), rb.recv()).await.is_err());
    assert!(b.cancel_file(&uid("amy"), id).await.is_err());
}

#[tokio::test]
async fn wrong_checksum_leaves_no_file() {
    let dl = tmp_dir("dl");
    let ((a, _ra), (b, mut rb)) = file_pair(&dl, crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
    let id = Uuid::new_v4();
    let data = vec![9u8; 1000];
    let lie = crate::transfer::sha256(b"something else");
    a.network().send(&uid("bob"), Packet::FileOffer { id, name: "bad.bin".into(), size: 1000, sha256: lie }).await.unwrap();
    let _ = next_non_presence(&mut rb).await;
    b.accept_file(&uid("amy"), id).await.unwrap();
    a.network().send(&uid("bob"), Packet::FileChunk { id, seq: 0, data }).await.unwrap();
    a.network().send(&uid("bob"), Packet::FileDone { id }).await.unwrap();
    let (_, end) = until_file_end(&mut rb).await;
    let Event::FileFailed { reason, .. } = end else { panic!("expected failure, got {end:?}") };
    assert_eq!(reason, "checksum mismatch");
    assert!(std::fs::read_dir(&dl).unwrap().next().is_none(), "neither .part nor final file remains");
}

#[tokio::test]
async fn losing_the_connection_fails_the_transfer() {
    let (dl, src_dir) = (tmp_dir("dl"), tmp_dir("src"));
    let ((a, mut ra), (b, mut rb)) = file_pair(&dl, crate::transfer::DEFAULT_MAX_FILE_SIZE).await;
    let src = src_dir.join("x.bin");
    std::fs::write(&src, vec![3u8; 5000]).unwrap();
    let id = a.send_file(&uid("bob"), &src).await.unwrap();
    let _ = next_non_presence(&mut rb).await; // offered, not answered
    b.shutdown().await;
    let end = loop {
        match next_non_presence(&mut ra).await {
            e @ Event::FileFailed { .. } => break e,
            _ => continue,
        }
    };
    let Event::FileFailed { id: failed, incoming, reason, .. } = end else { unreachable!() };
    assert_eq!((failed, incoming, reason.as_str()), (id, false, "connection lost"));
}
