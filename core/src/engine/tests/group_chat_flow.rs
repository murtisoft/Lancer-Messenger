//! Group chats between engines over loopback: create, message, leave, disconnect and delivery status.

use super::*;

async fn expect_message(rx: &mut mpsc::Receiver<Event>, chat: &ChatId, text: &str, from: &UserId) {
    match next_non_presence(rx).await {
        Event::Message(m) => {
            assert_eq!(&m.chat, chat);
            assert_eq!(m.text, text);
            assert_eq!(&m.from, from);
        }
        e => panic!("unexpected {e:?}"),
    }
}

#[tokio::test]
async fn group_create_message_and_leave() {
    let [(a, mut ra), (b, mut rb), (c, mut rc)] = trio().await;
    let g = a.create_group_chat("Family".into(), vec![uid("bob"), uid("cy")]).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(x) if x == g));
    assert!(matches!(next_non_presence(&mut rc).await, Event::GroupChatCreated(x) if x.id == g.id));
    assert_eq!(b.group_chats().len(), 1);

    // fan-out: both others get it and both ack
    let chat = ChatId::GroupChat(g.id);
    let sent = a.send_group_chat_text(g.id, "dinner at 7".into()).await.unwrap();
    assert!(sent.missed.is_empty());
    expect_message(&mut rb, &chat, "dinner at 7", &uid("amy")).await;
    expect_message(&mut rc, &chat, "dinner at 7", &uid("amy")).await;
    // no per-member Delivered for groups: one `Received` once everybody acked
    expect_status(&mut ra, sent.message.id, Delivery::Delivered).await;

    // a member replies; the third member sees it too
    b.send_group_chat_text(g.id, "ok!".into()).await.unwrap();
    expect_message(&mut ra, &chat, "ok!", &uid("bob")).await;
    expect_message(&mut rc, &chat, "ok!", &uid("bob")).await;

    // cy leaves: others see the update, and no longer send to cy
    c.leave_group_chat(g.id).await.unwrap();
    assert!(c.group_chats().is_empty());
    for rx in [&mut ra, &mut rb] {
        loop {
            if let Event::GroupChatUpdated(x) = next_non_presence(rx).await {
                assert_eq!(x.members, vec![uid("amy"), uid("bob")]);
                break;
            }
        }
    }
    let sent = a.send_group_chat_text(g.id, "just us".into()).await.unwrap();
    expect_message(&mut rb, &chat, "just us", &uid("amy")).await;
    // bob's ack completes it at amy, then cy must have seen nothing
    expect_status(&mut ra, sent.message.id, Delivery::Delivered).await;
    expect_no_event(&mut rc).await;
}

#[tokio::test]
async fn group_text_from_non_member_is_dropped() {
    let [(a, ra), (b, mut rb), (c, _rc)] = trio().await;
    let g = a.create_group_chat("Pair".into(), vec![uid("bob")]).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(_)));

    // cy fakes a group packet for a group it is not in
    c.network()
        .send(&uid("bob"), Packet::Text { id: Uuid::new_v4(), group: Some(g.id), text: "hi".into() })
        .await
        .unwrap();
    expect_no_event(&mut rb).await;
    drop((a, b, ra));
}

#[tokio::test]
async fn offline_member_never_gets_missed_group_messages() {
    let (a, _ra) = engine("amy", None).await;
    let (b, mut rb) = engine("bob", None).await;
    let g = a.create_group_chat("Late".into(), vec![uid("bob")]).await.unwrap();
    let sent = a.send_group_chat_text(g.id, "anyone?".into()).await.unwrap();
    assert_eq!(sent.missed, vec![uid("bob")]);

    a.network().connect(b.network().local_addr()).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(x) if x.id == g.id));
    // the message sent while bob was offline is gone; only new ones arrive
    a.send_group_chat_text(g.id, "now?".into()).await.unwrap();
    expect_message(&mut rb, &ChatId::GroupChat(g.id), "now?", &uid("amy")).await;
}

