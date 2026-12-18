//! Links in chat text. Pure: `parse` splits a message into plain text and links; the chat log shows the
//! links as clickable and opens `target` with the OS (10.6.2).
//!
//! Covered: network paths (`\\Share\e\Image.png`, `//Share/e`, `\\192.168.0.10\e`, also in "quotes" with
//! spaces), `http://` and `https://` URLs (also with an IP and port), and `www.` addresses. Everything
//! else stays plain text: bare domains and IPs, `smb://`, `%VAR%` paths, local paths, `file://` (the chat
//! box turns those into file sends). A path without quotes ends at the first space.
//!
//! It is a hand-written scanner (no backtracking), and as a safety it gives up after `BUDGET`: the whole
//! message is then returned as plain text.

use std::time::{Duration, Instant};

pub const BUDGET: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `http(s)://` or `www.`.
    Web,
    /// A path on a network share.
    Share,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece<'a> {
    Text(&'a str),
    /// `text` is shown; `target` is what the OS opens (a `www.` address gets `https://`).
    Link { text: &'a str, target: String, kind: Kind },
}

pub fn parse(text: &str) -> Vec<Piece<'_>> {
    parse_within(text, BUDGET)
}

pub fn parse_within(text: &str, budget: Duration) -> Vec<Piece<'_>> {
    let start = Instant::now();
    let mut pieces = Vec::new();
    let mut plain_from = 0; // where the pending plain text begins
    let mut i = 0;
    while i < text.len() {
        if start.elapsed() >= budget {
            return vec![Piece::Text(text)];
        }
        let rest = &text[i..];
        let Some(c) = rest.chars().next() else { break };
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        let token_end = i + rest.find(char::is_whitespace).unwrap_or(rest.len());
        match find_link(text, i, token_end) {
            Some((from, to, kind, resume)) => {
                if from > plain_from {
                    pieces.push(Piece::Text(&text[plain_from..from]));
                }
                let shown = &text[from..to];
                let target = if shown.len() >= 4 && shown[..4].eq_ignore_ascii_case("www.") { format!("https://{shown}") } else { shown.to_string() };
                pieces.push(Piece::Link { text: shown, target, kind });
                plain_from = to;
                i = resume;
            }
            None => i = token_end,
        }
    }
    if plain_from < text.len() {
        pieces.push(Piece::Text(&text[plain_from..]));
    }
    pieces
}

/// The link in the token `text[from..end]`: `(link start, link end, kind, where scanning goes on)`.
fn find_link(text: &str, from: usize, end: usize) -> Option<(usize, usize, Kind, usize)> {
    // "quoted path with spaces"
    if text[from..].starts_with('"') {
        if let Some(q) = text[from + 1..].find(['"', '\n']) {
            let (a, b) = (from + 1, from + 1 + q);
            if text[b..].starts_with('"') && is_share(&text[a..b]) {
                return Some((a, b, Kind::Share, b + 1));
            }
        }
    }
    let mut a = from;
    while let Some(c) = text[a..end].chars().next() {
        if !"([{<\"'".contains(c) {
            break;
        }
        a += c.len_utf8();
    }
    let candidate = trim_trailing(&text[a..end]);
    let b = a + candidate.len();
    let kind = if is_web(candidate) {
        Kind::Web
    } else if is_share(candidate) {
        Kind::Share
    } else {
        return None;
    };
    Some((a, b, kind, end))
}

/// `http://` or `https://` followed by a host, or `www.` followed by a domain with a dot.
fn is_web(s: &str) -> bool {
    let after_scheme = |scheme: &str| s.get(..scheme.len()).filter(|p| p.eq_ignore_ascii_case(scheme)).map(|_| &s[scheme.len()..]);
    if let Some(rest) = after_scheme("https://").or_else(|| after_scheme("http://")) {
        return rest.chars().next().is_some_and(char::is_alphanumeric);
    }
    if let Some(rest) = after_scheme("www.") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let labels: Vec<&str> = host.split('.').collect();
        return labels.len() >= 2 && labels.iter().all(|l| l.chars().next().is_some_and(char::is_alphanumeric));
    }
    false
}

/// `\\host\share...` or `//host/share...`: two separators, a host, a separator and something after it.
fn is_share(s: &str) -> bool {
    let sep = |c: char| c == '\\' || c == '/';
    let mut chars = s.chars();
    if !(chars.next().is_some_and(sep) && chars.next().is_some_and(sep)) {
        return false;
    }
    let rest = &s[2..]; // (both separators are one byte)
    let Some(at) = rest.find(sep) else { return false };
    let (host, share) = (&rest[..at], &rest[at + 1..]);
    host.chars().next().is_some_and(char::is_alphanumeric) && share.chars().next().is_some_and(|c| !sep(c))
}

