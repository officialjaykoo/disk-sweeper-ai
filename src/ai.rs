//! AI judgment via the local Claude Code CLI (`claude -p`). No API keys, metadata only.
use crate::env::CREATE_NO_WINDOW;
use crate::util::{fmt_date, fmt_size};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Delete,
    Hold,
    Keep,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Delete => "delete",
            Verdict::Hold => "hold",
            Verdict::Keep => "keep",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum AiState {
    None,
    Queued,
    /// `lang`: language of `reason` (a cached verdict may still lack a reason in the current language).
    Done { verdict: Verdict, reason: String, cached: bool, lang: String },
    Error(String),
}

impl AiState {
    pub fn verdict(&self) -> Option<Verdict> {
        match self {
            AiState::Done { verdict, .. } => Some(*verdict),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct Job {
    pub id: usize,
    pub path: String,
    pub size: u64,
    pub mtime: u32,
    pub category: String,
    pub match_info: String,
    pub flag_only: bool,
}

pub enum AiMsg {
    Result { id: usize, state: AiState },
    Finished,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct CacheEntry {
    verdict: Verdict,
    /// Reason in the language it was first asked in (older caches: Korean).
    reason: String,
    /// Reason per UI language ("ko", "en"). The verdict never changes with the language.
    #[serde(default)]
    reasons: HashMap<String, String>,
}

impl CacheEntry {
    fn reason_for(&self, lang: &str) -> (String, String) {
        match self.reasons.get(lang) {
            Some(r) => (r.clone(), lang.to_string()),
            // Entries from before per-language reasons were written in Korean.
            None if self.reasons.is_empty() => (self.reason.clone(), "ko".into()),
            None => self.reasons.iter().next().map(|(l, r)| (r.clone(), l.clone())).unwrap_or_default(),
        }
    }
    fn state(&self, j: &Job, lang: &str) -> AiState {
        let (reason, rl) = self.reason_for(lang);
        AiState::Done { verdict: cap(j, self.verdict), reason, cached: true, lang: rl }
    }
}

fn current_lang() -> String {
    rust_i18n::locale().to_string()
}

pub type Cache = HashMap<String, CacheEntry>;

impl Job {
    pub fn from_candidate(id: usize, c: &crate::stages::Candidate) -> Job {
        Job {
            id,
            path: c.key.clone(),
            size: c.size,
            mtime: c.mtime,
            category: c.category.clone(),
            match_info: format!(
                "owner: {}; {}; rules lean '{}' because: {}",
                c.owner,
                c.match_info,
                c.rule.verdict.as_str(),
                c.rule.reason
            ),
            flag_only: !c.tickable,
        }
    }
}

/// Verdict from the on-disk cache, if this item was judged before.
pub fn cached_state(cache: &Cache, j: &Job) -> AiState {
    match cache.get(&cache_key(j)) {
        Some(e) => e.state(j, &current_lang()),
        None => AiState::None,
    }
}

fn cache_path() -> std::path::PathBuf {
    crate::util::data_dir().join("cache").join("ai-cache.json")
}

fn cache_key(j: &Job) -> String {
    // path + size bucket only: the same folder at about the same size keeps its verdict
    // (a +-25% size change asks again).
    let bucket = if j.size == 0 { 0 } else { (j.size as f64).log(1.25) as i64 };
    format!("{}|{}", j.path.to_lowercase(), bucket)
}

pub fn load_cache() -> Cache {
    std::fs::read_to_string(cache_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_cache(c: &Cache) {
    let p = cache_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(s) = serde_json::to_string_pretty(c) {
        let _ = std::fs::write(p, s);
    }
}

const SYSTEM_PROMPT_TEMPLATE: &str = r#"You review disk-cleanup candidates on a Windows 11 PC whose C: drive is 92% full.
You only see metadata (path, size, last modified, category, environment match), never file contents.
For each item choose a verdict:
- "delete": safe to delete. It is regenerated automatically or clearly unneeded: caches, temp files, build outputs, crash dumps, data left behind by uninstalled programs.
- "hold": probably deletable, but the user should check first (may lose settings, saves or logins; needs a big re-download; recently used; owner unclear).
- "keep": needed by an installed program, or risky to delete.
Each item says which way the deterministic rules lean and why; disagree only with a concrete reason.
Be conservative with anything that may hold user data, game saves, settings, credentials, or virtual disks (.vhdx is never "delete").
Reply with ONLY a JSON array, no prose and no code fences:
[{"id":<id>,"verdict":"delete|hold|keep","reason":"<one short line in {LANG}, plain words>"}]"#;

fn system_prompt(lang: &str) -> String {
    let name = match lang {
        "ko" => "Korean",
        _ => "English",
    };
    SYSTEM_PROMPT_TEMPLATE.replace("{LANG}", name)
}

#[derive(Deserialize)]
struct RawVerdict {
    id: usize,
    verdict: String,
    #[serde(default)]
    reason: String,
}

fn build_prompt(batch: &[Job]) -> String {
    let mut s = String::from("Judge these items (one JSON object per line):\n");
    for j in batch {
        let line = serde_json::json!({
            "id": j.id,
            "path": j.path,
            "size": fmt_size(j.size),
            "last_modified": fmt_date(j.mtime),
            "category": j.category,
            "match": j.match_info,
        });
        s.push_str(&line.to_string());
        s.push('\n');
    }
    s
}

/// Run `claude -p` once. Returns raw stdout.
fn run_claude(prompt: &str, model: &str, lang: &str) -> Result<String, String> {
    let system = system_prompt(lang);
    let mut cmd = Command::new("claude");
    cmd.args([
        "-p",
        "--safe-mode",
        "--tools",
        "",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--output-format",
        "text",
        "--system-prompt",
        &system,
    ]);
    if !model.is_empty() && model != "default" {
        cmd.args(["--model", model]);
    }
    let mut child = cmd
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("cannot start `claude` CLI: {e}"))?;
    {
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        stdin.write_all(prompt.as_bytes()).map_err(|e| e.to_string())?;
    }
    let mut out = child.stdout.take().ok_or("no stdout")?;
    let mut err = child.stderr.take().ok_or("no stderr")?;
    let ro = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut out, &mut s);
        s
    });
    let re = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut err, &mut s);
        s
    });
    let t0 = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if t0.elapsed() < Duration::from_secs(300) => std::thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                let _ = child.kill();
                return Err("claude timed out (300 s)".into());
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let stdout = ro.join().unwrap_or_default();
    let stderr = re.join().unwrap_or_default();
    if !status.success() {
        let msg = if stderr.trim().is_empty() { stdout } else { stderr };
        return Err(format!("claude exited with {status}: {}", msg.trim().chars().take(300).collect::<String>()));
    }
    Ok(stdout)
}

