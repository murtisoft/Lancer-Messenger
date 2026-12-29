//! Checkpoint 10.8.T: embedded avatars and sender updates (file names: `name_tests`).
//! Run: `cargo test -p lancer-core history::group_tests`.

use std::{fs, path::PathBuf};

use chrono::{Local, NaiveDate, TimeZone};
use uuid::Uuid;

use super::{
    file_tests::{temp_history, TempHistory},
    *,
};
use crate::identity::UserId;

const BOB: &str = "AA:BB:CC:DD:EE:FF@bob";
const BOB_STEM: &str = "AABBCCDDEEFF_bob";

/// A small real avatar, as WebP.
fn avatar() -> Vec<u8> {
    let img = image::DynamicImage::ImageRgb8(image::ImageBuffer::from_pixel(30, 20, image::Rgb([200, 30, 30])));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    crate::history_image::from_picture(&png).unwrap()
}

fn uid(s: &str) -> UserId {
    UserId(s.into())
}

fn bob_chat() -> ChatId {
    ChatId::Direct(uid(BOB))
}

fn oct(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 10, day).unwrap()
}

/// A history in `<tmp>/ChatLogs` with its `Avatars` folder next to it, like the real data directory.
fn setup() -> (TempHistory, PathBuf) {
    let h = temp_history(Some("ChatLogs"));
    let avatars = h.dir().with_file_name("Avatars");
    (h, avatars)
}

fn said(chat: &ChatId, from: &str, text: &str, day: u32, hour: u32) -> Message {
    let mut m = Message::new(Uuid::new_v4(), chat.clone(), uid(from), text.into());
    m.time = Local.with_ymd_and_hms(2026, 10, day, hour, 0, 0).unwrap();
    m
}

fn file_name(h: &History, chat: &ChatId, day: u32) -> String {
    h.path_for_day(chat, oct(day)).file_name().unwrap().to_string_lossy().into_owned()
}

#[test]
fn group_file_is_named_after_the_host_the_number_and_the_id() {
    let (h, _) = setup();
    let a = Uuid::new_v4();
    let chat = ChatId::GroupChat(a);
    assert_eq!(file_name(&h, &chat, 10), format!("Group_Grp1_2026-10-10_{}.html", group_id(&a)), "host and number not known yet");
    h.set_group_host(a, "Amy");
    h.set_group_name(a, "Amy's Group Chat 3");
    assert_eq!(file_name(&h, &chat, 10), format!("Amy_Grp3_2026-10-10_{}.html", group_id(&a)));
    let b = Uuid::new_v4();
    h.set_group_host(b, "Amy");
    h.set_group_name(b, "Amy's Group Chat 3");
    assert_ne!(file_name(&h, &ChatId::GroupChat(b), 10), file_name(&h, &chat, 10), "same name, own file through the ID");
    assert_eq!(file_name(&h, &bob_chat(), 10), "AABBCCDDEEFF_2026-10-10_AABBCCDDEEFF.html");
}

#[test]
fn a_new_group_chat_after_a_restart_gets_its_own_file_and_the_next_number() {
    let (h, _) = setup();
    let first = Uuid::new_v4();
    let first_chat = ChatId::GroupChat(first);
    h.set_group_host(first, "Cat");
    h.set_group_name(first, "Cat's Group Chat 1");
    let mut m = Message::new(Uuid::new_v4(), first_chat.clone(), uid("CC@cat"), "hello group".into());
    m.time = Local::now();
    h.append(&first_chat, "Cat's Group Chat 1", &m, "Cat", false).unwrap();

    let again = History::new(h.dir().clone());
    let second = Uuid::new_v4();
    again.set_group_host(second, "Cat");
    again.set_group_name(second, "Group chat");
    let name = again.path_for(&ChatId::GroupChat(second)).file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(name, format!("Cat_Grp2_{}_{}.html", Local::now().date_naive().format("%Y-%m-%d"), group_id(&second)));
    assert!(again.load(&ChatId::GroupChat(second), None).unwrap().is_empty(), "a new group chat starts empty");
    assert_eq!(again.load(&first_chat, None).unwrap()[0].text, "hello group", "the first one is still found by its ID");
}

#[test]
fn an_avatar_is_embedded_once_and_every_header_only_names_its_class() {
    let (h, avatars) = setup();
    crate::avatar_cache::store_if_changed(&avatars, &uid(BOB), "Bob", &avatar()).unwrap();
    let chat = bob_chat();
    // bob, cat, bob: two headers for bob, one for cat (who has no avatar)
    for (from, text) in [(BOB, "one"), ("CC:CC@cat", "two"), (BOB, "three")] {
        h.append(&chat, "Bob", &said(&chat, from, text, 10, 9), from, false).unwrap();
    }
    let html = fs::read_to_string(h.path_for_day(&chat, oct(10))).unwrap();
    assert_eq!(html.matches(&format!("<style>.av-{BOB_STEM}{{")).count(), 1, "one embedded copy");
    assert_eq!(html.matches(&format!("class=\"av av-{BOB_STEM}\"")).count(), 2, "two headers use it");
    assert!(html.contains("data:image/webp;base64,"));
    assert!(!html.contains("<img class=\"av\""), "no linked avatars any more");
    assert!(html.contains("border-radius:20%"), "rounded squares, not circles");
    assert_eq!(h.load_from(&chat, None, oct(10)).unwrap().len(), 3, "the style line does not disturb loading");
}

#[test]
fn a_changed_sender_is_rewritten_in_the_shown_days_only() {
    let (h, avatars) = setup();
    let chat = bob_chat();
    h.append(&chat, "Bob", &said(&chat, BOB, "old day", 9, 9), "Bob", false).unwrap();
    h.append(&chat, "Bob", &said(&chat, BOB, "today", 12, 9), "Bob", false).unwrap();
    crate::avatar_cache::store_if_changed(&avatars, &uid(BOB), "Bob", &avatar()).unwrap();

    // on the 12th the 11th and 12th are shown; the 9th is left alone
    assert_eq!(h.update_sender_on(&uid(BOB), "Robert", Some(&avatar()), oct(12)).unwrap(), 1);
    let new = fs::read_to_string(h.path_for_day(&chat, oct(12))).unwrap();
    assert!(new.contains("data-name=\"Robert\"") && new.contains("<span class=\"who\">Robert</span>"));
    assert!(new.contains("<title>Robert</title>") && new.contains("<h1>Robert</h1>"), "the chat with them is retitled");
    assert_eq!(new.matches(&format!("<style>.av-{BOB_STEM}{{")).count(), 1);
    let old = fs::read_to_string(h.path_for_day(&chat, oct(9))).unwrap();
    assert!(old.contains("data-name=\"Bob\"") && !old.contains("Robert"));

    assert_eq!(h.load_from(&chat, None, oct(12)).unwrap()[0].sender, "Robert");
    assert_eq!(h.update_sender_on(&uid(BOB), "Robert", Some(&avatar()), oct(12)).unwrap(), 0, "nothing new, nothing written");
}