/// Sentence punctuation and unmatched closing brackets do not belong to the link.
fn trim_trailing(mut s: &str) -> &str {
    let count = |s: &str, c: char| s.chars().filter(|&x| x == c).count();
    while let Some(last) = s.chars().next_back() {
        let drop = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' => true,
            ')' => count(s, ')') > count(s, '('),
            ']' => count(s, ']') > count(s, '['),
            '}' => count(s, '}') > count(s, '{'),
            '>' => count(s, '>') > count(s, '<'),
            _ => false,
        };
        if !drop {
            break;
        }
        s = &s[..s.len() - last.len_utf8()];
    }
    s
}

/// Open a link of a message with the OS (browser, file manager). Only things `parse` would call a link
/// are opened. A network path to a program or script opens its folder instead, so a click never runs
/// something from the network.
pub fn open(target: &str) -> std::io::Result<()> {
    if !(is_web(target) || is_share(target)) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a link"));
    }
    crate::platform::open_url(&open_target(target))
}

/// Is this file name a program or script (by its extension)? Trailing dots and spaces are ignored:
/// Windows opens `x.exe.` and `x.exe ` as `x.exe`.
pub fn is_program(file_name: &str) -> bool {
    const PROGRAMS: [&str; 36] = [
        "exe", "bat", "cmd", "com", "scr", "msi", "msp", "msix", "appx", "pif", "scf", "url", "inf", "msc", "chm", "cpl", "lnk", "reg", "hta",
        "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "wsc", "jar", "sh", "command", "app", "desktop", "appimage", "run", "py", "pl",
    ];
    file_name.trim_end_matches(['.', ' ']).rsplit_once('.').is_some_and(|(_, ext)| PROGRAMS.iter().any(|p| ext.eq_ignore_ascii_case(p)))
}

