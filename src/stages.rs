//! Cleanup plan: Stage 0 (standard cleanup), 1 (AppData), 2 (profile tool folders),
//! 3 (project build output), plus information-only items and tier (b) Windows actions.
//! Rules and the reference list decide first; AI is only asked about unclear or conflicting items.
//! Every reason shown to the user is one plain sentence in the UI language (technical detail
//! goes to `match_info`, shown on hover).
use crate::ai::{AiState, Verdict};
use crate::bcu::{self, Level};
use crate::env::EnvInfo;
use crate::reference::Reference;
use crate::safety::{norm, safety};
use crate::tree::{Tree, ROOT};
use crate::util::{env_dir, now_unix};
use crate::winclean::{file_size, measure, Filter, Measure};
use std::collections::{HashMap, HashSet};

const MB: u64 = 1024 * 1024;
const DAY: u32 = 86400;

pub fn stage_title(s: u8) -> String {
    match s {
        0 => tr!("stage.0.title"),
        1 => tr!("stage.1.title"),
        2 => tr!("stage.2.title"),
        _ => tr!("stage.3.title"),
    }
}

pub fn stage_desc(s: u8) -> String {
    match s {
        0 => tr!("stage.0.desc"),
        1 => tr!("stage.1.desc"),
        2 => tr!("stage.2.desc"),
        _ => tr!("stage.3.desc"),
    }
}

/// What an item is, for icons and the CLI's JSON (`as_str` is stable).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Cache,
    Browser,
    Build,
    Leftover,
    Toolchain,
    Temp,
    Logs,
    RecycleBin,
    Windows,
    BigFile,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Cache => "cache",
            Kind::Browser => "browser_cache",
            Kind::Build => "build_output",
            Kind::Leftover => "app_leftover",
            Kind::Toolchain => "toolchain",
            Kind::Temp => "temp",
            Kind::Logs => "logs",
            Kind::RecycleBin => "recycle_bin",
            Kind::Windows => "windows",
            Kind::BigFile => "big_file",
        }
    }
}

/// Stable short id for an item: the same path gives the same id on every run.
pub fn item_id(key: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in crate::safety::norm(key).bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:012x}", h & 0xffff_ffff_ffff)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Permanent,
    Recycle,
    EmptyRecycleBin,
}

