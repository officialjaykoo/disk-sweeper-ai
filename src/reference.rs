//! Editable known-locations list (seeded from BleachBit CleanerML + czkawka + hand entries).
//! Lives at C:\disk-sweeper\data\reference.json. Entries with source "user" are J's own
//! decisions (delete / keep) and win over everything else.
use crate::safety::expand_env;
use crate::tree::{Tree, ROOT};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const SEED: &str = include_str!("../reference/seed.json");

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Entry {
    pub pattern: String,
    #[serde(default)]
    pub owner: String,
    /// cache | temp | logs | crash (deletable), tool | data | settings | cache-root (parts only),
    /// model (info only), secrets (never), user decisions: "decided".
    pub kind: String,
    #[serde(default)]
    pub safe: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detect: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default)]
    pub source: String,
    /// User decision: "delete" or "keep".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

impl Entry {
    pub fn is_user(&self) -> bool {
        self.source == "user"
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct RefDoc {
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub temp_extensions: Vec<String>,
    #[serde(default)]
    pub excluded_globs: Vec<String>,
    pub entries: Vec<Entry>,
}

pub struct Reference {
    pub doc: RefDoc,
    compiled: Vec<Vec<String>>,
    path: PathBuf,
}

/// Case-insensitive glob with `*` and `?` on one path component.
pub fn glob(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni, mut star, mut mark) = (0usize, 0usize, None::<usize>, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn compile(pattern: &str) -> Vec<String> {
    crate::safety::norm(&expand_env(pattern)).split('\\').map(|s| s.to_string()).collect()
}

/// Replace the user's own folders with %VARS% so the list stays readable and portable.
pub fn generalize(path: &str) -> String {
    let mut best: Option<(usize, &str)> = None;
    let lower = path.to_lowercase();
    for var in ["LOCALAPPDATA", "APPDATA", "USERPROFILE"] {
        let v = crate::util::env_dir(var).to_lowercase();
        if !v.is_empty() && crate::safety::under(&lower, &v) && best.is_none_or(|(l, _)| v.len() > l) {
            best = Some((v.len(), var));
        }
    }
    match best {
        Some((l, var)) => format!("%{var}%{}", &path[l..]),
        None => path.to_string(),
    }
}

impl Reference {
    pub fn load() -> Reference {
        let path = crate::util::data_dir().join("data").join("reference.json");
        let seed: RefDoc = serde_json::from_str(SEED).expect("embedded seed.json is valid");
        let mut doc = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<RefDoc>(&s).ok())
            .unwrap_or_else(|| seed.clone());
        // New seed entries flow in; the user's edits and decisions are kept.
        let known: std::collections::HashSet<String> = doc.entries.iter().map(|e| e.pattern.to_lowercase()).collect();
        for e in &seed.entries {
            if !known.contains(&e.pattern.to_lowercase()) {
                doc.entries.push(e.clone());
            }
        }
        if doc.temp_extensions.is_empty() {
            doc.temp_extensions = seed.temp_extensions.clone();
        }
        let mut r = Reference { doc, compiled: Vec::new(), path };
        r.recompile();
        r.save();
        r
    }

    #[cfg(test)]
    pub fn from_seed_for_tests() -> Reference {
        let doc: RefDoc = serde_json::from_str(SEED).unwrap();
        let path = std::env::temp_dir().join(format!("ds-ref-test-{}.json", std::process::id()));
        let mut r = Reference { doc, compiled: Vec::new(), path };
        r.recompile();
        r
    }

    fn recompile(&mut self) {
        self.compiled = self.doc.entries.iter().map(|e| compile(&e.pattern)).collect();
    }

    pub fn save(&self) {
        if let Some(d) = self.path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(s) = serde_json::to_string_pretty(&self.doc) {
            let _ = std::fs::write(&self.path, s);
        }
    }

    pub fn file_path(&self) -> &PathBuf {
        &self.path
    }

    fn matches(&self, i: usize, path: &str) -> bool {
        let comps: Vec<&str> = path.split('\\').collect();
        let pat = &self.compiled[i];
        pat.len() == comps.len() && pat.iter().zip(&comps).all(|(p, c)| glob(p, c))
    }

    /// Best entry for exactly this path: a user decision first, then the most specific pattern.
    pub fn lookup(&self, path: &str) -> Option<&Entry> {
        let p = crate::safety::norm(path);
        let mut best: Option<(i32, usize)> = None;
        for i in 0..self.compiled.len() {
            if self.matches(i, &p) {
                let e = &self.doc.entries[i];
                let wild = self.compiled[i].iter().filter(|c| c.contains('*') || c.contains('?')).count() as i32;
                let score = if e.is_user() { 1000 } else { 100 - wild };
                if best.is_none_or(|(s, _)| score > s) {
                    best = Some((score, i));
                }
            }
        }
        best.map(|(_, i)| &self.doc.entries[i])
    }

    /// J's own decision for this path, if any.
    pub fn user_decision(&self, path: &str) -> Option<crate::ai::Verdict> {
        let e = self.lookup(path)?;
        match (e.is_user(), e.decided.as_deref()) {
            (true, Some("delete")) => Some(crate::ai::Verdict::Delete),
            (true, Some("keep")) => Some(crate::ai::Verdict::Keep),
            _ => None,
        }
    }

    /// Record J's decision (delete after a confirmed delete, keep after an untick).
    pub fn record(&mut self, path: &str, decision: &str, owner: &str) {
        let pattern = generalize(path);
        let key = pattern.to_lowercase();
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        if let Some(e) = self.doc.entries.iter_mut().find(|e| e.is_user() && e.pattern.to_lowercase() == key) {
            e.decided = Some(decision.to_string());
            e.at = Some(now);
        } else {
            self.doc.entries.insert(
                0,
                Entry {
                    pattern,
                    owner: owner.to_string(),
                    kind: "decided".into(),
                    safe: decision == "delete",
                    source: "user".into(),
                    decided: Some(decision.to_string()),
                    at: Some(now),
                    ..Default::default()
                },
            );
        }
        self.recompile();
        self.save();
    }

    /// Drop J's recorded decision for this path.
    pub fn forget(&mut self, path: &str) {
        let key = generalize(path).to_lowercase();
        self.doc.entries.retain(|e| !(e.is_user() && e.pattern.to_lowercase() == key));
        self.recompile();
        self.save();
    }

    /// All tree nodes matched by entries whose pattern starts under `prefix` (lowercase path).
    pub fn resolve(&self, tree: &Tree, prefix: Option<&str>, kinds: &[&str]) -> Vec<(usize, u32)> {
        let mut out = Vec::new();
        for (i, comps) in self.compiled.iter().enumerate() {
            let e = &self.doc.entries[i];
            if !kinds.is_empty() && !kinds.contains(&e.kind.as_str()) {
                continue;
            }
            if comps.first().map(|c| c.as_str()) != Some("c:") {
                continue;
            }
            if let Some(pre) = prefix {
                let joined = comps.join("\\");
                if !crate::safety::under(&joined, pre) && !joined.starts_with(&format!("{pre}\\")) {
                    continue;
                }
            }
            let mut frontier = vec![ROOT];
            for c in &comps[1..] {
                let wild = c.contains('*') || c.contains('?');
                let mut next = Vec::new();
                for &n in &frontier {
                    if wild {
                        next.extend(tree.children(n).iter().copied().filter(|&k| glob(c, tree.name(k))));
                    } else if let Some(k) = tree.child_named(n, c) {
                        next.push(k);
                    }
                }
                frontier = next;
                if frontier.is_empty() {
                    break;
                }
            }
            out.extend(frontier.into_iter().map(|n| (i, n)));
        }
        out
    }

    pub fn entry(&self, i: usize) -> &Entry {
        &self.doc.entries[i]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn globbing() {
        assert!(glob("profile *", "Profile 12"));
        assert!(glob("androidstudio*", "AndroidStudio2024.1"));
        assert!(glob("*", "anything"));
        assert!(!glob("cache", "cache2"));
        assert!(glob("cache?", "cache2"));
    }
    #[test]
    fn user_decisions_win() {
        let mut r = Reference::from_seed_for_tests();
        let local = crate::util::env_dir("LOCALAPPDATA");
        let p = format!(r"{local}\npm-cache");
        assert_eq!(r.lookup(&p).unwrap().kind, "cache");
        assert_eq!(r.user_decision(&p), None);
        r.record(&p, "keep", "npm");
        assert_eq!(r.user_decision(&p), Some(crate::ai::Verdict::Keep));
        assert!(r.doc.entries[0].pattern.starts_with("%LOCALAPPDATA%"));
        r.record(&p, "delete", "npm");
        assert_eq!(r.user_decision(&p), Some(crate::ai::Verdict::Delete));
        assert_eq!(r.doc.entries.iter().filter(|e| e.is_user()).count(), 1);
        r.forget(&p);
        assert_eq!(r.user_decision(&p), None);
        assert_eq!(r.lookup(&p).unwrap().kind, "cache");
        let _ = std::fs::remove_file(r.file_path());
    }

    #[test]
    fn seed_lookup() {
        let r = Reference::from_seed_for_tests();
        let local = crate::util::env_dir("LOCALAPPDATA");
        let e = r.lookup(&format!(r"{local}\Google\Chrome\User Data\Profile 3\GPUCache")).unwrap();
        assert_eq!(e.kind, "cache");
        let home = crate::util::env_dir("USERPROFILE");
        assert_eq!(r.lookup(&format!(r"{home}\.ssh")).unwrap().kind, "secrets");
        assert_eq!(r.lookup(&format!(r"{home}\.cache\huggingface")).unwrap().kind, "model");
        // Nothing in the seed touches cookies, history or passwords.
        for e in &r.doc.entries {
            let p = e.pattern.to_lowercase();
            assert!(!p.contains("cookies") && !p.contains("history") && !p.contains("login data"), "{p}");
        }
    }
}
