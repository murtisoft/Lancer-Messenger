//! Checkpoint 14.T: the history page matches the chat log: cards, letter avatars, events, times.
//! Run: `cargo test -p lancer-core history::page_tests`.

use std::fs;

use chrono::{DateTime, Local, NaiveDate, TimeZone};
use uuid::Uuid;

use super::{
    file_tests::{temp_history, TempHistory},
    *,
};
use crate::{delivery::Tick, identity::UserId};

const BOB: &str = "AA:BB:CC:DD:EE:FF@bob";
const BOB_STEM: &str = "AABBCCDDEEFF_bob";
const ME: &str = "ME@me";

fn at(min: u32) -> DateTime<Local> {
    Local.with_ymd_and_hms(2026, 10, 25, 9, min, 0).unwrap()
}

fn oct25() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 10, 25).unwrap()
}

fn chat() -> ChatId {
    ChatId::Direct(UserId(BOB.into()))
}

fn say(h: &History, from: &str, name: &str, text: &str, min: u32) {
    let mut m = Message::new(Uuid::new_v4(), chat(), UserId(from.into()), text.into());
    m.time = at(min);
    h.append(&chat(), "Bob", &m, name, from == ME).unwrap();
}

fn file(h: &History, from: &str, name: &str, file: &str, status: &str, picture: Option<Vec<u8>>, min: u32) {
    let e = FileEntry { id: Uuid::new_v4(), from: UserId(from.into()), time: at(min), name: file.into(), size: 1536, picture, status: status.into() };
    // two ticks for a file of ours that was sent, none otherwise
    let ticks = (from == ME && status == "Sent").then_some(Ticks { sent: Tick::Ok, delivered: Tick::Ok });
    h.append_file_ticks(&chat(), "Bob", &e, name, from == ME, ticks).unwrap();
}

fn png_webp() -> Vec<u8> {
    let img = image::DynamicImage::ImageRgb8(image::ImageBuffer::from_pixel(30, 20, image::Rgb([200, 30, 30])));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    crate::history_image::from_picture(&png).unwrap()
}

/// A day of chat with every kind of line (see `page_snapshot`); folders `ChatLogs` and `Avatars` like the data dir.
fn page() -> (TempHistory, String) {
    let h = temp_history(Some("ChatLogs"));
    fs::create_dir_all(h.dir().with_file_name("Avatars")).unwrap();
    say(&h, BOB, "Bob", "hello", 0);
    say(&h, BOB, "Bob", "again", 1);
    h.append_event(&chat(), "Bob", at(2), "Bob requested a call").unwrap();
    file(&h, BOB, "Bob", "pic.png", "Saved to /tmp/pic.png", Some(png_webp()), 3);
    say(&h, ME, "Me", "hi", 4);
    file(&h, ME, "Me", "a.zip", "Sent", None, 5);
    file(&h, ME, "Me", "b.zip", "Declined by them", None, 6);
    let html = fs::read_to_string(h.path_for_day(&chat(), oct25())).unwrap();
    (h, html)
}

fn log_lines(html: &str) -> Vec<&str> {
    html.lines().skip_while(|l| *l != "<div id=\"log\">").skip(1).take_while(|l| *l != "</div>").collect()
}

fn text_of(line: &str) -> &str {
    let from = line.find("<span class=\"text\">").unwrap() + 19;
    &line[from..from + line[from..].find("</span>").unwrap()]
}

#[test]
fn page_snapshot() {
    let (_h, html) = page();
    let got: Vec<String> = log_lines(&html)
        .into_iter()
        .map(|l| {
            if l.starts_with("<style>") {
                "style".to_string()
            } else if l.starts_with("<div class=\"day\"") {
                format!("day|{}", l.split("<span>").nth(1).unwrap().trim_end_matches("</span></div>"))
            } else if l.starts_with(SYS_OPEN) {
                format!("event|{}", l.split("</span>").nth(1).unwrap().trim_end_matches("</div>"))
            } else {
                let class = &l["<div class=\"msg ".len()..];
                format!("{}|{}", &class[..class.find('"').unwrap()], text_of(l))
            }
        })
        .collect();
    let expected = [
        "style", "day|25 Oct 2026", "in first|hello", "in|again", "event|Bob requested a call", "in first|pic.png", "style", "out first|hi", "out|a.zip", "out|b.zip",
    ];
    assert_eq!(got, expected);
    assert!(html.ends_with(FOOTER));
}

