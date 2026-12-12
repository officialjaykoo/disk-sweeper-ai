"""Generate reference/seed.json (the editable known-locations list).

Sources (data only, no code is copied):
  * BleachBit CleanerML (GPL-3.0, https://github.com/bleachbit/bleachbit/tree/master/cleaners):
    Windows paths of cache / crash-report / log / temp options only. Options that touch cookies,
    history, passwords, sessions, site data, forms or sync are never imported.
  * czkawka (MIT, https://github.com/qarmin/czkawka): temporary-file extensions
    (czkawka_core/src/tools/temporary/mod.rs) and default Windows exclusions
    (czkawka_core/src/common/items.rs).
  * Hand-written disk-sweeper entries: dev tools under the user profile, model folders, secrets.

usage: python -I tools/gen_seed.py <bleachbit/cleaners dir> reference/seed.json
"""
import itertools, json, os, re, sys
import xml.etree.ElementTree as ET

KEEP = {"cache": "cache", "crash_reports": "crash", "logs": "logs", "log": "logs", "tmp": "temp",
        "temp": "temp", "temporary_files": "temp", "ide_cache": "cache", "gradle_cache": "cache",
        "debug_logs": "logs"}
# Never import a path containing any of these (personal data, not cache).
DENY = ["session storage", "blob_storage", "\\webcache", "\\userdata\\", "history", "domstore",
        "network persistent state", "cookies", "local storage", "indexeddb", "%documents%",
        "%windowssystem%", "netpredictions", "\\storage\\ext\\", "safe browsing", "b*.tmp",
        "shared dictionary", "\\default\\default\\", "\\profile *\\default\\", "bugsnag"]


def win(el):
    return el.get("os") in (None, "windows")


def bleachbit(d):
    out = {}
    for fn in sorted(os.listdir(d)):
        if not fn.endswith(".xml"):
            continue
        try:
            root = ET.parse(os.path.join(d, fn)).getroot()
        except ET.ParseError:
            continue
        label = (root.findtext("label") or root.get("id")).strip()
        vars_ = {v.get("name"): [x.text.strip() for x in v.findall("value") if win(x) and x.text]
                 for v in root.findall("var")}
        for opt in root.findall("option"):
            kind = KEEP.get(opt.get("id"))
            if not kind:
                continue
            for a in opt.findall("action"):
                if not win(a) or a.get("command") != "delete" or not a.get("path"):
                    continue
                if a.get("search") not in ("walk.all", "walk.files", "walk.top"):
                    continue  # directories only; single files and globs are skipped
                path = a.get("path")
                names = re.findall(r"\$\$(\w+)\$\$", path)
                for combo in itertools.product(*[vars_.get(n, []) for n in names]):
                    p = path
                    for n, v in zip(names, combo):
                        p = p.replace(f"$${n}$$", v)
                    p = p.replace("/", "\\").rstrip("\\")
                    p = re.sub(r"(?i)%userprofile%\\appdata\\roaming", "%APPDATA%", p)
                    p = re.sub(r"(?i)%localappdatalow%", r"%USERPROFILE%\\AppData\\LocalLow", p)
                    p = re.sub(r"(?i)%localappdata%", "%LOCALAPPDATA%", p)
                    p = re.sub(r"(?i)%appdata%", "%APPDATA%", p)
                    if not p.startswith("%") or any(x in p.lower() for x in DENY):
                        continue
                    key = p.lower()
                    if key not in out:
                        out[key] = {"pattern": p, "owner": label, "kind": kind, "safe": True,
                                    "source": f"bleachbit:{fn}"}
    return list(out.values())


def e(pattern, owner, kind, safe, detect=None, note=""):
    d = {"pattern": pattern, "owner": owner, "kind": kind, "safe": safe, "source": "disk-sweeper"}
    if detect:
        d["detect"] = detect
    if note:
        d["note"] = note
    return d