impl Mode {
    pub fn label(self) -> String {
        match self {
            Mode::Permanent => tr!("mode.permanent"),
            Mode::Recycle => tr!("mode.recycle"),
            Mode::EmptyRecycleBin => tr!("mode.empty_bin"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Target {
    pub path: String,
    /// Delete the contents but keep the folder itself.
    pub keep_root: bool,
    pub filter: Filter,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub verdict: Verdict,
    /// One plain sentence in the UI language.
    pub reason: String,
    /// true: rules are confident, AI is not asked.
    pub sure: bool,
}

#[derive(Clone)]
pub struct Candidate {
    pub stage: u8,
    pub kind: Kind,
    /// Representative path: AI cache key, reference-list key and exclude-list key.
    pub key: String,
    pub title: String,
    pub category: String,
    /// Owning program / tool, or the project for stage 3.
    pub owner: String,
    pub targets: Vec<Target>,
    pub size: u64,
    pub files: u32,
    pub mtime: u32,
    pub rule: Rule,
    pub ai: AiState,
    pub user: Option<Verdict>,
    pub mode: Mode,
    pub tickable: bool,
    pub needs_admin: bool,
    pub stop_service: Option<&'static str>,
    pub selected: bool,
    pub deleted: Option<String>,
    pub match_info: String,
}

impl Candidate {
    /// Stable id (CLI). The Recycle Bin's key is a translated title, so it gets a fixed one.
    pub fn id(&self) -> String {
        if self.kind == Kind::RecycleBin {
            item_id("::recycle-bin")
        } else {
            item_id(&self.key)
        }
    }

    pub fn needs_ai(&self) -> bool {
        self.user.is_none() && !self.rule.sure
    }

    /// Final verdict and a one-line plain reason:
    /// J's recorded decision > confident rules > rules + AI (disagreement = hold).
    pub fn verdict(&self) -> (Verdict, String) {
        if let Some(u) = self.user {
            return (u, if u == Verdict::Keep { tr!("why.user_keep") } else { tr!("why.user_delete") });
        }
        if self.rule.sure {
            return (self.rule.verdict, self.rule.reason.clone());
        }
        match &self.ai {
            AiState::Done { verdict, reason, .. } if *verdict == self.rule.verdict => (*verdict, reason.clone()),
            AiState::Done { verdict, reason, .. } => {
                let why = match (self.rule.verdict, verdict) {
                    (_, Verdict::Delete) => tr!("why.conflict_ai_delete", ai = reason),
                    (Verdict::Delete, _) => tr!("why.conflict_ai_careful", ai = reason),
                    _ => tr!("why.conflict_ai_keep", ai = reason),
                };
                (Verdict::Hold, why)
            }
            _ => (self.rule.verdict, format!("{} {}", self.rule.reason, tr!("why.not_asked"))),
        }
    }

    /// Recommended = verdict "delete" that someone actually confirmed: J's own decision, a sure
    /// rule, or the AI agreeing with the rule. A rule's unconfirmed lean is never recommended.
    pub fn recommended(&self) -> bool {
        let confirmed = self.user.is_some() || self.rule.sure || matches!(self.ai, AiState::Done { .. });
        self.deleted.is_none() && confirmed && self.verdict().0 == Verdict::Delete
    }

    /// Ticked by "Tick recommended". Emptying the Recycle Bin is permanent and is only ever
    /// ticked by hand.
    pub fn bulk_tick(&self) -> bool {
        self.tickable && self.kind != Kind::RecycleBin && self.recommended()
    }
}

#[derive(Clone)]
pub struct InfoItem {
    pub path: String,
    pub size: u64,
    pub mtime: u32,
    pub category: String,
    pub note: String,
}

#[derive(Default, Clone)]
pub struct TierB {
    pub windows_old: u64,
    pub windows_bt: u64,
    pub hiberfil: Option<u64>,
}

pub struct Plan {
    pub cands: Vec<Candidate>,
    pub info: Vec<InfoItem>,
    pub tier_b: TierB,
    pub build_ms: u128,
    /// Items left out because J chose "don't show again".
    pub hidden: usize,
}

struct B<'a> {
    tree: &'a Tree,
    env: &'a EnvInfo,
    reference: &'a Reference,
    excluded: &'a HashSet<String>,
    admin: bool,
    now: u32,
    out: Vec<Candidate>,
    info: Vec<InfoItem>,
    taken: HashSet<String>,
    anc: HashSet<String>,
    path_dirs: Vec<std::path::PathBuf>,
    hidden: usize,
}

fn ancestors(n: &str) -> impl Iterator<Item = &str> {
    n.match_indices('\\').map(move |(i, _)| &n[..i]).filter(|a| a.len() > 2)
}

impl<'a> B<'a> {
    fn overlaps(&self, p: &str) -> bool {
        let n = norm(p);
        self.taken.contains(&n) || self.anc.contains(&n) || ancestors(&n).any(|a| self.taken.contains(a))
    }

    fn take(&mut self, p: &str) {
        let n = norm(p);
        for a in ancestors(&n) {
            self.anc.insert(a.to_string());
        }
        self.taken.insert(n);
    }

    /// Size of a target from the tree (fast) or the filesystem (paths the tree never lists).
    fn measure(&self, t: &Target) -> Measure {
        if let Some(n) = self.tree.find(&t.path) {
            let nd = self.tree.node(n);
            if t.filter == Filter::All {
                return Measure { size: nd.size, files: nd.files, mtime: nd.mtime, exists: true, denied: false };
            }
            let mut m = Measure { exists: true, ..Default::default() };
            let mut stack = vec![n];
            while let Some(d) = stack.pop() {
                for &c in self.tree.children(d) {
                    let cn = self.tree.node(c);
                    if cn.is_dir {
                        stack.push(c);
                    } else if t.filter.accepts(self.tree.name(c), cn.mtime, self.now) {
                        m.size += cn.size;
                        m.files += 1;
                        m.mtime = m.mtime.max(cn.mtime);
                    }
                }
            }
            return m;
        }
        // Not in the tree: never measure (or offer) through a junction or link.
        if crate::safety::link_in_path(&t.path).is_some() {
            return Measure::default();
        }
        measure(&t.path, &t.filter)
    }

    /// A browser profile somewhere inside `path` (from the tree, a few levels down).
    fn browser_profile_in_tree(&self, path: &str) -> bool {
        let Some(n) = self.tree.find(path) else { return false };
        let mut stack = vec![(n, 0usize)];
        while let Some((d, depth)) = stack.pop() {
            let kids = self.tree.children(d);
            let names: Vec<String> = kids.iter().map(|&c| self.tree.name(c).to_string()).collect();
            if crate::safety::is_browser_profile_dir(self.tree.name(d), &names) {
                return true;
            }
            if depth < 5 {
                stack.extend(kids.iter().filter(|&&c| self.tree.node(c).is_dir).map(|&c| (c, depth + 1)));
            }
        }
        false
    }

    /// Add a candidate; overlapping / protected targets are dropped. Returns true if added.
    fn push(&mut self, mut c: Candidate, min: u64) -> bool {
        c.targets.retain(|t| !safety().is_no_offer(&t.path) || safety().is_windows_tier_a(&t.path, t.keep_root));
        c.targets.retain(|t| !self.overlaps(&t.path));
        // Browser profiles (cookies, passwords, history) are never inside an offered target.
        let temp = c.kind == Kind::Temp;
        c.targets.retain(|t| !crate::safety::is_browser_data_ancestor(&t.path) && (temp || !self.browser_profile_in_tree(&t.path)));
        if c.targets.is_empty() && c.mode != Mode::EmptyRecycleBin {
            return false;
        }
        if c.mode != Mode::EmptyRecycleBin {
            let (mut size, mut files, mut mtime, mut denied) = (0u64, 0u32, 0u32, false);
            let mut kept = Vec::new();
            for t in c.targets.drain(..) {
                let m = self.measure(&t);
                denied |= m.denied;
                if m.exists && (m.size > 0 || m.denied) {
                    size += m.size;
                    files += m.files;
                    mtime = mtime.max(m.mtime);
                    kept.push(t);
                }
            }
            c.targets = kept;
            if c.targets.is_empty() || (size < min && !(c.needs_admin && denied)) {
                return false;
            }
            c.size = size;
            c.files = files;
            if c.mtime == 0 {
                c.mtime = mtime;
            }
            if denied && c.needs_admin && !self.admin {
                c.match_info = format!("{} {}", c.match_info, tr!("info.denied_without_admin"));
            }
        }
        // Claimed even when hidden, so a parent folder is not offered in its place.
        for t in &c.targets {
            let p = t.path.clone();
            self.take(&p);
        }
        if self.excluded.contains(&norm(&c.key)) {
            self.hidden += 1;
            return false;
        }
        c.user = self.reference.user_decision(&c.key);
        if c.needs_admin && !self.admin {
            c.tickable = false;
        }
        self.out.push(c);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn cand(&self, stage: u8, kind: Kind, key: &str, category: String, owner: &str, targets: Vec<Target>, rule: Rule, mode: Mode) -> Candidate {
        Candidate {
            stage,
            kind,
            key: key.to_string(),
            title: key.to_string(),
            category,
            owner: owner.to_string(),
            targets,
            size: 0,
            files: 0,
            mtime: 0,
            rule,
            ai: AiState::None,
            user: None,
            mode,
            tickable: true,
            needs_admin: false,
            stop_service: None,
            selected: false,
            deleted: None,
            match_info: String::new(),
        }
    }

    /// Is a tool / program in use? Returns the evidence.
    fn in_use(&self, terms: &[String]) -> Option<String> {
        for t in terms {
            let t = t.to_lowercase();
            if t.len() < 2 {
                continue;
            }
            if let Some(d) = self.env.devtools.iter().find(|d| d.name.eq_ignore_ascii_case(&t)) {
                return Some(tr!("info.on_path", path = d.path));
            }
            if t.len() >= 4 {
                if let Some(p) = self.env.programs.iter().find(|p| p.name.to_lowercase().contains(&t)) {
                    return Some(tr!("info.installed", name = p.name));
                }
            }
            if self.env.processes.contains(&t) {
                return Some(tr!("info.running", name = t));
            }
            if !t.contains(' ') && !t.contains('\\') {
                for d in &self.path_dirs {
                    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
                        let f = d.join(format!("{t}{ext}"));
                        // 0-byte WindowsApps aliases are stubs, not installs
                        if std::fs::metadata(&f).is_ok_and(|m| m.len() > 0) {
                            return Some(tr!("info.on_path", path = f.display()));
                        }
                    }
                }
            }
        }
        None
    }

    fn add_info(&mut self, path: String, size: u64, mtime: u32, category: String, note: String) {
        self.take(&path);
        if self.excluded.contains(&norm(&path)) {
            self.hidden += 1;
            return;
        }
        self.info.push(InfoItem { path, size, mtime, category, note });
    }
}

fn t_all(p: impl Into<String>) -> Target {
    Target { path: p.into(), keep_root: false, filter: Filter::All }
}
fn t_contents(p: impl Into<String>) -> Target {
    Target { path: p.into(), keep_root: true, filter: Filter::All }
}
fn t_filter(p: impl Into<String>, f: Filter) -> Target {
    Target { path: p.into(), keep_root: true, filter: f }
}
fn sure(v: Verdict, r: impl Into<String>) -> Rule {
    Rule { verdict: v, reason: r.into(), sure: true }
}
fn lean(v: Verdict, r: impl Into<String>) -> Rule {
    Rule { verdict: v, reason: r.into(), sure: false }
}

/// BCU DirectoryNameBlacklist + Windows/shared folders that are never leftovers.
const NEVER_LEFTOVER: &[&str] = &[
    "microsoft", "microsoftgames", "temp", "programs", "common", "commonfiles", "clients", "downloads", "desktop",
    "internetexplorer", "windows", "windowsnt", "windowsphotoviewer", "windowsmail", "windowsdefender",
    "windowsmediaplayer", "uninstallinformation", "referenceassemblies", "installshieldinstallationinformation",
    "installer", "winsxs", "windowsapps", "directx", "directxredist", "packages", "comms", "connecteddevicesplatform",
    "d3dscache", "crashdumps", "history", "virtualstore", "publishers", "placeholdertilelogofolder", "iconcache",
    "elevateddiagnostics", "identities", "low", "fontcache", "squirreltemp", "peerdistrepub", "applicationdata",
    "microsoftedge", "packagecache", "nvidia", "nvidiacorporation", "intel", "amd", "realtek", "sun", "oracle",
    "programdata",
    // browsers and mail: their folders hold profiles (cookies, passwords, history)
    "mozilla", "thunderbird", "operasoftware", "bravesoftware", "vivaldi", "chromium", "yandex", "librewolf",
    "waterfox", "zen", "floorp",
];

const CACHE_DIR_NAMES: &[&str] = &[
    "cache", "code cache", "gpucache", "cache2", "shadercache", "grshadercache", "dawncache", "dawngraphitecache",
    "dawnwebgpucache", "crashpad", "crash reports", "cacheddata", "cachedextensionvsixs", "component_crx_cache",
    "extensions_crx_cache", "gpupersistentcache", "graphitedawncache", "media cache",
];

const EXECUTABLE_EXTS: &[&str] = &[".exe", ".dll", ".msi", ".bat", ".cmd", ".com", ".scr", ".sys"];

pub fn build(tree: &Tree, env: &EnvInfo, reference: &Reference, excluded: &HashSet<String>, recycle_bin: u64, admin: bool) -> Plan {
    let t0 = std::time::Instant::now();
    let mut b = B {
        tree,
        env,
        reference,
        excluded,
        admin,
        now: now_unix(),
        out: Vec::new(),
        info: Vec::new(),
        taken: HashSet::new(),
        anc: HashSet::new(),
        path_dirs: std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default(),
        hidden: 0,
    };
    let home = env_dir("USERPROFILE");
    let local = env_dir("LOCALAPPDATA");
    let roaming = env_dir("APPDATA");
    let locallow = format!(r"{home}\AppData\LocalLow");

    info_items(&mut b, &home);
    stage0(&mut b, &home, &local, &roaming, recycle_bin);
    stage3(&mut b, &home);
    stage1(&mut b, &[local.clone(), roaming.clone(), locallow]);
    stage2(&mut b, &home);

    // Verdicts that were already asked stay put (no flip-flopping): apply the AI cache.
    let cache = crate::ai::load_cache();
    for c in &mut b.out {
        if c.needs_ai() {
            c.ai = crate::ai::cached_state(&cache, &crate::ai::Job::from_candidate(0, c));
        }
    }
    let mut cands = b.out;
    cands.sort_by(|x, y| x.stage.cmp(&y.stage).then(y.size.cmp(&x.size)));
    let mut info = b.info;
    info.sort_by(|x, y| y.size.cmp(&x.size));
    let tier_b = TierB {
        windows_old: tree.find(r"C:\Windows.old").map(|n| tree.node(n).size).unwrap_or(0),
        windows_bt: tree.find(r"C:\$WINDOWS.~BT").map(|n| tree.node(n).size).unwrap_or(0),
        hiberfil: file_size(r"C:\hiberfil.sys"),
    };
    Plan { cands, info, tier_b, build_ms: t0.elapsed().as_millis(), hidden: b.hidden }
}

fn info_items(b: &mut B, home: &str) {
    let tree = b.tree;
    let old = b.now.saturating_sub(30 * DAY);
    let mut found: Vec<(u32, String, String)> = Vec::new();
    for i in 1..tree.nodes.len() as u32 {
        let nd = tree.node(i);
        if !nd.is_dir && nd.size >= 100 * MB {
            let l = tree.name(i).to_lowercase();
            if l.ends_with(".vhdx") || l.ends_with(".vhd") {
                found.push((i, tr!("cat.vhdx"), tr!("note.vhdx")));
            }
        }
    }
    for (_, n) in b.reference.resolve(tree, None, &["model"]) {
        if tree.node(n).size >= MB {
            found.push((n, tr!("cat.models"), tr!("note.models")));
        }
    }
    if let Some(dl) = tree.find(&format!(r"{home}\Downloads")) {
        let exts = [".exe", ".msi", ".msix", ".msixbundle", ".appx", ".appxbundle", ".iso"];
        let mut stack = vec![(dl, 0)];
        while let Some((d, depth)) = stack.pop() {
            for &c in tree.children(d) {
                let nd = tree.node(c);
                if nd.is_dir {
                    if depth < 2 {
                        stack.push((c, depth + 1));
                    }
                } else if nd.size >= 20 * MB && nd.mtime < old && exts.iter().any(|e| tree.name(c).to_lowercase().ends_with(e)) {
                    found.push((c, tr!("cat.installer"), tr!("note.installer")));
                }
            }
        }
    }
    for (n, cat, note) in found {
        let p = tree.path(n);
        if !b.overlaps(&p) {
            b.add_info(p, tree.node(n).size, tree.node(n).mtime, cat, note);
        }
    }
}

/// TEMP is `%LOCALAPPDATA%\Temp` or `C:\Windows\Temp` (compared on disk, so 8.3 short names
/// and different spellings of the same folder match).
pub fn temp_is_standard(temp: &str, local: &str) -> bool {
    let real = |p: &str| std::fs::canonicalize(crate::util::verbatim(p)).ok().map(|r| norm(&r.to_string_lossy()));
    let Some(t) = real(temp) else { return false };
    [format!(r"{local}\Temp"), r"C:\Windows\Temp".to_string()].iter().any(|s| real(s).as_deref() == Some(t.as_str()))
}

fn stage0(b: &mut B, home: &str, local: &str, roaming: &str, recycle_bin: u64) {
    let win = tr!("owner.windows");
    if recycle_bin > 0 {
        let mut c = b.cand(0, Kind::RecycleBin, &tr!("title.recycle_bin"), tr!("cat.recycle_bin"), &win, vec![], sure(Verdict::Delete, tr!("why.recycle_bin")), Mode::EmptyRecycleBin);
        c.size = recycle_bin;
        if b.excluded.contains(&norm(&c.key)) {
            b.hidden += 1;
        } else {
            b.out.push(c);
        }
    }
    let temp = std::env::var("TEMP").map(|t| t.trim_end_matches('\\').to_string()).unwrap_or(format!(r"{local}\Temp"));
    // Only the standard Temp folder is trusted as a sure, permanent cleanup. A TEMP that points
    // anywhere else is offered as "hold", to the Recycle Bin, so nothing goes unchecked.
    let (rule, mode) = if temp_is_standard(&temp, local) {
        (sure(Verdict::Delete, tr!("why.user_temp")), Mode::Permanent)
    } else {
        (sure(Verdict::Hold, tr!("why.user_temp_unusual", path = temp)), Mode::Recycle)
    };
    b.push(b.cand(0, Kind::Temp, &temp, tr!("cat.user_temp"), &win, vec![t_contents(&temp)], rule, mode), MB);
    // Browser caches: Cache, Code Cache, GPUCache only (never cookies, passwords, history, profiles)
    for (browser, ud) in [
        ("Microsoft Edge", format!(r"{local}\Microsoft\Edge\User Data")),
        ("Google Chrome", format!(r"{local}\Google\Chrome\User Data")),
    ] {
        let Some(udn) = b.tree.find(&ud) else { continue };
        let mut targets = Vec::new();
        for &p in b.tree.children(udn) {
            let pn = b.tree.name(p);
            if pn == "Default" || crate::reference::glob("profile *", pn) {
                for cache in ["Cache", "Code Cache", "GPUCache"] {
                    if b.tree.child_named(p, cache).is_some() {
                        targets.push(t_contents(format!(r"{ud}\{pn}\{cache}")));
                    }
                }
            }
        }
        let mut c = b.cand(0, Kind::Browser, &ud, tr!("cat.browser_cache", browser = browser), browser, targets, sure(Verdict::Delete, tr!("why.browser_cache")), Mode::Permanent);
        c.title = format!(r"{ud}\…\{{Cache, Code Cache, GPUCache}}");
        b.push(c, MB);
    }
    let ff = format!(r"{local}\Mozilla\Firefox\Profiles");
    if let Some(ffn) = b.tree.find(&ff) {
        let targets: Vec<Target> = b
            .tree
            .children(ffn)
            .iter()
            .filter(|&&p| b.tree.child_named(p, "cache2").is_some())
            .map(|&p| t_contents(format!(r"{ff}\{}\cache2", b.tree.name(p))))
            .collect();
        let mut c = b.cand(0, Kind::Browser, &ff, tr!("cat.browser_cache", browser = "Firefox"), "Mozilla Firefox", targets, sure(Verdict::Delete, tr!("why.browser_cache")), Mode::Permanent);
        c.title = format!(r"{ff}\*\cache2");
        b.push(c, MB);
    }
    let explorer = format!(r"{local}\Microsoft\Windows\Explorer");
    let mut c = b.cand(0, Kind::Cache, &explorer, tr!("cat.thumbs"), "Windows Explorer", vec![t_filter(&explorer, Filter::Names(vec!["thumbcache_*.db".into()]))], sure(Verdict::Delete, tr!("why.thumbs")), Mode::Permanent);
    c.title = format!(r"{explorer}\thumbcache_*.db");
    b.push(c, MB);
    let dumps = format!(r"{local}\CrashDumps");
    b.push(
        b.cand(0, Kind::Logs, &dumps, tr!("cat.crash_dumps"), &win, vec![t_contents(&dumps), t_contents(format!(r"{local}\Microsoft\Windows\WER"))], sure(Verdict::Delete, tr!("why.crash_dumps")), Mode::Permanent),
        MB,
    );
    // Old logs: log folders in AppData, files older than 30 days
    let log_filter = Filter::OlderThan { days: 30, exts: vec![".log".into(), ".etl".into()] };
    let mut log_targets = Vec::new();
    for root in [local.to_string(), roaming.to_string()] {
        let Some(rn) = b.tree.find(&root) else { continue };
        let mut stack = vec![(rn, 0)];
        while let Some((d, depth)) = stack.pop() {
            for &c in b.tree.children(d) {
                if !b.tree.node(c).is_dir {
                    continue;
                }
                let name = b.tree.name(c).to_lowercase();
                if name == "temp" || name == "packages" || name == "user data" || name == "profiles" {
                    continue;
                }
                if name == "logs" || name == "log" {
                    log_targets.push(t_filter(b.tree.path(c), log_filter.clone()));
                } else if depth < 4 {
                    stack.push((c, depth + 1));
                }
            }
        }
    }
    let mut c = b.cand(0, Kind::Logs, &format!(r"{local}\…\logs"), tr!("cat.old_logs"), &tr!("owner.various"), log_targets, sure(Verdict::Delete, tr!("why.old_logs")), Mode::Permanent);
    c.title = tr!("title.old_logs");
    b.push(c, MB);
    // Unfinished downloads (czkawka temporary-file extensions)
    let dl = format!(r"{home}\Downloads");
    let exts: Vec<String> = b.reference.doc.temp_extensions.iter().filter(|e| matches!(e.as_str(), ".crdownload" | ".part" | ".partial" | ".download")).cloned().collect();
    if !exts.is_empty() {
        let mut c = b.cand(0, Kind::Temp, &format!(r"{dl}\*.crdownload"), tr!("cat.partial_dl"), &tr!("owner.browsers"), vec![t_filter(&dl, Filter::OlderThan { days: 7, exts: exts.clone() })], sure(Verdict::Delete, tr!("why.partial_dl")), Mode::Permanent);
        c.title = format!(r"{dl}\*{}", exts.join(", *"));
        b.push(c, MB);
    }
    // Windows tier (a): contents deletable (needs administrator)
    let tier_a: Vec<(String, String, &[&str], Option<&'static str>)> = vec![
        (tr!("cat.win_temp"), tr!("why.win_temp"), &[r"C:\Windows\Temp"], None),
        (tr!("cat.win_update"), tr!("why.win_update"), &[r"C:\Windows\SoftwareDistribution\Download"], Some("wuauserv")),
        (
            tr!("cat.win_do"),
            tr!("why.win_do"),
            &[
                r"C:\Windows\ServiceProfiles\NetworkService\AppData\Local\Microsoft\Windows\DeliveryOptimization\Cache",
                r"C:\Windows\SoftwareDistribution\DeliveryOptimization",
            ],
            None,
        ),
        (tr!("cat.win_logs"), tr!("why.win_logs"), &[r"C:\Windows\Logs"], None),
        (tr!("cat.win_panther"), tr!("why.win_panther"), &[r"C:\Windows\Panther"], None),
        (tr!("cat.win_minidump"), tr!("why.win_minidump"), &[r"C:\Windows\Minidump"], None),
        (tr!("cat.win_lkr"), tr!("why.win_lkr"), &[r"C:\Windows\LiveKernelReports"], None),
        (tr!("cat.win_wer"), tr!("why.win_wer"), &[r"C:\ProgramData\Microsoft\Windows\WER"], None),
    ];
    for (cat, why, paths, svc) in tier_a {
        let targets = paths.iter().map(|p| t_contents(*p)).collect();
        let mut c = b.cand(0, Kind::Windows, paths[0], cat, &win, targets, sure(Verdict::Delete, why), Mode::Permanent);
        c.needs_admin = true;
        c.stop_service = svc;
        b.push(c, MB);
    }
    let mut c = b.cand(0, Kind::Windows, r"C:\Windows\MEMORY.DMP", tr!("cat.win_memdmp"), &win, vec![t_all(r"C:\Windows\MEMORY.DMP")], sure(Verdict::Delete, tr!("why.win_memdmp")), Mode::Permanent);
    c.needs_admin = true;
    b.push(c, MB);
}

fn stage3(b: &mut B, home: &str) {
    let tree = b.tree;
    let home_l = home.to_lowercase();
    let skip = |p: &str| -> bool {
        let l = p.to_lowercase();
        l.contains(r"\appdata\") || l.contains(r"\.git\") || (l.starts_with(&format!(r"{home_l}\."))) || safety().is_no_offer(&l)
    };
    let mut pycache: HashMap<String, Vec<String>> = HashMap::new();
    let mut found: Vec<(u32, String)> = Vec::new();
    for i in 1..tree.nodes.len() as u32 {
        let nd = tree.node(i);
        if !nd.is_dir || nd.size < MB {
            continue;
        }
        let name = tree.name(i);
        let p = nd.parent;
        if name.eq_ignore_ascii_case("target") && tree.child_named(p, "Cargo.toml").is_some() {
            found.push((i, tr!("cat.rust_target")));
        } else if name.eq_ignore_ascii_case("node_modules") && tree.child_named(p, "package.json").is_some() {
            let mut nested = false;
            let mut a = p;
            while a != ROOT {
                if tree.name(a).eq_ignore_ascii_case("node_modules") {
                    nested = true;
                    break;
                }
                a = tree.node(a).parent;
            }
            if !nested {
                found.push((i, "node_modules".to_string()));
            }
        } else if (name.eq_ignore_ascii_case(".venv") || name.eq_ignore_ascii_case("venv")) && tree.child_named(i, "pyvenv.cfg").is_some() {
            found.push((i, tr!("cat.venv")));
        }
    }
    // __pycache__ (any size) grouped by project root
    for i in 1..tree.nodes.len() as u32 {
        let nd = tree.node(i);
        if nd.is_dir && tree.name(i) == "__pycache__" {
            let mut root = nd.parent;
            let mut a = nd.parent;
            while a != ROOT {
                if ["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt", ".git"].iter().any(|m| tree.child_named(a, m).is_some()) {
                    root = a;
                    break;
                }
                a = tree.node(a).parent;
            }
            pycache.entry(tree.path(root)).or_default().push(tree.path(i));
        }
    }
    for (n, kind) in found {
        let path = tree.path(n);
        if skip(&path) {
            continue;
        }
        let project = tree.path(tree.node(n).parent);
        let last = tree.node(n).mtime;
        let age = b.now.saturating_sub(last) / DAY;
        let rule = if age > 30 { sure(Verdict::Delete, tr!("why.build_old", days = crate::settings::count(age as u64, crate::settings::Noun::Day))) } else { sure(Verdict::Hold, tr!("why.build_active", days = crate::settings::count(age as u64, crate::settings::Noun::Day))) };
        let mut c = b.cand(3, Kind::Build, &path, kind, &project, vec![t_all(&path)], rule, Mode::Permanent);
        c.match_info = tr!("info.project", path = project);
        b.push(c, MB);
    }
    let mut projects: Vec<_> = pycache.into_iter().collect();
    projects.sort();
    for (project, dirs) in projects {
        if skip(&project) || dirs.iter().any(|d| skip(d)) {
            continue;
        }
        let key = format!(r"{project}\**\__pycache__");
        let mut c = b.cand(3, Kind::Build, &key, "__pycache__".into(), &project, dirs.into_iter().map(t_all).collect(), sure(Verdict::Delete, tr!("why.pycache")), Mode::Permanent);
        c.match_info = tr!("info.project", path = project);
        b.push(c, MB);
    }
}

fn facts(tree: &Tree, n: u32, level: i32, parent_name: &str, now: u32) -> bcu::Facts {
    let nd = tree.node(n);
    let mut has_exe = false;
    let mut stack = vec![n];
    let mut seen = 0;
    while let Some(d) = stack.pop() {
        for &c in tree.children(d) {
            seen += 1;
            if tree.node(c).is_dir {
                stack.push(c);
            } else {
                let l = tree.name(c).to_lowercase();
                if EXECUTABLE_EXTS.iter().any(|e| l.ends_with(e)) {
                    has_exe = true;
                }
            }
        }
        if has_exe || seen > 200_000 {
            break;
        }
    }
    bcu::Facts {
        name: tree.name(n).to_string(),
        parent_name: parent_name.to_string(),
        level,
        files: nd.files,
        immediate_files: tree.children(n).iter().any(|&c| !tree.node(c).is_dir),
        has_subdirs: tree.children(n).iter().any(|&c| tree.node(c).is_dir),
        has_executables: has_exe,
        recently_modified: nd.mtime + 14 * DAY > now,
    }
}

/// Plain-words list of why an orphan folder is not a sure leftover.
fn caution_signs(f: &bcu::Facts, ev: &bcu::Eval) -> String {
    let mut s = Vec::new();
    if f.has_executables {
        s.push(tr!("sign.exe"));
    }
    if f.recently_modified {
        s.push(tr!("sign.recent"));
    }
    if ev.reasons.iter().any(|r| r == "name_program" || r == "name_publisher") {
        s.push(tr!("sign.name"));
    }
    if ev.reasons.iter().any(|r| r == "generic_name") {
        s.push(tr!("sign.generic"));
    }
    if f.files > 100 {
        s.push(tr!("sign.many"));
    }
    if s.is_empty() {
        s.push(tr!("sign.unknown"));
    }
    s.join(", ")
}

fn stage1(b: &mut B, roots: &[String]) {
    let tree = b.tree;
    let ctx = bcu::Ctx::new(b.env);
    let mut installed: Vec<(u32, String)> = Vec::new();
    let publishers: HashSet<String> = ctx.apps.iter().map(|a| crate::env::norm_name(&a.publisher)).filter(|p| p.len() > 2).collect();
    let not_installed = tr!("owner.not_installed");

    // A) known cache locations from the reference list, grouped by owner
    let prefixes: Vec<String> = roots.iter().map(|r| norm(r)).collect();
    let mut groups: HashMap<String, Vec<Target>> = HashMap::new();
    for pre in &prefixes {
        for (ei, n) in b.reference.resolve(tree, Some(pre), &["cache", "temp", "logs", "crash"]) {
            let e = b.reference.entry(ei);
            let lp = norm(&tree.path(n));
            // Browsers: Stage 0 takes Cache / Code Cache / GPUCache only; nothing else inside profiles.
            if lp.contains(r"\user data\") || lp.contains(r"\profiles\") || lp.contains(r"\mozilla\") {
                continue;
            }
            groups.entry(format!("{}|{}", e.owner, e.source.split(':').next().unwrap_or(""))).or_default().push(t_contents(tree.path(n)));
        }
    }
    let mut keys: Vec<_> = groups.keys().cloned().collect();
    keys.sort();
    for k in keys {
        let mut targets = groups.remove(&k).unwrap();
        targets.sort_by(|a, b| a.path.cmp(&b.path));
        targets.dedup_by(|a, b| a.path.eq_ignore_ascii_case(&b.path));
        let (owner, src) = k.split_once('|').unwrap();
        let key = targets[0].path.clone();
        let mut c = b.cand(1, Kind::Cache, &key, tr!("cat.app_cache_ref"), owner, targets, sure(Verdict::Delete, tr!("why.known_cache")), Mode::Recycle);
        let n = c.targets.len();
        c.title = if n > 1 { format!("{owner}: {key}  (+{})", n - 1) } else { format!("{owner}: {key}") };
        c.match_info = tr!("info.source", src = src);
        b.push(c, 5 * MB);
    }

    // B) per-folder: orphan (leftover) or installed (remember for cache parts)
    let mut todo: Vec<(u32, i32, String)> = Vec::new();
    for r in roots {
        let Some(rn) = tree.find(r) else { continue };
        for &c in tree.children(rn) {
            if tree.node(c).is_dir {
                todo.push((c, 0, String::new()));
            }
        }
    }
    while let Some((n, level, parent_name)) = todo.pop() {
        let name = tree.name(n).to_string();
        let nn = crate::env::norm_name(&name);
        let path = tree.path(n);
        if NEVER_LEFTOVER.contains(&nn.as_str()) || name.starts_with('{') || nn.starts_with("regid") || b.overlaps(&path) {
            continue;
        }
        // A folder that holds browser profiles (e.g. "Google"): never a leftover itself;
        // its other products are judged one level down.
        if crate::safety::is_browser_data_ancestor(&path) {
            if level == 0 {
                for &k in tree.children(n) {
                    if tree.node(k).is_dir {
                        todo.push((k, 1, name.clone()));
                    }
                }
            }
            continue;
        }
        // The reference list knows this folder (or something inside it): decide by its owner.
        let exact = b.reference.lookup(&path).filter(|e| !e.is_user()).cloned();
        if exact.as_ref().is_some_and(|e| matches!(e.kind.as_str(), "secrets" | "model" | "cache" | "temp" | "logs" | "crash")) {
            continue;
        }
        let known = exact.filter(|e| matches!(e.kind.as_str(), "tool" | "data" | "settings" | "cache-root")).or_else(|| {
            b.reference.resolve(tree, Some(&norm(&path)), &["tool", "data", "settings"]).first().map(|(i, _)| b.reference.entry(*i).clone())
        });
        if let Some(e) = known {
            let mut terms = e.detect.clone();
            terms.push(e.owner.clone());
            match b.in_use(&terms) {
                Some(ev) => installed.push((n, format!("{} ({ev})", e.owner))),
                None if tree.node(n).size >= 10 * MB => {
                    let mut c = b.cand(1, Kind::Leftover, &path, tr!("cat.leftover_known"), &e.owner, vec![t_all(&path)], lean(Verdict::Hold, tr!("why.known_app_gone", owner = e.owner)), Mode::Recycle);
                    c.match_info = tr!("info.reference_kind", owner = e.owner, kind = e.kind);
                    b.push(c, 10 * MB);
                }
                None => {}
            }
            continue;
        }
        // A publisher folder (e.g. "JetBrains", "Google"): judge its products one level down.
        if level == 0 && publishers.contains(&nn) {
            for &k in tree.children(n) {
                if tree.node(k).is_dir {
                    todo.push((k, 1, name.clone()));
                }
            }
            continue;
        }
        let f = facts(tree, n, level, &parent_name, b.now);
        let ev = bcu::evaluate(&f, &ctx);
        if let Some(owner) = ev.owner {
            installed.push((n, owner));
            continue;
        }
        if tree.node(n).size < 10 * MB {
            continue;
        }
        let lvl = bcu::level(ev.junk_score);
        let rule = match lvl {
            Level::Good | Level::VeryGood => sure(Verdict::Delete, tr!("why.leftover")),
            Level::Questionable => lean(Verdict::Delete, tr!("why.leftover_probable")),
            Level::Bad => lean(Verdict::Hold, tr!("why.leftover_unsure", signs = caution_signs(&f, &ev))),
        };
        let mut c = b.cand(1, Kind::Leftover, &path, tr!("cat.leftover"), &not_installed, vec![t_all(&path)], rule, Mode::Recycle);
        c.match_info = tr!("info.bcu", score = ev.junk_score, level = format!("{lvl:?}"), reasons = ev.reasons.join(", "));
        b.push(c, 10 * MB);
    }

    // Leftover data of Store apps that are no longer installed
    if !b.env.appx.is_empty() {
        let pk = format!(r"{}\Packages", roots[0]);
        if let Some(pkn) = tree.find(&pk) {
            for &c in tree.children(pkn) {
                let fam = tree.name(c);
                let pkg = fam.split('_').next().unwrap_or("").to_lowercase();
                if !pkg.is_empty() && !b.env.appx.contains(&pkg) {
                    let path = tree.path(c);
                    let mut cand = b.cand(1, Kind::Leftover, &path, tr!("cat.leftover_appx"), &not_installed, vec![t_all(&path)], sure(Verdict::Delete, tr!("why.appx_gone", pkg = pkg)), Mode::Recycle);
                    cand.match_info = tr!("info.appx", pkg = pkg);
                    b.push(cand, 10 * MB);
                }
            }
        }
    }

    // C) installed programs: only their cache-named subfolders, never the whole folder
    for (n, owner) in installed {
        let base = tree.path(n);
        if base.to_lowercase().contains(r"\roaming\mozilla") {
            continue;
        }
        let mut targets = Vec::new();
        let mut stack = vec![(n, 0)];
        while let Some((d, depth)) = stack.pop() {
            for &c in tree.children(d) {
                if !tree.node(c).is_dir {
                    continue;
                }
                let l = tree.name(c).to_lowercase();
                if CACHE_DIR_NAMES.contains(&l.as_str()) {
                    targets.push(t_contents(tree.path(c)));
                } else if depth < 3 && l != "user data" && l != "profiles" {
                    stack.push((c, depth + 1));
                }
            }
        }
        if targets.is_empty() {
            continue;
        }
        let mut c = b.cand(1, Kind::Cache, &targets[0].path.clone(), tr!("cat.app_cache_installed"), &owner, targets, sure(Verdict::Delete, tr!("why.app_cache")), Mode::Recycle);
        c.title = format!(r"{base}\…\{}", tr!("title.cache_folders"));
        b.push(c, 5 * MB);
    }
}

const PROFILE_SKIP: &[&str] = &[
    "appdata", "downloads", "contacts", "favorites", "links", "saved games", "searches", "3d objects", "source",
    "repos", "projects", "ansel", "intelgraphicsprofiles",
];

fn stage2(b: &mut B, home: &str) {
    let tree = b.tree;
    let Some(hn) = tree.find(home) else { return };
    let ctx = bcu::Ctx::new(b.env);
    for &c in tree.children(hn) {
        if !tree.node(c).is_dir {
            continue;
        }
        let name = tree.name(c).to_string();
        let path = tree.path(c);
        let lname = name.to_lowercase();
        if PROFILE_SKIP.contains(&lname.as_str()) || safety().is_no_offer(&path) || b.overlaps(&path) {
            continue;
        }
        let entry = b.reference.lookup(&path).cloned();
        match entry.as_ref().map(|e| e.kind.as_str()) {
            Some("secrets") | Some("model") => continue,
            Some("cache-root") => {
                // ~\.cache: XDG cache folder, every child is a cache of some tool
                for &k in tree.children(c) {
                    let kp = tree.path(k);
                    if b.overlaps(&kp) {
                        continue;
                    }
                    let ke = b.reference.lookup(&kp).cloned();
                    if ke.as_ref().is_some_and(|e| matches!(e.kind.as_str(), "model" | "secrets")) {
                        continue;
                    }
                    let owner = ke.as_ref().map(|e| e.owner.clone()).unwrap_or_else(|| tree.name(k).to_string());
                    let mut cand = b.cand(2, Kind::Cache, &kp, tr!("cat.xdg_cache"), &owner, vec![t_all(&kp)], sure(Verdict::Delete, tr!("why.xdg_cache")), Mode::Recycle);
                    cand.match_info = ke.map(|e| tr!("info.source", src = e.source)).unwrap_or_default();
                    b.push(cand, 5 * MB);
                }
            }
            Some(kind) => {
                let e = entry.clone().unwrap();
                let mut terms = e.detect.clone();
                terms.push(e.owner.clone());
                match b.in_use(&terms) {
                    Some(evidence) => {
                        // tool in use: only its cache parts
                        let pre = norm(&path);
                        let targets: Vec<Target> = b
                            .reference
                            .resolve(tree, Some(&pre), &["cache", "temp", "logs", "crash"])
                            .into_iter()
                            .filter(|(_, n)| *n != c)
                            .map(|(_, n)| t_contents(tree.path(n)))
                            .collect();
                        let mut extra = Vec::new();
                        if lname == ".rustup" {
                            if let (Some(tc), Some(def)) = (tree.child_named(c, "toolchains"), b.env.rust_default_toolchain.clone()) {
                                for &t in tree.children(tc) {
                                    if !tree.name(t).eq_ignore_ascii_case(&def) {
                                        extra.push(tree.path(t));
                                    }
                                }
                            }
                        }
                        if !targets.is_empty() {
                            let mut cand = b.cand(2, Kind::Cache, &targets[0].path.clone(), tr!("cat.tool_cache"), &e.owner, targets, sure(Verdict::Delete, tr!("why.tool_cache", owner = e.owner)), Mode::Recycle);
                            cand.title = format!(r"{path}\{{{}}}", tr!("title.cache_parts"));
                            cand.match_info = tr!("info.in_use", evidence = evidence);
                            b.push(cand, 5 * MB);
                        }
                        for t in extra {
                            let mut cand = b.cand(2, Kind::Toolchain, &t, tr!("cat.toolchain"), &e.owner, vec![t_all(&t)], sure(Verdict::Hold, tr!("why.toolchain")), Mode::Recycle);
                            cand.match_info = tr!("info.default_toolchain", tc = b.env.rust_default_toolchain.clone().unwrap_or_default());
                            b.push(cand, 50 * MB);
                        }
                    }
                    None => {
                        let rule = if kind == "tool" {
                            sure(Verdict::Delete, tr!("why.tool_gone", owner = e.owner))
                        } else {
                            lean(Verdict::Hold, tr!("why.known_app_gone", owner = e.owner))
                        };
                        let mut cand = b.cand(2, Kind::Leftover, &path, tr!("cat.tool_gone"), &e.owner, vec![t_all(&path)], rule, Mode::Recycle);
                        cand.match_info = tr!("info.reference_kind", owner = e.owner, kind = kind);
                        b.push(cand, 10 * MB);
                    }
                }
            }
            None => {
                if !name.starts_with('.') {
                    continue; // non-dot folders in the profile are likely your own data
                }
                let f = facts(tree, c, 0, "", b.now);
                let ev = bcu::evaluate(&bcu::Facts { name: name.trim_start_matches('.').to_string(), ..f }, &ctx);
                if let Some(owner) = ev.owner {
                    let targets: Vec<Target> = tree
                        .children(c)
                        .iter()
                        .filter(|&&k| tree.node(k).is_dir && matches!(tree.name(k).to_lowercase().as_str(), "cache" | "caches" | "logs" | "tmp"))
                        .map(|&k| t_contents(tree.path(k)))
                        .collect();
                    if !targets.is_empty() {
                        let mut cand = b.cand(2, Kind::Cache, &targets[0].path.clone(), tr!("cat.tool_cache"), &owner, targets, sure(Verdict::Delete, tr!("why.tool_cache", owner = owner)), Mode::Recycle);
                        cand.title = format!(r"{path}\{{cache, logs, tmp}}");
                        b.push(cand, 5 * MB);
                    }
                } else {
                    let mut cand = b.cand(2, Kind::Leftover, &path, tr!("cat.unknown_tool"), &tr!("owner.no_tool"), vec![t_all(&path)], lean(Verdict::Hold, tr!("why.unknown_dot")), Mode::Recycle);
                    cand.match_info = tr!("info.bcu", score = ev.junk_score, level = format!("{:?}", bcu::level(ev.junk_score)), reasons = ev.reasons.join(", "));
                    b.push(cand, 10 * MB);
                }
            }
        }
    }
}

/// A candidate for tests: owner "owner", one whole-folder target at `key`.
#[cfg(test)]
pub fn test_candidate(key: &str, kind: Kind, sure_rule: bool, rule: Verdict) -> Candidate {
    Candidate {
        stage: 1,
        kind,
        key: key.to_string(),
        title: key.to_string(),
        category: String::new(),
        owner: "owner".into(),
        targets: vec![Target { path: key.to_string(), keep_root: false, filter: Filter::All }],
        size: 100,
        files: 1,
        mtime: 0,
        rule: Rule { verdict: rule, reason: String::new(), sure: sure_rule },
        ai: AiState::None,
        user: None,
        mode: Mode::Recycle,
        tickable: true,
        needs_admin: false,
        stop_service: None,
        selected: false,
        deleted: None,
        match_info: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(v: Verdict) -> AiState {
        AiState::Done { verdict: v, reason: String::new(), cached: false, lang: "en".into() }
    }

    /// P1-4: only confirmed "delete" verdicts are recommended; the Recycle Bin is never bulk-ticked.
    #[test]
    fn recommended_needs_confirmation() {
        let lean = test_candidate(r"C:\x", Kind::Leftover, false, Verdict::Delete);
        assert_eq!(lean.verdict().0, Verdict::Delete); // still shown as the rule's lean
        assert!(!lean.recommended() && !lean.bulk_tick(), "unconfirmed lean must not be recommended");
        let mut agreed = lean.clone();
        agreed.ai = done(Verdict::Delete);
        assert!(agreed.recommended() && agreed.bulk_tick());
        let mut disagreed = lean.clone();
        disagreed.ai = done(Verdict::Keep);
        assert!(!disagreed.recommended());
        let mut user = lean.clone();
        user.user = Some(Verdict::Delete);
        assert!(user.recommended());
        let mut user_keep = agreed.clone();
        user_keep.user = Some(Verdict::Keep);
        assert!(!user_keep.recommended());
        let sure_rule = test_candidate(r"C:\y", Kind::Cache, true, Verdict::Delete);
        assert!(sure_rule.recommended() && sure_rule.bulk_tick());
        let mut gone = sure_rule.clone();
        gone.deleted = Some("done".into());
        assert!(!gone.recommended());
        let mut not_tickable = sure_rule.clone();
        not_tickable.tickable = false;
        assert!(!not_tickable.bulk_tick());
        let mut bin = test_candidate("::recycle-bin", Kind::RecycleBin, true, Verdict::Delete);
        bin.mode = Mode::EmptyRecycleBin;
        bin.targets.clear();
        assert!(bin.recommended(), "still a recommended verdict");
        assert!(!bin.bulk_tick(), "emptying the Recycle Bin is only ticked by hand");
    }

    /// P1-3: only the standard Temp folders are trusted (compared on disk).
    #[test]
    fn temp_must_be_standard() {
        let base = std::env::temp_dir().join(format!("disk-sweeper-test-temp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let local = base.join("Local");
        std::fs::create_dir_all(local.join("Temp")).unwrap();
        std::fs::create_dir_all(base.join("Elsewhere")).unwrap();
        let l = local.to_string_lossy().to_string();
        assert!(temp_is_standard(&format!(r"{l}\Temp"), &l));
        assert!(temp_is_standard(&format!(r"{l}\TEMP\"), &l), "case and trailing slash");
        assert!(temp_is_standard(r"C:\Windows\Temp", &l));
        assert!(!temp_is_standard(&base.join("Elsewhere").to_string_lossy(), &l));
        assert!(!temp_is_standard(&l, &l), "LOCALAPPDATA itself is not Temp");
        assert!(!temp_is_standard(r"C:\Users", &l));
        assert!(!temp_is_standard(&format!(r"{l}\Missing"), &l));
        // TEMP is often an 8.3 short path (C:\Users\JOHNSM~1\...): it still matches.
        let long = format!(r"{l}\Temp");
        let out = std::process::Command::new("cmd").arg("/c").arg(format!("for %I in ({long}) do @echo %~sI")).output().unwrap();
        let short = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !long.contains(' ') && !short.is_empty() && !short.eq_ignore_ascii_case(&long) {
            assert!(temp_is_standard(&short, &l), "{short}");
        }
        std::fs::remove_dir_all(&base).unwrap();
    }
}