#[test]
fn file_lines_are_cards_with_their_state() {
    let (h, html) = page();
    let line = |name: &str| html.lines().find(|l| l.contains(&format!("data-file=\"{name}\""))).unwrap().to_string();
    let pic = line("pic.png");
    assert!(pic.contains("<div class=\"card\"><img class=\"pic\"") && !pic.contains("ficon"));
    assert!(pic.contains("1.5 KB  ·  Saved to /tmp/pic.png") && !pic.contains('\u{2713}'), "received: no ticks");
    let sent = line("a.zip");
    assert!(sent.contains("class=\"ficon\"") && sent.contains("1.5 KB  ·  Sent<span class=\"tk\">\u{2713}\u{2713}</span>"));
    let declined = line("b.zip");
    assert!(declined.contains("Declined by them") && !declined.contains('\u{2713}'), "declined: no ticks");
    let loaded = h.load_from(&chat(), None, oct25()).unwrap();
    assert_eq!(loaded.len(), 6, "events are not read back as messages");
    assert_eq!(loaded[2].file.as_ref().map(|f| (f.name.as_str(), f.size, f.picture.is_some())), Some(("pic.png", 1536, true)));
    assert_eq!(loaded[4].text, "a.zip");
}

#[test]
fn letter_avatars_are_embedded_once_per_sender_and_follow_name_and_picture() {
    let (h, html) = page();
    let (r, g, b) = crate::letter_avatar::tint_rgb(BOB);
    let bob_rule = format!("<style>.av-{BOB_STEM}{{background-color:#{r:02x}{g:02x}{b:02x};");
    assert_eq!(html.matches(&bob_rule).count(), 1);
    assert!(html.contains(&format!(".av-{BOB_STEM}::after{{content:\"B\"}}")));
    assert!(html.contains(".av-ME_me::after{content:\"M\"}"));
    assert_eq!(html.matches("<style>.av-").count(), 2, "one rule per sender, not per header");

    h.update_sender_on(&UserId(BOB.into()), "Robert", None, oct25()).unwrap();
    let renamed = fs::read_to_string(h.path_for_day(&chat(), oct25())).unwrap();
    assert!(renamed.contains("::after{content:\"R\"}") && !renamed.contains("content:\"B\""));

    h.update_sender_on(&UserId(BOB.into()), "Robert", Some(&png_webp()), oct25()).unwrap();
    let pictured = fs::read_to_string(h.path_for_day(&chat(), oct25())).unwrap();
    assert!(pictured.contains(&format!("<style>.av-{BOB_STEM}{{background-image:url(")) && !pictured.contains("content:\"R\""));
}

#[test]
fn events_are_centered_notes_that_break_a_stack_and_start_a_day() {
    let (h, html) = page();
    let lines = log_lines(&html);
    let at_event = lines.iter().position(|l| l.starts_with(SYS_OPEN)).unwrap();
    assert!(lines[at_event].contains("data-time=\"") && lines[at_event].ends_with("Bob requested a call</div>"));
    assert!(lines[at_event + 1].contains("msg in first"), "the message after an event has a header again");
    assert!(html.contains(".sys{position:relative;text-align:center;"));

    // an event as the first line of a new day gets the date rule
    let next = Local.with_ymd_and_hms(2026, 10, 26, 8, 0, 0).unwrap();
    h.append_event(&chat(), "Bob", next, "Call between You and Bob ended. Lasted 5 minutes").unwrap();
    let day26 = fs::read_to_string(h.path_for_day(&chat(), oct25() + chrono::Days::new(1))).unwrap();
    let rows = log_lines(&day26);
    assert!(rows[0].contains("26 Oct 2026") && rows[1].starts_with(SYS_OPEN) && rows.len() == 2);
}