fn parse_reply(text: &str) -> Result<Vec<RawVerdict>, String> {
    let (Some(a), Some(b)) = (text.find('['), text.rfind(']')) else {
        return Err(format!("no JSON array in reply: {}", text.chars().take(200).collect::<String>()));
    };
    serde_json::from_str(&text[a..=b]).map_err(|e| format!("bad JSON from claude: {e}"))
}

fn to_verdict(s: &str) -> Option<Verdict> {
    match s.trim().to_lowercase().as_str() {
        "delete" => Some(Verdict::Delete),
        "hold" => Some(Verdict::Hold),
        "keep" => Some(Verdict::Keep),
        _ => None,
    }
}

/// Never let the AI recommend deleting a flag-only item.
fn cap(j: &Job, v: Verdict) -> Verdict {
    if j.flag_only && v == Verdict::Delete {
        Verdict::Hold
    } else {
        v
    }
}

pub fn judge_batch(batch: &[Job], model: &str, lang: &str) -> Vec<(usize, AiState)> {
    match run_claude(&build_prompt(batch), model, lang).and_then(|t| parse_reply(&t)) {
        Ok(list) => batch
            .iter()
            .map(|j| {
                let st = match list.iter().find(|r| r.id == j.id) {
                    Some(r) => match to_verdict(&r.verdict) {
                        Some(v) => AiState::Done { verdict: cap(j, v), reason: r.reason.trim().to_string(), cached: false, lang: lang.to_string() },
                        None => AiState::Error(format!("unknown verdict '{}'", r.verdict)),
                    },
                    None => AiState::Error("missing from AI reply".into()),
                };
                (j.id, st)
            })
            .collect(),
        Err(e) => batch.iter().map(|j| (j.id, AiState::Error(e.clone()))).collect(),
    }
}

