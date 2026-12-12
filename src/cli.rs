//! Command line for scripts and AI agents. Same engine and verdicts as the GUI.
//!
//!   disk-sweeper-ai scan [--json] [--stage 0|1|2|3|info] [--walk] [--lang ko|en]
//!   disk-sweeper-ai delete --ids a,b,... [--dry-run] [--walk]      (Recycle Bin only)
//!   disk-sweeper-ai exclude --ids a,b,... | --list | --remove a,b,...
//!
//! Permanent deletion is GUI-only. See CLAUDE.md for the JSON format and exit codes.

use crate::delete::{self, Ctl, DelItem};
use crate::scan::ScanResult;
use crate::settings::ExcludeList;
use crate::stages::{self, item_id, Candidate, Kind, Mode, Plan};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Exit codes (documented in CLAUDE.md).
pub const OK: i32 = 0;
pub const USAGE: i32 = 1;
pub const REFUSED: i32 = 2;
pub const FAILED: i32 = 3;

pub const COMMANDS: &[&str] = &["scan", "delete", "exclude"];

pub fn run(args: &[String]) -> i32 {
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    let rest = &args[2.min(args.len())..];
    match cmd {
        "scan" => scan(rest),
        "delete" => delete_cmd(rest),
        "exclude" => exclude(rest),
        _ => usage(&format!("unknown command {cmd:?}")),
    }
}

fn usage(msg: &str) -> i32 {
    eprintln!("error: {msg}");
    eprintln!("usage:");
    eprintln!("  disk-sweeper-ai scan [--json] [--stage 0|1|2|3|info] [--walk] [--lang ko|en]");
    eprintln!("  disk-sweeper-ai delete --ids a,b,... [--dry-run] [--walk]   (Recycle Bin only)");
    eprintln!("  disk-sweeper-ai exclude --ids a,b,... | --list | --remove a,b,...");
    USAGE
}

fn flag(args: &[String], f: &str) -> bool {
    args.iter().any(|a| a == f)
}

fn value<'a>(args: &'a [String], f: &str) -> Option<&'a str> {
    args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn ids(args: &[String], f: &str) -> Option<Vec<String>> {
    let v: Vec<String> = value(args, f)?.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    (!v.is_empty()).then_some(v)
}

/// Reject flags this command does not know, so a typo never runs a different action.
fn check_flags(args: &[String], known: &[&str], with_value: &[&str]) -> Result<(), String> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if with_value.contains(&a) {
            if args.get(i + 1).is_none() {
                return Err(format!("{a} needs a value"));
            }
            i += 2;
            continue;
        }
        if !known.contains(&a) {
            return Err(format!("unknown option {a:?}"));
        }
        i += 1;
    }
    Ok(())
}

struct Ctx {
    scan: ScanResult,
    plan: Plan,
}

/// Scan + environment (with winget, as the GUI) + reference list + exclude list + AI cache.
fn build(force_walk: bool) -> Ctx {
    let env_thread = std::thread::spawn(|| {
        let mut env = crate::env::detect();
        env.set_winget(crate::env::winget_list());
        env
    });
    let scan = crate::scan::scan(force_walk);
    let env = env_thread.join().unwrap_or_else(|_| crate::env::detect());
    let reference = crate::reference::Reference::load();
    let excluded = ExcludeList::load().keys();
    let plan = stages::build(&scan.tree, &env, &reference, &excluded, scan.recycle, crate::util::is_admin());
    Ctx { scan, plan }
}

/// What `scan` showed, per id: `delete` refuses an item whose targets changed or that grew
/// a lot since then, so the agent never deletes something the user did not see.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
struct Shown {
    targets: Vec<String>,
    size: u64,
    /// Unix seconds.
    at: i64,
}

/// A scan is "recent" for this long.
const SHOWN_MAX_AGE: i64 = 24 * 3600;

fn shown_path() -> PathBuf {
    crate::util::data_dir().join("cache").join("cli-last-scan.json")
}

