//! What is installed on this machine: registry programs, Appx packages, winget, dev tools.
use std::collections::{HashMap, HashSet};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use winreg::RegKey;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
pub struct Program {
    pub name: String,
    pub publisher: String,
    pub location: String,
    pub source: &'static str,
}

#[derive(Clone, Debug)]
pub struct DevTool {
    pub name: &'static str,
    pub path: String,
}

#[derive(Default, Clone)]
pub struct EnvInfo {
    pub programs: Vec<Program>,
    /// Appx package names (e.g. Microsoft.WindowsTerminal), lowercase.
    pub appx: HashSet<String>,
    pub winget: Option<Vec<String>>,
    pub devtools: Vec<DevTool>,
    pub processes: HashSet<String>,
    pub startmenu: Vec<String>,
    pub rust_default_toolchain: Option<String>,
    pub matcher: Matcher,
}

impl EnvInfo {
    pub fn set_winget(&mut self, list: Option<Vec<String>>) {
        if let Some(l) = &list {
            for s in l {
                self.matcher.add(s, "winget");
            }
        }
        self.winget = list;
    }
}

pub fn norm_name(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

const STOPWORDS: &[&str] = &[
    "corporation", "inc", "ltd", "llc", "gmbh", "company", "software", "the", "for", "and",
    "version", "update", "x64", "x86", "64bit", "32bit", "edition", "setup", "runtime", "windows",
];

/// Fuzzy "does this folder belong to something installed?" matcher.
#[derive(Default, Clone)]
pub struct Matcher {
    full: Vec<(String, String)>,
    words: HashMap<String, String>,
}

impl Matcher {
    pub fn add(&mut self, s: &str, label: &str) {
        let n = norm_name(s);
        if n.len() >= 2 {
            self.full.push((n.clone(), format!("{s} ({label})")));
            self.words.entry(n).or_insert_with(|| format!("{s} ({label})"));
        }
        for w in s.split(|c: char| !c.is_alphanumeric()) {
            let w = w.to_lowercase();
            if w.chars().count() >= 4 && !STOPWORDS.contains(&w.as_str()) && !w.chars().all(|c| c.is_ascii_digit()) {
                self.words.entry(w).or_insert_with(|| format!("{s} ({label})"));
            }
        }
    }

    /// Returns what the folder name matches, if anything.
    #[allow(dead_code)]
    pub fn find(&self, folder: &str) -> Option<String> {
        let f = norm_name(folder);
        if f.len() < 3 {
            return Some("(name too short to judge)".into());
        }
        if let Some(d) = self.words.get(&f) {
            return Some(d.clone());
        }
        for (full, d) in &self.full {
            if (f.len() >= 4 && full.contains(&f)) || (full.len() >= 5 && f.contains(full.as_str())) {
                return Some(d.clone());
            }
        }
        for (w, d) in &self.words {
            if w.len() >= 5 && f.contains(w.as_str()) {
                return Some(d.clone());
            }
        }
        None
    }
}

fn read_uninstall() -> Vec<Program> {
    let mut out = Vec::new();
    let keys = [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", "HKLM"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall", "HKLM32"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", "HKCU"),
        (HKEY_CURRENT_USER, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall", "HKCU32"),
    ];
    for (hive, path, src) in keys {
        let Ok(k) = RegKey::predef(hive).open_subkey(path) else { continue };
        for sub in k.enum_keys().flatten() {
            let Ok(s) = k.open_subkey(&sub) else { continue };
            let name: String = s.get_value("DisplayName").unwrap_or_default();
            if name.trim().is_empty() {
                continue;
            }
            let mut location: String = s.get_value("InstallLocation").unwrap_or_default();
            if location.is_empty() {
                let icon: String = s.get_value("DisplayIcon").unwrap_or_default();
                location = icon.split(',').next().unwrap_or("").trim_matches('"').to_string();
            }
            out.push(Program {
                name,
                publisher: s.get_value("Publisher").unwrap_or_default(),
                location,
                source: src,
            });
        }
    }
    out
}

fn read_appx() -> HashSet<String> {
    let mut out = HashSet::new();
    let path = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(path) {
        for full in k.enum_keys().flatten() {
            if let Some(name) = full.split('_').next() {
                out.insert(name.to_lowercase());
            }
        }
    }
    out
}

const TOOLS: &[(&str, &[&str])] = &[
    ("cargo", &["cargo.exe"]),
    ("rustup", &["rustup.exe"]),
    ("node", &["node.exe"]),
    ("npm", &["npm.cmd", "npm.exe"]),
    ("pnpm", &["pnpm.cmd", "pnpm.exe"]),
    ("yarn", &["yarn.cmd", "yarn.exe"]),
    ("bun", &["bun.exe"]),
    ("deno", &["deno.exe"]),
    ("python", &["python.exe", "py.exe"]),
    ("pip", &["pip.exe"]),
    ("uv", &["uv.exe"]),
    ("conda", &["conda.exe"]),
    ("go", &["go.exe"]),
    ("java", &["java.exe"]),
    ("gradle", &["gradle.bat"]),
    ("mvn", &["mvn.cmd"]),
    ("dotnet", &["dotnet.exe"]),
    ("docker", &["docker.exe"]),
    ("wsl", &["wsl.exe"]),
    ("git", &["git.exe"]),
    ("claude", &["claude.exe"]),
];

fn detect_tools() -> Vec<DevTool> {
    let path = std::env::var("PATH").unwrap_or_default();
    let dirs: Vec<&str> = path.split(';').filter(|d| !d.is_empty()).collect();
    let home = crate::util::env_dir("USERPROFILE");
    let extra = [
        format!(r"{home}\.cargo\bin"),
        format!(r"{home}\.bun\bin"),
        format!(r"{home}\.local\bin"),
    ];
    let mut out = Vec::new();
    for (name, exes) in TOOLS {
        let found = dirs.iter().map(|s| s.to_string()).chain(extra.iter().cloned()).find_map(|d| {
            exes.iter().find_map(|e| {
                let p = std::path::Path::new(&d).join(e);
                let md = std::fs::metadata(&p).ok()?;
                // WindowsApps python.exe is a 0-byte Store alias, not a real install.
                if md.len() == 0 && d.to_lowercase().contains("windowsapps") {
                    return None;
                }
                Some(p.to_string_lossy().into_owned())
            })
        });
        if let Some(p) = found {
            out.push(DevTool { name, path: p });
        }
    }
    out
}

pub fn processes() -> HashSet<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    let mut out = HashSet::new();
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
                let n = String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase();
                out.insert(n.trim_end_matches(".exe").to_string());
                if Process32NextW(h, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(h);
    }
    out
}

fn start_menu() -> Vec<String> {
    let mut out = Vec::new();
    let roots = [
        r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs".to_string(),
        format!(r"{}\Microsoft\Windows\Start Menu\Programs", crate::util::env_dir("APPDATA")),
    ];
    fn rec(dir: &std::path::Path, out: &mut Vec<String>, depth: u32) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                out.push(name);
                if depth < 3 {
                    rec(&e.path(), out, depth + 1);
                }
            } else if let Some(stem) = name.strip_suffix(".lnk") {
                out.push(stem.to_string());
            }
        }
    }
    for r in roots {
        rec(std::path::Path::new(&r), &mut out, 0);
    }
    out
}

