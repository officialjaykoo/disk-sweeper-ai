//! Leftover scoring ported from Bulk Crap Uninstaller's junk finder (Apache-2.0,
//! github.com/Klocman/Bulk-Crap-Uninstaller: UninstallTools/Junk/Confidence/*,
//! ProgramFilesOrphans.cs). Re-implemented in Rust; the point values and thresholds are BCU's.
use crate::env::{norm_name, EnvInfo};

// --- BCU ConfidenceRecords (points) ---
pub const COMPANY_NAME_MATCH: i32 = 4;
pub const EXPLICIT_CONNECTION: i32 = 4;
pub const ITEM_NAME_EQUALS_COMPANY_NAME: i32 = -2;
pub const PRODUCT_NAME_DODGY_MATCH: i32 = -2;
pub const PRODUCT_NAME_PERFECT_MATCH: i32 = 2;
pub const QUESTIONABLE_DIRECTORY_NAME: i32 = -3;
pub const DIRECTORY_STILL_USED: i32 = -7;
pub const IS_EMPTY_FOLDER: i32 = 4;
pub const EXECUTABLES_ARE_PRESENT: i32 = -4;
pub const FILES_ARE_PRESENT: i32 = 0;
pub const MANY_FILES_ARE_PRESENT: i32 = -2;
pub const PROGRAM_NAME_IS_STILL_USED: i32 = -4;
pub const FOLDER_HAS_NO_SUBDIRECTORIES: i32 = 2;
pub const PUBLISHER_IS_STILL_USED: i32 = -4;
/// disk-sweeper addition (not in BCU): modified within the last 14 days.
pub const RECENTLY_MODIFIED: i32 = -3;

/// BCU UninstallToolsGlobalConfig.QuestionableDirectoryNames
const QUESTIONABLE: &[&str] = &["install", "settings", "config", "configuration", "users", "data"];

/// BCU ConfidenceLevel thresholds (ConfidenceCollection.GetConfidence).
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum Level {
    Bad,
    Questionable,
    Good,
    VeryGood,
}

pub fn level(score: i32) -> Level {
    if score < 0 {
        Level::Bad
    } else if score < 2 {
        Level::Questionable
    } else if score < 5 {
        Level::Good
    } else {
        Level::VeryGood
    }
}

/// Sift4 "simplest" string distance (Siderite's algorithm, used by BCU for name matching).
pub fn sift4(s1: &str, s2: &str, max_offset: usize) -> usize {
    let a: Vec<char> = s1.chars().collect();
    let b: Vec<char> = s2.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let (l1, l2) = (a.len(), b.len());
    let (mut c1, mut c2, mut lcss, mut local) = (0usize, 0usize, 0usize, 0usize);
    while c1 < l1 && c2 < l2 {
        if a[c1] == b[c2] {
            local += 1;
        } else {
            lcss += local;
            local = 0;
            if c1 != c2 {
                c1 = c1.max(c2);
                c2 = c1;
            }
            let mut i = 0;
            while i < max_offset && (c1 + i < l1 || c2 + i < l2) {
                if c1 + i < l1 && c2 < l2 && a[c1 + i] == b[c2] {
                    c1 += i;
                    local += 1;
                    break;
                }
                if c2 + i < l2 && c1 < l1 && a[c1] == b[c2 + i] {
                    c2 += i;
                    local += 1;
                    break;
                }
                i += 1;
            }
        }
        c1 += 1;
        c2 += 1;
    }
    lcss += local;
    l1.max(l2) - lcss.min(l1.max(l2))
}

/// BCU-style trimming: drop versions, architecture tags and parenthesised parts.
pub fn trim_display_name(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for ch in s.chars() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let words: Vec<&str> = out
        .split_whitespace()
        .filter(|w| {
            let l = w.to_lowercase();
            !(l.starts_with('v') && l[1..].chars().next().is_some_and(|c| c.is_ascii_digit()))
                && !l.chars().next().is_some_and(|c| c.is_ascii_digit())
                && !matches!(l.as_str(), "x64" | "x86" | "64-bit" | "32-bit" | "(x64)" | "-" | "amd64" | "arm64")
        })
        .collect();
    words.join(" ").trim().to_string()
}

pub fn trim_publisher(s: &str) -> String {
    let mut words: Vec<&str> = s.split(|c: char| c.is_whitespace() || c == ',' || c == '.').filter(|w| !w.is_empty()).collect();
    while let Some(last) = words.last() {
        if matches!(last.to_lowercase().as_str(), "inc" | "corporation" | "corp" | "ltd" | "llc" | "gmbh" | "co" | "limited" | "s" | "a" | "ab" | "bv") {
            words.pop();
        } else {
            break;
        }
    }
    words.join(" ")
}

