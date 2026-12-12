//! Hard safety rules. Everything that lists or deletes goes through here.
use std::sync::OnceLock;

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

pub struct Safety {
    /// Extra protected paths (known folders from the registry), lowercase.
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
        Ok(())
    }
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
}
