//! 17.3.2: file names of the history (found by ID, renamed with the peer, group chat numbers).
//! Run: `cargo test -p lancer-core history::name_tests`.

use std::fs;

use chrono::{Local, NaiveDate, TimeZone};
use uuid::Uuid;

use super::*;
use crate::identity::UserId;

const BOB: &str = "AA:BB:CC:DD:EE:FF@bob";
const BOB_ID: &str = "AABBCCDDEEFF";

fn uid(s: &str) -> UserId {
    UserId(s.into())
}

fn bob_chat() -> ChatId {
    ChatId::Direct(uid(BOB))
}

fn oct(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 10, day).unwrap()
}

fn hist() -> History {
    History::new(std::env::temp_dir().join(format!("lancer-names-{}", Uuid::new_v4())).join("ChatLogs"))
}

fn said(chat: &ChatId, from: &str, day: u32) -> Message {
    let mut m = Message::new(Uuid::new_v4(), chat.clone(), uid(from), "hello".into());
    m.time = Local.with_ymd_and_hms(2026, 10, day, 9, 0, 0).unwrap();
    m
}

fn names(h: &History) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(h.dir()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

fn cleanup(h: &History) {
    fs::remove_dir_all(h.dir().parent().unwrap()).ok();
}

/// A group chat of host `host` with the automatic name `name`, with one message on `day`.
fn group_with_message(h: &History, host: &str, name: &str, day: u32) -> ChatId {
    let g = Uuid::new_v4();
    h.set_group_host(g, host);
    h.set_group_name(g, name);
    let chat = ChatId::GroupChat(g);
    h.append(&chat, name, &said(&chat, "CC@cat", day), "Cat", false).unwrap();
    chat
}

#[test]
fn a_renamed_peer_renames_the_shown_days_only_and_the_chat_is_still_found() {
    let h = hist();
    let chat = bob_chat();
    for day in [9, 11, 12] {
        h.append(&chat, "Bob", &said(&chat, BOB, day), "Bob", false).unwrap();
    }
    // on the 12th the 11th and 12th are shown; the 9th is left alone
    assert_eq!(h.sync_file_names_on(&chat, "Robert", oct(12)), 2);
    assert_eq!(
        names(&h),
        [format!("Bob_2026-10-09_{BOB_ID}.html"), format!("Robert_2026-10-11_{BOB_ID}.html"), format!("Robert_2026-10-12_{BOB_ID}.html")]
    );
    let new = fs::read_to_string(h.path_for_day(&chat, oct(12))).unwrap();
    assert!(new.contains("<title>Robert</title>") && new.contains("<h1>Robert</h1>"), "the page title follows");
    assert_eq!(h.load_from(&chat, None, oct(12)).unwrap().len(), 2, "still found by the ID");
    assert_eq!(h.sync_file_names_on(&chat, "Robert", oct(12)), 0, "nothing to do the second time");

    // the next day's file is created with the new name, and appends keep going into the renamed file
    h.append(&chat, "Robert", &said(&chat, BOB, 13), "Robert", false).unwrap();
    h.append(&chat, "Robert", &said(&chat, BOB, 12), "Robert", false).unwrap();
    assert_eq!(names(&h).len(), 4);
    assert!(names(&h).contains(&format!("Robert_2026-10-13_{BOB_ID}.html")));
    cleanup(&h);
}

#[test]
fn the_name_is_fixed_on_first_sight_after_a_start() {
    let h = hist();
    let chat = bob_chat();
    h.append(&chat, "Bob", &said(&chat, BOB, 12), "Bob", false).unwrap();
    // a new run: the history knows nothing, the first profile of the peer carries the new name
    let again = History::new(h.dir().clone());
    assert_eq!(again.sync_file_names_on(&chat, "Robert", oct(12)), 1);
    assert_eq!(names(&again), [format!("Robert_2026-10-12_{BOB_ID}.html")]);
    cleanup(&h);
}

#[test]
fn a_file_name_that_is_taken_is_not_overwritten() {
    let h = hist();
    let chat = bob_chat();
    h.append(&chat, "Bob", &said(&chat, BOB, 12), "Bob", false).unwrap();
    // a stray file that already has the wanted name
    fs::write(h.dir().join(format!("Robert_2026-10-12_{BOB_ID}.html")), "x").unwrap();
    assert_eq!(h.sync_file_names_on(&chat, "Robert", oct(12)), 0, "kept, not overwritten");
    assert_eq!(fs::read_to_string(h.dir().join(format!("Robert_2026-10-12_{BOB_ID}.html"))).unwrap(), "x");
    cleanup(&h);
}

#[test]
fn group_files_follow_the_host_name_and_keep_number_and_id() {
    let h = hist();
    let chat = group_with_message(&h, "Amy", "Amy's Group Chat 2", 12);
    let ChatId::GroupChat(g) = &chat else { unreachable!() };
    let id = group_id(g);
    assert_eq!(names(&h), [format!("Amy_Grp2_2026-10-12_{id}.html")]);
    assert_eq!(h.sync_file_names_on(&chat, "Amelia", oct(12)), 1);
    assert_eq!(names(&h), [format!("Amelia_Grp2_2026-10-12_{id}.html")]);
    let html = fs::read_to_string(h.path_for_day(&chat, oct(12))).unwrap();
    assert!(!html.contains("Amelia"), "the page title of a group chat is its own name");
    assert_eq!(h.load_from(&chat, None, oct(12)).unwrap().len(), 1);
    cleanup(&h);
}

#[test]
fn the_next_group_number_counts_the_hosts_files_of_that_day() {
    let h = hist();
    group_with_message(&h, "Amy", "Amy's Group Chat 1", 12);
    group_with_message(&h, "Amy", "Amy's Group Chat 4", 12);
    group_with_message(&h, "Bob", "Bob's Group Chat 7", 12);
    group_with_message(&h, "Amy", "Amy's Group Chat 9", 11);
    assert_eq!(h.max_group_number("Amy", oct(12)), 4);
    assert_eq!(h.max_group_number("Bob", oct(12)), 7);
    assert_eq!(h.max_group_number("Amy", oct(11)), 9);
    assert_eq!(h.max_group_number("Amy", oct(13)), 0);
    assert_eq!(h.max_group_number("Nobody", oct(12)), 0);

    // a name without a number takes the next free one of its host and day
    let g = Uuid::new_v4();
    h.set_group_host(g, "Amy");
    h.set_group_name(g, "Group chat");
    let name = h.path_for_day(&ChatId::GroupChat(g), oct(12)).file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(name, format!("Amy_Grp5_2026-10-12_{}.html", group_id(&g)));
    cleanup(&h);
}
