//! User settings (data\settings.json) and the "don't show again" list (data\excluded.json).
use crate::safety::norm;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Languages with full translations. Future ones are listed in the README.
pub const LANGS: &[(&str, &str)] = &[("ko", "한국어"), ("en", "English")];

#[derive(Serialize, Deserialize, Clone)]
pub struct Settings {
    /// "ko" or "en"; empty = follow the Windows UI language.
    #[serde(default)]
    pub lang: String,
    /// Ask once at startup to restart as administrator.
    #[serde(default = "yes")]
    pub ask_admin: bool,
    #[serde(default = "haiku")]
    pub model: String,
    /// Last sort of each list: "stage0".."stage3", "info".
    #[serde(default)]
    pub sort: HashMap<String, Sort>,
    /// "" = follow Windows, "light" or "dark".
    #[serde(default)]
    pub theme: String,
}

/// What a list is sorted by.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum SortKey {
    Name,
    Size,
    Verdict,
    Kind,
    Date,
}

impl SortKey {
    /// Direction of the first click: size and date largest/newest first, the others A-Z
    /// (verdict: delete, hold, keep, info).
    pub fn first_desc(self) -> bool {
        matches!(self, SortKey::Size | SortKey::Date)
    }
}

/// Two states only (descending / ascending); the default is size, largest first.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sort {
    pub key: SortKey,
    pub desc: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Sort { key: SortKey::Size, desc: true }
    }
}

impl Sort {
    /// A click on `key`: the active key flips direction, another key starts in its own direction.
    pub fn click(&mut self, key: SortKey) {
        if self.key == key {
            self.desc = !self.desc;
        } else {
            *self = Sort { key, desc: key.first_desc() };
        }
    }
}

/// What a count counts (see [`count`]).
#[derive(Clone, Copy)]
pub enum Noun {
    Item,
    File,
    Day,
    Path,
}

/// A number with its noun in the UI language: "1 file" / "1,234 files" (en), "1,234개" (ko).
/// English strings put a count placeholder where a plural noun would follow; the
/// `english_counts_have_plurals` test checks that no "%{n} files" is left.
pub fn count(n: u64, noun: Noun) -> String {
    let n = crate::util::fmt_count(n);
    let one = n == "1";
    match (noun, one) {
        (Noun::Item, true) => tr!("count.item_one", n = n),
        (Noun::Item, false) => tr!("count.item", n = n),
        (Noun::File, true) => tr!("count.file_one", n = n),
        (Noun::File, false) => tr!("count.file", n = n),
        (Noun::Day, true) => tr!("count.day_one", n = n),
        (Noun::Day, false) => tr!("count.day", n = n),
        (Noun::Path, true) => tr!("count.path_one", n = n),
        (Noun::Path, false) => tr!("count.path", n = n),
    }
}

fn yes() -> bool {
    true
}
fn haiku() -> String {
    "haiku".into()
}

impl Default for Settings {
    fn default() -> Self {
        Settings { lang: String::new(), ask_admin: true, model: haiku(), sort: HashMap::new(), theme: String::new() }
    }
}

fn dir() -> PathBuf {
    crate::util::data_dir().join("data")
}

fn write_json<T: Serialize>(name: &str, v: &T) {
    let _ = std::fs::create_dir_all(dir());
    if let Ok(s) = serde_json::to_string_pretty(v) {
        let _ = std::fs::write(dir().join(name), s);
    }
}

impl Settings {
    pub fn load() -> Settings {
        std::fs::read_to_string(dir().join("settings.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        write_json("settings.json", self);
    }
    pub fn sort_for(&self, list: &str) -> Sort {
        self.sort.get(list).copied().unwrap_or_default()
    }

    /// The language actually used: the saved choice, else the Windows UI language.
    pub fn effective_lang(&self) -> &'static str {
        match self.lang.as_str() {
            "ko" => "ko",
            "en" => "en",
            _ => windows_ui_lang(),
        }
    }
}

/// Korean if the Windows display language is Korean, English otherwise.
pub fn windows_ui_lang() -> &'static str {
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    if id & 0x3ff == 0x12 {
        "ko"
    } else {
        "en"
    }
}

