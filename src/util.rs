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

/// Quote one argument for a Windows command line (CommandLineToArgvW rules).
fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in a.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

/// Relaunch this exe elevated ("Run as administrator") with the same arguments plus
/// `--elevated-from <this pid>`. Returns false if UAC was declined or the launch failed.
/// `DISK_SWEEPER_TEST_RELAUNCH_VERB=open` relaunches without UAC (tests only).
pub fn relaunch_as_admin() -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut args: Vec<String> = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == "--elevated-from" {
            it.next();
        } else {
            args.push(a);
        }
    }
    args.push("--elevated-from".into());
    args.push(std::process::id().to_string());
    let params = to_wide(&args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" "));
    let exe = to_wide(&exe.to_string_lossy());
    let verb = to_wide(&std::env::var("DISK_SWEEPER_TEST_RELAUNCH_VERB").unwrap_or_else(|_| "runas".into()));
    let r = unsafe {
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), exe.as_ptr(), params.as_ptr(), std::ptr::null(), SW_SHOWNORMAL)
    };
    r as isize > 32
}

#[cfg(test)]
mod tests {
    use super::quote_arg;

    #[test]
    fn quoting_for_relaunch() {
        assert_eq!(quote_arg("--dry-run"), "--dry-run");
        assert_eq!(quote_arg("stage 1"), "\"stage 1\"");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg(r"C:\a b\"), r#""C:\a b\\""#);
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
    }
}

/// Dark or light Windows title bar for this window (Windows 10 20H1+ / 11; ignored elsewhere).
pub fn set_dark_title_bar(hwnd: isize, dark: bool) {
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    let on: i32 = dark as i32;
    unsafe {
        DwmSetWindowAttribute(hwnd as _, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &on as *const i32 as *const _, 4);
    }
}