/// Judge jobs in the background: cached first, then batches of 15 with 3 parallel CLI calls.
pub fn spawn(jobs: Vec<Job>, model: String, tx: Sender<AiMsg>, wake: impl Fn() + Send + Sync + 'static) {
    let lang = current_lang();
    std::thread::spawn(move || {
        let wake = Arc::new(wake);
        let cache = Arc::new(Mutex::new(load_cache()));
        let mut todo = Vec::new();
        {
            let c = cache.lock().unwrap();
            for j in jobs {
                match c.get(&cache_key(&j)) {
                    Some(e) => {
                        let st = e.state(&j, &lang);
                        let missing = matches!(&st, AiState::Done { lang: l, .. } if *l != lang);
                        let _ = tx.send(AiMsg::Result { id: j.id, state: st });
                        if missing {
                            // Verdict stays cached; only ask again for a reason in this language.
                            let mut j = j;
                            j.match_info = format!("{}; earlier verdict (keep it, just explain it): {}", j.match_info, e.verdict.as_str());
                            todo.push(j);
                        }
                    }
                    None => todo.push(j),
                }
            }
        }
        wake();
        let queue: Arc<Mutex<VecDeque<Vec<Job>>>> =
            Arc::new(Mutex::new(todo.chunks(15).map(|c| c.to_vec()).collect()));
        let workers: Vec<_> = (0..3)
            .map(|_| {
                let (queue, cache, tx, model, wake, lang) = (queue.clone(), cache.clone(), tx.clone(), model.clone(), wake.clone(), lang.clone());
                std::thread::spawn(move || loop {
                    let Some(batch) = queue.lock().unwrap().pop_front() else { break };
                    let mut results = judge_batch(&batch, &model, &lang);
                    {
                        let mut c = cache.lock().unwrap();
                        // A verdict that was cached before wins over the new answer (no flip-flopping).
                        for (id, st) in results.iter_mut() {
                            if let (AiState::Done { verdict, cached, .. }, Some(j)) = (st, batch.iter().find(|j| j.id == *id)) {
                                if let Some(e) = c.get(&cache_key(j)) {
                                    *verdict = cap(j, e.verdict);
                                    *cached = true;
                                }
                            }
                        }
                        for (id, st) in &results {
                            if let (AiState::Done { verdict, reason, .. }, Some(j)) = (st, batch.iter().find(|j| j.id == *id)) {
                                let e = c.entry(cache_key(j)).or_insert_with(|| CacheEntry { verdict: *verdict, reason: reason.clone(), reasons: HashMap::new() });
                                // An existing verdict is never overwritten; only the reason text is added.
                                if e.reasons.is_empty() && lang != "ko" {
                                    // older cache entry: its single reason was written in Korean
                                    e.reasons.insert("ko".into(), e.reason.clone());
                                }
                                e.reasons.insert(lang.clone(), reason.clone());
                            }
                        }
                        save_cache(&c);
                    }
                    for (id, state) in results {
                        let _ = tx.send(AiMsg::Result { id, state });
                    }
                    wake();
                })
            })
            .collect();
        for w in workers {
            let _ = w.join();
        }
        let _ = tx.send(AiMsg::Finished);
        wake();
    });
}
