//! Windows-specific cleanup helpers: filesystem measuring, services, Recycle Bin, and the
//! tier (b) official commands (Storage cleanup, DISM, powercfg).
use crate::env::CREATE_NO_WINDOW;
use crate::util::{filetime_to_unix, to_wide, verbatim};
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    All,
    /// File-name globs (e.g. thumbcache_*.db), any depth.
    Names(Vec<String>),
    /// Files whose name ends with one of `exts` and are older than `days`.
    OlderThan { days: u32, exts: Vec<String> },
}

impl Filter {
    pub fn accepts(&self, name: &str, mtime: u32, now: u32) -> bool {
        match self {
            Filter::All => true,
            Filter::Names(g) => g.iter().any(|p| crate::reference::glob(p, name)),
            Filter::OlderThan { days, exts } => {
                let l = name.to_lowercase();
                mtime > 0 && mtime + days * 86400 < now && exts.iter().any(|e| l.ends_with(e.as_str()) || l.contains(&format!("{e}.")))
            }
        }
    }
    pub fn describe(&self) -> String {
        match self {
            Filter::All => String::new(),
            Filter::Names(g) => format!(" [{}]", g.join(", ")),
            Filter::OlderThan { days, exts } => format!(" [{}]", tr!("filter.older", exts = exts.join(" "), days = crate::settings::count(*days as u64, crate::settings::Noun::Day))),
        }
    }
}

#[derive(Default, Clone, Copy, Debug)]
pub struct Measure {
    pub size: u64,
    pub files: u32,
    pub mtime: u32,
    pub exists: bool,
    pub denied: bool,
}

/// Size of a path on disk (not from the tree). Never follows links.
pub fn measure(path: &str, filter: &Filter) -> Measure {
    let mut m = Measure::default();
    let now = crate::util::now_unix();
    fn rec(p: &std::path::Path, filter: &Filter, now: u32, m: &mut Measure, depth: u32) {
        let rd = match std::fs::read_dir(p) {
            Ok(r) => r,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    m.denied = true;
                }
                return;
            }
        };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            let attrs = md.file_attributes();
            let is_link = attrs & 0x400 != 0;
            if md.is_dir() {
                if !is_link && depth < 64 {
                    rec(&e.path(), filter, now, m, depth + 1);
                }
                continue;
            }
            let mt = md.last_write_time();
            let mt = filetime_to_unix(mt);
            if filter.accepts(&e.file_name().to_string_lossy(), mt, now) {
                m.size += md.len();
                m.files += 1;
                m.mtime = m.mtime.max(mt);
            }
        }
    }
    let vp = verbatim(path);
    match std::fs::symlink_metadata(&vp) {
        Ok(md) => {
            m.exists = true;
            if md.is_dir() {
                rec(&vp, filter, now, &mut m, 0);
            } else {
                m.size = md.len();
                m.files = 1;
                m.mtime = filetime_to_unix(md.last_write_time());
            }
        }
        Err(e) => {
            m.denied = e.kind() == std::io::ErrorKind::PermissionDenied;
        }
    }
    m
}

/// Size of a single file without opening it (works for hiberfil.sys without admin).
pub fn file_size(path: &str) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA};
    let w = to_wide(path);
    let mut d: WIN32_FILE_ATTRIBUTE_DATA = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileAttributesExW(w.as_ptr(), GetFileExInfoStandard, &mut d as *mut _ as *mut _) };
    if ok == 0 {
        // Fall back to a directory listing of the root (FindFirstFile needs no handle on the file).
        let parent = std::path::Path::new(path).parent()?;
        let name = std::path::Path::new(path).file_name()?.to_string_lossy().to_lowercase();
        return std::fs::read_dir(parent)
            .ok()?
            .flatten()
            .find(|e| e.file_name().to_string_lossy().to_lowercase() == name)
            .and_then(|e| e.metadata().ok())
            .map(|m| m.len());
    }
    Some(((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64)
}

fn run(cmd: &str, args: &[&str]) -> (bool, String) {
    match Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).to_string();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            (o.status.success(), s.trim().to_string())
        }
        Err(e) => (false, e.to_string()),
    }
}

