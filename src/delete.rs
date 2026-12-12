//! Deletion of user-confirmed items only. Never follows links; skips locked files.
use crate::safety::safety;
use crate::stages::{Mode, Target};
use crate::util::{fmt_size, verbatim};
use crate::winclean::{self, Filter};
use std::fs;
use std::io::Write;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};

#[derive(Clone)]
pub struct DelItem {
    /// The candidate's key: results are matched back by key, never by list position.
    pub key: String,
    pub stage: u8,
    pub title: String,
    pub targets: Vec<Target>,
    pub mode: Mode,
    pub stop_service: Option<&'static str>,
    pub size: u64,
    pub verdict: String,
}

/// Live control of a delete run: Cancel button and progress counters.
#[derive(Default)]
pub struct Ctl {
    pub cancel: AtomicBool,
    pub freed: AtomicU64,
    pub files: AtomicU64,
    pub current: Mutex<String>,
}

impl Ctl {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

#[derive(Default, Clone)]
pub struct Stats {
    /// Bytes removed (permanent) or moved to the Recycle Bin (recycle mode).
    pub freed: u64,
    pub files: u64,
    pub failures: Vec<(String, String)>,
    ctl: Option<Arc<Ctl>>,
}

impl Stats {
    fn cancelled(&self) -> bool {
        self.ctl.as_ref().is_some_and(|c| c.cancelled())
    }
    fn bump(&mut self, bytes: u64, files: u64) {
        self.freed += bytes;
        self.files += files;
        if let Some(c) = &self.ctl {
            c.freed.fetch_add(bytes, Ordering::Relaxed);
            c.files.fetch_add(files, Ordering::Relaxed);
        }
    }
}

#[derive(Clone)]
pub struct DelOutcome {
    pub key: String,
    pub path: String,
    pub mode: Mode,
    pub stats: Stats,
    pub complete: bool,
    pub refused: Option<String>,
    pub cancelled: bool,
}

fn display(p: &Path) -> String {
    let s = p.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn describe(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(32) | Some(33) => tr!("del.locked"),
        Some(5) => tr!("del.denied"),
        _ => e.to_string(),
    }
}

fn clear_readonly(p: &Path) {
    if let Ok(md) = fs::symlink_metadata(p) {
        let mut perm = md.permissions();
        if perm.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = fs::set_permissions(p, perm);
        }
    }
}

/// Remove `p` (a verbatim path). Returns true if everything under it (and it, unless keep_root) is gone.
pub fn remove_tree(p: &Path, keep_root: bool, st: &mut Stats) -> bool {
    let md = match fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
        Err(e) => {
            st.failures.push((display(p), describe(&e)));
            return false;
        }
    };
    let attrs = md.file_attributes();
    let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
    let is_link = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;

    let remove_one = |st: &mut Stats, dir: bool| -> bool {
        let attempt = || if dir { fs::remove_dir(p) } else { fs::remove_file(p) };
        let mut r = attempt();
        if matches!(&r, Err(e) if e.raw_os_error() == Some(5)) {
            clear_readonly(p);
            r = attempt();
        }
        match r {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => {
                st.failures.push((display(p), describe(&e)));
                false
            }
        }
    };

    if is_link {
        // Junction / symlink: remove the link itself, never what it points to.
        if keep_root {
            return true;
        }
        return remove_one(st, is_dir);
    }
    if !is_dir {
        let ok = remove_one(st, false);
        if ok {
            st.bump(md.len(), 1);
        }
        return ok;
    }
    let mut all = true;
    match fs::read_dir(p) {
        Ok(rd) => {
            for e in rd {
                if st.cancelled() {
                    return false;
                }
                match e {
                    Ok(e) => all &= remove_tree(&e.path(), false, st),
                    Err(err) => {
                        st.failures.push((display(p), describe(&err)));
                        all = false;
                    }
                }
            }
        }
        Err(e) => {
            st.failures.push((display(p), describe(&e)));
            return false;
        }
    }
    if keep_root || !all {
        return all;
    }
    remove_one(st, true)
}