/// BCU MatchStringToProductName: -1 if no match, 0 perfect, higher = worse.
pub fn match_product(product: &str, publisher: &str, item: &str) -> i32 {
    let product = product.to_lowercase();
    let s = item.replace('_', " ").to_lowercase().trim().to_string();
    let lowest = product.chars().count().min(s.chars().count());
    if lowest <= 4 {
        return -1;
    }
    let r = sift4(&product, &s, 1) as i32;
    if r <= 1 {
        return r;
    }
    let publisher = publisher.to_lowercase();
    if publisher.len() > 4 && product.contains(&publisher) {
        let trimmed = product.replace(&publisher, "").trim().to_string();
        if trimmed.chars().count() <= 4 {
            return -1;
        }
        let t = sift4(&trimmed, &s, 1) as i32;
        if t <= 1 {
            return t;
        }
    }
    if s.contains(&product) || product.contains(&s) {
        return 2;
    }
    if r < lowest as i32 / 3 {
        return r;
    }
    -1
}

#[allow(dead_code)] // kept for parity with BCU's records
#[derive(Clone)]
pub struct App {
    pub name: String,
    pub publisher: String,
    pub dirs: Vec<String>,
}

/// Everything installed / in use, prepared for scoring.
pub struct Ctx {
    pub apps: Vec<App>,
    /// Exact explicit connections: normalized name -> owner label.
    pub explicit: std::collections::HashMap<String, String>,
    pub publishers: Vec<String>,
    pub names: Vec<String>,
    pub running: std::collections::HashSet<String>,
}

impl Ctx {
    pub fn new(env: &EnvInfo) -> Ctx {
        let mut explicit = std::collections::HashMap::new();
        let mut apps = Vec::new();
        for p in &env.programs {
            let name = trim_display_name(&p.name);
            let publisher = trim_publisher(&p.publisher);
            let loc = p.location.trim_end_matches('\\');
            let mut dirs = Vec::new();
            for part in loc.split('\\').rev().take(2) {
                let stem = part.trim_end_matches(".exe").trim_end_matches(".EXE");
                if !stem.is_empty() && !stem.contains(':') {
                    dirs.push(stem.to_string());
                    explicit.entry(norm_name(stem)).or_insert_with(|| format!("{} (install folder)", p.name));
                }
            }
            if !name.is_empty() {
                apps.push(App { name, publisher, dirs });
            }
        }
        for a in &env.appx {
            if let Some(tail) = a.rsplit('.').next() {
                explicit.entry(norm_name(tail)).or_insert_with(|| format!("{a} (Store app)"));
            }
            explicit.entry(norm_name(a)).or_insert_with(|| format!("{a} (Store app)"));
        }
        for t in &env.devtools {
            explicit.entry(norm_name(t.name)).or_insert_with(|| format!("{} (dev tool on PATH)", t.name));
        }
        for s in &env.startmenu {
            explicit.entry(norm_name(s)).or_insert_with(|| format!("{s} (Start menu)"));
        }
        if let Some(w) = &env.winget {
            for s in w {
                explicit.entry(norm_name(s)).or_insert_with(|| format!("{s} (winget)"));
            }
        }
        explicit.retain(|k, _| k.len() >= 3);
        let publishers = apps.iter().map(|a| a.publisher.to_lowercase()).filter(|p| p.len() > 3).collect();
        let names = apps.iter().map(|a| a.name.to_lowercase()).filter(|n| n.len() > 3).collect();
        Ctx { apps, explicit, publishers, names, running: env.processes.clone() }
    }
}

/// Facts about a folder that the scoring needs.
#[allow(dead_code)] // kept for parity with BCU's records
pub struct Facts {
    pub name: String,
    pub parent_name: String,
    pub level: i32,
    pub files: u32,
    pub immediate_files: bool,
    pub has_subdirs: bool,
    pub has_executables: bool,
    pub recently_modified: bool,
}

#[allow(dead_code)] // kept for parity with BCU's records
pub struct Eval {
    /// Installed owner, when a match reached BCU's "Good" level.
    pub owner: Option<String>,
    pub match_score: i32,
    /// Orphan (junk) confidence when no owner was found.
    pub junk_score: i32,
    pub reasons: Vec<String>,
}

