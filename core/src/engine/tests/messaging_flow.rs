//! Direct messages between engines over loopback: notifications, nudges, acks, retry, stealth and discovery.

use super::*;

#[tokio::test]
async fn notifications_fire_for_peer_online_and_messages() {
    let (a, mut ra) = engine("amy", None).await;
    let (b, mut rb) = engine("bob", None).await;
    let mut notes = b.notifications();
    a.network().connect(b.network().local_addr()).await.unwrap();
    expect_online(&mut ra, &uid("bob")).await;
    expect_online(&mut rb, &uid("amy")).await;
    assert_eq!(next_note(&mut notes).await, NotifyEvent::PeerOnline { peer: uid("amy") });

    // direct message, delivered twice: one notification
    let dup = Packet::Text { id: Uuid::new_v4(), group: None, text: "hi".into() };
    a.network().send(&uid("bob"), dup.clone()).await.unwrap();
    a.network().send(&uid("bob"), dup).await.unwrap();
    assert_eq!(next_note(&mut notes).await, NotifyEvent::MessageReceived { from: uid("amy") });

    // group message
    let g = a.create_group_chat("crew".into(), vec![uid("bob")]).await.unwrap();
    loop {
        if let Event::GroupChatCreated(_) = next(&mut rb).await {
            break;
        }
    }
    a.send_group_chat_text(g.id, "hello all".into()).await.unwrap();
    assert_eq!(next_note(&mut notes).await, NotifyEvent::GroupChatMessageReceived { group: g.id, from: uid("amy") });
    // nothing else (in particular no second MessageReceived from the duplicate)
    assert!(notes.try_recv().is_err());
}

#[tokio::test]
async fn nudge_arrives_once_per_cooldown_with_notification() {
    let ((a, _ra), (b, mut rb)) = linked_pair().await;
    let mut notes = b.notifications();
    let chat = ChatId::Direct(uid("bob"));
    assert!(a.send_nudge(chat.clone()).await.unwrap());
    match next_non_presence(&mut rb).await {
        Event::Nudge { chat, from } => {
            assert_eq!(chat, ChatId::Direct(uid("amy")));
            assert_eq!(from, uid("amy"));
        }
        e => panic!("unexpected {e:?}"),
    }
    assert_eq!(next_note(&mut notes).await, NotifyEvent::Nudge { from: uid("amy") });
    // inside the cooldown: the sender refuses, and a raw second packet is ignored by the receiver
    assert!(!a.send_nudge(chat).await.unwrap());
    a.network().send(&uid("bob"), Packet::Nudge { group: None }).await.unwrap();
    expect_no_event(&mut rb).await;
}

#[tokio::test]
async fn group_nudge_needs_membership() {
    let ((a, _ra), (_b, mut rb)) = linked_pair().await;
    // not a group we share: ignored
    a.network().send(&uid("bob"), Packet::Nudge { group: Some(Uuid::new_v4()) }).await.unwrap();
    expect_no_event(&mut rb).await;
    // a shared group: delivered with the group chat
    let g = a.create_group_chat("crew".into(), vec![uid("bob")]).await.unwrap();
    loop {
        if let Event::GroupChatCreated(_) = next(&mut rb).await {
            break;
        }
    }
    assert!(a.send_nudge(ChatId::GroupChat(g.id)).await.unwrap());
    assert!(matches!(next_non_presence(&mut rb).await, Event::Nudge { chat, .. } if chat == ChatId::GroupChat(g.id)));
}

#[tokio::test]
async fn text_with_delivery_ack() {
    let ((a, mut ra), (_b, mut rb)) = linked_pair().await;
    let sent = a.send_text(&uid("bob"), "hello bob".into()).await.unwrap();
    assert_eq!(sent.chat, ChatId::Direct(uid("bob")));

    match next_non_presence(&mut rb).await {
        Event::Message(m) => {
            assert_eq!(m.id, sent.id);
            assert_eq!(m.from, uid("amy"));
            assert_eq!(m.chat, ChatId::Direct(uid("amy")));
            assert_eq!(m.text, "hello bob");
        }
        e => panic!("unexpected {e:?}"),
    }
    expect_status(&mut ra, sent.id, Delivery::Delivered).await;
}

