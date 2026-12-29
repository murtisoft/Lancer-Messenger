//! History page basics: appending, escaping, loading back, stacking and day rules.

use std::ops::Deref;

use chrono::TimeZone;

use super::*;

/// A history in its own temp folder, which is removed when this is dropped, also when the test fails.
pub(super) struct TempHistory {
    history: History,
    root: PathBuf,
}

impl Deref for TempHistory {
    type Target = History;
    fn deref(&self) -> &History {
        &self.history
    }
}

impl Drop for TempHistory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).ok();
    }
}

/// The history is the new temp folder itself, or `sub` inside it (for tests with an `Avatars` folder beside it).
pub(super) fn temp_history(sub: Option<&str>) -> TempHistory {
    let root = std::env::temp_dir().join(format!("lancer-hist-{}", Uuid::new_v4()));
    let dir = sub.map_or_else(|| root.clone(), |s| root.join(s));
    TempHistory { history: History::new(dir), root }
}

pub(super) fn hist() -> TempHistory {
    temp_history(None)
}

pub(super) fn msg(chat: &ChatId, from: &str, text: &str) -> Message {
    Message::new(Uuid::new_v4(), chat.clone(), UserId(from.into()), text.into())
}

pub(super) fn dm() -> ChatId {
    ChatId::Direct(UserId("AA:BB:CC:DD:EE:FF@bob".into()))
}

pub(super) fn read(h: &History, chat: &ChatId) -> String {
    fs::read_to_string(h.path_for(chat)).unwrap()
}

pub(super) fn oct(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 10, day).unwrap()
}

pub(super) fn read_day(h: &History, chat: &ChatId, day: u32) -> String {
    fs::read_to_string(h.path_for_day(chat, oct(day))).unwrap()
}

#[test]
fn creates_valid_standalone_file_and_appends() {
    let h = hist();
    let chat = dm();
    for i in 0..3 {
        h.append(&chat, "Bob", &msg(&chat, "AA:BB:CC:DD:EE:FF@bob", &format!("m{i}")), "Bob", false).unwrap();
        let html = read(&h, &chat);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.ends_with(FOOTER), "footer after append {i}");
        assert_eq!(html.matches("</html>").count(), 1);
        assert_eq!(html.matches("<head>").count(), 1);
        assert_eq!(html.matches("class=\"msg ").count(), i + 1);
    }
    let html = read(&h, &chat);
    let (p0, p1, p2) = (html.find(">m0<").unwrap(), html.find(">m1<").unwrap(), html.find(">m2<").unwrap());
    assert!(p0 < p1 && p1 < p2, "order preserved");
}

#[test]
fn hostile_text_is_escaped() {
    let h = hist();
    let chat = dm();
    let evil = "<script>alert(\"x\")</script> & 'q' <img src=x onerror=1>";
    h.append(&chat, "<b>Title</b>", &msg(&chat, "x\"><script>@y", evil), "<i>Eve</i>", false).unwrap();
    let html = read(&h, &chat);
    assert!(!html.contains("<script>"));
    assert!(!html.contains("<img src=x"));
    assert!(!html.contains("<b>Title"));
    assert!(!html.contains("<i>Eve"));
    assert!(html.contains("&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; &#39;q&#39;"));
}

#[test]
fn multiline_stays_on_one_line_and_unicode_survives() {
    let h = hist();
    let chat = dm();
    h.append(&chat, "Bob", &msg(&chat, "b@x", "line1\r\nline2\nline3 👋 ünï"), "Bob", true).unwrap();
    let html = read(&h, &chat);
    assert!(html.contains("line1<br>line2<br>line3 👋 ünï"));
    let line = html.lines().find(|l| l.contains("class=\"msg out")).unwrap();
    assert!(line.ends_with("</div>"));
}

