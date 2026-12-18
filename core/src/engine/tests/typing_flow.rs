//! Typing indicators, two engines over loopback: our signal reaches the peer as `Event::Typing`, the stop
//! signal and the arriving message clear it, and a signal for a group chat we are not in is ignored.

use super::*;
use crate::{model::ChatId, protocol::Packet};

/// The next `Event::Typing` (everything else is skipped).
async fn next_typing(rx: &mut mpsc::Receiver<Event>) -> (ChatId, Vec<UserId>) {
    loop {
        if let Event::Typing { chat, peers } = next(rx).await {
            return (chat, peers);
        }
    }
}

#[tokio::test]
async fn direct_typing_and_stop_reach_the_peer() {
    let ((a, _ra), (_b, mut rb)) = linked_pair().await;
    let chat = ChatId::Direct(uid("bob"));

    a.typing_input(chat.clone(), true).await;
    assert_eq!(next_typing(&mut rb).await, (ChatId::Direct(uid("amy")), vec![uid("amy")]));

    a.typing_stop(chat).await;
    assert_eq!(next_typing(&mut rb).await, (ChatId::Direct(uid("amy")), vec![]));
}

#[tokio::test]
async fn emptying_the_box_sends_stop() {
    let ((a, _ra), (_b, mut rb)) = linked_pair().await;
    let chat = ChatId::Direct(uid("bob"));

    a.typing_input(chat.clone(), true).await;
    assert_eq!(next_typing(&mut rb).await.1, vec![uid("amy")]);
    a.typing_input(chat, false).await;
    assert_eq!(next_typing(&mut rb).await.1, vec![]);
}

#[tokio::test]
async fn arriving_message_clears_typing() {
    let ((a, _ra), (_b, mut rb)) = linked_pair().await;

    a.typing_input(ChatId::Direct(uid("bob")), true).await;
    assert_eq!(next_typing(&mut rb).await.1, vec![uid("amy")]);
    a.send_text(&uid("bob"), "hi".into()).await.unwrap();
    assert_eq!(next_typing(&mut rb).await.1, vec![]);
}

#[tokio::test]
async fn group_chat_typing_reaches_members() {
    let ((a, _ra), (_b, mut rb)) = linked_pair().await;
    let g = a.create_group_chat("crew".into(), vec![uid("bob")]).await.unwrap().id;
    loop {
        if let Event::GroupChatCreated(_) = next(&mut rb).await {
            break;
        }
    }

    a.typing_input(ChatId::GroupChat(g), true).await;
    assert_eq!(next_typing(&mut rb).await, (ChatId::GroupChat(g), vec![uid("amy")]));
}

#[tokio::test]
async fn signal_for_an_unknown_group_chat_is_ignored() {
    let ((a, _ra), (_b, mut rb)) = linked_pair().await;

    // Packets arrive in order: if the first one were accepted, it would be the first event seen.
    let stray = Packet::Typing { group: Some(Uuid::new_v4()), typing: true };
    a.inner.net.send(&uid("bob"), stray).await.unwrap();
    a.typing_input(ChatId::Direct(uid("bob")), true).await;
    assert_eq!(next_typing(&mut rb).await, (ChatId::Direct(uid("amy")), vec![uid("amy")]));
}