/// A junction / symbolic link is never entered: `root` itself must be a real folder.
fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

/// Delete only the files under `root` that `filter` accepts (any depth, never following links).
fn remove_filtered(root: &Path, filter: &Filter, now: u32, mode: Mode, st: &mut Stats) -> bool {
    if is_link(root) {
        st.failures.push((display(root), tr!("del.link_root")));
        return false;
    }
    let rd = match fs::read_dir(root) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
        Err(e) => {
            st.failures.push((display(root), describe(&e)));
            return false;
        }
    };
    let mut all = true;
    for e in rd.flatten() {
        if st.cancelled() {
            return false;
        }
        let p = e.path();
        let Ok(md) = fs::symlink_metadata(&p) else { continue };
        let attrs = md.file_attributes();
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            continue;
        }
        if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
            all &= remove_filtered(&p, filter, now, mode, st);
            continue;
        }
        let mt = crate::util::filetime_to_unix(md.last_write_time());
        if !filter.accepts(&e.file_name().to_string_lossy(), mt, now) {
            continue;
        }
        if mode == Mode::Recycle {
            match winclean::recycle(&display(&p)) {
                Ok(()) => st.bump(md.len(), 1),
                Err(err) => {
                    st.failures.push((display(&p), err));
                    all = false;
                }
            }
        } else {
            all &= remove_tree(&p, false, st);
        }
    }
    all
}

/// Move a target to the Recycle Bin (the whole folder, or each child when keep_root).
fn recycle_target(t: &Target, st: &mut Stats) -> bool {
    let vp = verbatim(&t.path);
    if is_link(&vp) {
        st.failures.push((t.path.clone(), tr!("del.link_root")));
        return false;
    }
    let paths: Vec<PathBuf> = if t.keep_root {
        match fs::read_dir(&vp) {
            Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(e) => {
                st.failures.push((t.path.clone(), describe(&e)));
                return false;
            }
        }
    } else {
        vec![vp]
    };
    let mut all = true;
    for p in paths {
        if st.cancelled() {
            return false;
        }
        let d = display(&p);
        if is_link(&p) {
            // What the Shell does with a junction is not certain: leave links in place.
            st.failures.push((d, tr!("del.link_left")));
            all = false;
            continue;
        }
        let before = winclean::measure(&d, &Filter::All);
        if !before.exists {
            continue;
        }
        match winclean::recycle(&d) {
            Ok(()) => st.bump(before.size, before.files as u64),
            Err(e) => {
                // Partial moves happen when some files are locked: count what actually left.
                let after = winclean::measure(&d, &Filter::All);
                st.bump(before.size.saturating_sub(after.size), before.files.saturating_sub(after.files) as u64);
                st.failures.push((d, e));
                all = false;
            }
        }
    }
    all
}

fn delete_target(t: &Target, mode: Mode, st: &mut Stats) -> bool {
    match (&t.filter, mode) {
        (Filter::All, Mode::Recycle) => recycle_target(t, st),
        (Filter::All, _) => remove_tree(&verbatim(&t.path), t.keep_root, st),
        (f, m) => remove_filtered(&verbatim(&t.path), f, crate::util::now_unix(), m, st),
    }
}

