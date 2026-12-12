//! Deletion of user-confirmed items only. Never follows links; skips locked files.
use crate::safety::safety;
use crate::util::{fmt_size, verbatim};
use std::fs;
use std::io::Write;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};

#[derive(Clone)]
pub struct DelItem {
    pub cand: usize,
    pub path: String,
    pub size: u64,
    pub verdict: String,
    pub keep_root: bool,
}

#[derive(Default, Clone)]
pub struct Stats {
    pub freed: u64,
    pub files: u64,
    pub failures: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct DelOutcome {
    pub cand: usize,
    pub path: String,
    pub stats: Stats,
    pub complete: bool,
    pub refused: Option<String>,
}

fn display(p: &Path) -> String {
    let s = p.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn describe(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(32) | Some(33) => "locked (in use by another program)".into(),
        Some(5) => "access denied".into(),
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
            st.freed += md.len();
            st.files += 1;
        }
        return ok;
    }
    let mut all = true;
    match fs::read_dir(p) {
        Ok(rd) => {
            for e in rd {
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

/// Delete confirmed items one by one, writing a log. `progress(i, outcome)` after each item.
pub fn run(items: &[DelItem], mut progress: impl FnMut(usize, &DelOutcome)) -> (Vec<DelOutcome>, PathBuf) {
    let dir = log_dir();
    let _ = fs::create_dir_all(&dir);
    let log_path = dir.join(format!("delete-{}.log", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let mut log = fs::File::create(&log_path).ok();
    let mut w = |s: String| {
        if let Some(f) = log.as_mut() {
            let _ = writeln!(f, "{s}");
        }
    };
    w("time\tresult\tverdict\tsize\tfreed\tpath".into());
    let mut outcomes = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let mut st = Stats::default();
        let (complete, refused) = match safety().can_delete(&it.path) {
            Err(why) => (false, Some(why)),
            Ok(()) if dry_run() => (false, Some("dry run: nothing deleted".to_string())),
            Ok(()) => (remove_tree(&verbatim(&it.path), it.keep_root, &mut st), None),
        };
        let result = match (&refused, complete) {
            (Some(_), _) => "REFUSED",
            (None, true) => "deleted",
            (None, false) if st.files > 0 => "partial",
            _ => "failed",
        };
        w(format!(
            "{time}\t{result}\t{}\t{}\t{}\t{}{}",
            it.verdict,
            it.size,
            st.freed,
            it.path,
            if it.keep_root { " (contents only)" } else { "" }
        ));
        if let Some(r) = &refused {
            w(format!("\t\trefused: {r}"));
        }
        for (p, e) in &st.failures {
            w(format!("\t\tskipped: {p}\t{e}"));
        }
        let o = DelOutcome { cand: it.cand, path: it.path.clone(), stats: st, complete, refused };
        progress(i, &o);
        outcomes.push(o);
    }
    let freed: u64 = outcomes.iter().map(|o| o.stats.freed).sum();
    w(format!("# total freed: {} ({freed} bytes)", fmt_size(freed)));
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
        let item = DelItem { cand: 0, path: path.clone(), size: 0, verdict: "test".into(), keep_root: false };
        let (out, log) = run(std::slice::from_ref(&item), |_, _| {});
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
        let (out, _) = run(&[item], |_, _| {});
        assert!(out[0].complete, "{:?}", out[0].stats.failures);
        assert!(!victim.exists());
        assert!(outside.join("keep.txt").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn refuses_protected() {
        std::env::set_var("DISK_SWEEPER_LOG_DIR", std::env::temp_dir().join("disk-sweeper-test-logs"));
        let item = DelItem { cand: 0, path: r"C:\Windows\Temp".into(), size: 0, verdict: "x".into(), keep_root: true };
        let (out, _) = run(&[item], |_, _| {});
        assert!(out[0].refused.is_some());
    }
}
