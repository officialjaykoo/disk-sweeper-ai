//! Hard safety rules. Everything that lists or deletes goes through here.
use std::sync::OnceLock;

/// Never listed, never deleted (component-prefix match, lowercase).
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

/// May be listed in the tree, but never offered for deletion.
const NO_OFFER: &[&str] = &[r"c:\marmot", r"c:\lantern-festival"];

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
    "downloads",
    ".cargo",
    ".rustup",
    ".cache",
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

fn under(p: &str, root: &str) -> bool {
    p == root || (p.starts_with(root) && p.as_bytes().get(root.len()) == Some(&b'\\'))
}

impl Safety {
    fn load() -> Safety {
        let mut extra = Vec::new();
        // Known folders may be redirected (e.g. into OneDrive or elsewhere on C:).
        use winreg::enums::HKEY_CURRENT_USER;
        if let Ok(k) = winreg::RegKey::predef(HKEY_CURRENT_USER).open_subkey(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders",
        ) {
            for v in ["Personal", "My Pictures", "Desktop", "My Video", "My Music"] {
                if let Ok(s) = k.get_value::<String, _>(v) {
                    let expanded = expand_env(&s);
                    let n = norm(&expanded);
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

    /// Never list or delete.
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
        NO_OFFER.iter().any(|r| under(&p, r)) || self.is_excluded(&p)
    }

    /// Final gate before deleting anything. Ok(()) only for clearly safe targets.
    pub fn can_delete(&self, path: &str) -> Result<(), String> {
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
        if self.is_no_offer(&p) {
            return Err("protected path".into());
        }
        // Must not contain a protected path.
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
            if NEVER_DELETE_EXACT_UNDER_PROFILE.contains(&rest.as_str()) {
                return Err("profile container folder".into());
            }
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

        assert!(s.can_delete(r"C:\").is_err());
        assert!(s.can_delete(r"C:\Users").is_err());
        assert!(s.can_delete(r"C:\Users\Bob").is_err());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local").is_err());
        assert!(s.can_delete(r"C:\Users\Bob\Documents\old").is_err());
        assert!(s.can_delete(r"C:\Windows\Temp").is_err());
        assert!(s.can_delete(r"C:\marmot\target").is_err());
        assert!(s.can_delete(r"C:\disk-sweeper\logs").is_err());
        assert!(s.can_delete(r"C:\ProgramData").is_err());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local\..\..\Documents").is_err());
        assert!(s.can_delete(r"C:\Users\Bob\AppData\Local\npm-cache").is_ok());
        assert!(s.can_delete(r"C:\proj\foo\target").is_ok());
    }
}
