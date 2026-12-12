//! Hard safety rules. Everything that lists or deletes goes through here.
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::sync::OnceLock;
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};

/// Never listed in the tree (component-prefix match, lowercase).
/// C:\Windows is excluded entirely; only the tier (a) paths below are measured separately.
const FIXED_EXCLUDED: &[&str] = &[
    r"c:\windows",
    r"c:\program files",
    r"c:\program files (x86)",
    r"c:\system volume information",
    r"c:\$recycle.bin",
    r"c:\pagefile.sys",
    r"c:\hiberfil.sys",
    r"c:\swapfile.sys",
    r"c:\disk-sweeper",
];

/// Personal folders directly under every C:\Users\<name>\.
const USER_FOLDERS: &[&str] = &["documents", "pictures", "desktop", "videos", "music"];

/// Credentials / secrets directly under a profile: never offered.
const SECRET_FOLDERS: &[&str] = &[
    ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".password-store", ".git-credentials",
];

/// May be listed, but never offered for deletion.
const NO_OFFER: &[&str] = &[r"c:\marmot", r"c:\lantern-festival"];

/// Windows tier (a): the only places under C:\Windows (and WER) whose *contents* may be deleted.
pub const WINDOWS_TIER_A_DIRS: &[&str] = &[
    r"c:\windows\temp",
    r"c:\windows\softwaredistribution\download",
    r"c:\windows\softwaredistribution\deliveryoptimization",
    r"c:\windows\serviceprofiles\networkservice\appdata\local\microsoft\windows\deliveryoptimization\cache",
    r"c:\windows\logs",
    r"c:\windows\panther",
    r"c:\windows\minidump",
    r"c:\windows\livekernelreports",
    r"c:\programdata\microsoft\windows\wer",
];
pub const WINDOWS_TIER_A_FILES: &[&str] = &[r"c:\windows\memory.dmp"];

/// Container folders that must never be deleted as a whole.
const NEVER_DELETE_EXACT_UNDER_PROFILE: &[&str] = &[
    "appdata",
    r"appdata\local",
    r"appdata\roaming",
    r"appdata\locallow",
    r"appdata\local\microsoft",
    r"appdata\roaming\microsoft",
    r"appdata\local\packages",
    r"appdata\local\programs",
    r"appdata\local\temp",
    "downloads",
];
const NEVER_DELETE_EXACT: &[&str] = &[r"c:\programdata", r"c:\programdata\microsoft", r"c:\users"];

/// Where browsers keep profiles (cookies, passwords, history), relative to a user profile.
/// These folders and every folder that contains them are never deleted.
const BROWSER_DATA_UNDER_PROFILE: &[&str] = &[
    r"appdata\local\google\chrome\user data",
    r"appdata\local\google\chrome beta\user data",
    r"appdata\local\google\chrome dev\user data",
    r"appdata\local\google\chrome sxs\user data",
    r"appdata\local\microsoft\edge\user data",
    r"appdata\local\microsoft\edge beta\user data",
    r"appdata\local\microsoft\edge dev\user data",
    r"appdata\local\microsoft\edge sxs\user data",
    r"appdata\local\bravesoftware\brave-browser\user data",
    r"appdata\local\bravesoftware\brave-browser-beta\user data",
    r"appdata\local\bravesoftware\brave-browser-nightly\user data",
    r"appdata\local\vivaldi\user data",
    r"appdata\local\chromium\user data",
    r"appdata\local\yandex\yandexbrowser\user data",
    r"appdata\roaming\opera software",
    r"appdata\roaming\mozilla",
    r"appdata\roaming\thunderbird",
    r"appdata\roaming\librewolf",
    r"appdata\roaming\waterfox",
    r"appdata\roaming\zen",
    r"appdata\roaming\floorp",
];

