//! Cleanup candidates: known caches + leftovers of programs that are no longer installed.
use crate::ai::AiState;
use crate::env::{norm_name, EnvInfo};
use crate::safety::safety;
use crate::tree::{Tree, ROOT};
use crate::util::{env_dir, now_unix};
use std::collections::HashSet;

const MB: u64 = 1024 * 1024;

#[derive(Clone)]
pub struct Candidate {
    pub path: String,
    pub size: u64,
    pub files: u32,
    pub mtime: u32,
    pub category: String,
    pub match_info: String,
    /// Shown for information; the AI may never recommend deleting it.
    pub flag_only: bool,
    /// Whether the user may tick it at all.
    pub tickable: bool,
    /// Delete the contents but keep the folder itself (e.g. Temp).
    pub keep_root: bool,
    pub selected: bool,
    pub ai: AiState,
    pub deleted: Option<String>,
}

struct Builder<'a> {
    tree: &'a Tree,
    out: Vec<Candidate>,
    taken: HashSet<u32>,
    /// Ancestors of taken nodes (so we never add an overlapping parent).
    anc: HashSet<u32>,
}

impl<'a> Builder<'a> {
    fn overlaps(&self, n: u32) -> bool {
        if self.taken.contains(&n) || self.anc.contains(&n) {
            return true;
        }
        let mut cur = n;
        while cur != ROOT {
            cur = self.tree.node(cur).parent;
            if self.taken.contains(&cur) {
                return true;
            }
        }
        false
    }

    fn add_node(&mut self, n: u32, category: &str, match_info: String, opts: Opts) {
        let nd = *self.tree.node(n);
        if nd.size < opts.min.max(MB) || self.overlaps(n) {
            return;
        }
        let path = self.tree.path(n);
        if safety().is_no_offer(&path) {
            return;
        }
        let tickable = opts.tickable && safety().can_delete(&path).is_ok();
        self.taken.insert(n);
        let mut cur = n;
        while cur != ROOT {
            cur = self.tree.node(cur).parent;
            self.anc.insert(cur);
        }
        self.out.push(Candidate {
            path,
            size: nd.size,
            files: nd.files,
            mtime: nd.mtime,
            category: category.to_string(),
            match_info,
            flag_only: opts.flag_only,
            tickable,
            keep_root: opts.keep_root && nd.is_dir,
            selected: false,
            ai: AiState::None,
            deleted: None,
        });
    }

    fn add_path(&mut self, path: &str, category: &str, match_info: String, opts: Opts) {
        if let Some(n) = self.tree.find(path) {
            self.add_node(n, category, match_info, opts);
        }
    }
}

#[derive(Clone, Copy)]
struct Opts {
    keep_root: bool,
    flag_only: bool,
    tickable: bool,
    min: u64,
}
const CACHE: Opts = Opts { keep_root: false, flag_only: false, tickable: true, min: MB };
const CONTENTS: Opts = Opts { keep_root: true, flag_only: false, tickable: true, min: MB };
const FLAG: Opts = Opts { keep_root: false, flag_only: true, tickable: true, min: 50 * MB };
const FLAG_LOCKED: Opts = Opts { keep_root: false, flag_only: true, tickable: false, min: 100 * MB };
const LEFTOVER: Opts = Opts { keep_root: false, flag_only: false, tickable: true, min: 10 * MB };

fn tool_info(env: &EnvInfo, tool: &str) -> String {
    match env.devtools.iter().find(|t| t.name == tool) {
        Some(t) => format!("{tool} installed ({})", t.path),
        None => format!("{tool} not found on PATH"),
    }
}