#[tokio::test]
async fn group_member_disconnect_is_reported_and_messages_are_not_queued() {
    let [(a, mut ra), (b, mut rb), (_c, mut rc)] = trio().await;
    let g = a.create_group_chat("Trip".into(), vec![uid("bob"), uid("cy")]).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(_)));
    assert!(matches!(next_non_presence(&mut rc).await, Event::GroupChatCreated(_)));

    b.shutdown().await;
    // bob going offline removes him from the group chat for everybody (a "left" event may be
    // skipped when the other member's update arrives first)
    for rx in [&mut ra, &mut rc] {
        loop {
            if let Event::GroupChatUpdated(x) = next_non_presence(rx).await {
                assert_eq!(x.members, vec![uid("amy"), uid("cy")]);
                break;
            }
        }
    }
    assert_eq!(a.group_chats()[0].members, vec![uid("amy"), uid("cy")]);

    let sent = a.send_group_chat_text(g.id, "still there?".into()).await.unwrap();
    assert!(sent.missed.is_empty());
    assert_eq!(a.pending_total(), 0);
    expect_message(&mut rc, &ChatId::GroupChat(g.id), "still there?", &uid("amy")).await;
}

#[tokio::test]
async fn group_member_connect_is_reported_and_misses_old_messages() {
    let (a, mut ra) = engine("amy", None).await;
    let (b, mut rb) = engine("bob", None).await;
    let g = a.create_group_chat("Late".into(), vec![uid("bob")]).await.unwrap();
    a.send_group_chat_text(g.id, "before".into()).await.unwrap();

    a.network().connect(b.network().local_addr()).await.unwrap();
    loop {
        match next_non_presence(&mut ra).await {
            Event::GroupChatMemberJoined { group, member } => {
                assert_eq!((group, member), (g.id, uid("bob")));
                break;
            }
            e => panic!("unexpected {e:?}"),
        }
    }
    assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(x) if x.id == g.id));
    a.send_group_chat_text(g.id, "after".into()).await.unwrap();
    expect_message(&mut rb, &ChatId::GroupChat(g.id), "after", &uid("amy")).await;
}

#[tokio::test]
async fn direct_status_goes_sent_then_received() {
    let ((a, mut ra), (_b, _rb)) = linked_pair().await;
    let sent = a.send_text(&uid("bob"), "hi".into()).await.unwrap();
    expect_status(&mut ra, sent.id, Delivery::Sent).await;
    expect_status(&mut ra, sent.id, Delivery::Delivered).await;
}

#[tokio::test]
async fn offline_direct_status_is_unknown_until_it_goes_out() {
    let (a, mut ra) = engine("amy", None).await;
    let (b, _rb) = engine("bob", None).await;
    let sent = a.send_text(&uid("bob"), "later".into()).await.unwrap();
    expect_status(&mut ra, sent.id, Delivery::Unknown).await;
    a.network().connect(b.network().local_addr()).await.unwrap();
    expect_status(&mut ra, sent.id, Delivery::Sent).await;
    expect_status(&mut ra, sent.id, Delivery::Delivered).await;
}

#[tokio::test]
async fn group_status_sent_then_received_after_all_acks() {
    let [(a, mut ra), (_b, mut rb), (_c, mut rc)] = trio().await;
    let g = a.create_group_chat("Trip".into(), vec![uid("bob"), uid("cy")]).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(_)));
    assert!(matches!(next_non_presence(&mut rc).await, Event::GroupChatCreated(_)));
    let sent = a.send_group_chat_text(g.id, "hi".into()).await.unwrap();
    expect_status(&mut ra, sent.message.id, Delivery::Sent).await;
    expect_status(&mut ra, sent.message.id, Delivery::Delivered).await;
}

#[tokio::test]
async fn group_status_fails_when_nobody_is_reachable() {
    let (a, mut ra) = engine("amy", None).await;
    let g = a.create_group_chat("Solo".into(), vec![uid("bob")]).await.unwrap();
    let sent = a.send_group_chat_text(g.id, "x".into()).await.unwrap();
    assert_eq!(sent.missed, vec![uid("bob")]);
    expect_status(&mut ra, sent.message.id, Delivery::Failed).await;
}