fn load_shown() -> HashMap<String, Shown> {
    std::fs::read_to_string(shown_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Remember the items a scan printed (merged with earlier scans; old entries dropped).
fn save_shown(items: &[&Candidate], now: i64) {
    let mut all = load_shown();
    all.retain(|_, s| now - s.at <= SHOWN_MAX_AGE);
    for c in items {
        all.insert(c.id(), shown(c, now));
    }
    let path = shown_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string(&all).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn target_sig(c: &Candidate) -> Vec<String> {
    let mut v: Vec<String> = c
        .targets
        .iter()
        .map(|t| format!("{}|{}|{}", crate::safety::norm(&t.path), t.keep_root, t.filter.describe().trim()))
        .collect();
    v.sort();
    v
}

fn shown(c: &Candidate, now: i64) -> Shown {
    Shown { targets: target_sig(c), size: c.size, at: now }
}

/// Why `delete` refuses this item compared with what `scan` showed: (code, detail).
fn changed_since_scan(saved: Option<&Shown>, c: &Candidate, now: i64) -> Option<(&'static str, String)> {
    let Some(s) = saved.filter(|s| now - s.at <= SHOWN_MAX_AGE && s.at <= now + 60) else {
        return Some(("not_scanned", "run scan again and show the user the list first".into()));
    };
    if s.targets != target_sig(c) {
        return Some(("changed", "its folders changed since the scan".into()));
    }
    // Grew by more than 10% (and more than 1 MB): the user saw a different size.
    if c.size > s.size + s.size / 10 && c.size - s.size > 1024 * 1024 {
        return Some(("changed", format!("size grew from {} to {} bytes since the scan", s.size, c.size)));
    }
    None
}

fn disk() -> Value {
    let (total, free) = crate::util::disk_space("C:\\");
    let used = total.saturating_sub(free);
    let pct = if total > 0 { (used as f64 * 1000.0 / total as f64).round() / 10.0 } else { 0.0 };
    json!({ "drive": "C:", "total_bytes": total, "free_bytes": free, "used_bytes": used, "used_pct": pct })
}

fn mode_str(m: Mode) -> &'static str {
    match m {
        Mode::Permanent => "permanent",
        Mode::Recycle => "recycle",
        Mode::EmptyRecycleBin => "empty_recycle_bin",
    }
}

/// Why `delete --ids` refuses this item, if it does.
fn cli_refusal(c: &Candidate) -> Option<&'static str> {
    if c.kind == Kind::Windows || c.stop_service.is_some() {
        Some("windows_tier")
    } else if c.mode == Mode::EmptyRecycleBin {
        Some("permanent_only")
    } else if !c.tickable {
        Some("needs_admin")
    } else {
        None
    }
}

fn item_json(c: &Candidate) -> Value {
    let (verdict, reason) = c.verdict();
    let decided_by = if c.user.is_some() {
        "user"
    } else if c.rule.sure {
        "rule"
    } else if c.ai.verdict().is_some() {
        "rule+ai"
    } else {
        "rule_unconfirmed"
    };
    let refusal = cli_refusal(c);
    json!({
        "id": c.id(),
        "stage": c.stage,
        "kind": c.kind.as_str(),
        "title": c.title,
        "category": c.category,
        "owner": c.owner,
        "path": c.key,
        "targets": c.targets.iter().map(|t| json!({
            "path": t.path,
            "contents_only": t.keep_root,
            "filter": t.filter.describe().trim().to_string(),
        })).collect::<Vec<_>>(),
        "size_bytes": c.size,
        "files": c.files,
        "modified": crate::util::fmt_date(c.mtime),
        "verdict": verdict.as_str(),
        "reason": reason,
        "decided_by": decided_by,
        "rule_verdict": c.rule.verdict.as_str(),
        "ai_verdict": c.ai.verdict().map(|v| v.as_str()),
        "needs_admin": c.needs_admin,
        "delete_mode": mode_str(c.mode),
        "cli_deletable": refusal.is_none(),
        "cli_refusal": refusal,
    })
}

fn scan(args: &[String]) -> i32 {
    if let Err(e) = check_flags(args, &["--json", "--walk"], &["--stage", "--lang"]) {
        return usage(&e);
    }
    let stage = value(args, "--stage");
    let want_stage: Option<u8> = match stage {
        None | Some("info") => None,
        Some(s) => match s.parse::<u8>() {
            Ok(n) if n < 4 => Some(n),
            _ => return usage("--stage must be 0, 1, 2, 3 or info"),
        },
    };
    let info_only = stage == Some("info");
    let ctx = build(flag(args, "--walk"));
    let plan = &ctx.plan;
    let stages: Vec<Value> = (0..4u8)
        .filter(|s| !info_only && want_stage.is_none_or(|w| w == *s))
        .map(|s| {
            let v: Vec<&Candidate> = plan.cands.iter().filter(|c| c.stage == s).collect();
            json!({
                "stage": s,
                "title": stages::stage_title(s),
                "items": v.len(),
                "listed_bytes": v.iter().map(|c| c.size).sum::<u64>(),
                "recommended_bytes": v.iter().filter(|c| c.recommended() && c.tickable).map(|c| c.size).sum::<u64>(),
                "needs_admin_bytes": v.iter().filter(|c| !c.tickable && c.needs_admin).map(|c| c.size).sum::<u64>(),
            })
        })
        .collect();
    let items: Vec<&Candidate> = plan.cands.iter().filter(|c| !info_only && want_stage.is_none_or(|w| w == c.stage)).collect();
    let info: Vec<Value> = if stage.is_none() || info_only {
        plan.info
            .iter()
            .map(|i| {
                json!({
                    "id": item_id(&i.path),
                    "kind": Kind::BigFile.as_str(),
                    "category": i.category,
                    "path": i.path,
                    "size_bytes": i.size,
                    "modified": crate::util::fmt_date(i.mtime),
                    "verdict": "info",
                    "reason": i.note,
                    "cli_deletable": false,
                    "cli_refusal": "info_only",
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    save_shown(&items, chrono::Utc::now().timestamp());
    if flag(args, "--json") {
        let tb = &plan.tier_b;
        let out = json!({
            "schema": 1,
            "lang": rust_i18n::locale().to_string(),
            "admin": crate::util::is_admin(),
            "scan_mode": match ctx.scan.mode { crate::scan::Mode::Mft => "mft", crate::scan::Mode::Walk => "walk" },
            "scan_note": ctx.scan.note,
            "disk": disk(),
            "recommended_bytes": stages.iter().map(|s| s["recommended_bytes"].as_u64().unwrap_or(0)).sum::<u64>(),
            "stages": stages,
            "items": items.iter().map(|c| item_json(c)).collect::<Vec<_>>(),
            "info": info,
            "windows_official_tools_only": {
                "windows_old_bytes": tb.windows_old,
                "windows_bt_bytes": tb.windows_bt,
                "hiberfil_bytes": tb.hiberfil,
            },
            "hidden_by_exclude": plan.hidden,
        });
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
    } else {
        let d = disk();
        println!("C: {}% used, {} free", d["used_pct"], crate::util::fmt_size(d["free_bytes"].as_u64().unwrap_or(0)));
        for s in &stages {
            println!(
                "\n== {} — recommended {}",
                s["title"].as_str().unwrap_or(""),
                crate::util::fmt_size(s["recommended_bytes"].as_u64().unwrap_or(0))
            );
            for c in items.iter().filter(|c| Some(c.stage as u64) == s["stage"].as_u64()) {
                let (v, reason) = c.verdict();
                println!("  {}  {:<6} {:>9}  {}\n                {}", c.id(), v.as_str(), crate::util::fmt_size(c.size), c.title, reason);
            }
        }
        if !info.is_empty() {
            println!("\n== info only (not deletable here)");
            for i in &info {
                println!("  {}  info   {:>9}  {}", i["id"].as_str().unwrap_or(""), crate::util::fmt_size(i["size_bytes"].as_u64().unwrap_or(0)), i["path"].as_str().unwrap_or(""));
            }
        }
    }
    OK
}

enum Found<'a> {
    Item(&'a Candidate),
    Info(String),
    Excluded(String),
    Unknown,
}

fn find<'a>(plan: &'a Plan, excluded: &ExcludeList, id: &str) -> Found<'a> {
    if let Some(c) = plan.cands.iter().find(|c| c.id() == id) {
        return Found::Item(c);
    }
    if let Some(i) = plan.info.iter().find(|i| item_id(&i.path) == id) {
        return Found::Info(i.path.clone());
    }
    if let Some(e) = excluded.items.iter().find(|e| item_id(&e.path) == id) {
        return Found::Excluded(e.path.clone());
    }
    Found::Unknown
}

fn delete_cmd(args: &[String]) -> i32 {
    if let Err(e) = check_flags(args, &["--dry-run", "--walk"], &["--ids", "--lang"]) {
        return usage(&e);
    }
    let Some(want) = ids(args, "--ids") else { return usage("delete needs --ids a,b,...") };
    let before = disk();
    let ctx = build(flag(args, "--walk"));
    let excluded = ExcludeList::load();
    let mut results: Vec<Value> = Vec::new();
    let mut items: Vec<DelItem> = Vec::new();
    let mut slot: HashMap<usize, usize> = HashMap::new(); // DelItem index -> results index
    let mut refused = false;
    let shown = load_shown();
    let now = chrono::Utc::now().timestamp();
    for id in &want {
        let r = match find(&ctx.plan, &excluded, id) {
            Found::Item(c) => match (cli_refusal(c), changed_since_scan(shown.get(id), c, now)) {
                (Some(why), _) => json!({ "id": id, "status": "refused", "reason": why, "path": c.key }),
                (None, Some((why, detail))) => json!({ "id": id, "status": "refused", "reason": why, "detail": detail, "path": c.key }),
                (None, None) => {
                    slot.insert(items.len(), results.len());
                    items.push(DelItem {
                        key: c.key.clone(),
                        stage: c.stage,
                        title: c.title.clone(),
                        targets: c.targets.clone(),
                        // The CLI never deletes permanently.
                        mode: Mode::Recycle,
                        stop_service: None,
                        size: c.size,
                        verdict: c.verdict().0.as_str().to_string(),
                    });
                    json!({ "id": id, "status": "pending", "path": c.key })
                }
            },
            Found::Info(p) => json!({ "id": id, "status": "refused", "reason": "info_only", "path": p }),
            Found::Excluded(p) => json!({ "id": id, "status": "refused", "reason": "excluded", "path": p }),
            Found::Unknown => json!({ "id": id, "status": "refused", "reason": "unknown_id" }),
        };
        if r["status"] == "refused" {
            refused = true;
        }
        results.push(r);
    }
    let mut failed = false;
    let mut log = None;
    if !items.is_empty() {
        let (outcomes, log_path) = delete::run(&items, Arc::new(Ctl::default()), |_, _| {});
        log = Some(log_path.display().to_string());
        let mut reference = crate::reference::Reference::load();
        for (n, o) in outcomes.iter().enumerate() {
            // outcomes follow `items` order (no Recycle Bin emptying in the CLI)
            let Some(&ri) = slot.get(&n) else { continue };
            let Some(c) = ctx.plan.cands.iter().find(|c| c.key == o.key) else { continue };
            let status = if delete::dry_run() && o.refused.as_deref() == Some(tr!("del.dry_run").as_str()) {
                "dry_run"
            } else if o.refused.is_some() {
                "refused"
            } else if o.complete {
                "recycled"
            } else if o.stats.freed > 0 {
                "partial"
            } else {
                "failed"
            };
            if matches!(status, "refused" | "partial" | "failed") {
                if status == "refused" {
                    refused = true;
                } else {
                    failed = true;
                }
            }
            // Same as the GUI: a confirmed delete is remembered.
            if matches!(status, "recycled" | "partial") {
                reference.record(&c.key, "delete", &c.owner);
            }
            let skipped: Vec<Value> = o.stats.failures.iter().take(20).map(|(p, e)| json!({ "path": p, "error": e })).collect();
            results[ri] = json!({
                "id": results[ri]["id"],
                "status": status,
                "path": c.key,
                "title": c.title,
                "size_bytes": c.size,
                "moved_to_recycle_bin_bytes": o.stats.freed,
                "files": o.stats.files,
                "reason": o.refused,
                "skipped": skipped,
                "skipped_total": o.stats.failures.len(),
            });
        }
    }
    let out = json!({
        "dry_run": delete::dry_run(),
        "disk_before": before,
        "disk_after": disk(),
        "log": log,
        "results": results,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
    if failed {
        FAILED
    } else if refused {
        REFUSED
    } else {
        OK
    }
}

fn exclude(args: &[String]) -> i32 {
    if let Err(e) = check_flags(args, &["--list", "--walk"], &["--ids", "--remove", "--lang"]) {
        return usage(&e);
    }
    let mut list = ExcludeList::load();
    let entry = |e: &crate::settings::Excluded| json!({ "id": item_id(&e.path), "path": e.path, "title": e.title, "at": e.at });
    let modes = [flag(args, "--list"), value(args, "--ids").is_some(), value(args, "--remove").is_some()];
    if modes.iter().filter(|m| **m).count() != 1 {
        return usage("exclude needs exactly one of --ids, --list, --remove");
    }
    if flag(args, "--list") {
        println!("{}", serde_json::to_string_pretty(&json!({ "excluded": list.items.iter().map(entry).collect::<Vec<_>>() })).unwrap());
        return OK;
    }
    let mut code = OK;
    let mut results = Vec::new();
    if let Some(want) = ids(args, "--remove") {
        for id in want {
            match list.items.iter().find(|e| item_id(&e.path) == id || crate::safety::norm(&e.path) == crate::safety::norm(&id)).map(|e| e.path.clone()) {
                Some(p) => {
                    list.remove(&p);
                    results.push(json!({ "id": id, "status": "restored", "path": p }));
                }
                None => {
                    code = REFUSED;
                    results.push(json!({ "id": id, "status": "refused", "reason": "not_excluded" }));
                }
            }
        }
    } else if let Some(want) = ids(args, "--ids") {
        let ctx = build(flag(args, "--walk"));
        for id in want {
            let r = match find(&ctx.plan, &list, &id) {
                Found::Item(c) => {
                    list.add(&c.key, &c.title);
                    json!({ "id": id, "status": "excluded", "path": c.key })
                }
                Found::Info(p) => {
                    list.add(&p, &p);
                    json!({ "id": id, "status": "excluded", "path": p })
                }
                Found::Excluded(p) => json!({ "id": id, "status": "already_excluded", "path": p }),
                Found::Unknown => {
                    code = REFUSED;
                    json!({ "id": id, "status": "refused", "reason": "unknown_id" })
                }
            };
            results.push(r);
        }
    } else {
        return usage("--ids / --remove need a value");
    }
    println!("{}", serde_json::to_string_pretty(&json!({ "results": results })).unwrap());
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::Verdict;
    use crate::stages::{test_candidate, Target};
    use crate::winclean::Filter;

    /// P1-2: `delete` refuses an id whose targets changed or that grew a lot since the scan the
    /// user saw, or that no recent scan showed.
    #[test]
    fn delete_refuses_items_changed_since_scan() {
        let now = 1_800_000_000;
        let c = test_candidate(r"C:\proj\target", Kind::Build, true, Verdict::Delete);
        let saved = shown(&c, now - 60);
        assert_eq!(changed_since_scan(Some(&saved), &c, now), None);
        // Same id (same key), but the folders behind it changed.
        let mut other = c.clone();
        other.targets = vec![Target { path: r"C:\proj".into(), keep_root: false, filter: Filter::All }];
        assert_eq!(changed_since_scan(Some(&saved), &other, now).map(|r| r.0), Some("changed"));
        let mut contents = c.clone();
        contents.targets[0].keep_root = true;
        assert_eq!(changed_since_scan(Some(&saved), &contents, now).map(|r| r.0), Some("changed"));
        let mut more = c.clone();
        more.targets.push(Target { path: r"C:\proj\other".into(), keep_root: false, filter: Filter::All });
        assert_eq!(changed_since_scan(Some(&saved), &more, now).map(|r| r.0), Some("changed"));
        // Order and case of the targets do not matter.
        let mut same = more.clone();
        same.targets.reverse();
        same.targets[0].path = same.targets[0].path.to_uppercase();
        assert_eq!(changed_since_scan(Some(&shown(&more, now)), &same, now), None);
        // Size: shrinking or a small growth is fine; more than 10% (and > 1 MB) is not.
        let mb = 1024 * 1024;
        let mut big = c.clone();
        big.size = 100 * mb;
        let saved_big = shown(&big, now);
        big.size = 50 * mb;
        assert_eq!(changed_since_scan(Some(&saved_big), &big, now), None);
        big.size = 109 * mb;
        assert_eq!(changed_since_scan(Some(&saved_big), &big, now), None);
        big.size = 111 * mb;
        assert_eq!(changed_since_scan(Some(&saved_big), &big, now).map(|r| r.0), Some("changed"));
        let mut tiny = c.clone();
        tiny.size = 1000;
        let saved_tiny = shown(&tiny, now);
        tiny.size = 5000; // +400%, but only a few KB
        assert_eq!(changed_since_scan(Some(&saved_tiny), &tiny, now), None);
        // Never shown, or shown too long ago.
        assert_eq!(changed_since_scan(None, &c, now).map(|r| r.0), Some("not_scanned"));
        let old = shown(&c, now - SHOWN_MAX_AGE - 1);
        assert_eq!(changed_since_scan(Some(&old), &c, now).map(|r| r.0), Some("not_scanned"));
    }
}