pub fn apply_lang(lang: &str) {
    rust_i18n::set_locale(lang);
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Excluded {
    pub path: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub at: String,
}

/// Items J never wants to see again (matched by the item's key path, case-insensitive).
#[derive(Default)]
pub struct ExcludeList {
    pub items: Vec<Excluded>,
}

impl ExcludeList {
    pub fn load() -> ExcludeList {
        let items = std::fs::read_to_string(dir().join("excluded.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        ExcludeList { items }
    }
    fn save(&self) {
        write_json("excluded.json", &self.items);
    }
    pub fn keys(&self) -> HashSet<String> {
        self.items.iter().map(|e| norm(&e.path)).collect()
    }
    pub fn add(&mut self, path: &str, title: &str) {
        if self.items.iter().any(|e| norm(&e.path) == norm(path)) {
            return;
        }
        let at = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        self.items.push(Excluded { path: path.to_string(), title: title.to_string(), at });
        self.save();
    }
    pub fn remove(&mut self, path: &str) {
        self.items.retain(|e| norm(&e.path) != norm(path));
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::{count, Noun};
    use std::collections::{BTreeMap, BTreeSet};

    const SOURCES: &[&str] = &[
        include_str!("app.rs"),
        include_str!("stages.rs"),
        include_str!("delete.rs"),
        include_str!("bcu.rs"),
        include_str!("winclean.rs"),
        include_str!("ai.rs"),
        include_str!("main.rs"),
        include_str!("settings.rs"),
        include_str!("scan.rs"),
        include_str!("cli.rs"),
    ];

    fn yml() -> BTreeMap<String, BTreeMap<String, String>> {
        let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut key = String::new();
        for line in include_str!("../locales/app.yml").lines() {
            if line.starts_with('#') || line.starts_with('_') || line.trim().is_empty() {
                continue;
            }
            if !line.starts_with(' ') {
                key = line.trim_end_matches(':').to_string();
            } else if let Some((lang, text)) = line.trim().split_once(": ") {
                out.entry(key.clone()).or_default().insert(lang.to_string(), text.to_string());
            }
        }
        out
    }

    fn placeholders(s: &str) -> BTreeSet<String> {
        s.split("%{").skip(1).filter_map(|p| p.split_once('}').map(|(k, _)| k.to_string())).collect()
    }

    #[test]
    fn every_key_translated() {
        let y = yml();
        let mut used = BTreeSet::new();
        for src in SOURCES {
            for (i, _) in src.match_indices("tr!(") {
                // `tr!(` itself, not the end of e.g. `include_str!(`
                if src[..i].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let p = src[i + 4..].trim_start();
                if let Some(rest) = p.strip_prefix('"') {
                    if let Some(end) = rest.find('"') {
                        let k = &rest[..end];
                        if k.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.') {
                            used.insert(k.to_string());
                        }
                    }
                }
            }
        }
        assert!(used.len() > 200, "only {} keys found", used.len());
        for k in &used {
            let e = y.get(k).unwrap_or_else(|| panic!("missing key {k}"));
            let (en, ko) = (e.get("en").unwrap_or_else(|| panic!("{k}: no en")), e.get("ko").unwrap_or_else(|| panic!("{k}: no ko")));
            assert_eq!(placeholders(en), placeholders(ko), "{k}: placeholders differ");
        }
        for k in y.keys() {
            assert!(used.contains(k), "unused key {k}");
        }
    }

    /// English: a count placeholder must not be followed by a plural noun ("%{n} files"
    /// reads "1 files"). Use `count()` for the number, or a label ("files: %{n}").
    #[test]
    fn english_counts_have_plurals() {
        const VERBS: [&str; 4] = ["is", "was", "has", "needs"];
        let mut bad = Vec::new();
        for (k, e) in yml() {
            let Some(en) = e.get("en") else { continue };
            if k.starts_with("count.") {
                continue; // the plural forms themselves
            }
            for part in en.split("%{").skip(1) {
                let Some((_, after)) = part.split_once('}') else { continue };
                // the bare word right after the number ("files", "more paths"); labels like "(files:" are fine
                let mut words = after.split_whitespace().map(|w| w.trim_end_matches(['.', ',', ';', ')']));
                let mut w = words.next().unwrap_or("");
                if w == "more" {
                    w = words.next().unwrap_or("");
                }
                if !w.chars().all(|c| c.is_ascii_alphabetic()) {
                    continue;
                }
                if after.starts_with(' ') && w.len() >= 3 && w.ends_with('s') && !VERBS.contains(&w) {
                    bad.push(format!("{k}: …{w}"));
                }
            }
        }
        assert!(bad.is_empty(), "count followed by a plural noun: {bad:?}");
    }

    #[test]
    fn switching_language() {
        rust_i18n::set_locale("ko");
        assert_eq!(tr!("verdict.hold"), "보류");
        assert_eq!(tr!("why.build_old", days = count(40, Noun::Day)), "다시 빌드할 수 있습니다. 마지막 빌드는 40일 전입니다.");
        assert_eq!(count(1234, Noun::File), "1,234개");
        rust_i18n::set_locale("en");
        assert_eq!(tr!("verdict.hold"), "hold");
        assert!(tr!("why.conflict_ai_delete", ai = "cache").contains("(cache)"));
        assert_eq!(tr!("why.build_old", days = count(1, Noun::Day)), "Rebuildable; last built 1 day ago.");
        assert_eq!(count(2, Noun::Path), "2 paths");
        assert_eq!(count(1, Noun::Item), "1 item");
    }
}