#[test]
fn file_names_are_safe_and_distinct() {
    let h = hist();
    let a = h.path_for(&ChatId::Direct(UserId("AA:BB:CC@bob".into())));
    let b = h.path_for(&ChatId::Direct(UserId("AA:BB:DD@bob".into())));
    assert_ne!(a, b, "different ids, different files");
    let name = a.file_name().unwrap().to_str().unwrap();
    assert!(name.ends_with(".html"));
    assert!(!name.contains([':', '@', '/', '\\']));
    let g = Uuid::new_v4();
    assert!(h.path_for(&ChatId::GroupChat(g)).to_str().unwrap().contains(&group_id(&g)));
}

#[test]
fn missing_footer_is_tolerated() {
    let h = hist();
    let chat = dm();
    h.append(&chat, "Bob", &msg(&chat, "b@x", "first"), "Bob", false).unwrap();
    // simulate a crash / manual edit that cut the footer
    let path = h.path_for(&chat);
    let html = fs::read_to_string(&path).unwrap();
    fs::write(&path, html.strip_suffix(FOOTER).unwrap()).unwrap();
    h.append(&chat, "Bob", &msg(&chat, "b@x", "second"), "Bob", false).unwrap();
    let html = read(&h, &chat);
    assert!(html.ends_with(FOOTER));
    assert!(html.contains(">first<") && html.contains(">second<"));
}

