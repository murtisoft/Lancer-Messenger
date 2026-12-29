//! How a chat is laid out, shared by the app and the saved HTML history so both look the same:
//! a rule with the date at the start of every day, and one header (avatar, name, time) per run of
//! messages from the same sender; the following messages stack under it.

use chrono::NaiveDate;

/// What layout needs to know about one chat line (no text, so any message type can be mapped).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    /// Who sent it (any stable key: user id or name). Ignored for system lines.
    pub sender: String,
    /// Local calendar day it was sent.
    pub day: NaiveDate,
    /// A note from the program ("A connected to the group chat"), not a message.
    pub system: bool,
}

/// One row to draw, in order. `index` points into the slice given to [`layout_rows`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// A horizontal rule with the date (see [`day_label`]).
    DayRule(NaiveDate),
    /// A message. `header`: draw avatar, name and time above it; otherwise stack it under the previous one.
    Message { index: usize, header: bool },
    /// A centered system note.
    System { index: usize },
}

/// The rows for `items` (oldest first). A header is drawn for the first message, when the sender
/// changes, after a day rule, and after a system note.
pub fn layout_rows(items: &[Slot]) -> Vec<Row> {
    let mut rows = Vec::with_capacity(items.len() + 1);
    let mut prev: Option<&Slot> = None;
    for (index, item) in items.iter().enumerate() {
        let new_day = prev.map_or(true, |p| p.day != item.day);
        if new_day {
            rows.push(Row::DayRule(item.day));
        }
        if item.system {
            rows.push(Row::System { index });
        } else {
            let header = new_day || prev.map_or(true, |p| p.system || p.sender != item.sender);
            rows.push(Row::Message { index, header });
        }
        prev = Some(item);
    }
    rows
}

/// Date shown on a day rule: `25 Oct 2026`.
pub fn day_label(day: NaiveDate) -> String {
    day.format("%-d %b %Y").to_string()
}

/// A piece of a message after splitting at rule lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Text(String),
    /// A horizontal rule (the message had a line like `--`, `==` or `___`).
    Rule,
}

/// A rule line is 2 or more of the same `-`, `=` or `_` (spaces around it are ignored).
fn is_rule_line(line: &str) -> bool {
    let l = line.trim();
    let mut chars = l.chars();
    match chars.next() {
        Some(c @ ('-' | '=' | '_')) => l.chars().count() >= 2 && chars.all(|x| x == c),
        _ => false,
    }
}

/// Split message text at rule lines. Display only: the text itself is sent and saved unchanged.
/// Text without rule lines comes back as one `Text` part, exactly as it was.
pub fn split_rules(text: &str) -> Vec<Part> {
    fn flush(buf: &mut Vec<&str>, parts: &mut Vec<Part>) {
        let s = buf.join("\n");
        if !s.trim().is_empty() {
            parts.push(Part::Text(s));
        }
        buf.clear();
    }
    let mut parts = Vec::new();
    let mut buf: Vec<&str> = Vec::new();
    for line in text.split('\n') {
        if is_rule_line(line) {
            flush(&mut buf, &mut parts);
            parts.push(Part::Rule);
        } else {
            buf.push(line);
        }
    }
    flush(&mut buf, &mut parts);
    if parts.is_empty() {
        parts.push(Part::Text(text.to_string()));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, d).unwrap()
    }

    fn msg(sender: &str, d: u32) -> Slot {
        Slot { sender: sender.into(), day: day(d), system: false }
    }

    fn note(d: u32) -> Slot {
        Slot { sender: String::new(), day: day(d), system: true }
    }

    #[test]
    fn empty_chat_has_no_rows() {
        assert!(layout_rows(&[]).is_empty());
    }

    #[test]
    fn first_message_gets_a_day_rule_and_a_header() {
        assert_eq!(layout_rows(&[msg("amy", 25)]), vec![Row::DayRule(day(25)), Row::Message { index: 0, header: true }]);
    }

    #[test]
    fn same_sender_stacks_under_one_header() {
        let rows = layout_rows(&[msg("amy", 25), msg("amy", 25), msg("amy", 25)]);
        assert_eq!(
            rows,
            vec![
                Row::DayRule(day(25)),
                Row::Message { index: 0, header: true },
                Row::Message { index: 1, header: false },
                Row::Message { index: 2, header: false },
            ]
        );
    }

    #[test]
    fn sender_change_starts_a_new_header_and_back() {
        let rows = layout_rows(&[msg("amy", 25), msg("bob", 25), msg("amy", 25)]);
        let headers: Vec<bool> = rows.iter().filter_map(|r| if let Row::Message { header, .. } = r { Some(*header) } else { None }).collect();
        assert_eq!(headers, [true, true, true]);
        assert_eq!(rows.len(), 4); // one day rule only
    }

    #[test]
    fn new_day_adds_a_rule_and_repeats_the_header() {
        let rows = layout_rows(&[msg("amy", 25), msg("amy", 26)]);
        assert_eq!(
            rows,
            vec![
                Row::DayRule(day(25)),
                Row::Message { index: 0, header: true },
                Row::DayRule(day(26)),
                Row::Message { index: 1, header: true },
            ]
        );
    }

    #[test]
    fn system_note_breaks_the_stack() {
        let rows = layout_rows(&[msg("amy", 25), note(25), msg("amy", 25)]);
        assert_eq!(
            rows,
            vec![
                Row::DayRule(day(25)),
                Row::Message { index: 0, header: true },
                Row::System { index: 1 },
                Row::Message { index: 2, header: true },
            ]
        );
    }

    #[test]
    fn a_prefix_of_the_chat_lays_out_as_a_prefix() {
        let items = [msg("amy", 25), msg("amy", 25), note(25), msg("bob", 26)];
        let full = layout_rows(&items);
        for n in 0..=items.len() {
            assert_eq!(layout_rows(&items[..n]), full[..layout_rows(&items[..n]).len()]);
        }
    }

    #[test]
    fn day_label_has_no_padding_on_the_day() {
        assert_eq!(day_label(day(25)), "25 Oct 2026");
        assert_eq!(day_label(day(5)), "5 Oct 2026");
    }

    #[test]
    fn plain_text_is_one_untouched_part() {
        assert_eq!(split_rules("hello\nworld"), vec![Part::Text("hello\nworld".into())]);
        assert_eq!(split_rules(""), vec![Part::Text(String::new())]);
        assert_eq!(split_rules("a -- b"), vec![Part::Text("a -- b".into())]);
    }

    #[test]
    fn rule_lines_are_two_or_more_of_one_char() {
        for s in ["--", "==", "__", "-----", " -- ", "=====\r"] {
            assert_eq!(split_rules(s), vec![Part::Rule], "{s:?}");
        }
        for s in ["-", "=", "_", "-=", "--x", "- -"] {
            assert_eq!(split_rules(s), vec![Part::Text(s.into())], "{s:?}");
        }
    }

    #[test]
    fn rules_split_the_text_around_them() {
        assert_eq!(split_rules("a\n--\nb"), vec![Part::Text("a".into()), Part::Rule, Part::Text("b".into())]);
        assert_eq!(split_rules("a\n--\n==\nb"), vec![Part::Text("a".into()), Part::Rule, Part::Rule, Part::Text("b".into())]);
        assert_eq!(split_rules("--\nb"), vec![Part::Rule, Part::Text("b".into())]);
        assert_eq!(split_rules("a\n__"), vec![Part::Text("a".into()), Part::Rule]);
    }
}