/// True if `path` is a known browser data folder or a folder that contains one
/// (e.g. `AppData\Local\Google`, `AppData\Roaming\Mozilla`), for any user.
pub fn is_browser_data_ancestor(path: &str) -> bool {
    let p = norm(path);
    let comps: Vec<&str> = p.split('\\').collect();
    if comps.len() < 4 || comps[0] != "c:" || comps[1] != "users" {
        return false;
    }
    let rest = comps[3..].join("\\");
    BROWSER_DATA_UNDER_PROFILE.iter().any(|r| under(r, &rest))
}

/// The Temp folders themselves (emptied as a whole): test browsers (Selenium, Playwright) leave
/// throwaway profiles in them, which are not the user's browser data. Folders inside Temp
/// get the full check.
fn is_temp_folder(p: &str) -> bool {
    let comps: Vec<&str> = p.split('\\').collect();
    p == r"c:\windows\temp" || (comps.len() == 6 && comps[1] == "users" && comps[3..6].join("\\") == r"appdata\local\temp")
}

/// File names that only exist inside a browser (or mail) profile.
const BROWSER_PROFILE_FILES: &[&str] = &["login data", "profiles.ini", "cookies.sqlite", "logins.json", "key4.db", "places.sqlite"];

/// True if a folder with these entries is (part of) a browser profile.
/// `Local State` counts only directly inside a folder named `User Data` (Chromium browsers).
pub fn is_browser_profile_dir(dir_name: &str, entries: &[String]) -> bool {
    entries.iter().any(|e| {
        let e = e.to_lowercase();
        BROWSER_PROFILE_FILES.contains(&e.as_str()) || (e == "local state" && dir_name.eq_ignore_ascii_case("user data"))
    })
}

/// How deep `browser_profile_inside` looks (Google\Chrome\User Data\Default\Login Data = 4).
const BROWSER_SCAN_DEPTH: usize = 5;
const BROWSER_SCAN_MAX_DIRS: usize = 20_000;