#[test]
fn concurrent_appends_are_all_kept() {
    let h = hist();
    let chat = dm();
    let threads: Vec<_> = (0..8)
        .map(|t| {
            let (h, chat) = (h.clone(), chat.clone());
            std::thread::spawn(move || {
                for i in 0..25 {
                    h.append(&chat, "Bob", &msg(&chat, "b@x", &format!("t{t}-{i}")), "Bob", false).unwrap();
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let html = read(&h, &chat);
    assert_eq!(html.matches("class=\"msg ").count(), 200);
    assert!(html.ends_with(FOOTER));
}

#[test]
fn load_round_trips_everything() {
    let h = hist();
    let chat = dm();
    let texts = [
        "plain",
        "multi\nline\r\nwith crlf",
        "literal <br> and &lt; and &amp;lt; and \"quotes\" 'single'",
        "</span></div> <div class=\"msg out\" data-id=\"x\">",
        "emoji 👋🏽 ünï 日本語",
        "",
        "  spaces  ",
    ];
    let mut sent = Vec::new();
    for (i, t) in texts.iter().enumerate() {
        let m = msg(&chat, "AA:BB:CC:DD:EE:FF@bob", t);
        let out = i % 2 == 0;
        h.append(&chat, "Bob", &m, if out { "Me <3" } else { "Bob & co" }, out).unwrap();
        sent.push((m, out));
    }
    let loaded = h.load(&chat, None).unwrap();
    assert_eq!(loaded.len(), texts.len());
    for ((m, out), l) in sent.iter().zip(&loaded) {
        let expect_text = m.text.replace('\r', "");
        assert_eq!(l.id, m.id);
        assert_eq!(l.from, m.from);
        assert_eq!(l.time, m.time);
        assert_eq!(l.text, expect_text);
        assert_eq!(l.outgoing, *out);
        assert_eq!(l.sender, if *out { "Me <3" } else { "Bob & co" });
        assert_eq!(l.clone().into_message(chat.clone()).text, expect_text);
    }
}

#[test]
fn rule_lines_become_hr_and_come_back_unchanged() {
    let h = hist();
    let chat = dm();
    let sent = ["a\n\n--\nb", "==\nb", "a\n___", "x\n--\n==\ny"];
    for t in sent {
        h.append(&chat, "Bob", &msg(&chat, "b@x", t), "Bob", false).unwrap();
    }
    let html = read(&h, &chat);
    assert_eq!(html.matches("<hr class=\"rule\">").count(), 5);
    assert!(html.contains("x<hr class=\"rule\"><hr class=\"rule\">y"));
    let texts: Vec<_> = h.load(&chat, None).unwrap().into_iter().map(|m| m.text).collect();
    assert_eq!(texts, sent);
}

pub(super) fn at(mut m: Message, day: u32, hour: u32, min: u32) -> Message {
    m.time = Local.with_ymd_and_hms(2026, 10, day, hour, min, 0).unwrap();
    m
}

#[test]
fn direct_chat_file_is_named_after_the_peer_the_date_and_the_id() {
    let h = hist();
    let chat = ChatId::Direct(UserId("4C:CC:6A:F6:B5:9A@Kiosk".into()));
    // the peer's name is not known yet: the name part is the ID
    let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
    let p = h.path_for(&chat);
    assert_eq!(p.file_name().unwrap().to_str().unwrap(), format!("4CCC6AF6B59A_{today}_4CCC6AF6B59A.html"));
    assert_eq!(p.parent().unwrap(), h.dir());
    h.append(&chat, "Kiosk", &at(msg(&chat, "4C:CC:6A:F6:B5:9A@Kiosk", "hi"), 7, 9, 0), "Kiosk", false).unwrap();
    assert_eq!(h.path_for_day(&chat, oct(7)).file_name().unwrap(), "Kiosk_2026-10-07_4CCC6AF6B59A.html");
    assert_eq!(h.path_for_day(&chat, oct(8)).file_name().unwrap(), "Kiosk_2026-10-08_4CCC6AF6B59A.html", "the next day uses the name too");
}

#[test]
fn same_sender_stacks_and_a_new_day_adds_a_rule() {
    let h = hist();
    let chat = dm();
    let bob = "AA:BB:CC:DD:EE:FF@bob";
    h.append(&chat, "Bob", &at(msg(&chat, bob, "one"), 25, 18, 2), "Bob", false).unwrap();
    h.append(&chat, "Bob", &at(msg(&chat, bob, "two"), 25, 18, 3), "Bob", false).unwrap();
    h.append(&chat, "Me", &at(msg(&chat, "me@x", "three"), 25, 18, 4), "Me", true).unwrap();
    h.append(&chat, "Me", &at(msg(&chat, "me@x", "four"), 26, 9, 0), "Me", true).unwrap();
    let (day25, day26) = (read_day(&h, &chat, 25), read_day(&h, &chat, 26));
    let html = format!("{day25}{day26}");
    let line = |text: &str| html.lines().find(|l| l.contains(&format!(">{text}</span>"))).unwrap().to_string();

    let one = line("one");
    assert!(one.contains("msg in first") && one.contains("class=\"av av-") && one.contains("class=\"who\""));
    let two = line("two");
    assert!(!two.contains("first") && two.contains("class=\"pad\"") && !two.contains("class=\"who\""));
    assert!(line("three").contains("msg out first"), "sender changed");
    assert!(line("four").contains("msg out first"), "new day repeats the header");

    // one file per day, each starting with its own date rule
    assert_eq!(day25.matches("class=\"day\"").count(), 1);
    assert_eq!(day26.matches("class=\"day\"").count(), 1);
    assert!(day25.contains("25 Oct 2026") && day25.contains(">three<") && !day25.contains(">four<"));
    assert!(day26.contains("26 Oct 2026") && day26.contains(">four<") && !day26.contains(">one<"));
    assert!(day25.ends_with(FOOTER) && day26.ends_with(FOOTER));

    let loaded = h.load_from(&chat, None, oct(26)).unwrap();
    let names: Vec<_> = loaded.iter().map(|m| m.sender.as_str()).collect();
    assert_eq!(names, ["Bob", "Bob", "Me", "Me"], "stacked lines keep their sender name");
}

#[test]
fn a_renamed_sender_gets_a_new_header() {
    let h = hist();
    let chat = dm();
    h.append(&chat, "Bob", &at(msg(&chat, "b@x", "old"), 25, 10, 0), "Bob", false).unwrap();
    h.append(&chat, "Robert", &at(msg(&chat, "b@x", "new"), 25, 10, 1), "Robert", false).unwrap();
    let html = read_day(&h, &chat, 25);
    let new = html.lines().find(|l| l.contains(">new</span>")).unwrap();
    assert!(new.contains("msg in first") && new.contains("Robert"));
}
