//! Data behind the credits page.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{assets, platform, CreditItem, CreditsData, MainWindow};

fn item(person: Person) -> CreditItem {
    CreditItem {
        title: person.name.into(),
        text: person.text.replace('\n', " ").into(),
        picture: person.picture.and_then(|b| assets::decode(&b)).unwrap_or_default(),
    }
}

fn model(items: impl Iterator<Item = CreditItem>) -> ModelRc<CreditItem> {
    ModelRc::new(VecModel::from(items.collect::<Vec<_>>()))
}

pub(crate) fn fill(ui: &MainWindow, data_dir: &Path) {
    let data = ui.global::<CreditsData>();
    data.set_authors(model(authors().into_iter().map(item)));
    data.set_translators(model(translators().into_iter().map(item)));
    // Android may only hand other apps a few folders (`file_paths.xml`): `downloads` is one
    let folder = if cfg!(target_os = "android") {
        data_dir.join("downloads")
    } else {
        data_dir.to_path_buf()
    };
    data.on_open_licenses(move || {
        if let Err(e) = open_licenses(&folder) {
            lancer_core::debuglog::error(format!("cannot open the licenses page: {e}"));
        }
    });
}

/// Written anew on every click, so it always matches the running version.
fn open_licenses(folder: &Path) -> io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let path: PathBuf = folder.join("licenses.html");
    std::fs::write(&path, licenses_page())?;
    // not `file_open::open`: it treats .html as a program and only shows the folder
    platform::open_path(&path)
}

// `FILES`: every license file in `resources/credits/`, collected by `build.rs`
include!(concat!(env!("OUT_DIR"), "/credits_files.rs"));

pub(crate) struct CrateCredit {
    pub name: String,
    pub version: String,
    /// Every license text that lists this crate.
    pub licenses: Vec<String>,
}

/// One row per crate or library: Lancer first, then by name and version.
pub(crate) fn crates() -> Vec<CrateCredit> {
    // every block starts with its own `===` line, so the files can simply be joined
    let mut rows = parse(&FILES.join("\n"));
    rows.sort_by_cached_key(|r| (r.name != "Lancer", r.name.to_lowercase(), r.version.clone()));
    rows
}

const PAGE_HEAD: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Lancer licenses</title>
<style>
:root { color-scheme: light dark }
body { max-width: 50rem; margin: auto; padding: 1rem; font: 16px/1.5 system-ui, sans-serif }
summary { cursor: pointer; padding: .25rem 0 }
pre { white-space: pre-wrap; overflow-wrap: anywhere; font-size: .85rem }
</style>
</head>
<body>
"#;

/// The licenses as one HTML page: Lancer's own in full first, then one folded entry per library.
pub(crate) fn licenses_page() -> String {
    page(&crates())
}

fn page(rows: &[CrateCredit]) -> String {
    let mut html = String::from(PAGE_HEAD);
    let (own, others): (Vec<_>, Vec<_>) = rows.iter().partition(|r| r.name == "Lancer");
    html.push_str("<h1>Lancer</h1>\n");
    for text in own.iter().flat_map(|r| &r.licenses) {
        html.push_str(&format!("<pre>{}</pre>\n", escape(text)));
    }
    html.push_str("<h2>Third-party licenses</h2>\n");
    for row in others {
        let title = format!("{} {}", row.name, row.version);
        html.push_str(&format!("<details><summary>{}</summary>\n", escape(title.trim_end())));
        for text in &row.licenses {
            html.push_str(&format!("<pre>{}</pre>\n", escape(text)));
        }
        html.push_str("</details>\n");
    }
    html.push_str("</body>\n</html>\n");
    html
}

/// For element content only (not attributes).
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A block is `=== License`, `name version` lines (version optional), a blank line, then the text.
fn parse(source: &str) -> Vec<CrateCredit> {
    let source = format!("\n{}", source.replace('\u{feff}', "").replace("\r\n", "\n"));
    let mut found: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
    for block in source.split("\n=== ").skip(1) {
        let Some((_title, rest)) = block.split_once('\n') else {
            continue;
        };
        let Some((names, text)) = rest.split_once("\n\n") else {
            continue;
        };
        let text = text.trim_matches('\n').trim_end();
        for (name, version) in names
            .lines()
            .map(|l| l.split_once(' ').unwrap_or((l, ""))) {
            let texts = found.entry((name, version)).or_default();
            if !texts.iter().any(|t| t == text) {
                texts.push(text.to_owned());
            }
        }
    }
    found
        .into_iter()
        .map(|((name, version), licenses)| CrateCredit {
            name: name.to_owned(),
            version: version.to_owned(),
            licenses,
        })
        .collect()
}

const AUTHORS: &str = include_str!("../../resources/credits/_authors.md");
const TRANSLATORS: &str = include_str!("../../resources/credits/_translators.md");

pub(crate) struct Person {
    pub name: String,
    pub text: String,
    /// The picture's file bytes (webp), if it has one.
    pub picture: Option<Vec<u8>>,
}

pub(crate) fn authors() -> Vec<Person> {
    people(AUTHORS)
}

pub(crate) fn translators() -> Vec<Person> {
    people(TRANSLATORS)
}

/// Each `## Name` starts an entry. `![..][label]` names its picture, given anywhere in the file
/// as `[label]: data:image/webp;base64,..`. `<!-- -->` comments are skipped.
fn people(source: &str) -> Vec<Person> {
    let source = without_comments(source);
    let pictures: BTreeMap<&str, &str> = source
        .lines()
        .filter_map(|l| {
            let (label, uri) = l.trim().strip_prefix('[')?.split_once("]:")?;
            Some((label, uri.trim().split_once(";base64,")?.1))
        })
        .collect();
    let mut found: Vec<Person> = Vec::new();
    for line in source.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("## ") {
            found.push(Person {
                name: name.trim().to_owned(),
                text: String::new(),
                picture: None,
            });
            continue;
        }
        let Some(person) = found.last_mut() else {
            continue;
        };
        if line.starts_with("![") {
            person.picture = line
                .split_once("][")
                .and_then(|(_, rest)| rest.strip_suffix(']'))
                .and_then(|label| pictures.get(label))
                .and_then(|data| base64(data));
        } else if !line.is_empty() && !(line.starts_with('[') && line.contains("]:")) {
            if !person.text.is_empty() {
                person.text.push('\n');
            }
            person.text.push_str(line);
        }
    }
    found
}

fn without_comments(source: &str) -> String {
    let mut out = String::new();
    let mut rest = source;
    while let Some((before, after)) = rest.split_once("<!--") {
        out.push_str(before);
        rest = after.split_once("-->").map_or("", |(_, tail)| tail);
    }
    out.push_str(rest);
    out
}

/// Standard base64; `None` on any other character.
fn base64(data: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    let (mut bits, mut count) = (0u32, 0);
    for c in data.bytes().take_while(|&c| c != b'=') {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}