/// On disk: the first browser profile folder inside `path` (never following links), if any.
/// Looks BROWSER_SCAN_DEPTH levels down and at most BROWSER_SCAN_MAX_DIRS folders (the known
/// browser folders are refused by name in `can_delete` regardless).
pub fn browser_profile_inside(path: &Path) -> Option<String> {
    let mut stack = vec![(path.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    while let Some((d, depth)) = stack.pop() {
        seen += 1;
        if seen > BROWSER_SCAN_MAX_DIRS {
            return None;
        }
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut names = Vec::new();
        for e in rd.flatten() {
            // DirEntry metadata comes from the directory listing and never follows links.
            let Ok(md) = e.metadata() else { continue };
            let a = md.file_attributes();
            if a & FILE_ATTRIBUTE_DIRECTORY != 0 && a & FILE_ATTRIBUTE_REPARSE_POINT == 0 && depth < BROWSER_SCAN_DEPTH {
                stack.push((e.path(), depth + 1));
            }
            names.push(e.file_name().to_string_lossy().to_string());
        }
        let name = d.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if is_browser_profile_dir(&name, &names) {
            let s = d.to_string_lossy();
            return Some(s.strip_prefix(r"\\?\").unwrap_or(&s).to_string());
        }
    }
    None
}

/// The first path component (from `C:\x` down to `path` itself) that is a junction,
/// symbolic link or other reparse point. Stops at the first component that does not exist.
pub fn link_in_path(path: &str) -> Option<String> {
    let p = norm(path);
    let comps: Vec<&str> = p.split('\\').collect();
    for i in 2..=comps.len() {
        let prefix = comps[..i].join("\\");
        match std::fs::symlink_metadata(crate::util::verbatim(&prefix)) {
            Ok(md) if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => return Some(prefix),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    None
}

pub struct Safety {
    /// Extra protected paths (known folders from the registry, this app's own folders), lowercase.
    extra: Vec<String>,
}

pub fn safety() -> &'static Safety {
    static S: OnceLock<Safety> = OnceLock::new();
    S.get_or_init(Safety::load)
}

pub fn norm(path: &str) -> String {
    let p = path.strip_prefix(r"\\?\").unwrap_or(path);
    let mut s = p.replace('/', "\\").to_lowercase();
    while s.ends_with('\\') && s.len() > 3 {
        s.pop();
    }
    if s.len() == 2 && s.ends_with(':') {
        s.push('\\');
    }
    s
}

pub fn under(p: &str, root: &str) -> bool {
    p == root || (p.starts_with(root) && p.as_bytes().get(root.len()) == Some(&b'\\'))
}

/// Browser profile roots hold cookies, passwords and history: never delete them as a whole.
fn is_browser_profile_root(p: &str) -> bool {
    let comps: Vec<&str> = p.split('\\').collect();
    let n = comps.len();
    let last = comps[n - 1];
    if last == "user data" {
        return true;
    }
    if n >= 2 && comps[n - 2] == "user data" && (last == "default" || last.starts_with("profile ") || last == "guest profile") {
        return true;
    }
    // Firefox-family profiles: ...\Profiles\<profile> (roaming copy holds all personal data)
    if n >= 2 && comps[n - 2] == "profiles" {
        return true;
    }
    p.contains(r"\appdata\roaming\mozilla\firefox\profiles\")
}

impl Safety {
    fn load() -> Safety {
        let mut extra = Vec::new();
        use winreg::enums::HKEY_CURRENT_USER;
        if let Ok(k) = winreg::RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders")
        {
            for v in ["Personal", "My Pictures", "Desktop", "My Video", "My Music"] {
                if let Ok(s) = k.get_value::<String, _>(v) {
                    let n = norm(&expand_env(&s));
                    if n.starts_with(r"c:\") && n.len() > 3 {
                        extra.push(n);
                    }
                }
            }
        }
        for var in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
            if let Ok(s) = std::env::var(var) {
                let n = norm(&s);
                if n.starts_with(r"c:\") && n.len() > 3 {
                    extra.push(n);
                }
            }
        }
        extra.extend(own_paths(std::env::current_exe().ok().as_deref(), &crate::util::data_dir()));
        Safety { extra }
    }

    /// Never listed in the tree, never deleted (except Windows tier (a), see `can_delete`).
    pub fn is_excluded(&self, path: &str) -> bool {
        let p = norm(path);
        if FIXED_EXCLUDED.iter().any(|r| under(&p, r)) {
            return true;
        }
        let comps: Vec<&str> = p.split('\\').collect();
        if comps.len() >= 4 && comps[0] == "c:" && comps[1] == "users" {
            let f = comps[3];
            if USER_FOLDERS.contains(&f) || f.starts_with("onedrive") {
                return true;
            }
        }
        self.extra.iter().any(|r| under(&p, r))
    }

    /// Never offered as a deletion candidate.
    pub fn is_no_offer(&self, path: &str) -> bool {
        let p = norm(path);
        if NO_OFFER.iter().any(|r| under(&p, r)) || self.is_excluded(&p) {
            return true;
        }
        let comps: Vec<&str> = p.split('\\').collect();
        comps.len() >= 4 && comps[1] == "users" && SECRET_FOLDERS.contains(&comps[3])
    }

    pub fn is_windows_tier_a(&self, path: &str, keep_root: bool) -> bool {
        let p = norm(path);
        WINDOWS_TIER_A_FILES.contains(&p.as_str())
            || WINDOWS_TIER_A_DIRS.iter().any(|r| (p == *r && keep_root) || (p.len() > r.len() && under(&p, r)))
    }

    /// Final gate before deleting anything. Ok(()) only for clearly safe targets.
    pub fn can_delete(&self, path: &str, keep_root: bool) -> Result<(), String> {
        let p = norm(path);
        if !p.starts_with(r"c:\") {
            return Err("not on C:".into());
        }
        if p.contains("\\..") || p.contains("\\.\\") {
            return Err("relative path components".into());
        }
        let comps: Vec<&str> = p.split('\\').collect();
        if comps.len() < 3 || comps.iter().any(|c| c.is_empty()) {
            return Err("too close to drive root".into());
        }
        // Windows tier (a): contents of a fixed allowlist only; everything else stays forbidden.
        if under(&p, r"c:\windows") || under(&p, r"c:\programdata\microsoft\windows\wer") {
            return if self.is_windows_tier_a(&p, keep_root) {
                Ok(())
            } else {
                Err("Windows folder outside the tier (a) allowlist".into())
            };
        }
        if self.is_no_offer(&p) {
            return Err("protected path".into());
        }
        let contains = |r: &str| r.starts_with(&p) && r.as_bytes().get(p.len()) == Some(&b'\\');
        if FIXED_EXCLUDED.iter().chain(NO_OFFER).any(|r| contains(r)) || self.extra.iter().any(|r| contains(r)) {
            return Err("contains a protected path".into());
        }
        if comps[1] == "users" && comps.len() <= 3 {
            return Err("user profile root".into());
        }
        if NEVER_DELETE_EXACT.contains(&p.as_str()) {
            return Err("system container folder".into());
        }
        if comps[1] == "users" && comps.len() >= 4 {
            let rest = comps[3..].join("\\");
            if NEVER_DELETE_EXACT_UNDER_PROFILE.contains(&rest.as_str()) && !keep_root {
                return Err("profile container folder".into());
            }
            if NEVER_DELETE_EXACT_UNDER_PROFILE.contains(&rest.as_str()) && rest != r"appdata\local\temp" {
                return Err("profile container folder".into());
            }
        }
        if is_browser_profile_root(&p) {
            return Err("browser profile (cookies, passwords, history)".into());
        }
        if is_browser_data_ancestor(&p) {
            return Err("contains browser profiles (cookies, passwords, history)".into());
        }
        Ok(())
    }

    /// Second gate, on the real disk, right before deleting: no junction / symbolic link anywhere
    /// in the path (or the target itself), the resolved final path passes `can_delete` again, and
    /// no browser profile is inside it. A target that does not exist passes (nothing to delete).
    pub fn check_on_disk(&self, path: &str, keep_root: bool) -> Result<(), String> {
        if let Some(l) = link_in_path(path) {
            return Err(format!("path goes through a junction or link: {l}"));
        }
        let vp = crate::util::verbatim(path);
        let real = match std::fs::canonicalize(&vp) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("cannot resolve the real path: {e}")),
        };
        let rs = real.to_string_lossy().to_string();
        if let Err(why) = self.can_delete(&rs, keep_root) {
            return Err(format!("real path {}: {why}", rs.strip_prefix(r"\\?\").unwrap_or(&rs)));
        }
        if let Some(l) = link_in_path(&rs) {
            return Err(format!("path goes through a junction or link: {l}"));
        }
        if !is_temp_folder(&norm(&rs)) {
            if let Some(b) = browser_profile_inside(&real) {
                return Err(format!("contains a browser profile (cookies, passwords, history): {b}"));
            }
        }
        Ok(())
    }
}

/// This app's own files: the exe folder and the data folder (logs, cache, settings).
/// A shared folder (Downloads, Temp, a profile container...) is not protected as a whole;
/// then only the exe itself and the app's own subfolders are.
fn own_paths(exe: Option<&Path>, data: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let add_dir = |dir: &str, out: &mut Vec<String>| {
        let d = norm(dir);
        let comps: Vec<&str> = d.split('\\').collect();
        let shared = comps.len() < 3
            || NEVER_DELETE_EXACT.contains(&d.as_str())
            || (comps[1] == "users"
                && (comps.len() <= 3 || {
                    let rest = comps[3..].join("\\");
                    NEVER_DELETE_EXACT_UNDER_PROFILE.contains(&rest.as_str()) || USER_FOLDERS.contains(&rest.as_str())
                }));
        if shared {
            for sub in ["data", "cache", "logs"] {
                out.push(norm(&format!(r"{d}\{sub}")));
            }
        } else {
            out.push(d);
        }
    };
    if let Some(exe) = exe {
        out.push(norm(&exe.to_string_lossy()));
        if let Some(dir) = exe.parent() {
            add_dir(&dir.to_string_lossy(), &mut out);
        }
    }
    add_dir(&data.to_string_lossy(), &mut out);
    out.retain(|p| p.starts_with(r"c:\") && p.len() > 3);
    out.sort();
    out.dedup();
    out
}

pub fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(j) = after.find('%') {
            let var = &after[..j];
            out.push_str(&std::env::var(var).unwrap_or_else(|_| format!("%{var}%")));
            rest = &after[j + 1..];
        } else {
            out.push_str(&rest[i..]);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rules() {
        let s = safety();
        assert!(s.is_excluded(r"C:\Windows"));
        assert!(s.is_excluded(r"C:\Windows\Temp"));
        assert!(!s.is_excluded(r"C:\Windows.old"));
        assert!(s.is_excluded(r"C:\Program Files (x86)\Foo"));
        assert!(s.is_excluded(r"C:\Users\Bob\Documents\x.txt"));
        assert!(s.is_excluded(r"C:\Users\Bob\OneDrive - Corp"));
        assert!(s.is_excluded(r"C:\disk-sweeper\target"));
        assert!(s.is_excluded(r"\\?\C:\pagefile.sys"));
        assert!(!s.is_excluded(r"C:\marmot"));
        assert!(s.is_no_offer(r"C:\marmot\target"));
        assert!(s.is_no_offer(r"C:\lantern-festival"));
        assert!(s.is_no_offer(r"C:\Users\Bob\.ssh"));

        assert!(s.can_delete(r"C:\", false).is_err());
        assert!(s.can_delete(r"C:\Users", false).is_err());
        assert!(s.can_delete(r"C:\Users\Bob", false).is_err());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local", false).is_err());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local\Temp", false).is_err());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local\Temp", true).is_ok());
        assert!(s.can_delete(r"C:\Users\Bob\Documents\old", false).is_err());
        assert!(s.can_delete(r"C:\Users\Bob\.aws", false).is_err());
        assert!(s.can_delete(r"C:\marmot\target", false).is_err());
        assert!(s.can_delete(r"C:\disk-sweeper\logs", false).is_err());
        assert!(s.can_delete(r"C:\ProgramData", false).is_err());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local\..\..\Documents", false).is_err());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local\npm-cache", false).is_ok());
        assert!(s.can_delete(r"C:\proj\foo\target", false).is_ok());
        // Browser data
        let ud = r"C:\Users\Bob\AppData\Local\Google\Chrome\User Data";
        assert!(s.can_delete(ud, false).is_err());
        assert!(s.can_delete(&format!(r"{ud}\Default"), false).is_err());
        assert!(s.can_delete(&format!(r"{ud}\Profile 2"), true).is_err());
        assert!(s.can_delete(&format!(r"{ud}\Default\Cache"), true).is_ok());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Roaming\Mozilla\Firefox\Profiles\x.default\cookies.sqlite", false).is_err());
        // Windows tiers
        assert!(s.can_delete(r"C:\Windows\Temp", true).is_ok());
        assert!(s.can_delete(r"C:\Windows\Temp", false).is_err());
        assert!(s.can_delete(r"C:\Windows\Temp\x.tmp", false).is_ok());
        assert!(s.can_delete(r"C:\Windows\MEMORY.DMP", false).is_ok());
        assert!(s.can_delete(r"C:\Windows\SoftwareDistribution\Download", true).is_ok());
        assert!(s.can_delete(r"C:\Windows\SoftwareDistribution", true).is_err());
        assert!(s.can_delete(r"C:\Windows\Installer", true).is_err());
        assert!(s.can_delete(r"C:\Windows\System32\drivers", true).is_err());
        assert!(s.can_delete(r"C:\Windows\Prefetch", true).is_err());
        assert!(s.can_delete(r"C:\Windows\WinSxS", true).is_err());
        assert!(s.can_delete(r"C:\ProgramData\Microsoft\Windows\WER", true).is_ok());
        assert!(s.can_delete(r"C:\ProgramData\Microsoft\Windows\WER", false).is_err());
    }

    fn junction(link: &Path, target: &Path) {
        let out = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(out.status.success(), "mklink failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// P0-1 (by name): a folder that contains a browser profile is never deletable.
    #[test]
    fn browser_parent_folders_refused() {
        let s = safety();
        for p in [
            r"C:\Users\Bob\AppData\Local\Google",
            r"C:\Users\Bob\AppData\Local\Google\Chrome",
            r"C:\Users\Bob\AppData\Local\Microsoft\Edge",
            r"C:\Users\Bob\AppData\Local\BraveSoftware",
            r"C:\Users\Bob\AppData\Local\BraveSoftware\Brave-Browser",
            r"C:\Users\Bob\AppData\Local\Vivaldi",
            r"C:\Users\Bob\AppData\Roaming\Mozilla",
            r"C:\Users\Bob\AppData\Roaming\Opera Software",
            r"C:\Users\Bob\AppData\Roaming\Thunderbird",
        ] {
            assert!(s.can_delete(p, false).is_err(), "{p}");
            assert!(s.can_delete(p, true).is_err(), "{p} (contents)");
            assert!(is_browser_data_ancestor(p), "{p}");
        }
        // Caches inside profiles and other products of the same vendor stay deletable.
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local\Google\Chrome\User Data\Default\Cache", true).is_ok());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local\Google\AndroidStudio2024.1", false).is_ok());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local\Mozilla\Firefox\Profiles\x.default\cache2", true).is_ok());
    }

    /// P0-1 (on disk): an unknown folder holding a browser profile, directly or through a
    /// junction, is refused right before deleting.
    #[test]
    fn browser_profile_on_disk_refused() {
        let base = std::env::temp_dir().join(format!("disk-sweeper-test-bp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // Chromium-style: Vendor\Browser\User Data\{Local State, Default\Login Data}
        let ud = base.join("Vendor").join("Browser").join("User Data");
        std::fs::create_dir_all(ud.join("Default")).unwrap();
        std::fs::write(ud.join("Local State"), b"{}").unwrap();
        std::fs::write(ud.join("Default").join("Login Data"), b"secret").unwrap();
        // Firefox-style: Fox\Profiles\abc.default\cookies.sqlite
        let ff = base.join("Fox").join("Profiles").join("abc.default");
        std::fs::create_dir_all(&ff).unwrap();
        std::fs::write(ff.join("cookies.sqlite"), b"secret").unwrap();
        // A plain leftover folder, and one whose only content is a junction to the profile.
        std::fs::create_dir_all(base.join("Plain").join("sub")).unwrap();
        std::fs::write(base.join("Plain").join("sub").join("a.bin"), b"x").unwrap();
        std::fs::create_dir_all(base.join("Holder")).unwrap();
        junction(&base.join("Holder").join("profile"), &base.join("Vendor"));
        junction(&base.join("VendorLink"), &base.join("Vendor"));

        let s = safety();
        let p = |x: &Path| x.to_string_lossy().to_string();
        for (path, keep) in [(base.join("Vendor"), false), (base.join("Vendor"), true), (base.join("Vendor").join("Browser"), false), (base.join("Fox"), false)] {
            assert!(s.can_delete(&p(&path), keep).is_ok(), "lexically fine: {}", path.display());
            let e = s.check_on_disk(&p(&path), keep);
            assert!(e.is_err(), "not refused: {}", path.display());
        }
        assert!(s.can_delete(&p(&ud), true).is_err(), "User Data itself, by name");
        assert!(s.check_on_disk(&p(&base.join("VendorLink")), false).unwrap_err().contains("junction"));
        assert!(s.check_on_disk(&p(&base.join("VendorLink").join("Browser")), false).is_err());
        assert!(s.check_on_disk(&p(&base.join("Plain")), false).is_ok());
        // The junction inside Holder is not followed (and remove_tree removes only the link).
        assert!(s.check_on_disk(&p(&base.join("Holder")), false).is_ok());
        assert!(browser_profile_inside(&base.join("Holder")).is_none());
        assert!(browser_profile_inside(&base.join("Vendor")).is_some());
        // Only the Temp folders themselves skip the on-disk profile search (test-browser profiles).
        assert!(is_temp_folder(r"c:\users\bob\appdata\local\temp") && is_temp_folder(r"c:\windows\temp"));
        assert!(!is_temp_folder(&norm(&p(&base))), "folders inside Temp get the full check");
        assert!(ud.join("Default").join("Login Data").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// P0-2: junctions anywhere in the path, and the real (final) path, are checked on disk.
    #[test]
    fn junctions_and_real_path_checked() {
        let base = std::env::temp_dir().join(format!("disk-sweeper-test-jn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("real").join("victim")).unwrap();
        junction(&base.join("mid"), &base.join("real"));
        let s = safety();
        let p = |x: &Path| x.to_string_lossy().to_string();
        assert!(s.check_on_disk(&p(&base.join("real").join("victim")), false).is_ok());
        assert!(link_in_path(&p(&base.join("real").join("victim"))).is_none());
        // Through an intermediate junction, and the junction itself.
        let via = base.join("mid").join("victim");
        assert_eq!(link_in_path(&p(&via)).map(|l| l.to_lowercase()), Some(norm(&p(&base.join("mid")))));
        assert!(s.check_on_disk(&p(&via), false).is_err());
        assert!(s.check_on_disk(&p(&via), true).is_err());
        assert!(s.check_on_disk(&p(&base.join("mid")), true).is_err());
        // Not existing: nothing to delete, passes.
        assert!(s.check_on_disk(&p(&base.join("nope").join("x")), false).is_ok());
        // An 8.3 short name hides a protected folder from the path rules; the real path does not.
        if std::fs::canonicalize(r"C:\PROGRA~1").is_ok_and(|r| norm(&r.to_string_lossy()) == r"c:\program files") {
            assert!(s.can_delete(r"C:\PROGRA~1\Common Files", false).is_ok(), "lexical check cannot see it");
            assert!(s.check_on_disk(r"C:\PROGRA~1\Common Files", false).unwrap_err().contains("real path"));
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// P1-7: the app's own exe and data folders are protected wherever they are.
    #[test]
    fn own_folders_protected() {
        let own = own_paths(Some(Path::new(r"C:\Tools\DiskSweeper\disk-sweeper-ai.exe")), Path::new(r"C:\Tools\DiskSweeper"));
        assert_eq!(own, vec![r"c:\tools\disksweeper".to_string(), r"c:\tools\disksweeper\disk-sweeper-ai.exe".to_string()]);
        let s = Safety { extra: own };
        assert!(s.is_excluded(r"C:\Tools\DiskSweeper\logs"));
        assert!(s.can_delete(r"C:\Tools\DiskSweeper", false).is_err());
        assert!(s.can_delete(r"C:\Tools\DiskSweeper\cache", true).is_err());
        assert!(s.can_delete(r"C:\Tools", false).is_err(), "contains the app");
        assert!(s.can_delete(r"C:\Tools\Other", false).is_ok());
        // Run from Downloads: Downloads itself is not hidden, only the exe and the app's folders.
        let own = own_paths(Some(Path::new(r"C:\Users\Bob\Downloads\disk-sweeper-ai.exe")), Path::new(r"C:\Users\Bob\Downloads"));
        assert!(!own.contains(&r"c:\users\bob\downloads".to_string()));
        let s = Safety { extra: own };
        assert!(s.can_delete(r"C:\Users\Bob\Downloads\disk-sweeper-ai.exe", false).is_err());
        assert!(s.can_delete(r"C:\Users\Bob\Downloads\logs", false).is_err());
        assert!(s.can_delete(r"C:\Users\Bob\Downloads\old-setup.exe", false).is_ok());
        // The real gate protects the folder of the running exe (this test binary).
        let exe = std::env::current_exe().unwrap();
        assert!(safety().can_delete(&exe.parent().unwrap().to_string_lossy(), false).is_err());
        assert!(safety().is_excluded(&exe.to_string_lossy()));
    }
}