pub fn evaluate(f: &Facts, ctx: &Ctx) -> Eval {
    let n = norm_name(&f.name);
    let lname = f.name.to_lowercase();
    // 1) explicit connections (install folder / exe / Store app / tool / Start menu / running process)
    if ctx.running.contains(&lname) || ctx.running.contains(&n) {
        return Eval {
            owner: Some(format!("{} (running process)", f.name)),
            match_score: EXPLICIT_CONNECTION - DIRECTORY_STILL_USED,
            junk_score: DIRECTORY_STILL_USED,
            reasons: vec!["a running process has this name (BCU DirectoryStillUsed)".into()],
        };
    }
    if let Some(owner) = ctx.explicit.get(&n) {
        return Eval { owner: Some(owner.clone()), match_score: EXPLICIT_CONNECTION, junk_score: -EXPLICIT_CONNECTION, reasons: vec!["explicit connection".into()] };
    }
    // 2) BCU GenerateConfidence against every installed program, keep the best
    let mut best: Option<(i32, &App)> = None;
    for a in &ctx.apps {
        let m = match_product(&a.name, &a.publisher, &f.name);
        if m < 0 {
            continue;
        }
        let mut s = if m < 2 { PRODUCT_NAME_PERFECT_MATCH } else { PRODUCT_NAME_DODGY_MATCH };
        s += 2 - f.level.abs() * 2;
        let publ = a.publisher.to_lowercase();
        if publ != a.name.to_lowercase() && publ.contains(&lname) {
            s += ITEM_NAME_EQUALS_COMPANY_NAME;
        }
        if f.level > 0 && !f.parent_name.is_empty() && publ.contains(&f.parent_name.replace('_', " ").to_lowercase()) {
            s += COMPANY_NAME_MATCH;
        }
        if best.is_none_or(|(b, _)| s > b) {
            best = Some((s, a));
        }
    }
    if let Some((s, a)) = best {
        if level(s) >= Level::Good {
            return Eval { owner: Some(format!("{} (installed, BCU score {s})", a.name)), match_score: s, junk_score: -s, reasons: vec![] };
        }
    }
    // 3) BCU ProgramFilesOrphans confidence for a folder nobody claims
    let mut junk = 0;
    let mut reasons = Vec::new();
    if f.files == 0 {
        junk += IS_EMPTY_FOLDER;
        reasons.push("empty".to_string());
    } else if f.has_executables {
        junk += EXECUTABLES_ARE_PRESENT;
        reasons.push("contains executables".into());
    } else {
        junk += FILES_ARE_PRESENT;
    }
    if ctx.publishers.iter().any(|p| lname.contains(p.as_str())) {
        junk += PUBLISHER_IS_STILL_USED;
        reasons.push("name contains an installed publisher".into());
    }
    if ctx.names.iter().any(|p| lname.contains(p.as_str())) {
        junk += PROGRAM_NAME_IS_STILL_USED;
        reasons.push("name contains an installed program".into());
    }
    if QUESTIONABLE.iter().any(|q| lname.contains(q)) {
        junk += QUESTIONABLE_DIRECTORY_NAME;
        reasons.push("generic folder name".into());
    }
    if f.files > 100 {
        junk += MANY_FILES_ARE_PRESENT;
    }
    junk += f.level * -2;
    if !f.has_subdirs {
        junk += FOLDER_HAS_NO_SUBDIRECTORIES;
    }
    if f.recently_modified {
        junk += RECENTLY_MODIFIED;
        reasons.push("modified in the last 14 days".into());
    }
    Eval { owner: None, match_score: best.map(|b| b.0).unwrap_or(-10), junk_score: junk, reasons }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sift4_basics() {
        assert_eq!(sift4("discord", "discord", 1), 0);
        assert_eq!(sift4("discord", "discrod", 1), 2);
        assert!(sift4("notepad++", "visual studio code", 1) > 8);
    }
    #[test]
    fn product_match() {
        assert_eq!(match_product("Discord", "Discord Inc", "discord"), 0);
        assert_eq!(match_product("JetBrains Toolbox", "JetBrains", "Toolbox"), 0); // publisher trimmed → perfect
        assert_eq!(match_product("Microsoft Visual Studio Code", "Microsoft Corporation", "Visual Studio Code"), 2);
        assert_eq!(match_product("Steam", "Valve", "zoom"), -1);
        assert_eq!(trim_display_name("Python 3.12.1 (64-bit)"), "Python");
        assert_eq!(trim_publisher("Microsoft Corporation"), "Microsoft");
    }
}