/// What goes to the OS for `target`: the link, or the folder of a program on a share.
pub fn open_target(target: &str) -> String {
    let program = is_program(target.rsplit(['\\', '/']).next().unwrap_or(""));
    match target.rfind(['\\', '/']) {
        Some(i) if is_share(target) && program && i > 2 => target[..i].to_string(),
        _ => target.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shown text of every link in `text`.
    fn links(text: &str) -> Vec<&str> {
        parse(text)
            .into_iter()
            .filter_map(|p| match p {
                Piece::Link { text, .. } => Some(text),
                Piece::Text(_) => None,
            })
            .collect()
    }

    fn assert_plain(text: &str) {
        assert_eq!(parse(text), vec![Piece::Text(text)], "{text}");
    }

    fn assert_one_link(text: &str) {
        assert_eq!(links(text), vec![text], "{text}");
        assert_eq!(parse(text).len(), 1, "{text}: nothing around the link");
    }

    // The cases of the Revisions 3 list, by number.

    #[test]
    fn case_00_to_02_network_paths_with_either_separator() {
        assert_one_link(r"\\Share\e\Image.png");
        assert_one_link("//Share/e/Image.png");
        assert_one_link(r"\\Share\e/Image.png");
    }

    #[test]
    fn case_03_an_unquoted_path_breaks_at_the_first_space() {
        let pieces = parse(r"\\Share\e\I m a g e.png");
        assert_eq!(pieces.len(), 2);
        assert!(matches!(&pieces[0], Piece::Link { text, .. } if *text == r"\\Share\e\I"));
        assert_eq!(pieces[1], Piece::Text(" m a g e.png"));
    }

    #[test]
    fn case_04_a_quoted_path_keeps_its_spaces() {
        let pieces = parse(r#""\\Share\e\I m a g e.png""#);
        assert_eq!(pieces.len(), 3);
        assert_eq!(pieces[0], Piece::Text("\""));
        assert!(matches!(&pieces[1], Piece::Link { text, kind: Kind::Share, .. } if *text == r"\\Share\e\I m a g e.png"));
        assert_eq!(pieces[2], Piece::Text("\""));
    }

    #[test]
    fn case_05_unicode_paths() {
        assert_one_link(r"\\Share\e\Ünıcöde.png");
    }

    #[test]
    fn case_06_to_08_undecided_ones_stay_plain() {
        assert_plain("smb://for linux.");
        assert_plain("%WINDIR%");
        assert_plain(r"%USERPROFILE%\Folder\%USERNAME%_log.txt");
    }

    #[test]
    fn case_09_to_14_shares_and_folders() {
        for case in [r"\\Share\e\", "//Share/e/", r"\\Share\e", "//Share/e", r"\\192.168.0.10\e", "//192.168.0.10/e"] {
            assert_one_link(case);
        }
    }

    #[test]
    fn case_15_to_17_web_addresses() {
        assert_one_link("https://github.com");
        assert_one_link("https://google.com/search?q=qt+6");
        let pieces = parse("(https://google.com)");
        assert_eq!(pieces.len(), 3);
        assert_eq!(pieces[0], Piece::Text("("));
        assert!(matches!(&pieces[1], Piece::Link { text, .. } if *text == "https://google.com"));
        assert_eq!(pieces[2], Piece::Text(")"));
    }

    #[test]
    fn case_18_www_gets_a_scheme_to_open() {
        let pieces = parse("www.github.com");
        assert_eq!(pieces, vec![Piece::Link { text: "www.github.com", target: "https://www.github.com".into(), kind: Kind::Web }]);
    }

    #[test]
    fn case_19_to_22_and_24_bare_names_and_addresses_stay_plain() {
        for case in ["github.com", "v3.beta.github.com", "192.168.0.10", "192.168.0.10:1111", "ftp.debian.org"] {
            assert_plain(case);
        }
    }

    #[test]
    fn case_23_an_ip_with_a_scheme_and_port() {
        assert_one_link("http://192.168.0.20:1111/");
    }

    #[test]
    fn case_25_file_urls_are_not_handled_here() {
        assert_plain("file:///E:/Image.png");
    }

    // More than one link, and the failsafe.

    #[test]
    fn several_links_in_one_message_and_one_line() {
        assert_eq!(links("https://a.com https://b.com"), vec!["https://a.com", "https://b.com"]);
        assert_eq!(links("see https://a.com and //Share/e/f.txt, also www.b.org."), vec!["https://a.com", "//Share/e/f.txt", "www.b.org"]);
        assert_eq!(links("https://a.com\nhttps://b.com\n\\\\Share\\e"), vec!["https://a.com", "https://b.com", r"\\Share\e"]);
        assert_eq!(links(r#""\\Share\e\a b.png" https://x.org"#), vec![r"\\Share\e\a b.png", "https://x.org"]);
    }

    #[test]
    fn the_pieces_always_add_up_to_the_message() {
        for text in [
            "plain words only",
            "https://a.com, https://b.com; (www.c.org)!",
            r#"say "\\Share\e\a b.png" or \\Share\e\c now"#,
            "emoji \u{1F600} https://a.com \u{1F44D}",
            "  leading and trailing  ",
            "",
        ] {
            let joined: String = parse(text)
                .into_iter()
                .map(|p| match p {
                    Piece::Text(t) | Piece::Link { text: t, .. } => t,
                })
                .collect();
            assert_eq!(joined, text);
        }
    }

    #[test]
    fn running_out_of_time_gives_plain_text() {
        assert_eq!(parse_within("https://a.com and //Share/e", Duration::ZERO), vec![Piece::Text("https://a.com and //Share/e")]);
    }

    #[test]
    fn a_very_long_message_is_parsed_well_within_the_time() {
        let text = "https://example.com/aaaaaaaa ".repeat(20_000);
        let started = Instant::now();
        assert_eq!(links(&text).len(), 20_000, "not cut short by the time limit");
        assert!(started.elapsed() < BUDGET);
    }

    #[test]
    fn a_program_on_a_share_opens_its_folder_and_nothing_else_changes() {
        assert_eq!(open_target(r"\\Share\e\setup.exe"), r"\\Share\e");
        assert_eq!(open_target("//Share/e/run.BAT"), "//Share/e");
        assert_eq!(open_target(r"\\Share\e\Image.png"), r"\\Share\e\Image.png");
        assert_eq!(open_target("https://a.com/x.exe"), "https://a.com/x.exe");
        assert_eq!(open("not a link").unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn programs_are_recognised_by_their_extension() {
        for name in ["a.exe", "A.EXE", "x.ps1", "run.sh", "tool.AppImage", "a.b.bat", "evil.exe.", "evil.exe . ", "x.jar", "k.desktop", "m.py"] {
            assert!(is_program(name), "{name}");
        }
        for name in ["photo.png", "notes.txt", "exe", "archive.tar.gz", "", ".", "readme", "a.exe.txt"] {
            assert!(!is_program(name), "{name}");
        }
    }
}
