//! What the engine saves: message history, chat file names and group chat numbers.

use super::*;

/// A history whose folder is removed when dropped (`clone()` gives a plain `History`).
struct TempHistory {
    history: History,
    _dir: TempDir,
}

impl Deref for TempHistory {
    type Target = History;
    fn deref(&self) -> &History {
        &self.history
    }
}

fn temp_history() -> TempHistory {
    let dir = TempDir::new("eng-hist");
    TempHistory { history: History::new(dir.to_path_buf()), _dir: dir }
}

async fn linked_pair_h(
    ha: Option<History>,
    hb: Option<History>,
) -> ((Engine, mpsc::Receiver<Event>), (Engine, mpsc::Receiver<Event>)) {
    let (a, mut ra) = engine_h("amy", None, ha).await;
    let (b, mut rb) = engine_h("bob", None, hb).await;
    a.network().connect(b.network().local_addr()).await.unwrap();
    expect_online(&mut ra, &uid("bob")).await;
    expect_online(&mut rb, &uid("amy")).await;
    ((a, ra), (b, rb))
}

#[tokio::test]
async fn direct_messages_are_saved_on_both_sides() {
    let (ha, hb) = (temp_history(), temp_history());
    let ((a, mut ra), (b, mut rb)) = linked_pair_h(Some(ha.clone()), Some(hb.clone())).await;

    let sent = a.send_text(&uid("bob"), "hi bob <3".into()).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::Message(_)));
    expect_status(&mut ra, sent.id, Delivery::Delivered).await;
    let reply = b.send_text(&uid("amy"), "hi amy".into()).await.unwrap();
    assert!(matches!(next_non_presence(&mut ra).await, Event::Message(_)));
    expect_status(&mut rb, reply.id, Delivery::Delivered).await;

    let at_a = a.load_history(&ChatId::Direct(uid("bob")), None).unwrap();
    assert_eq!(at_a.len(), 2);
    assert_eq!((at_a[0].id, at_a[0].outgoing, at_a[0].sender.as_str()), (sent.id, true, "amy"));
    assert_eq!(at_a[0].text, "hi bob <3");
    assert_eq!((at_a[1].outgoing, at_a[1].sender.as_str(), at_a[1].text.as_str()), (false, "bob", "hi amy"));
    let html = std::fs::read_to_string(ha.path_for(&ChatId::Direct(uid("bob")))).unwrap();
    assert!(html.contains("<title>bob</title>"));

    let at_b = b.load_history(&ChatId::Direct(uid("amy")), None).unwrap();
    assert_eq!(at_b.len(), 2);
    assert_eq!((at_b[0].outgoing, at_b[0].sender.as_str()), (false, "amy"));

    // a duplicate packet is neither shown nor saved twice
    let dup = Packet::Text { id: Uuid::new_v4(), group: None, text: "dup".into() };
    for _ in 0..2 {
        a.network().send(&uid("bob"), dup.clone()).await.unwrap();
    }
    assert!(matches!(next_non_presence(&mut rb).await, Event::Message(_)));
    expect_no_event(&mut rb).await;
    assert_eq!(b.load_history(&ChatId::Direct(uid("amy")), None).unwrap().len(), 3);

}

#[tokio::test]
async fn group_messages_are_saved_under_the_host_the_number_and_the_id() {
    let ha = temp_history();
    let ((a, mut ra), (b, mut rb)) = linked_pair_h(Some(ha.clone()), None).await;
    let name = a.next_group_chat_name();
    assert_eq!(name, "amy's Group Chat 1");
    let g = a.create_group_chat(name, vec![uid("bob")]).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::GroupChatCreated(_)));

    a.send_group_chat_text(g.id, "chapter 3?".into()).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::Message(_)));
    b.send_group_chat_text(g.id, "yes".into()).await.unwrap();
    loop {
        if let Event::Message(_) = next_non_presence(&mut ra).await {
            break;
        }
    }

    let chat = ChatId::GroupChat(g.id);
    let saved = a.load_history(&chat, None).unwrap();
    assert_eq!(saved.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["chapter 3?", "yes"]);
    let today = chrono::Local::now().date_naive().format("%Y-%m-%d");
    let file = ha.path_for(&chat);
    assert_eq!(file.file_name().unwrap().to_str().unwrap(), format!("amy_Grp1_{today}_{}.html", crate::file_names::group_id(&g.id)));
    assert!(file.exists());

    // the next group chat of the day gets the next number, in its name and in its file
    let name2 = a.next_group_chat_name();
    assert_eq!(name2, "amy's Group Chat 2");
    let g2 = a.create_group_chat(name2, vec![uid("bob")]).await.unwrap();
    loop {
        if let Event::GroupChatCreated(_) = next_non_presence(&mut rb).await {
            break;
        }
    }
    a.send_group_chat_text(g2.id, "second".into()).await.unwrap();
    loop {
        if let Event::Message(_) = next_non_presence(&mut rb).await {
            break;
        }
    }
    let second = ha.path_for(&ChatId::GroupChat(g2.id));
    assert_eq!(second.file_name().unwrap().to_str().unwrap(), format!("amy_Grp2_{today}_{}.html", crate::file_names::group_id(&g2.id)));
    assert!(second.exists());
}

