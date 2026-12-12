//! One Disk Sweeper AI window at a time.
//!
//! A named mutex marks the running instance. A second launch brings that window to the
//! front and exits. The elevated relaunch (`--elevated-from <pid>`) first waits for the
//! process that started it to exit, then takes over the mutex.

use crate::util::to_wide;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, BOOL, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HWND, LPARAM};

const MUTEX: &str = "Local\\disk-sweeper.single-instance";

/// The pid given by `--elevated-from`, if any.
pub fn elevated_from(args: &[String]) -> Option<u32> {
    args.iter().position(|a| a == "--elevated-from").and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok())
}

/// True if this process may open its window; false if another instance runs
/// (its window has been brought to the front).
pub fn acquire(args: &[String]) -> bool {
    let from = elevated_from(args);
    if let Some(pid) = from {
        wait_for_exit(pid, Duration::from_secs(15));
    }
    // The old process may need a moment to release the mutex after its window closed.
    let deadline = Instant::now() + if from.is_some() { Duration::from_secs(5) } else { Duration::ZERO };
    loop {
        if try_take() {
            return true;
        }
        if Instant::now() >= deadline {
            focus_existing();
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Create the mutex and keep its handle for the life of the process.
fn try_take() -> bool {
    use windows_sys::Win32::System::Threading::CreateMutexW;
    // DISK_SWEEPER_INSTANCE (tests only): a separate lock, so a test window can run beside J's.
    let name = to_wide(&match std::env::var("DISK_SWEEPER_INSTANCE") {
        Ok(tag) => format!("{MUTEX}.{tag}"),
        Err(_) => MUTEX.to_string(),
    });
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        let err = GetLastError();
        if h.is_null() {
            // An elevated instance owns it and we may not open it: another instance runs.
            // Any other failure: run anyway rather than refuse to start.
            return err != ERROR_ACCESS_DENIED;
        }
        if err == ERROR_ALREADY_EXISTS {
            CloseHandle(h);
            return false;
        }
        // Intentionally never closed: released when the process exits.
        true
    }
}

fn wait_for_exit(pid: u32, timeout: Duration) {
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return; // already gone
        }
        WaitForSingleObject(h, timeout.as_millis() as u32);
        CloseHandle(h);
    }
}

/// Pids of other running processes with this exe's file name.
fn other_instances() -> Vec<u32> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    let me = std::process::id();
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
        .unwrap_or_else(|| "disk-sweeper-ai.exe".into());
    let mut out = Vec::new();
    unsafe {
        let h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if h == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(h, &mut e) != 0 {
            loop {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                if e.th32ProcessID != me && String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase() == exe {
                    out.push(e.th32ProcessID);
                }
                if Process32NextW(h, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(h);
    }
    out
}

/// Restore and raise the main window of the running instance. Returns true if found.
pub fn focus_existing() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    struct Find {
        pids: Vec<u32>,
        hwnd: HWND,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let f = &mut *(lp as *mut Find);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if f.pids.contains(&pid) && IsWindowVisible(hwnd) != 0 {
            let mut buf = [0u16; 64];
            let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if String::from_utf16_lossy(&buf[..n.max(0) as usize]).starts_with(crate::APP_NAME) {
                f.hwnd = hwnd;
                return 0; // stop
            }
        }
        1
    }
    let mut f = Find { pids: other_instances(), hwnd: std::ptr::null_mut() };
    if f.pids.is_empty() {
        return false;
    }
    unsafe {
        EnumWindows(Some(each), &mut f as *mut Find as LPARAM);
        if f.hwnd.is_null() {
            return false;
        }
        if IsIconic(f.hwnd) != 0 {
            ShowWindow(f.hwnd, SW_RESTORE);
        }
        SetForegroundWindow(f.hwnd);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elevated_from_arg() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(elevated_from(&a(&["x.exe", "--dry-run", "--elevated-from", "1234"])), Some(1234));
        assert_eq!(elevated_from(&a(&["x.exe", "--elevated-from"])), None);
        assert_eq!(elevated_from(&a(&["x.exe"])), None);
    }
}