fn rust_default_toolchain() -> Option<String> {
    let home = crate::util::env_dir("USERPROFILE");
    let s = std::fs::read_to_string(format!(r"{home}\.rustup\settings.toml")).ok()?;
    s.lines().find_map(|l| {
        let l = l.trim();
        let v = l.strip_prefix("default_toolchain")?.trim().strip_prefix('=')?;
        Some(v.trim().trim_matches('"').to_string())
    })
}

/// Fast part of environment detection (registry, PATH, processes). ~100 ms.
pub fn detect() -> EnvInfo {
    let mut env = EnvInfo {
        programs: read_uninstall(),
        appx: read_appx(),
        devtools: detect_tools(),
        processes: processes(),
        startmenu: start_menu(),
        rust_default_toolchain: rust_default_toolchain(),
        ..Default::default()
    };
    let mut m = Matcher::default();
    for p in &env.programs {
        m.add(&p.name, "installed");
        if !p.publisher.is_empty() {
            m.add(&p.publisher, "publisher");
        }
        let loc = p.location.trim_end_matches('\\');
        let parts: Vec<&str> = loc.split('\\').collect();
        // Install folder name and exe stem (e.g. ...\Discord\app.exe -> Discord).
        for part in parts.iter().rev().take(2) {
            let stem = part.trim_end_matches(".exe");
            if !stem.is_empty() && !stem.contains(':') {
                m.add(stem, "install dir");
            }
        }
    }
    for a in &env.appx {
        m.add(a, "appx");
        if let Some(last) = a.rsplit('.').next() {
            m.add(last, "appx");
        }
    }
    for t in &env.devtools {
        m.add(t.name, "dev tool");
    }
    for p in &env.processes {
        m.add(p, "running");
    }
    for s in &env.startmenu {
        m.add(s, "start menu");
    }
    env.matcher = m;
    env
}

/// `winget list` (slow, a few seconds). None if winget is missing or failed.
pub fn winget_list() -> Option<Vec<String>> {
    let mut child = Command::new("winget")
        .args(["list", "--accept-source-agreements", "--disable-interactivity"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut v);
        v
    });
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if t0.elapsed() < Duration::from_secs(90) => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                return None;
            }
        }
    }
    let bytes = reader.join().ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut out = Vec::new();
    let mut in_table = false;
    for line in text.split('\n') {
        let line = line.rsplit('\r').find(|s| !s.trim().is_empty()).unwrap_or("");
        if !in_table {
            if line.trim().len() > 10 && line.trim().chars().all(|c| c == '-') {
                in_table = true;
            }
            continue;
        }
        let fields: Vec<&str> = line.split("  ").map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        if let Some(name) = fields.first() {
            out.push(name.trim_end_matches('…').to_string());
        }
        if let Some(id) = fields.get(1) {
            out.push(id.to_string());
            for part in id.split('.') {
                out.push(part.to_string());
            }
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matcher() {
        let mut m = Matcher::default();
        m.add("JetBrains Toolbox", "installed");
        m.add("Discord", "installed");
        m.add("Microsoft Corporation", "publisher");
        assert!(m.find("Discord").is_some());
        assert!(m.find("JetBrains").is_some());
        assert!(m.find("MicrosoftEdge").is_some());
        assert!(m.find("SomeOldGameLauncher").is_none());
    }
}
