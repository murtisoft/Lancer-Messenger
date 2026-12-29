//! Translations for text that Rust builds (toasts, status text, tray menu). Text in `.slint` files uses `@tr`.
//! `tr("English text")` returns the translation, or the English text when there is none. Placeholders are
//! written `{}` and filled in order by `tr_args`; a sentence is always one whole string, never glued from pieces.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{LazyLock, OnceLock, RwLock},
};

// `BUNDLED`: code and `.po` text of every language in `resources/languages` (written by `build.rs`).
include!(concat!(env!("OUT_DIR"), "/languages.rs"));

type Catalog = LazyLock<RwLock<HashMap<String, String>>>;

/// Strings Rust builds.
static CATALOG: Catalog = LazyLock::new(Default::default);
/// `.slint` strings of the language in use, looked up by `msgid` alone (see `slint_text`).
static SLINT_CATALOG: Catalog = LazyLock::new(Default::default);

fn lookup(catalog: &Catalog, msg: &str) -> Option<String> {
    catalog.read().ok()?.get(msg).cloned()
}

/// A `.slint` string: the `.po` file's translation of `msgid`, else `fallback` (what `@tr` gave).
pub fn slint_text(msgid: &str, fallback: &str) -> String {
    lookup(&SLINT_CATALOG, msgid).unwrap_or_else(|| fallback.to_string())
}

/// `slint_text` for a string with one `{}` (or `{0}`): `arg` fills the translation; `fallback`, from
/// `@tr`, is already filled.
pub fn slint_text_arg(msgid: &str, fallback: &str, arg: &str) -> String {
    match lookup(&SLINT_CATALOG, msgid) {
        Some(text) if text.contains("{0}") => text.replace("{0}", arg),
        Some(text) => text.replacen("{}", arg, 1),
        None => fallback.to_string(),
    }
}

/// Replace the translations (English text -> translated text). An empty map means English.
pub fn set_catalog(entries: HashMap<String, String>) {
    if let Ok(mut c) = CATALOG.write() {
        *c = entries;
    }
}

/// The translation of `msg`, or `msg` itself when there is none.
pub fn tr(msg: &str) -> String {
    lookup(&CATALOG, msg).unwrap_or_else(|| msg.to_string())
}

/// Like `tr`, then each `{}` is replaced by the next of `args`, and `{0}`, `{1}`, ... by that argument, so a
/// translation can reorder them. A placeholder without an argument stays as it is.
pub fn tr_args(msg: &str, args: &[&str]) -> String {
    fill(&tr(msg), args)
}

fn fill(text: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut next = 0;
    let mut rest = text;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let found = rest.find('}').and_then(|end| {
            let index = match &rest[1..end] {
                "" => {
                    next += 1;
                    Some(next - 1)
                }
                n => n.parse::<usize>().ok(),
            };
            index.and_then(|n| args.get(n)).map(|arg| (*arg, end))
        });
        match found {
            Some((arg, end)) => {
                out.push_str(arg);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A language: its code and the text of its `.po` file.
type Language = (&'static str, &'static str);

static USER_DIR: OnceLock<PathBuf> = OnceLock::new();

/// The data folder, whose `languages/` is read too. Call it before the first use of a language.
pub fn set_user_dir(dir: &Path) {
    let _ = USER_DIR.set(dir.to_path_buf());
}

/// The bundled languages plus the external `.po` files, read once per run.
fn languages() -> &'static [Language] {
    static ALL: OnceLock<Vec<Language>> = OnceLock::new();
    ALL.get_or_init(|| merge(BUNDLED, external()))
}

/// Code and text of every `<code>.po` in `languages/` beside the exe, then in the data folder (which wins).
fn external() -> Vec<(String, String)> {
    let exe = std::env::current_exe().ok();
    let beside = exe.as_deref().and_then(Path::parent);
    beside.into_iter().chain(USER_DIR.get().map(PathBuf::as_path)).flat_map(|d| read_folder(&d.join("languages"))).collect()
}

/// The `.po` files of one folder (none when it does not exist); what cannot be read is logged.
fn read_folder(dir: &Path) -> Vec<(String, String)> {
    let warn = |e: std::io::Error| lancer_core::debuglog::warn(format!("cannot read a language file: {e}"));
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                warn(e);
            }
            return Vec::new();
        }
    };
    entries
        .flatten()
        .filter_map(|e| {
            let po = e.path();
            if po.extension()? != "po" {
                return None;
            }
            let code = po.file_stem()?.to_str()?.to_string();
            let text = std::fs::read_to_string(&po).map_err(warn).ok()?;
            Some((code, text.trim_start_matches('\u{feff}').to_string()))
        })
        .collect()
}

/// A-Z by code; an external file replaces the bundled one of the same code. The texts live as long as the app.
fn merge(bundled: &[Language], external: Vec<(String, String)>) -> Vec<Language> {
    let mut all: BTreeMap<&'static str, &'static str> = bundled.iter().copied().collect();
    for (code, text) in external {
        all.insert(Box::leak(code.into_boxed_str()), Box::leak(text.into_boxed_str()));
    }
    all.into_iter().collect()
}

/// Language codes that have a translation, A-Z.
pub fn available() -> Vec<&'static str> {
    languages().iter().map(|(code, _)| *code).collect()
}