H = "%USERPROFILE%"
L = "%LOCALAPPDATA%"
R = "%APPDATA%"
HAND = [
    # --- tool roots under the profile (whole folder offered only when the tool is gone) ---
    e(H + r"\.cargo", "Rust (cargo)", "tool", False, ["cargo", "rustup"]),
    e(H + r"\.rustup", "Rust (rustup)", "tool", False, ["rustup", "cargo"]),
    e(H + r"\.npm", "npm", "tool", False, ["npm", "node"]),
    e(H + r"\.bun", "bun", "tool", False, ["bun"]),
    e(H + r"\.deno", "Deno", "tool", False, ["deno"]),
    e(H + r"\.gradle", "Gradle", "tool", False, ["gradle", "android studio", "intellij", "jetbrains"]),
    e(H + r"\.m2", "Maven", "tool", False, ["mvn", "maven", "intellij", "jetbrains"]),
    e(H + r"\.nuget", ".NET / NuGet", "tool", False, ["dotnet", "visual studio", "rider"]),
    e(H + r"\.dotnet", ".NET SDK", "tool", False, ["dotnet"]),
    e(H + r"\.vscode", "Visual Studio Code", "tool", False, ["code", "visual studio code"],
      "VS Code extensions; reinstallable but holds your extension set"),
    e(H + r"\.android", "Android SDK / Studio", "tool", False, ["android studio", "adb"]),
    e(H + r"\.conda", "conda", "tool", False, ["conda", "anaconda", "miniconda"]),
    e(H + r"\anaconda3", "Anaconda", "tool", False, ["conda", "anaconda"]),
    e(H + r"\miniconda3", "Miniconda", "tool", False, ["conda", "miniconda"]),
    e(H + r"\.pyenv", "pyenv-win", "tool", False, ["pyenv"]),
    e(H + r"\go", "Go (GOPATH)", "tool", False, ["go"]),
    e(H + r"\.claude", "Claude Code", "data", False, ["claude"], "settings, sessions and memory"),
    e(H + r"\.codex", "Codex CLI", "data", False, ["codex"]),
    e(H + r"\.gemini", "Gemini CLI", "data", False, ["gemini"]),
    e(H + r"\.config", "various tools", "settings", False),
    e(H + r"\.cache", "various tools (XDG cache)", "cache-root", False),
    # --- cache parts of those tools ---
    e(H + r"\.cargo\registry\cache", "Rust (cargo)", "cache", True, ["cargo"]),
    e(H + r"\.cargo\registry\src", "Rust (cargo)", "cache", True, ["cargo"]),
    e(H + r"\.cargo\registry\index", "Rust (cargo)", "cache", True, ["cargo"]),
    e(H + r"\.cargo\git\checkouts", "Rust (cargo)", "cache", True, ["cargo"]),
    e(H + r"\.cargo\git\db", "Rust (cargo)", "cache", True, ["cargo"]),
    e(H + r"\.rustup\downloads", "Rust (rustup)", "cache", True, ["rustup"]),
    e(H + r"\.rustup\tmp", "Rust (rustup)", "temp", True, ["rustup"]),
    e(H + r"\.npm\_cacache", "npm", "cache", True, ["npm"]),
    e(H + r"\.npm\_npx", "npm", "cache", True, ["npm"]),
    e(H + r"\.npm\_logs", "npm", "logs", True, ["npm"]),
    e(H + r"\.bun\install\cache", "bun", "cache", True, ["bun"]),
    e(H + r"\.gradle\caches", "Gradle", "cache", True, ["gradle"]),
    e(H + r"\.gradle\daemon", "Gradle", "logs", True, ["gradle"]),
    e(H + r"\.gradle\wrapper\dists", "Gradle", "cache", True, ["gradle"], "re-downloaded per project"),
    e(H + r"\.m2\repository", "Maven", "cache", True, ["mvn"]),
    e(H + r"\.nuget\packages", ".NET / NuGet", "cache", True, ["dotnet"]),
    e(H + r"\.android\cache", "Android SDK / Studio", "cache", True),
    e(H + r"\.conda\pkgs", "conda", "cache", True, ["conda"]),
    e(H + r"\anaconda3\pkgs", "Anaconda", "cache", True, ["conda"]),
    e(H + r"\miniconda3\pkgs", "Miniconda", "cache", True, ["conda"]),
    e(H + r"\.pyenv\pyenv-win\install_cache", "pyenv-win", "cache", True),
    e(H + r"\go\pkg\mod\cache", "Go", "cache", True, ["go"]),
    e(H + r"\.cache\pip", "pip", "cache", True, ["pip", "python"]),
    e(H + r"\.cache\uv", "uv", "cache", True, ["uv"]),
    e(H + r"\.cache\pre-commit", "pre-commit", "cache", True),
    e(H + r"\.cache\yarn", "yarn", "cache", True),
    e(H + r"\.cache\selenium", "Selenium", "cache", True),
    e(H + r"\.cache\puppeteer", "Puppeteer", "cache", True),
    e(H + r"\.cache\ms-playwright", "Playwright", "cache", True),
    # --- model weights: information only ---
    e(H + r"\.cache\huggingface", "Hugging Face", "model", False),
    e(H + r"\.cache\torch", "PyTorch", "model", False),
    e(H + r"\.ollama", "Ollama", "model", False),
    e(H + r"\.lmstudio", "LM Studio", "model", False),
    # --- secrets: never offered ---
    *[e(H + "\\" + d, "credentials", "secrets", False) for d in
      [".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".password-store", ".git-credentials"]],
    # --- AppData caches of dev tools and common apps ---
    e(L + r"\npm-cache", "npm", "cache", True, ["npm"]),
    e(R + r"\npm-cache", "npm", "cache", True, ["npm"]),
    e(L + r"\Yarn\Cache", "yarn", "cache", True),
    e(L + r"\pnpm-cache", "pnpm", "cache", True),
    e(L + r"\pnpm\store", "pnpm", "cache", True),
    e(L + r"\pip\cache", "pip", "cache", True),
    e(L + r"\uv\cache", "uv", "cache", True),
    e(L + r"\pypoetry\Cache", "Poetry", "cache", True),
    e(L + r"\NuGet\v3-cache", ".NET / NuGet", "cache", True),
    e(L + r"\NuGet\plugins-cache", ".NET / NuGet", "cache", True),
    e(L + r"\go-build", "Go", "cache", True),
    e(L + r"\ms-playwright", "Playwright", "cache", True, None, "browser binaries, re-downloaded on demand"),
    e(L + r"\Pub\Cache", "Dart / Flutter", "cache", True),
    e(L + r"\D3DSCache", "DirectX", "cache", True),
    e(L + r"\Unity\cache", "Unity", "cache", True),
    e(L + r"\JetBrains\*\caches", "JetBrains IDEs", "cache", True),
    e(L + r"\JetBrains\*\log", "JetBrains IDEs", "logs", True),
    e(L + r"\electron\Cache", "Electron", "cache", True),
    e(L + r"\SquirrelTemp", "Squirrel installers", "temp", True),
    e(L + r"\Microsoft\Windows\INetCache", "Windows (WinINet)", "cache", True),
    e(R + r"\Code\User", "Visual Studio Code", "settings", False),
    e(R + r"\Code\User\workspaceStorage", "Visual Studio Code", "data", False),
]

CZKAWKA_TEMP_EXTENSIONS = ["#", "thumbs.db", ".bak", "~", ".tmp", ".temp", ".ds_store", ".crdownload",
                           ".part", ".cache", ".dmp", ".download", ".partial"]
CZKAWKA_EXCLUDED = ["*\\.git\\*", "*:\\$SysReset\\*", "*:\\OneDriveTemp\\*"]


def main():
    entries = HAND + bleachbit(sys.argv[1])
    seen, uniq = set(), []
    for x in entries:
        k = x["pattern"].lower()
        if k not in seen:
            seen.add(k)
            uniq.append(x)
    doc = {
        "about": "Known locations: a hint, not truth. Edit freely; entries with source 'user' are your own "
                 "decisions and win over everything else. kind: cache|temp|logs|crash (deletable), "
                 "tool|data|settings|cache-root (only parts are offered), model (info only), secrets (never).",
        "temp_extensions": CZKAWKA_TEMP_EXTENSIONS,
        "excluded_globs": CZKAWKA_EXCLUDED,
        "entries": uniq,
    }
    with open(sys.argv[2], "w", encoding="utf-8") as f:
        json.dump(doc, f, indent=1, ensure_ascii=False)
    print(len(uniq), "entries")


main()