/// Poll `f` for up to 2 s (the engines work in the background).
async fn wait_until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..40 {
        if f() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn file_name_of(h: &History, chat: &ChatId) -> String {
    h.path_for(chat).file_name().unwrap().to_string_lossy().into_owned()
}

#[tokio::test]
async fn a_renamed_peer_gets_its_chat_file_renamed() {
    let (ha, hb) = (temp_history(), temp_history());
    let ((a, mut ra), (b, mut rb)) = linked_pair_h(Some(ha.clone()), Some(hb.clone())).await;
    let today = chrono::Local::now().date_naive().format("%Y-%m-%d");
    let chat = ChatId::Direct(uid("bob"));

    let sent = a.send_text(&uid("bob"), "hi bob".into()).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::Message(_)));
    expect_status(&mut ra, sent.id, Delivery::Delivered).await;
    assert_eq!(file_name_of(&ha, &chat), format!("bob_{today}_bob.html"));

    b.set_profile(Profile { display_name: "Robert".into(), ..b.profile() }).await.unwrap();
    let want = format!("Robert_{today}_bob.html");
    wait_until("the file follows the new name", || file_name_of(&ha, &chat) == want).await;
    let html = std::fs::read_to_string(ha.path_for(&chat)).unwrap();
    assert!(html.contains("<title>Robert</title>"));
    assert_eq!(a.load_history(&chat, None).unwrap().len(), 1, "still found by the ID");
}

#[tokio::test]
async fn group_chat_files_follow_the_hosts_new_name_on_both_sides() {
    let (ha, hb) = (temp_history(), temp_history());
    let ((a, mut ra), (b, mut rb)) = linked_pair_h(Some(ha.clone()), Some(hb.clone())).await;
    let today = chrono::Local::now().date_naive().format("%Y-%m-%d");

    let g = a.create_group_chat(a.next_group_chat_name(), vec![uid("bob")]).await.unwrap();
    loop {
        if let Event::GroupChatCreated(_) = next_non_presence(&mut rb).await {
            break;
        }
    }
    a.send_group_chat_text(g.id, "hello".into()).await.unwrap();
    loop {
        if let Event::Message(_) = next_non_presence(&mut rb).await {
            break;
        }
    }
    let chat = ChatId::GroupChat(g.id);
    let id = crate::file_names::group_id(&g.id);
    assert_eq!(file_name_of(&ha, &chat), format!("amy_Grp1_{today}_{id}.html"));
    wait_until("the member saved it too", || file_name_of(&hb, &chat) == format!("amy_Grp1_{today}_{id}.html")).await;

    a.set_profile(Profile { display_name: "Amelia".into(), ..a.profile() }).await.unwrap();
    let want = format!("Amelia_Grp1_{today}_{id}.html");
    wait_until("the host's own file follows", || file_name_of(&ha, &chat) == want).await;
    wait_until("the member's file follows", || file_name_of(&hb, &chat) == want).await;
    assert_eq!(a.next_group_chat_name(), "Amelia's Group Chat 2", "the renamed file still counts");
    assert_eq!(b.load_history(&chat, None).unwrap().len(), 1);
    let _ = &mut ra;
}

#[tokio::test]
async fn group_chat_numbers_count_the_live_group_chats_without_a_history() {
    let ((a, _ra), (_b, _rb)) = linked_pair_h(None, None).await;
    assert_eq!(a.next_group_chat_name(), "amy's Group Chat 1");
    a.create_group_chat(a.next_group_chat_name(), vec![uid("bob")]).await.unwrap();
    assert_eq!(a.next_group_chat_name(), "amy's Group Chat 2");
    a.create_group_chat(a.next_group_chat_name(), vec![uid("bob")]).await.unwrap();
    assert_eq!(a.next_group_chat_name(), "amy's Group Chat 3");
}

#[tokio::test]
async fn history_can_be_disabled() {
    let ((a, mut ra), (_b, mut rb)) = linked_pair_h(None, None).await;
    let sent = a.send_text(&uid("bob"), "not saved".into()).await.unwrap();
    assert!(matches!(next_non_presence(&mut rb).await, Event::Message(_)));
    expect_status(&mut ra, sent.id, Delivery::Delivered).await;
    assert!(a.load_history(&ChatId::Direct(uid("bob")), None).unwrap().is_empty());
}