const SYSTEM_NAMES: &[&str] = &[
    "microsoft", "packages", "temp", "programs", "comms", "connecteddevicesplatform", "d3dscache",
    "crashdumps", "history", "virtualstore", "publishers", "placeholdertilelogofolder", "iconcache",
    "elevateddiagnostics", "packagecache", "ssh", "usoprivate", "usoshared", "softwaredistribution",
    "windows", "windowsholographicdevices", "applicationdata", "desktop", "documents", "startmenu",
    "templates", "favorites", "intel", "nvidia", "nvidiacorporation", "amd", "realtek", "dell", "hp",
    "lenovo", "asus", "oem", "regid19910615commicrosoft", "regid199106commicrosoft", "squirreltemp",
    "peerdistrepub", "microsoftedge", "sun", "oracle", "identities", "low", "fontcache", "ssl",
    "npm", "npmcache", "pip", "uv", "yarn", "pnpm", "pnpmcache", "gobuild", "nuget", "pypoetry",
];

pub fn find(tree: &Tree, env: &EnvInfo) -> Vec<Candidate> {
    let mut b = Builder { tree, out: Vec::new(), taken: HashSet::new(), anc: HashSet::new() };
    let home = env_dir("USERPROFILE");
    let local = env_dir("LOCALAPPDATA");
    let roaming = env_dir("APPDATA");

    // --- Temp / crash dumps (delete contents, keep the folder) ---
    b.add_path(&format!(r"{local}\Temp"), "Temp files", "user temp folder".into(), CONTENTS);
    b.add_path(&format!(r"{local}\CrashDumps"), "Crash dumps", "app crash dumps".into(), CONTENTS);
    for wer in [r"C:\ProgramData\Microsoft\Windows\WER", &format!(r"{local}\Microsoft\Windows\WER")] {
        for sub in ["ReportArchive", "ReportQueue", "Temp"] {
            b.add_path(&format!(r"{wer}\{sub}"), "Crash dumps", "Windows Error Reporting".into(), CONTENTS);
        }
    }
    b.add_path(&format!(r"{local}\D3DSCache"), "Shader cache", "DirectX shader cache".into(), CONTENTS);

    // --- Rust ---
    let cargo = tool_info(env, "cargo");
    for sub in [r"registry\cache", r"registry\src", r"registry\index", r"git\checkouts", r"git\db"] {
        b.add_path(&format!(r"{home}\.cargo\{sub}"), "Cargo cache", cargo.clone(), CACHE);
    }
    let rustup = tool_info(env, "rustup");
    for sub in ["downloads", "tmp"] {
        b.add_path(&format!(r"{home}\.rustup\{sub}"), "Rustup cache", rustup.clone(), CACHE);
    }
    if let Some(tc) = tree.find(&format!(r"{home}\.rustup\toolchains")) {
        let def = env.rust_default_toolchain.clone().unwrap_or_default();
        for &c in tree.children(tc) {
            let name = tree.name(c);
            if !def.is_empty() && name.eq_ignore_ascii_case(&def) {
                continue;
            }
            let info = if def.is_empty() {
                "default toolchain unknown".to_string()
            } else {
                format!("not the default toolchain ({def})")
            };
            b.add_node(c, "Rust toolchain", info, Opts { min: 100 * MB, ..CACHE });
        }
    }

    // --- Node / bun ---
    let npm = tool_info(env, "npm");
    for p in [format!(r"{local}\npm-cache"), format!(r"{roaming}\npm-cache"), format!(r"{home}\.npm\_cacache")] {
        b.add_path(&p, "npm cache", npm.clone(), CACHE);
    }
    b.add_path(&format!(r"{local}\Yarn\Cache"), "yarn cache", tool_info(env, "yarn"), CACHE);
    b.add_path(&format!(r"{local}\pnpm-cache"), "pnpm cache", tool_info(env, "pnpm"), CACHE);
    b.add_path(&format!(r"{local}\pnpm\store"), "pnpm store", tool_info(env, "pnpm"), CACHE);
    b.add_path(&format!(r"{home}\.bun\install\cache"), "bun cache", tool_info(env, "bun"), CACHE);

    // --- Python / ML ---
    let pip = tool_info(env, "pip");
    b.add_path(&format!(r"{local}\pip\cache"), "pip cache", pip.clone(), CACHE);
    b.add_path(&format!(r"{home}\.cache\pip"), "pip cache", pip, CACHE);
    b.add_path(&format!(r"{local}\uv\cache"), "uv cache", tool_info(env, "uv"), CACHE);
    b.add_path(&format!(r"{home}\.cache\uv"), "uv cache", tool_info(env, "uv"), CACHE);
    b.add_path(&format!(r"{local}\pypoetry\Cache"), "poetry cache", "python package cache".into(), CACHE);
    for c in ["anaconda3", "miniconda3", ".conda"] {
        b.add_path(&format!(r"{home}\{c}\pkgs"), "conda pkgs cache", tool_info(env, "conda"), CACHE);
    }
    b.add_path(&format!(r"{home}\.cache\huggingface"), "HuggingFace cache", "downloaded models/datasets".into(), CACHE);
    b.add_path(&format!(r"{home}\.cache\torch"), "torch cache", "downloaded model weights".into(), CACHE);
    b.add_path(&format!(r"{local}\ms-playwright"), "Playwright browsers", "browser binaries downloaded by Playwright; re-downloaded on demand".into(), CACHE);

    // --- Other dev caches ---
    b.add_path(&format!(r"{home}\.gradle\caches"), "Gradle cache", tool_info(env, "gradle"), CACHE);
    b.add_path(&format!(r"{home}\.m2\repository"), "Maven repository", tool_info(env, "mvn"), CACHE);
    b.add_path(&format!(r"{home}\.nuget\packages"), "NuGet cache", tool_info(env, "dotnet"), CACHE);
    b.add_path(&format!(r"{local}\NuGet\v3-cache"), "NuGet cache", tool_info(env, "dotnet"), CACHE);
    b.add_path(&format!(r"{local}\go-build"), "Go build cache", tool_info(env, "go"), CACHE);
    if let Some(dc) = tree.find(&format!(r"{home}\.cache")) {
        for &c in tree.children(dc) {
            if tree.node(c).is_dir {
                let n = tree.name(c).to_string();
                b.add_node(c, "Cache folder", format!(r"~\.cache\{n}"), Opts { min: 50 * MB, ..CACHE });
            }
        }
    }

    // --- Whole-tree searches: Rust target dirs, node_modules, vhdx, app caches ---
    let old = now_unix().saturating_sub(30 * 86400);
    let local_l = local.to_lowercase();
    let roaming_l = roaming.to_lowercase();
    let mut targets = Vec::new();
    let mut node_modules = Vec::new();
    let mut vdisks = Vec::new();
    let mut app_caches = Vec::new();
    for i in 1..tree.nodes.len() as u32 {
        let nd = tree.node(i);
        let name = tree.name(i);
        if nd.is_dir {
            if name.eq_ignore_ascii_case("target") && nd.size >= 10 * MB {
                let p = nd.parent;
                let has_toml = tree.child_named(p, "Cargo.toml").is_some();
                let looks = ["CACHEDIR.TAG", ".rustc_info.json", "debug", "release"]
                    .iter()
                    .any(|m| tree.child_named(i, m).is_some());
                if has_toml && looks {
                    targets.push(i);
                }
            } else if name.eq_ignore_ascii_case("node_modules") && nd.size >= 100 * MB {
                let p = nd.parent;
                let mut nested = false;
                let mut a = p;
                while a != ROOT {
                    let an = tree.name(a);
                    if an.eq_ignore_ascii_case("node_modules") || an.eq_ignore_ascii_case("npm") {
                        nested = true; // inside another package or a global npm install
                        break;
                    }
                    a = tree.node(a).parent;
                }
                if !nested && tree.child_named(p, "package.json").is_some() {
                    node_modules.push(i);
                }
            } else if nd.size >= 100 * MB
                && matches!(
                    name.to_lowercase().as_str(),
                    "cache" | "cache_data" | "code cache" | "gpucache" | "cache2" | "shadercache" | "grshadercache"
                )
            {
                app_caches.push(i);
            }
        } else if nd.size >= 100 * MB {
            let l = name.to_lowercase();
            if l.ends_with(".vhdx") || l.ends_with(".vhd") {
                vdisks.push(i);
            }
        }
    }
    for n in vdisks {
        let p = tree.path(n).to_lowercase();
        let what = if p.contains("docker") {
            "Docker virtual disk"
        } else if p.contains(r"\packages\") {
            "WSL distro virtual disk"
        } else {
            "virtual disk"
        };
        b.add_node(
            n,
            "WSL/Docker disk (flag only)",
            format!("{what}; use `wsl --unregister`/Docker prune or compact instead of deleting"),
            FLAG_LOCKED,
        );
    }
    for n in targets {
        let proj = tree.path(tree.node(n).parent);
        b.add_node(n, "Rust target dir", format!("build output of {proj} ({cargo})"), CACHE);
    }

    // --- Old installers in Downloads (flag only) ---
    if let Some(dl) = tree.find(&format!(r"{home}\Downloads")) {
        let exts = [".exe", ".msi", ".msix", ".msixbundle", ".appx", ".appxbundle", ".iso"];
        let mut stack = vec![(dl, 0)];
        while let Some((d, depth)) = stack.pop() {
            for &c in tree.children(d) {
                let nd = tree.node(c);
                if nd.is_dir {
                    if depth < 2 {
                        stack.push((c, depth + 1));
                    }
                    continue;
                }
                let l = tree.name(c).to_lowercase();
                if exts.iter().any(|e| l.ends_with(e)) && nd.mtime < old {
                    b.add_node(c, "Old installer (flag only)", "installer in Downloads, >30 days old".into(), Opts { min: 20 * MB, ..FLAG });
                }
            }
        }
    }

    // --- Windows.old (flag only, use Disk Cleanup) ---
    b.add_path(r"C:\Windows.old", "Windows.old (flag only)", "previous Windows install; remove with Disk Cleanup / Storage Sense".into(), FLAG_LOCKED);

    for n in node_modules {
        let proj = tree.path(tree.node(n).parent);
        b.add_node(n, "node_modules", format!("dependencies of {proj}; reinstall with npm/bun install ({npm})"), Opts { min: 100 * MB, ..CACHE });
    }
    for n in app_caches {
        let p = tree.path(n).to_lowercase();
        if p.starts_with(&local_l) || p.starts_with(&roaming_l) {
            b.add_node(n, "App cache", "cache folder inside an app's data".into(), Opts { min: 100 * MB, ..CONTENTS });
        }
    }

    // --- Leftovers: AppData / ProgramData folders matching no installed program ---
    let roots = [
        local.clone(),
        roaming.clone(),
        format!(r"{home}\AppData\LocalLow"),
        r"C:\ProgramData".to_string(),
    ];
    for r in &roots {
        let Some(rn) = tree.find(r) else { continue };
        for &c in tree.children(rn) {
            if !tree.node(c).is_dir {
                continue;
            }
            let name = tree.name(c);
            let nn = norm_name(name);
            if SYSTEM_NAMES.contains(&nn.as_str()) || nn.starts_with("regid") || name.starts_with('{') {
                continue;
            }
            if env.matcher.find(name).is_none() {
                b.add_node(c, "Leftover?", "no installed program / tool / process matches this folder".into(), LEFTOVER);
            }
        }
    }
    // Appx package data for packages that are no longer installed.
    if !env.appx.is_empty() {
        if let Some(pk) = tree.find(&format!(r"{local}\Packages")) {
            for &c in tree.children(pk) {
                let fam = tree.name(c);
                let pkg = fam.split('_').next().unwrap_or("").to_lowercase();
                if !pkg.is_empty() && !env.appx.contains(&pkg) {
                    b.add_node(c, "Leftover? (Appx data)", format!("package {pkg} is not installed"), LEFTOVER);
                }
            }
        }
    }

    let mut out = b.out;
    out.sort_by(|a, b| b.size.cmp(&a.size));
    out
}
