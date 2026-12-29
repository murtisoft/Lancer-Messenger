//! History read-back: limits, damaged lines, shown days, file lines and picture size.

use super::{
    file_tests::{at, dm, hist, msg, oct, read},
    html::STYLE,
    *,
};

#[test]
fn load_missing_file_is_empty_and_limit_keeps_newest() {
    let h = hist();
    let chat = dm();
    assert!(h.load(&chat, None).unwrap().is_empty());
    for i in 0..10 {
        h.append(&chat, "Bob", &msg(&chat, "b@x", &format!("m{i}")), "Bob", false).unwrap();
    }
    let last3: Vec<_> = h.load(&chat, Some(3)).unwrap().into_iter().map(|m| m.text).collect();
    assert_eq!(last3, ["m7", "m8", "m9"]);
    assert_eq!(h.load(&chat, Some(100)).unwrap().len(), 10);
}

#[test]
fn load_skips_garbage_lines() {
    let h = hist();
    let chat = dm();
    h.append(&chat, "Bob", &msg(&chat, "b@x", "good1"), "Bob", false).unwrap();
    let path = h.path_for(&chat);
    let html = fs::read_to_string(&path).unwrap();
    let broken = format!(
        "{}this line is hand-written junk\n<div class=\"msg in\" data-id=\"not-a-uuid\">oops</div>\n<div class=\"msg in\" data-id=\"{}\" data-from=\"b@x\" data-time=\"yesterday\"></div>\n{}",
        html.strip_suffix(FOOTER).unwrap(),
        Uuid::new_v4(),
        FOOTER
    );
    fs::write(&path, broken).unwrap();
    h.append(&chat, "Bob", &msg(&chat, "b@x", "good2"), "Bob", false).unwrap();
    let texts: Vec<_> = h.load(&chat, None).unwrap().into_iter().map(|m| m.text).collect();
    assert_eq!(texts, ["good1", "good2"]);
}

#[test]
fn unescape_is_inverse_of_escape() {
    for s in ["a&b", "&amp;", "&lt;script&gt;", "<>\"'&", "&", "&unknown;", "ünï&amp"] {
        assert_eq!(html_unescape(&html_escape(s)), s);
    }
}

#[test]
fn load_shows_only_today_and_yesterday() {
    let h = hist();
    let chat = dm();
    let bob = "AA:BB:CC:DD:EE:FF@bob";
    // written out of order, and one other chat in the same folder
    h.append(&chat, "Bob", &at(msg(&chat, bob, "day26"), 26, 9, 0), "Bob", false).unwrap();
    h.append(&chat, "Bob", &at(msg(&chat, bob, "day25"), 25, 9, 0), "Bob", false).unwrap();
    h.append(&chat, "Bob", &at(msg(&chat, bob, "day24"), 24, 9, 0), "Bob", false).unwrap();
    let other = ChatId::Direct(UserId("11:22:33:44:55:66@amy".into()));
    h.append(&other, "Amy", &at(msg(&other, "x@y", "not mine"), 25, 9, 0), "Amy", false).unwrap();
    let texts = |today| h.load_from(&chat, None, oct(today)).unwrap().into_iter().map(|m| m.text).collect::<Vec<_>>();
    assert_eq!(texts(26), ["day25", "day26"], "a talk over midnight stays together");
    assert_eq!(texts(27), ["day26"]);
    assert!(texts(28).is_empty(), "an empty chat is fine");
    assert_eq!(texts(24), ["day24", "day25", "day26"], "days after `today` are not hidden");
    assert_eq!(h.load_from(&chat, Some(1), oct(26)).unwrap().len(), 1);
}

#[test]
fn file_lines_round_trip_with_and_without_a_picture() {
    let h = hist();
    let chat = dm();
    let bob = UserId("AA:BB:CC:DD:EE:FF@bob".into());
    let webp = crate::history_image::from_picture(&{
        let img = image::DynamicImage::ImageRgb8(image::ImageBuffer::from_pixel(30, 20, image::Rgb([200, 30, 30])));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    })
    .unwrap();
    h.append(&chat, "Bob", &msg(&chat, &bob.0, "before"), "Bob", false).unwrap();
    let entry = |name: &str, size, picture| FileEntry { id: Uuid::new_v4(), from: bob.clone(), time: Local::now(), name: name.into(), size, picture, status: "Sent".into() };
    let with = entry("holiday <1>.png", 123_456, Some(webp.clone()));
    let without = entry("data \"x\" & y.zip", 7, None);
    h.append_file_ticks(&chat, "Bob", &with, "Bob", false, None).unwrap();
    h.append_file_ticks(&chat, "Bob", &without, "Me", true, None).unwrap();
    h.append(&chat, "Bob", &msg(&chat, &bob.0, "after"), "Bob", false).unwrap();

    let loaded = h.load(&chat, None).unwrap();
    assert_eq!(loaded.len(), 4);
    assert_eq!(loaded[0].file, None);
    assert_eq!(loaded[1].file, Some(StoredFile { name: "holiday <1>.png".into(), size: 123_456, picture: Some(webp), status: "Sent".into() }));
    assert_eq!((loaded[1].id, loaded[1].text.as_str(), loaded[1].outgoing), (with.id, "holiday <1>.png", false));
    assert_eq!(loaded[2].file, Some(StoredFile { name: "data \"x\" & y.zip".into(), size: 7, picture: None, status: "Sent".into() }));
    assert!(loaded[2].outgoing && loaded[2].sender == "Me");
    assert_eq!((loaded[3].text.as_str(), loaded[3].file.clone()), ("after", None));
    let html = read(&h, &chat);
    assert!(html.ends_with(FOOTER));
    assert_eq!(html.matches("class=\"pic\"").count(), 1);
    assert!(!html.contains("holiday <1>"), "the name is escaped");
}

#[test]
fn a_file_line_stacks_under_the_same_sender() {
    let h = hist();
    let chat = dm();
    let bob = UserId("AA:BB:CC:DD:EE:FF@bob".into());
    h.append(&chat, "Bob", &msg(&chat, &bob.0, "look"), "Bob", false).unwrap();
    let f = FileEntry { id: Uuid::new_v4(), from: bob, time: Local::now(), name: "a.txt".into(), size: 1, picture: None, status: "Received".into() };
    h.append_file_ticks(&chat, "Bob", &f, "Bob", false, None).unwrap();
    let html = read(&h, &chat);
    let line = html.lines().find(|l| l.contains("data-file=")).unwrap();
    assert!(line.contains("class=\"pad\"") && !line.contains("msg in first"));
    assert_eq!(html.matches("class=\"day\"").count(), 1);
}

#[test]
fn history_pictures_are_capped_at_100_px_in_any_direction() {
    assert!(STYLE.contains(".pic{display:block;max-width:100px;max-height:100px"));
    assert_eq!(crate::history_image::MAX_SIDE, 100);
}