/// Programs that keep caches open: path fragment (lowercase) -> (process names, display name).
const CACHE_OWNERS: &[(&str, &[&str], &str)] = &[
    (r"\microsoft\edge\", &["msedge"], "Microsoft Edge"),
    (r"\google\chrome\", &["chrome"], "Google Chrome"),
    (r"\mozilla\firefox\", &["firefox"], "Firefox"),
    (r"\bravesoftware\", &["brave"], "Brave"),
    (r"\roaming\code\", &["code"], "VS Code"),
    (r"\roaming\code - insiders\", &["code - insiders"], "VS Code Insiders"),
    (r"\roaming\cursor\", &["cursor"], "Cursor"),
    (r"\roaming\windsurf\", &["windsurf"], "Windsurf"),
    (r"\roaming\antigravity", &["antigravity"], "Antigravity"),
    (r"\roaming\vscodium\", &["vscodium"], "VSCodium"),
    (r"\discord\", &["discord"], "Discord"),
    (r"\slack\", &["slack"], "Slack"),
    (r"\microsoft\teams\", &["teams", "ms-teams"], "Microsoft Teams"),
    (r"\packages\msteams_", &["ms-teams"], "Microsoft Teams"),
    (r"\spotify\", &["spotify"], "Spotify"),
    (r"\jetbrains\", &["idea64", "pycharm64", "webstorm64", "rider64", "clion64", "goland64", "rustrover64"], "JetBrains IDE"),
    (r"\google\androidstudio", &["studio64"], "Android Studio"),
    (r"\.gradle\", &["java", "studio64"], "Gradle / Android Studio"),
];

/// Never asked to close these, even if a folder name matches.
const SYSTEM_PROCS: &[&str] = &[
    "explorer", "svchost", "system", "registry", "csrss", "wininit", "winlogon", "services", "lsass", "dwm",
    "runtimebroker", "searchhost", "startmenuexperiencehost", "shellexperiencehost", "textinputhost", "ctfmon",
    "sihost", "taskhostw", "conhost", "disk-sweeper", "disk-sweeper-ai", "microsoft", "windows", "packages",
];

/// Running programs that hold caches inside the given targets ("VS Code (code.exe)").
pub fn running_programs<'a>(targets: impl Iterator<Item = &'a Target>) -> Vec<String> {
    let procs = crate::env::processes();
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    for t in targets {
        let p = format!("{}\\", crate::safety::norm(&t.path));
        for (frag, exes, name) in CACHE_OWNERS {
            if p.contains(frag) {
                for e in exes.iter().filter(|e| procs.contains(**e)) {
                    add(format!("{name} ({e}.exe)"));
                }
            }
        }
        // Generic: the first folder under AppData\Local|Roaming|LocalLow named like a running program.
        let comps: Vec<&str> = p.split('\\').filter(|c| !c.is_empty()).collect();
        if let Some(i) = comps.iter().position(|c| *c == "appdata") {
            if let Some(app) = comps.get(i + 2) {
                let n = crate::env::norm_name(app);
                if n.len() >= 3 && !SYSTEM_PROCS.contains(&n.as_str()) {
                    for pr in procs.iter().filter(|pr| crate::env::norm_name(pr) == n && !SYSTEM_PROCS.contains(&pr.as_str())) {
                        add(format!("{app} ({pr}.exe)"));
                    }
                }
            }
        }
    }
    out
}

static DRY_RUN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `--dry-run`: go through the whole flow and log, but remove nothing.
pub fn set_dry_run() {
    DRY_RUN.store(true, std::sync::atomic::Ordering::SeqCst);
}
pub fn dry_run() -> bool {
    DRY_RUN.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn log_dir() -> PathBuf {
    if let Ok(d) = std::env::var("DISK_SWEEPER_LOG_DIR") {
        return PathBuf::from(d);
    }
    crate::util::data_dir().join("logs")
}

/// Both safety gates for one target: the path rules, then the real disk (links, final path).
fn check_target(t: &Target) -> Result<(), String> {
    safety().can_delete(&t.path, t.keep_root)?;
    safety().check_on_disk(&t.path, t.keep_root)
}

/// A new log file that no other run uses (milliseconds + process id, never overwritten).
fn open_log(dir: &Path) -> std::io::Result<(fs::File, PathBuf)> {
    fs::create_dir_all(dir)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
    let pid = std::process::id();
    let mut last = None;
    for n in 0..100 {
        let name = if n == 0 { format!("delete-{stamp}-{pid}.log") } else { format!("delete-{stamp}-{pid}-{n}.log") };
        let p = dir.join(name);
        match fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(f) => return Ok((f, p)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free log file name")))
}

/// Delete confirmed items one by one, writing a log. `progress(i, outcome)` after each item.
/// Order: empty the Recycle Bin first (so recycled items of this run are not purged with it),
/// then each item; a service named by an item is stopped before and restarted after it.
/// `ctl.cancel` stops at the next file; the remaining items are reported as cancelled.
/// Nothing is deleted without a log: if the log cannot be written, every item is refused, and
/// each item's "start" line is on disk before anything of it is touched.
pub fn run(items: &[DelItem], ctl: Arc<Ctl>, progress: impl FnMut(usize, &DelOutcome)) -> (Vec<DelOutcome>, PathBuf) {
    run_in(&log_dir(), items, ctl, progress)
}

fn run_in(dir: &Path, items: &[DelItem], ctl: Arc<Ctl>, mut progress: impl FnMut(usize, &DelOutcome)) -> (Vec<DelOutcome>, PathBuf) {
    let (mut log, log_path, log_error) = match open_log(dir) {
        Ok((f, p)) => (Some(f), p, None),
        Err(e) => (None, dir.to_path_buf(), Some(e.to_string())),
    };
    // Returns false if the line did not reach the disk.
    let mut w = |s: String| -> bool {
        match log.as_mut() {
            Some(f) => writeln!(f, "{s}").and_then(|_| f.flush()).and_then(|_| f.sync_data()).is_ok(),
            None => false,
        }
    };
    w("time\tresult\tstage\tmode\tverdict\tsize\tfreed\tpath".into());
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| if items[i].mode == Mode::EmptyRecycleBin { 0 } else { 1 });
    let mut outcomes = Vec::new();
    for (n, &i) in order.iter().enumerate() {
        let it = &items[i];
        let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let mut st = Stats { ctl: Some(ctl.clone()), ..Default::default() };
        let mut refused = None;
        let mut complete = true;
        let mut notes = Vec::new();
        *ctl.current.lock().unwrap() = it.title.clone();
        let skipped_by_cancel = ctl.cancelled();
        let logged = !skipped_by_cancel && log_error.is_none() && {
            let mut ok = w(format!("{time}\tSTART\t{}\t{}\t{}\t{}\t\t{}", it.stage, it.mode.label(), it.verdict, it.size, it.title));
            for t in &it.targets {
                ok &= w(format!("\t\tstart target: {}{}{}", t.path, if t.keep_root { " (contents only)" } else { "" }, t.filter.describe()));
            }
            ok
        };
        if skipped_by_cancel {
            refused = Some(tr!("del.cancelled"));
            complete = false;
        } else if !logged {
            let why = log_error.clone().unwrap_or_else(|| tr!("del.log_write_failed"));
            refused = Some(tr!("del.no_log", path = log_path.display(), why = why));
            complete = false;
        } else if it.mode == Mode::EmptyRecycleBin {
            if dry_run() {
                refused = Some(tr!("del.dry_run"));
                complete = false;
            } else {
                match winclean::empty_recycle_bin() {
                    Ok(()) => st.bump(it.size, 0),
                    Err(e) => {
                        st.failures.push(("Recycle Bin".into(), e));
                        complete = false;
                    }
                }
            }
        } else {
            // Every target must pass the safety gate, or the whole item is refused.
            for t in &it.targets {
                if let Err(why) = check_target(t) {
                    refused = Some(format!("{}: {why}", t.path));
                    break;
                }
            }
            if refused.is_none() && dry_run() {
                refused = Some(tr!("del.dry_run"));
            }
            if refused.is_some() {
                complete = false;
            } else {
                let mut stopped = false;
                if let Some(svc) = it.stop_service {
                    let (ok, out) = winclean::stop_service(svc);
                    // "not started" is fine too
                    stopped = ok;
                    notes.push(format!("net stop {svc}: {}", if ok { "ok".into() } else { out.lines().next().unwrap_or("").to_string() }));
                }
                for t in &it.targets {
                    // Checked again right before acting: the disk may have changed meanwhile.
                    if let Err(why) = check_target(t) {
                        st.failures.push((t.path.clone(), why));
                        complete = false;
                        continue;
                    }
                    complete &= delete_target(t, it.mode, &mut st);
                }
                if let (Some(svc), true) = (it.stop_service, stopped) {
                    let (ok, out) = winclean::start_service(svc);
                    notes.push(format!("net start {svc}: {}", if ok { "ok".into() } else { out.lines().next().unwrap_or("").to_string() }));
                }
            }
        }
        let cancelled = skipped_by_cancel || (refused.is_none() && !complete && ctl.cancelled());
        let result = match (&refused, complete) {
            _ if cancelled => "CANCELLED",
            (Some(_), _) => "REFUSED",
            (None, true) if it.mode == Mode::Recycle => "recycled",
            (None, true) => "deleted",
            (None, false) if st.files > 0 => "partial",
            _ => "failed",
        };
        w(format!("{time}\t{result}\t{}\t{}\t{}\t{}\t{}\t{}", it.stage, it.mode.label(), it.verdict, it.size, st.freed, it.title));
        for t in &it.targets {
            w(format!(
                "\t\ttarget: {}{}{}",
                t.path,
                if t.keep_root { " (contents only)" } else { "" },
                t.filter.describe()
            ));
        }
        for note in notes {
            w(format!("\t\t{note}"));
        }
        if let Some(r) = &refused {
            w(format!("\t\trefused: {r}"));
        }
        for (p, e) in &st.failures {
            w(format!("\t\tskipped: {p}\t{e}"));
        }
        st.ctl = None;
        let o = DelOutcome { key: it.key.clone(), path: it.title.clone(), mode: it.mode, stats: st, complete, refused, cancelled };
        progress(n, &o);
        outcomes.push(o);
    }
    let freed: u64 = outcomes.iter().filter(|o| o.mode != Mode::Recycle).map(|o| o.stats.freed).sum();
    let recycled: u64 = outcomes.iter().filter(|o| o.mode == Mode::Recycle).map(|o| o.stats.freed).sum();
    w(format!("# total freed: {} ({freed} bytes); moved to Recycle Bin: {} ({recycled} bytes)", fmt_size(freed), fmt_size(recycled)));
    (outcomes, log_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn deletes_throwaway_folder_safely() {
        let base = std::env::temp_dir().join(format!("disk-sweeper-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        std::env::set_var("DISK_SWEEPER_LOG_DIR", base.join("logs"));
        let victim = base.join("victim");
        let outside = base.join("outside");
        fs::create_dir_all(victim.join("sub")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"must survive").unwrap();
        fs::write(victim.join("a.txt"), b"aaaa").unwrap();
        fs::write(victim.join("sub").join("b.bin"), vec![0u8; 4096]).unwrap();
        // Reserved device names only work through \\?\ paths.
        let vb = verbatim(&victim.to_string_lossy());
        fs::write(vb.join("nul"), b"reserved").unwrap();
        fs::write(vb.join("con.txt"), b"reserved").unwrap();
        let ro = victim.join("readonly.txt");
        fs::write(&ro, b"ro").unwrap();
        let mut perm = fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&ro, perm).unwrap();
        // Junction pointing outside the victim folder: must not be followed.
        let st = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(victim.join("link"))
            .arg(&outside)
            .output()
            .unwrap();
        assert!(st.status.success(), "mklink failed");
        // Locked file: held open with no sharing.
        let locked = victim.join("locked.txt");
        fs::write(&locked, b"locked").unwrap();
        let guard = fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();

        let path = victim.to_string_lossy().to_string();
        let item = item(vec![Target { path: path.clone(), keep_root: false, filter: Filter::All }], Mode::Permanent);
        let (out, log) = run(std::slice::from_ref(&item), Arc::default(), |_, _| {});
        let o = &out[0];
        assert!(o.refused.is_none(), "refused: {:?}", o.refused);
        assert!(!o.complete);
        assert_eq!(o.stats.failures.len(), 1, "{:?}", o.stats.failures); // only the locked file
        assert!(locked.exists());
        assert!(outside.join("keep.txt").exists(), "junction target was touched!");
        assert!(!victim.join("a.txt").exists());
        assert!(!vb.join("nul").exists());
        assert!(!ro.exists());
        assert!(!victim.join("link").exists());
        assert!(log.exists());

        drop(guard);
        let (out, _) = run(&[item], Arc::default(), |_, _| {});
        assert!(out[0].complete, "{:?}", out[0].stats.failures);
        assert!(!victim.exists());
        assert!(outside.join("keep.txt").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    fn item(targets: Vec<Target>, mode: Mode) -> DelItem {
        DelItem { key: "test".into(), stage: 9, title: "test".into(), targets, mode, stop_service: None, size: 0, verdict: "test".into() }
    }

    #[test]
    fn refuses_protected() {
        std::env::set_var("DISK_SWEEPER_LOG_DIR", std::env::temp_dir().join("disk-sweeper-test-logs"));
        // Only paths the safety gate refuses (never a deletable real folder).
        for (p, keep) in [(r"C:\Windows\System32", true), (r"C:\Windows\Installer", true), (r"C:\Windows\Temp", false), (r"C:\marmot", false)] {
            let it = item(vec![Target { path: p.into(), keep_root: keep, filter: Filter::All }], Mode::Permanent);
            let (out, _) = run(&[it], Arc::default(), |_, _| {});
            assert!(out[0].refused.is_some(), "{p} was not refused");
        }
        // One bad target refuses the whole item.
        let it = item(
            vec![
                Target { path: std::env::temp_dir().join("disk-sweeper-nonexistent-x").to_string_lossy().into(), keep_root: false, filter: Filter::All },
                Target { path: r"C:\Windows\System32\drivers".into(), keep_root: true, filter: Filter::All },
            ],
            Mode::Permanent,
        );
        let (out, _) = run(&[it], Arc::default(), |_, _| {});
        assert!(out[0].refused.is_some());
    }

    #[test]
    fn cancel_stops_and_reports() {
        let base = std::env::temp_dir().join(format!("disk-sweeper-test-c-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        std::env::set_var("DISK_SWEEPER_LOG_DIR", base.join("logs"));
        let a = base.join("a");
        let b = base.join("b");
        for d in [&a, &b] {
            fs::create_dir_all(d).unwrap();
            for i in 0..20 {
                fs::write(d.join(format!("f{i}.tmp")), b"x").unwrap();
            }
        }
        let t = |p: &PathBuf| Target { path: p.to_string_lossy().into(), keep_root: false, filter: Filter::All };
        // Cancel pressed after the first item: the second one is not touched.
        let ctl = Arc::new(Ctl::default());
        let c2 = ctl.clone();
        let (out, _) = run(&[item(vec![t(&a)], Mode::Permanent), item(vec![t(&b)], Mode::Permanent)], ctl.clone(), move |_, _| {
            c2.cancel.store(true, Ordering::Relaxed)
        });
        assert!(out[0].complete && !a.exists());
        assert!(out[1].cancelled && out[1].refused.is_some());
        assert_eq!(fs::read_dir(&b).unwrap().count(), 20, "cancelled item was touched");
        assert_eq!(ctl.files.load(Ordering::Relaxed), 20);
        // Cancel already set: remove_tree stops before the first file.
        let ctl = Arc::new(Ctl::default());
        ctl.cancel.store(true, Ordering::Relaxed);
        let mut st = Stats { ctl: Some(ctl), ..Default::default() };
        assert!(!remove_tree(&verbatim(&b.to_string_lossy()), false, &mut st));
        assert_eq!(fs::read_dir(&b).unwrap().count(), 20);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn filtered_and_recycle_on_throwaway_folder() {
        let base = std::env::temp_dir().join(format!("disk-sweeper-test-f-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        std::env::set_var("DISK_SWEEPER_LOG_DIR", base.join("logs"));
        let logs = base.join("app").join("logs");
        fs::create_dir_all(logs.join("sub")).unwrap();
        let old = logs.join("old.log");
        let new = logs.join("new.log");
        let other = logs.join("sub").join("old.txt");
        let nested_old = logs.join("sub").join("deep.log");
        for f in [&old, &new, &other, &nested_old] {
            fs::write(f, b"log line").unwrap();
        }
        // Age two of them by 60 days.
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 86400);
        for f in [&old, &other, &nested_old] {
            fs::File::options().write(true).open(f).unwrap().set_modified(past).unwrap();
        }
        let filter = Filter::OlderThan { days: 30, exts: vec![".log".into()] };
        let it = item(vec![Target { path: logs.to_string_lossy().into(), keep_root: true, filter }], Mode::Permanent);
        let (out, _) = run(&[it], Arc::default(), |_, _| {});
        assert!(out[0].complete && out[0].refused.is_none(), "{:?} {:?}", out[0].refused, out[0].stats.failures);
        assert!(!old.exists() && !nested_old.exists());
        assert!(new.exists() && other.exists(), "filter deleted too much");
        assert!(logs.exists());

        // Recycle mode, contents only: lands in the real Recycle Bin (throwaway test data only).
        let rb = base.join("recycle-me");
        fs::create_dir_all(rb.join("inner")).unwrap();
        fs::write(rb.join("inner").join("x.bin"), vec![1u8; 1000]).unwrap();
        fs::write(rb.join("y.txt"), b"y").unwrap();
        let it = item(vec![Target { path: rb.to_string_lossy().into(), keep_root: true, filter: Filter::All }], Mode::Recycle);
        let (out, _) = run(&[it], Arc::default(), |_, _| {});
        assert!(out[0].complete, "{:?}", out[0].stats.failures);
        assert_eq!(out[0].stats.freed, 1001);
        assert!(rb.exists() && fs::read_dir(&rb).unwrap().next().is_none());
        fs::remove_dir_all(&base).unwrap();
    }

    fn junction(link: &Path, target: &Path) {
        let out = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(out.status.success(), "mklink failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn t(p: &Path, keep_root: bool, filter: Filter) -> Target {
        Target { path: p.to_string_lossy().into(), keep_root, filter }
    }

    /// P0-2: a path that became a junction after the scan, a junction in the middle of the path,
    /// and a junction as the target root are all refused; nothing outside is touched.
    #[test]
    fn junction_swapped_in_after_scan_is_refused() {
        let base = std::env::temp_dir().join(format!("disk-sweeper-test-sw-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let outside = base.join("outside");
        fs::create_dir_all(outside.join("deep")).unwrap();
        fs::write(outside.join("keep.txt"), b"must survive").unwrap();
        fs::write(outside.join("deep").join("old.log"), b"must survive").unwrap();
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(90 * 86400);
        fs::File::options().write(true).open(outside.join("deep").join("old.log")).unwrap().set_modified(past).unwrap();
        let count = || fs::read_dir(&outside).unwrap().count();

        // At scan time "cache" is a real folder; before the delete it is swapped for a junction.
        let cache = base.join("app").join("cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("x.tmp"), b"x").unwrap();
        let logs = base.join("logs");
        let modes = [
            (Filter::All, Mode::Permanent, true),
            (Filter::All, Mode::Permanent, false),
            (Filter::All, Mode::Recycle, true),
            (Filter::All, Mode::Recycle, false),
            (Filter::OlderThan { days: 30, exts: vec![".log".into()] }, Mode::Permanent, true),
            (Filter::OlderThan { days: 30, exts: vec![".log".into()] }, Mode::Recycle, true),
        ];
        let items: Vec<DelItem> = modes.iter().map(|(f, m, keep)| item(vec![t(&cache, *keep, f.clone())], *m)).collect();
        fs::remove_dir_all(&cache).unwrap();
        junction(&cache, &outside);
        for it in &items {
            let (out, _) = run_in(&logs, std::slice::from_ref(it), Arc::default(), |_, _| {});
            let why = out[0].refused.clone().unwrap_or_default();
            assert!(why.contains("junction"), "{:?} {:?}: not refused ({why})", it.mode, it.targets[0].filter);
            assert_eq!(out[0].stats.freed, 0);
        }
        assert!(cache.exists(), "the link itself is left alone");
        // Junction in the middle of the path: app2 -> app, target app2\cache\deep.
        junction(&base.join("app2"), &base.join("app"));
        let it = item(vec![t(&base.join("app2").join("cache").join("deep"), true, Filter::All)], Mode::Permanent);
        let (out, _) = run_in(&logs, &[it], Arc::default(), |_, _| {});
        assert!(out[0].refused.as_deref().is_some_and(|r| r.contains("junction")), "{:?}", out[0].refused);
        assert_eq!(count(), 2);
        assert!(outside.join("keep.txt").exists() && outside.join("deep").join("old.log").exists(), "junction target was touched!");

        // The engine's own root checks (second line of defence, below the gate).
        let mut st = Stats::default();
        assert!(!remove_filtered(&verbatim(&cache.to_string_lossy()), &Filter::All, crate::util::now_unix(), Mode::Permanent, &mut st));
        assert!(!recycle_target(&t(&cache, true, Filter::All), &mut st));
        assert_eq!(st.failures.len(), 2);
        assert!(outside.join("deep").join("old.log").exists());

        // Recycle, contents only: a junction among the children is left in place, not followed.
        let rb = base.join("rb");
        fs::create_dir_all(&rb).unwrap();
        fs::write(rb.join("y.txt"), b"y").unwrap();
        junction(&rb.join("link"), &outside);
        let (out, _) = run_in(&logs, &[item(vec![t(&rb, true, Filter::All)], Mode::Recycle)], Arc::default(), |_, _| {});
        assert!(out[0].refused.is_none(), "{:?}", out[0].refused);
        assert!(!out[0].complete && out[0].stats.files == 1 && !rb.join("y.txt").exists());
        assert!(rb.join("link").exists() && outside.join("keep.txt").exists());
        fs::remove_dir_all(&base).unwrap();
        assert!(!outside.exists());
    }

    /// P1-5: no log, no delete; each item's start line is on disk first; log names never collide.
    #[test]
    fn log_is_required_and_written_first() {
        let base = std::env::temp_dir().join(format!("disk-sweeper-test-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let victim = base.join("victim");
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join("a.txt"), b"a").unwrap();
        // The log folder cannot be created (a file is in the way): everything is refused.
        let blocker = base.join("not-a-dir");
        fs::write(&blocker, b"file").unwrap();
        let it = item(vec![t(&victim, false, Filter::All)], Mode::Permanent);
        let (out, _) = run_in(&blocker.join("logs"), std::slice::from_ref(&it), Arc::default(), |_, _| {});
        assert!(out[0].refused.is_some() && !out[0].complete);
        assert!(victim.join("a.txt").exists(), "deleted without a log");

        // With a log: a START line for the item comes before its result line.
        let logs = base.join("logs");
        let mut seen = Vec::new();
        let (out, log) = run_in(&logs, &[it], Arc::default(), |_, o| seen.push(o.complete));
        assert!(out[0].complete && !victim.exists());
        let text = fs::read_to_string(&log).unwrap();
        let start = text.find("\tSTART\t").expect("no start line");
        let done = text.find("\tdeleted\t").expect("no result line");
        assert!(start < done, "{text}");
        assert!(text.contains("start target:"));
        // Two runs in the same second get different files; neither is overwritten.
        let (_, l1) = run_in(&logs, &[], Arc::default(), |_, _| {});
        let (_, l2) = run_in(&logs, &[], Arc::default(), |_, _| {});
        assert_ne!(l1, l2);
        assert!(l1.exists() && l2.exists() && log.exists());
        fs::remove_dir_all(&base).unwrap();
    }
}
