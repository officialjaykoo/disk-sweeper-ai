use std::path::PathBuf;

pub fn fmt_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", U[i])
    } else {
        format!("{v:.1} {}", U[i])
    }
}

pub fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Unix seconds -> local date string.
pub fn fmt_date(unix: u32) -> String {
    use chrono::TimeZone;
    if unix == 0 {
        return "-".into();
    }
    match chrono::Local.timestamp_opt(unix as i64, 0) {
        chrono::LocalResult::Single(t) => t.format("%Y-%m-%d").to_string(),
        _ => "-".into(),
    }
}

/// Windows FILETIME (100ns since 1601) -> unix seconds (0 if before 1970).
pub fn filetime_to_unix(ft: u64) -> u32 {
    const EPOCH_DIFF: u64 = 11_644_473_600;
    let secs = ft / 10_000_000;
    if secs <= EPOCH_DIFF {
        0
    } else {
        (secs - EPOCH_DIFF).min(u32::MAX as u64) as u32
    }
}

pub fn now_unix() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `C:\foo` -> `\\?\C:\foo` so reserved names (nul, con...) and long paths work.
pub fn verbatim(path: &str) -> PathBuf {
    if path.starts_with(r"\\?\") {
        PathBuf::from(path)
    } else {
        PathBuf::from(format!(r"\\?\{path}"))
    }
}

/// Where logs/ and cache/ live: C:\disk-sweeper if it exists, else next to the exe.
pub fn data_dir() -> PathBuf {
    let fixed = PathBuf::from(r"C:\disk-sweeper");
    if fixed.is_dir() {
        return fixed;
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn env_dir(var: &str) -> String {
    std::env::var(var).unwrap_or_default().trim_end_matches('\\').to_string()
}

pub fn is_admin() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

pub fn disk_space(root: &str) -> (u64, u64) {
    let w = to_wide(root);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            w.as_ptr(),
            &mut avail,
            &mut total,
            &mut free,
        );
    }
    (total, free)
}

pub fn recycle_bin_size(root: &str) -> u64 {
    use windows_sys::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
    let w = to_wide(root);
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        i64Size: 0,
        i64NumItems: 0,
    };
    let hr = unsafe { SHQueryRecycleBinW(w.as_ptr(), &mut info) };
    if hr == 0 {
        info.i64Size.max(0) as u64
    } else {
        0
    }
}

/// Relaunch this exe elevated ("Run as administrator"). Returns true if launched.
pub fn relaunch_as_admin() -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = to_wide(&exe.to_string_lossy());
    let verb = to_wide("runas");
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            exe.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    r as isize > 32
}