/// `net stop <svc>` (waits until stopped). Needs admin.
pub fn stop_service(svc: &str) -> (bool, String) {
    run("net", &["stop", svc])
}
pub fn start_service(svc: &str) -> (bool, String) {
    run("net", &["start", svc])
}

/// Empty the Recycle Bin of C: (permanent).
pub fn empty_recycle_bin() -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND};
    let root = to_wide("C:\\");
    let hr = unsafe {
        SHEmptyRecycleBinW(std::ptr::null_mut(), root.as_ptr(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND)
    };
    // S_OK, or E_UNEXPECTED when it was already empty.
    if hr == 0 || hr as u32 == 0x8000_FFFF {
        Ok(())
    } else {
        Err(format!("SHEmptyRecycleBin failed (0x{:08X})", hr as u32))
    }
}

/// Move one path to the Recycle Bin (Shell, with undo). Warns the user if it is too big to recycle.
pub fn recycle(path: &str) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE,
        SHFILEOPSTRUCTW,
    };
    let mut from: Vec<u16> = path.encode_utf16().collect();
    from.push(0);
    from.push(0); // double-NUL terminated list
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 {
        return Err(match r {
            0x20 | 0x78 => tr!("del.locked_or_denied"),
            _ => tr!("del.shell_failed", code = format!("0x{r:X}")),
        });
    }
    if op.fAnyOperationsAborted != 0 {
        return Err(tr!("del.cancelled"));
    }
    Ok(())
}

/// Tier (b) official tools.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Official {
    StorageSettings,
    DiskCleanup,
    DismAnalyze,
    DismCleanup,
    HibernateOff,
}

impl Official {
    pub fn needs_admin(self) -> bool {
        matches!(self, Official::DismAnalyze | Official::DismCleanup | Official::HibernateOff)
    }
    pub fn command_line(self) -> &'static str {
        match self {
            Official::StorageSettings => "ms-settings:storagesense",
            Official::DiskCleanup => "cleanmgr.exe /d C:",
            Official::DismAnalyze => "DISM /Online /Cleanup-Image /AnalyzeComponentStore",
            Official::DismCleanup => "DISM /Online /Cleanup-Image /StartComponentCleanup",
            Official::HibernateOff => "powercfg -h off",
        }
    }
    /// Runs the tool. UI tools just open; the others return their output.
    pub fn run(self) -> (bool, String) {
        match self {
            Official::StorageSettings => {
                let ok = shell_open("ms-settings:storagesense");
                (ok, tr!("official.opened_storage"))
            }
            Official::DiskCleanup => match Command::new("cleanmgr.exe").args(["/d", "C:"]).spawn() {
                Ok(_) => (true, tr!("official.opened_cleanmgr")),
                Err(e) => (false, e.to_string()),
            },
            Official::DismAnalyze => run("dism.exe", &["/Online", "/Cleanup-Image", "/AnalyzeComponentStore"]),
            Official::DismCleanup => run("dism.exe", &["/Online", "/Cleanup-Image", "/StartComponentCleanup"]),
            Official::HibernateOff => run("powercfg.exe", &["-h", "off"]),
        }
    }
}

pub fn shell_open(target: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let t = to_wide(target);
    let verb = to_wide("open");
    let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), t.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    r as isize > 32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters() {
        let now = 2_000_000_000;
        let f = Filter::OlderThan { days: 30, exts: vec![".log".into()] };
        assert!(f.accepts("app.log", now - 40 * 86400, now));
        assert!(f.accepts("app.log.1", now - 40 * 86400, now));
        assert!(!f.accepts("app.log", now - 5 * 86400, now));
        assert!(!f.accepts("app.txt", now - 40 * 86400, now));
        let g = Filter::Names(vec!["thumbcache_*.db".into()]);
        assert!(g.accepts("thumbcache_256.db", 0, now));
        assert!(!g.accepts("iconcache_256.db", 0, now));
    }
}