#[test]
fn every_line_shows_its_time_without_hover() {
    let (_h, html) = page();
    let times: Vec<&str> = log_lines(&html)
        .into_iter()
        .filter(|l| l.starts_with("<div class=\"msg ") || l.starts_with(SYS_OPEN))
        .map(|l| {
            assert_eq!(l.matches("<span class=\"time\">").count(), 1, "exactly one visible time: {l}");
            let from = l.find("<span class=\"time\">").unwrap() + 19;
            &l[from..from + 5]
        })
        .collect();
    assert_eq!(times, ["09:00", "09:01", "09:02", "09:03", "09:04", "09:05", "09:06"]);
    let stacked = html.lines().find(|l| l.contains(">again<")).unwrap();
    assert!(stacked.contains("<div class=\"pad\"><span class=\"time\">09:01</span></div>"));
    assert!(html.contains(".sys .time{position:absolute;"), "events carry their time at the left edge");
}

#[test]
fn ticks_of_messages_and_cards_are_saved_and_read_back() {
    let (h, _) = page();
    let ok = Ticks { sent: Tick::Ok, delivered: Tick::Ok };
    let gone = Ticks { sent: Tick::Ok, delivered: Tick::Cross };
    let page = || fs::read_to_string(h.path_for_day(&chat(), oct25())).unwrap();
    let line_of = |html: &str, key: &str| html.lines().find(|l| l.contains(key)).unwrap().to_string();

    // a message of ours starts without ticks and gets them rewritten in place
    let mut m = Message::new(Uuid::new_v4(), chat(), UserId(ME.into()), "ticking".into());
    m.time = at(10);
    h.append(&chat(), "Bob", &m, "Me", true).unwrap();
    let key = format!("data-id=\"{}\"", m.id);
    assert!(line_of(&page(), &key).contains("<span class=\"tk\"></span>"));
    assert!(h.update_ticks(&chat(), oct25(), m.id, ok).unwrap());
    assert!(!h.update_ticks(&chat(), oct25(), m.id, ok).unwrap(), "same ticks: nothing to write");
    assert!(!h.update_ticks(&chat(), oct25(), Uuid::new_v4(), ok).unwrap(), "no such line");
    assert!(line_of(&page(), &key).contains("<span class=\"tk\">\u{2713}\u{2713}</span>"));
    let loaded = h.load_from(&chat(), None, oct25()).unwrap();
    let mine = loaded.iter().find(|l| l.id == m.id).unwrap();
    assert_eq!((mine.text.as_str(), mine.ticks), ("ticking", Some(ok)));
    assert_eq!(loaded[0].ticks, None, "a received line has none");

    // file cards keep what happened to the offer, whatever came after
    let add = |name: &str, status: &str, ticks: Ticks| {
        let e = FileEntry { id: Uuid::new_v4(), from: UserId(ME.into()), time: at(11), name: name.into(), size: 10, picture: None, status: status.into() };
        h.append_file_ticks(&chat(), "Bob", &e, "Me", true, Some(ticks)).unwrap();
    };
    add("declined.zip", "Declined by them", ok);
    add("lost.zip", "Failed: cancelled", gone);
    add("late.zip", "Failed: connection lost", ok);
    let html = page();
    let card = |name: &str| line_of(&html, &format!("data-file=\"{name}\""));
    assert!(card("declined.zip").contains("Declined by them<span class=\"tk\">\u{2713}\u{2713}</span>"));
    assert!(card("lost.zip").contains("Failed: cancelled<span class=\"tk\">\u{2713}\u{2717}</span>"));
    assert!(card("late.zip").contains("Failed: connection lost<span class=\"tk\">\u{2713}\u{2713}</span>"));
    let loaded = h.load_from(&chat(), None, oct25()).unwrap();
    let back = |name: &str| {
        let l = loaded.iter().find(|l| l.file.as_ref().is_some_and(|f| f.name == name)).unwrap();
        (l.file.as_ref().unwrap().status.clone(), l.ticks)
    };
    assert_eq!(back("declined.zip"), ("Declined by them".to_string(), Some(ok)));
    assert_eq!(back("lost.zip"), ("Failed: cancelled".to_string(), Some(gone)));
    assert_eq!(back("late.zip"), ("Failed: connection lost".to_string(), Some(ok)));
    assert_eq!(back("pic.png").1, None, "a received card has no ticks");
}