#[tokio::test]
async fn offline_message_is_queued_then_delivered_on_connect() {
    let (a, mut ra) = engine("amy", None).await;
    let (b, mut rb) = engine("bob", None).await;
    let sent = a.send_text(&uid("bob"), "while you were out".into()).await.unwrap();
    assert_eq!(a.pending_for(&uid("bob")), 1);

    a.network().connect(b.network().local_addr()).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::Message(m) if m.id == sent.id && m.text == "while you were out"));
    expect_status(&mut ra, sent.id, Delivery::Delivered).await;
    assert_eq!(a.pending_total(), 0);
}

#[tokio::test]
async fn duplicate_packets_show_once() {
    let ((a, _ra), (_b, mut rb)) = linked_pair().await;
    let dup = Packet::Text { id: Uuid::new_v4(), group: None, text: "once".into() };
    a.network().send(&uid("bob"), dup.clone()).await.unwrap();
    a.network().send(&uid("bob"), dup).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::Message(m) if m.text == "once"));
    expect_no_event(&mut rb).await;
}

#[tokio::test]
async fn unacked_message_is_retried_until_acked() {
    use crate::net::NetEvent as N;
    let (a, mut ra) = engine("amy", None).await;
    // A bare network node that receives but never acks on its own.
    let ident = Identity::generate(uid("raw")).unwrap();
    let (raw, mut rraw) =
        Network::start(profile("raw"), &ident, TrustStore::in_memory(), "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
    a.network().connect(raw.local_addr()).await.unwrap();
    let sent = a.send_text(&uid("raw"), "ping".into()).await.unwrap();

    let mut copies = 0;
    while copies < 2 {
        match timeout(Duration::from_secs(3), rraw.recv()).await.expect("no retry").expect("closed") {
            N::Packet { packet: Packet::Text { id, .. }, .. } if id == sent.id => copies += 1,
            _ => {}
        }
    }
    raw.send(&uid("amy"), Packet::Ack { id: sent.id }).await.unwrap();
    expect_status(&mut ra, sent.id, Delivery::Delivered).await;
    assert_eq!(a.pending_total(), 0);

    // acked -> no more retries
    while let Ok(Some(ev)) = timeout(Duration::from_millis(700), rraw.recv()).await {
        assert!(!matches!(ev, N::Packet { packet: Packet::Text { .. }, .. }), "retried after ack");
    }
}

#[tokio::test]
async fn stealth_peer_hidden_but_messages_flow() {
    let ((a, mut ra), (b, mut rb)) = linked_pair().await;
    a.set_profile(Profile { status: Status::Stealth, ..a.profile() }).await.unwrap();
    loop {
        if let Event::Presence(PresenceEvent::Offline(id)) = next(&mut rb).await {
            assert_eq!(id, uid("amy"));
            break;
        }
    }
    assert!(b.visible_peers().is_empty());

    let sent = b.send_text(&uid("amy"), "still there?".into()).await.unwrap();
    assert!(matches!(next_non_presence(&mut ra).await, Event::Message(m) if m.text == "still there?"));
    expect_status(&mut rb, sent.id, Delivery::Delivered).await;
}

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn disc(n: &str, port: u16, peer_port: u16) -> DiscoveryConfig {
    let mut d = DiscoveryConfig::new(uid(n), 0);
    d.port = port;
    d.targets = vec![SocketAddr::from(([127, 0, 0, 1], peer_port))];
    d.announce_interval = Duration::from_millis(100);
    d
}

#[tokio::test]
async fn discovery_auto_connects_peers() {
    let (pa, pb) = (free_port(), free_port());
    let (a, mut ra) = engine("amy", Some(disc("amy", pa, pb))).await;
    let (_b, mut rb) = engine("bob", Some(disc("bob", pb, pa))).await;
    expect_online(&mut ra, &uid("bob")).await;
    expect_online(&mut rb, &uid("amy")).await;
    assert_eq!(a.visible_peers().len(), 1);

    a.send_text(&uid("bob"), "found you".into()).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::Message(m) if m.text == "found you"));
}