/// The language's own name for the dropdown; the code itself when it is not in the short table.
pub fn language_name(code: &str) -> String {
    let name = match code.split(['-', '_', '@']).next().unwrap_or(code) {
        "en" => "English",
        "tr" => "Türkçe",
        "de" => "Deutsch",
        "fr" => "Français",
        "es" => "Español",
        "it" => "Italiano",
        "pt" => "Português",
        "nl" => "Nederlands",
        "pl" => "Polski",
        "ru" => "Русский",
        "ja" => "日本語",
        "ko" => "한국어",
        "zh" => "中文",
        "ar" => "العربية",
        _ => code,
    };
    name.to_string()
}

/// `ca_ES.UTF-8@valencia` -> `ca-es@valencia`: lower case, `-`, no codeset.
fn normal(code: &str) -> String {
    let (name, modifier) = code.split_once('@').map_or((code, None), |(n, m)| (n, Some(m)));
    let mut out = name.split('.').next().unwrap_or(name).replace('_', "-");
    if let Some(m) = modifier {
        out.push('@');
        out.push_str(m);
    }
    out.to_lowercase()
}

/// The code that fits `wanted` (already `normal`) best: exact, the base language with the same `@modifier`,
/// without the modifier, the base language, then any region of it (`pt-PT` -> `pt-BR`).
fn pick(wanted: &str, codes: &[&'static str]) -> Option<&'static str> {
    let (plain, modifier) = wanted.split_once('@').map_or((wanted, None), |(p, m)| (p, Some(m)));
    let base = plain.split('-').next().unwrap_or(plain);
    let exact = |want: &str| codes.iter().copied().find(|c| normal(c) == want);
    let region = |c: &&str| {
        let code = normal(c);
        !code.contains('@') && code.split('-').next() == Some(base)
    };
    exact(wanted)
        .or_else(|| modifier.and_then(|m| exact(&format!("{base}@{m}"))))
        .or_else(|| exact(plain))
        .or_else(|| exact(base))
        .or_else(|| codes.iter().copied().find(region))
}

/// The available language for a saved setting: `""` = the system's language, otherwise a code. `None` = English
/// (no language matches, see `pick`).
pub fn resolve(setting: &str) -> Option<&'static str> {
    let wanted = if setting.is_empty() { normal(&sys_locale::get_locale().unwrap_or_default()) } else { normal(setting) };
    if wanted.is_empty() {
        return None;
    }
    pick(&wanted, &available())
}

/// Switch to the language of a saved setting. The `.slint` strings only know bundled languages: without one
/// they go to `en` (when that is bundled); a failure only leaves the strings as they are.
pub fn apply(setting: &str) {
    let resolved = resolve(setting);
    let code = resolved.unwrap_or("en");
    if let Err(e) = slint::select_bundled_translation(code) {
        tracing::debug!("no bundled translation for {code}: {e}");
        // an external-only language: do not leave the previous language on screen
        let _ = slint::select_bundled_translation("en");
    }
    let found = languages().iter().copied().find(|(c, _)| Some(*c) == resolved);
    set_catalog(found.map(|(_, po)| parse_po(po, false)).unwrap_or_default());
    // bundled languages too: Slint looks `@tr` up with a context (the component name), our `.po` files have none
    if let Ok(mut c) = SLINT_CATALOG.write() {
        *c = found.map(|(_, po)| parse_po(po, true)).unwrap_or_default();
    }
}

#[derive(Default)]
struct Entry {
    id: String,
    text: String,
    /// Fuzzy, plural or with a context: the strings Rust asks for have none of these.
    skip: bool,
    /// Has a `msgctxt`.
    context: bool,
    /// 0 outside an entry, 1 reading `msgid`, 2 reading `msgstr`, 3 reading something that is skipped.
    field: u8,
}

impl Entry {
    fn finish(&mut self, out: &mut HashMap<String, String>) {
        let e = std::mem::take(self);
        if !e.skip && !e.id.is_empty() && !e.text.is_empty() {
            // lookups go by `msgid` alone: the entry without a context wins, else the first one
            if e.context {
                out.entry(e.id).or_insert(e.text);
            } else {
                out.insert(e.id, e.text);
            }
        }
    }
}

/// The text between the quotes of a `.po` line, with `\n`, `\t`, `\"` and `\\` resolved.
fn unquote(s: &str) -> String {
    let inner = s.trim().strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or("");
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Read a `.po` file into English text -> translation. Empty translations, the header, fuzzy entries, plurals and
/// entries with a context (those belong to the `.slint` strings) are left out; `with_context` keeps the latter,
/// by `msgid` alone (an entry without a context wins over them).
fn parse_po(text: &str, with_context: bool) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut cur = Entry::default();
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            cur.finish(&mut out);
        } else if line.starts_with('#') {
            if cur.field == 2 {
                cur.finish(&mut out);
            }
            if line.starts_with("#,") && line.contains("fuzzy") {
                cur.skip = true;
            }
        } else if line.starts_with("msgid_plural") {
            cur.skip = true;
            cur.field = 3;
        } else if let Some(rest) = line.strip_prefix("msgid") {
            if cur.field == 2 {
                cur.finish(&mut out);
            }
            cur.field = 1;
            cur.id = unquote(rest);
        } else if line.starts_with("msgctxt") {
            if cur.field == 2 {
                cur.finish(&mut out);
            }
            cur.skip |= !with_context;
            cur.context = true;
            cur.field = 3;
        } else if line.starts_with("msgstr[") {
            cur.skip = true;
            cur.field = 3;
        } else if let Some(rest) = line.strip_prefix("msgstr") {
            cur.field = 2;
            cur.text = unquote(rest);
        } else if line.starts_with('"') {
            match cur.field {
                1 => cur.id.push_str(&unquote(line)),
                2 => cur.text.push_str(&unquote(line)),
                _ => {}
            }
        }
    }
    cur.finish(&mut out);
    out
}
