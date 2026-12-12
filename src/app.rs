use crate::ai::{self, AiMsg, AiState, Verdict};
use crate::delete::{self, Ctl, DelItem, DelOutcome};
use crate::env::{self, EnvInfo};
use crate::reference::Reference;
use crate::scan::{self, ScanResult};
use crate::settings::{self, ExcludeList, Settings, LANGS};
use crate::stages::{self, stage_desc, stage_title, Candidate, InfoItem, Mode as DelMode, Plan, TierB};
use crate::tree::ROOT;
use crate::util::{fmt_count, fmt_date, fmt_size};
use crate::winclean::Official;
use eframe::egui::{self, Align, Align2, Color32, Layout, ProgressBar, RichText, Sense};
use egui_extras::{Column, TableBuilder};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Start,
    Stage(u8),
    Info,
    Tree,
    Environment,
    Settings,
    Log,
}

enum DelMsg {
    Item(DelOutcome),
    Done(PathBuf),
}

/// Free space and usage of C: around a delete run.
struct RunSummary {
    before_free: u64,
    before_used_pct: f64,
    after_free: u64,
    after_used_pct: f64,
    total: u64,
}

/// The logo (assets/icon.png, made from assets/disk-sweeper.png by tools/make_icon.py).
pub const LOGO_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn load_logo(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let icon = eframe::icon_data::from_png_bytes(LOGO_PNG).ok()?;
    let img = egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
    let opts = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
    Some(ctx.load_texture("logo", img, opts))
}

const RED: Color32 = Color32::from_rgb(230, 90, 70);
const ORANGE: Color32 = Color32::from_rgb(230, 160, 50);
const GREEN: Color32 = Color32::from_rgb(90, 190, 100);
const BLUE: Color32 = Color32::from_rgb(110, 160, 230);

fn verdict_color(v: Verdict) -> Color32 {
    match v {
        Verdict::Delete => RED,
        Verdict::Hold => ORANGE,
        Verdict::Keep => GREEN,
    }
}

fn verdict_label(v: Verdict) -> String {
    match v {
        Verdict::Delete => tr!("verdict.delete"),
        Verdict::Hold => tr!("verdict.hold"),
        Verdict::Keep => tr!("verdict.keep"),
    }
}

fn disk_now() -> (u64, u64, f64) {
    let (total, free) = crate::util::disk_space("C:\\");
    let used = total.saturating_sub(free) as f64 / total.max(1) as f64 * 100.0;
    (total, free, used)
}

pub struct App {
    ctx: egui::Context,
    tab: Tab,
    admin: bool,
    force_walk: bool,
    settings: Settings,
    excluded: ExcludeList,
    admin_prompt: bool,
    admin_prompt_never: bool,
    /// Clicks that queued up while the UAC prompt was open are ignored until then.
    restart_blocked_until: Option<Instant>,
    restart_note: Option<String>,
    logo: Option<egui::TextureHandle>,

    scan_rx: Option<Receiver<ScanResult>>,
    scan_started: Option<Instant>,
    scan: Option<Arc<ScanResult>>,

    env_rx: Option<Receiver<EnvInfo>>,
    winget_rx: Option<Receiver<Option<Vec<String>>>>,
    winget_early: Option<Option<Vec<String>>>,
    winget_status: String,
    winget_started: bool,
    env: Option<EnvInfo>,

    reference: Arc<Mutex<Reference>>,

    expanded: HashSet<u32>,
    rows: Vec<(u32, u16)>,
    rows_dirty: bool,

    plan_rx: Option<Receiver<Plan>>,
    plan_dirty: bool,
    cands: Vec<Candidate>,
    info: Vec<InfoItem>,
    tier_b: TierB,
    hidden: usize,
    filter: String,

    ai_rx: Option<Receiver<AiMsg>>,

    confirm: bool,
    running_warn: Vec<String>,
    del_rx: Option<Receiver<DelMsg>>,
    del_ctl: Option<Arc<Ctl>>,
    del_total: usize,
    del_bytes: u64,
    del_done: Vec<DelOutcome>,
    del_summary: Option<RunSummary>,
    show_results: bool,
    last_log: Option<PathBuf>,

    official_confirm: Option<Official>,
    official_rx: Option<Receiver<(Official, bool, String)>>,
    official_out: String,

    log: Vec<String>,
}

/// Windows CJK fonts as fallbacks (loaded at runtime, nothing embedded).
fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        ("ko", vec![r"C:\Windows\Fonts\malgun.ttf", r"C:\Windows\Fonts\gulim.ttc"]),
        ("zh", vec![r"C:\Windows\Fonts\msyh.ttc", r"C:\Windows\Fonts\msyh.ttf", r"C:\Windows\Fonts\simsun.ttc"]),
        ("ja", vec![r"C:\Windows\Fonts\YuGothR.ttc", r"C:\Windows\Fonts\YuGothM.ttc", r"C:\Windows\Fonts\meiryo.ttc", r"C:\Windows\Fonts\msgothic.ttc"]),
    ];
    for (key, paths) in candidates {
        for path in paths {
            if let Ok(bytes) = std::fs::read(path) {
                fonts.font_data.insert(key.into(), Arc::new(egui::FontData::from_owned(bytes)));
                for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    fonts.families.entry(fam).or_default().push(key.into());
                }
                break;
            }
        }
    }
    ctx.set_fonts(fonts);
}

fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / 1024f64.powi(3))
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        let settings = Settings::load();
        settings::apply_lang(settings.effective_lang());
        let admin = crate::util::is_admin();
        let args: Vec<String> = std::env::args().collect();
        let mut app = App {
            ctx: cc.egui_ctx.clone(),
            tab: Tab::Start,
            admin,
            force_walk: false,
            // Never inside the elevated relaunch: a failed elevation must not loop back here.
            admin_prompt: !admin
                && settings.ask_admin
                && !args.iter().any(|a| a == "--no-admin-prompt")
                && crate::instance::elevated_from(&args).is_none(),
            admin_prompt_never: false,
            restart_blocked_until: None,
            restart_note: None,
            logo: load_logo(&cc.egui_ctx),
            settings,
            excluded: ExcludeList::load(),
            scan_rx: None,
            scan_started: None,
            scan: None,
            env_rx: None,
            winget_rx: None,
            winget_early: None,
            winget_status: tr!("env.winget_running"),
            winget_started: false,
            env: None,
            reference: Arc::new(Mutex::new(Reference::load())),
            expanded: HashSet::from([ROOT]),
            rows: Vec::new(),
            rows_dirty: true,
            plan_rx: None,
            plan_dirty: false,
            cands: Vec::new(),
            info: Vec::new(),
            tier_b: TierB::default(),
            hidden: 0,
            filter: String::new(),
            ai_rx: None,
            confirm: false,
            running_warn: Vec::new(),
            del_rx: None,
            del_ctl: None,
            del_total: 0,
            del_bytes: 0,
            del_done: Vec::new(),
            del_summary: None,
            show_results: false,
            last_log: None,
            official_confirm: None,
            official_rx: None,
            official_out: String::new(),
            log: Vec::new(),
        };
        let ctx = cc.egui_ctx.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(env::detect());
            ctx.request_repaint();
        });
        app.env_rx = Some(rx);
        // `--tab start|stage0..stage3|info|tree|env|settings|log` opens that tab first.
        if let Some(t) = args.iter().position(|a| a == "--tab").and_then(|i| args.get(i + 1)) {
            app.tab = match t.as_str() {
                "stage0" => Tab::Stage(0),
                "stage1" => Tab::Stage(1),
                "stage2" => Tab::Stage(2),
                "stage3" => Tab::Stage(3),
                "info" => Tab::Info,
                "tree" => Tab::Tree,
                "env" => Tab::Environment,
                "settings" => Tab::Settings,
                "log" => Tab::Log,
                _ => Tab::Start,
            };
        }
        let (n, path) = {
            let r = app.reference.lock().unwrap();
            (r.doc.entries.len(), r.file_path().display().to_string())
        };
        app.log(tr!("log.reference", n = n, path = path));
        app.start_scan(&cc.egui_ctx);
        app
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let force = self.force_walk;
        std::thread::spawn(move || {
            let _ = tx.send(scan::scan(force));
            ctx.request_repaint();
        });
        self.scan_rx = Some(rx);
        self.scan_started = Some(Instant::now());
        self.log(tr!("log.scan_started"));
    }

    fn log(&mut self, s: String) {
        let t = chrono::Local::now().format("%H:%M:%S");
        self.log.push(format!("[{t}] {s}"));
    }

    fn busy(&self) -> bool {
        self.scan_rx.is_some()
            || self.ai_rx.is_some()
            || self.del_rx.is_some()
            || self.env_rx.is_some()
            || self.winget_rx.is_some()
            || self.plan_rx.is_some()
            || self.official_rx.is_some()
    }

    fn set_lang(&mut self, lang: &str) {
        self.settings.lang = lang.to_string();
        self.settings.save();
        settings::apply_lang(self.settings.effective_lang());
        // Reasons and categories are built in the UI language: rebuild the plan.
        self.plan_dirty = true;
        self.winget_status = match &self.env.as_ref().and_then(|e| e.winget.as_ref()) {
            Some(l) => tr!("env.winget_entries", n = l.len()),
            None if self.winget_rx.is_some() => tr!("env.winget_running"),
            None => tr!("env.winget_none"),
        };
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.scan_rx {
            if let Ok(r) = rx.try_recv() {
                self.scan_rx = None;
                self.log(tr!(
                    "log.scan_done",
                    mode = format!("{:?}", r.mode),
                    secs = format!("{:.2}", r.elapsed.as_secs_f64()),
                    files = fmt_count(r.tree.file_count()),
                    note = r.note.clone().unwrap_or_default()
                ));
                self.scan = Some(Arc::new(r));
                if !self.winget_started {
                    self.winget_started = true;
                    // Started after the scan so it does not compete for I/O.
                    let (tx, rx) = channel();
                    let ctx = self.ctx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(env::winget_list());
                        ctx.request_repaint();
                    });
                    self.winget_rx = Some(rx);
                }
                self.expanded = HashSet::from([ROOT]);
                self.rows_dirty = true;
                self.plan_dirty = true;
                for c in &mut self.cands {
                    c.deleted = None;
                }
            }
        }
        if let Some(rx) = &self.env_rx {
            if let Ok(mut e) = rx.try_recv() {
                self.env_rx = None;
                if let Some(w) = self.winget_early.take() {
                    e.set_winget(w);
                }
                self.log(tr!("log.env", programs = e.programs.len(), appx = e.appx.len(), tools = e.devtools.len()));
                self.env = Some(e);
                self.plan_dirty = true;
            }
        }
        if let Some(rx) = &self.winget_rx {
            if let Ok(w) = rx.try_recv() {
                self.winget_rx = None;
                self.winget_status = match &w {
                    Some(l) => tr!("env.winget_entries", n = l.len()),
                    None => tr!("env.winget_none"),
                };
                let s = self.winget_status.clone();
                self.log(s);
                match &mut self.env {
                    Some(e) => {
                        e.set_winget(w);
                        self.plan_dirty = true;
                    }
                    None => self.winget_early = Some(w),
                }
            }
        }
        if let Some(rx) = &self.plan_rx {
            if let Ok(p) = rx.try_recv() {
                self.plan_rx = None;
                self.apply_plan(p);
            }
        }
        if let Some(rx) = &self.ai_rx {
            let mut finished = false;
            while let Ok(m) = rx.try_recv() {
                match m {
                    AiMsg::Result { id, state } => {
                        if let Some(c) = self.cands.get_mut(id) {
                            c.ai = state;
                        }
                    }
                    AiMsg::Finished => finished = true,
                }
            }
            if finished {
                self.ai_rx = None;
                let errs = self.cands.iter().filter(|c| matches!(c.ai, AiState::Error(_))).count();
                let conflicts = self.cands.iter().filter(|c| c.needs_ai() && c.ai.verdict().is_some_and(|v| v != c.rule.verdict)).count();
                self.log(tr!("log.ai_done", errors = errs, conflicts = conflicts));
            }
        }
        if let Some(rx) = &self.del_rx {
            let mut done = None;
            while let Ok(m) = rx.try_recv() {
                match m {
                    DelMsg::Item(o) => {
                        let mut record = None;
                        if let Some(c) = self.cands.get_mut(o.cand) {
                            c.selected = false;
                            if !o.cancelled {
                                let moved = if o.mode == DelMode::Recycle { tr!("res.moved") } else { tr!("res.freed") };
                                c.deleted = Some(match (&o.refused, o.complete) {
                                    (Some(r), _) => tr!("res.refused", why = r),
                                    (None, true) => tr!("res.done", what = moved, size = fmt_size(o.stats.freed)),
                                    (None, false) => tr!("res.partial", what = moved, size = fmt_size(o.stats.freed), n = o.stats.failures.len()),
                                });
                            }
                            // J's confirmed delete is remembered (wins over rules and AI next time).
                            if o.refused.is_none() && o.stats.freed > 0 && c.mode != DelMode::EmptyRecycleBin {
                                record = Some((c.key.clone(), c.owner.clone()));
                            }
                        }
                        if let Some((k, owner)) = record {
                            self.reference.lock().unwrap().record(&k, "delete", &owner);
                        }
                        self.del_done.push(o);
                    }
                    DelMsg::Done(p) => done = Some(p),
                }
            }
            if let Some(p) = done {
                self.del_rx = None;
                self.del_ctl = None;
                let freed: u64 = self.del_done.iter().filter(|o| o.mode != DelMode::Recycle).map(|o| o.stats.freed).sum();
                let recycled: u64 = self.del_done.iter().filter(|o| o.mode == DelMode::Recycle).map(|o| o.stats.freed).sum();
                let skipped: usize = self.del_done.iter().map(|o| o.stats.failures.len()).sum();
                if let Some(s) = &mut self.del_summary {
                    let (total, free, used) = disk_now();
                    s.after_free = free;
                    s.after_used_pct = used;
                    s.total = total;
                }
                self.log(tr!(
                    "log.del_done",
                    freed = fmt_size(freed),
                    recycled = fmt_size(recycled),
                    skipped = skipped,
                    path = p.display()
                ));
                self.last_log = Some(p);
                self.show_results = true;
            }
        }
        if let Some(rx) = &self.official_rx {
            if let Ok((o, ok, out)) = rx.try_recv() {
                self.official_rx = None;
                let res = if ok { tr!("official.ok") } else { tr!("official.failed") };
                self.official_out = format!("{} → {}\n{}", o.command_line(), res, out);
                self.log(format!("{} → {}", o.command_line(), res));
            }
        }
        if self.plan_dirty && self.plan_rx.is_none() && self.ai_rx.is_none() && self.del_rx.is_none() {
            if let (Some(s), Some(e)) = (&self.scan, &self.env) {
                self.plan_dirty = false;
                let (s, e, r, admin) = (s.clone(), e.clone(), self.reference.clone(), self.admin);
                let excluded = self.excluded.keys();
                let lang = rust_i18n::locale().to_string();
                let (tx, rx) = channel();
                let ctx = self.ctx.clone();
                std::thread::spawn(move || {
                    rust_i18n::set_locale(&lang);
                    let reference = r.lock().unwrap();
                    let _ = tx.send(stages::build(&s.tree, &e, &reference, &excluded, s.recycle, admin));
                    ctx.request_repaint();
                });
                self.plan_rx = Some(rx);
            }
        }
    }

    fn apply_plan(&mut self, p: Plan) {
        let old: HashMap<String, (bool, AiState)> = self.cands.drain(..).map(|c| (c.key.to_lowercase(), (c.selected, c.ai))).collect();
        let mut list = p.cands;
        for c in &mut list {
            if let Some((sel, ai)) = old.get(&c.key.to_lowercase()) {
                c.selected = *sel && c.tickable;
                if matches!(ai, AiState::Done { .. }) && !matches!(c.ai, AiState::Done { .. }) {
                    c.ai = ai.clone();
                }
            }
        }
        let parts: Vec<String> = (0..4u8)
            .map(|s| {
                let v: Vec<&Candidate> = list.iter().filter(|c| c.stage == s).collect();
                format!("{s}: {} / {}", v.len(), gb(v.iter().filter(|c| c.recommended()).map(|c| c.size).sum()))
            })
            .collect();
        self.log(tr!("log.plan", ms = p.build_ms, parts = parts.join(", "), hidden = p.hidden));
        self.cands = list;
        self.info = p.info;
        self.tier_b = p.tier_b;
        self.hidden = p.hidden;
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        let Some(s) = &self.scan else { return };
        let t = &s.tree;
        let mut stack = vec![(ROOT, 0u16)];
        while let Some((n, d)) = stack.pop() {
            self.rows.push((n, d));
            if self.expanded.contains(&n) {
                for &c in t.children(n).iter().rev() {
                    stack.push((c, d + 1));
                }
            }
        }
    }

    fn stage_sums(&self, s: u8) -> (u64, u64, usize, u64) {
        let live = || self.cands.iter().filter(move |c| c.stage == s && c.deleted.is_none());
        let rec: u64 = live().filter(|c| c.recommended() && c.tickable).map(|c| c.size).sum();
        let all: u64 = live().map(|c| c.size).sum();
        let admin: u64 = live().filter(|c| !c.tickable && c.needs_admin).map(|c| c.size).sum();
        (rec, all, live().count(), admin)
    }

    /// Work that must not be cut off by the relaunch (it exits this process).
    fn restart_blocked(&self) -> bool {
        self.ai_rx.is_some() || self.del_rx.is_some() || self.official_rx.is_some()
    }

    fn restart_as_admin(&mut self) {
        if self.restart_blocked_until.is_some_and(|t| Instant::now() < t) || self.restart_blocked() {
            return;
        }
        if crate::util::relaunch_as_admin() {
            // Exit right away. Closing through the viewport only happens on a later frame,
            // and clicks queued while the UAC prompt was open could start a second elevated
            // copy before that. The new process waits for this one to exit, then opens.
            std::process::exit(0);
        }
        // UAC declined (or the launch failed): keep this window, stay in walk mode.
        self.restart_blocked_until = Some(Instant::now() + Duration::from_secs(2));
        self.restart_note = Some(tr!("admin.relaunch_failed"));
        self.log(tr!("admin.relaunch_failed"));
    }

    fn top_panel(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(logo) = &self.logo {
                ui.add(egui::Image::new((logo.id(), egui::vec2(28.0, 28.0))));
            }
            ui.heading("disk-sweeper");
            if delete::dry_run() {
                ui.label(RichText::new(tr!("top.dry_run")).color(RED).strong());
            }
            ui.separator();
            let scanning = self.scan_rx.is_some();
            if ui.add_enabled(!scanning && self.del_rx.is_none(), egui::Button::new(tr!("top.scan"))).clicked() {
                self.start_scan(ctx);
            }
            ui.checkbox(&mut self.force_walk, tr!("top.force_walk"));
            ui.separator();
            if self.admin {
                ui.label(RichText::new(tr!("top.admin_yes")).color(GREEN));
            } else {
                ui.label(RichText::new(tr!("top.admin_no")).color(ORANGE));
                let ok = !self.restart_blocked();
                let b = ui.add_enabled(ok, egui::Button::new(tr!("top.restart_admin")));
                if b.on_disabled_hover_text(tr!("admin.busy")).clicked() {
                    self.restart_as_admin();
                }
                if let Some(n) = &self.restart_note {
                    ui.label(RichText::new(n).color(ORANGE).small());
                }
            }
            if scanning {
                ui.separator();
                ui.spinner();
                let secs = self.scan_started.map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0);
                ui.label(tr!("top.scanning", secs = format!("{secs:.1}")));
            } else if self.plan_rx.is_some() {
                ui.separator();
                ui.spinner();
                ui.label(tr!("top.planning"));
            }
        });
        if let Some(s) = &self.scan {
            let used = s.used();
            let frac = used as f32 / s.total.max(1) as f32;
            ui.add(ProgressBar::new(frac).text(tr!(
                "top.disk",
                used = fmt_size(used),
                total = fmt_size(s.total),
                pct = format!("{:.0}", frac * 100.0),
                free = fmt_size(s.free)
            )));
            let listed = s.tree.node(ROOT).size;
            ui.horizontal_wrapped(|ui| {
                let mode = if s.mode == scan::Mode::Mft { tr!("top.mode_mft") } else { tr!("top.mode_walk") };
                ui.label(RichText::new(tr!("top.scanned", secs = format!("{:.2}", s.elapsed.as_secs_f64()), mode = mode)).strong());
                ui.label(tr!(
                    "top.listed",
                    listed = fmt_size(listed),
                    files = fmt_count(s.tree.file_count()),
                    unlisted = fmt_size(used.saturating_sub(listed)),
                    errors = s.errors
                ));
                if let Some(n) = &s.note {
                    ui.label(RichText::new(n).weak());
                }
            });
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Start, tr!("tab.start"));
            for s in 0..4u8 {
                let (rec, _, n, _) = self.stage_sums(s);
                ui.selectable_value(&mut self.tab, Tab::Stage(s), tr!("tab.stage", n = s, items = n, size = gb(rec)));
            }
            ui.selectable_value(&mut self.tab, Tab::Info, tr!("tab.info", n = self.info.len()));
            ui.selectable_value(&mut self.tab, Tab::Tree, tr!("tab.tree"));
            ui.selectable_value(&mut self.tab, Tab::Environment, tr!("tab.env"));
            ui.selectable_value(&mut self.tab, Tab::Settings, tr!("tab.settings"));
            ui.selectable_value(&mut self.tab, Tab::Log, tr!("tab.log"));
        });
    }

    fn start_tab(&mut self, ui: &mut egui::Ui) {
        if self.cands.is_empty() && (self.plan_rx.is_some() || self.scan.is_none() || self.env.is_none()) {
            ui.centered_and_justified(|ui| ui.label(tr!("start.waiting")));
            return;
        }
        let mut go = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(tr!("start.heading"));
            ui.label(tr!("start.explain"));
            ui.add_space(6.0);
            egui::Grid::new("start").striped(true).num_columns(6).spacing([24.0, 8.0]).show(ui, |ui| {
                for h in [tr!("start.col_stage"), tr!("start.col_rec"), tr!("start.col_all"), tr!("start.col_items"), tr!("start.col_mode"), String::new()] {
                    ui.strong(h);
                }
                ui.end_row();
                let (mut tr_, mut ta) = (0, 0);
                for s in 0..4u8 {
                    let (rec, all, n, admin) = self.stage_sums(s);
                    tr_ += rec;
                    ta += all;
                    ui.label(RichText::new(stage_title(s)).strong()).on_hover_text(stage_desc(s));
                    ui.label(RichText::new(gb(rec)).color(RED).strong().size(16.0));
                    let mut t = gb(all);
                    if admin > 0 && !self.admin {
                        t.push_str(&format!("  {}", tr!("start.needs_admin", size = gb(admin))));
                    }
                    ui.label(t);
                    ui.label(n.to_string());
                    ui.label(match s {
                        0 | 3 => DelMode::Permanent.label(),
                        _ => DelMode::Recycle.label(),
                    });
                    if ui.button(tr!("start.open")).clicked() {
                        go = Some(Tab::Stage(s));
                    }
                    ui.end_row();
                }
                ui.strong(tr!("start.total"));
                ui.label(RichText::new(gb(tr_)).color(RED).strong().size(16.0));
                ui.label(gb(ta));
                ui.end_row();
            });
            if self.hidden > 0 {
                ui.label(RichText::new(tr!("start.hidden", n = self.hidden)).weak());
            }
            ui.add_space(10.0);
            ui.separator();
            ui.heading(tr!("start.tierb_heading"));
            let tb = &self.tier_b;
            ui.label(tr!(
                "start.tierb",
                old = fmt_size(tb.windows_old),
                bt = fmt_size(tb.windows_bt),
                hib = tb.hiberfil.map(fmt_size).unwrap_or_else(|| tr!("common.none"))
            ));
            ui.add_space(6.0);
            let info_total: u64 = self.info.iter().map(|i| i.size).sum();
            ui.heading(tr!("start.info_heading"));
            ui.label(tr!("start.info", n = self.info.len(), size = gb(info_total)));
            if ui.button(tr!("start.show_info")).clicked() {
                go = Some(Tab::Info);
            }
            ui.add_space(6.0);
            ui.label(RichText::new(tr!("start.recycle_note")).weak());
        });
        if let Some(t) = go {
            self.tab = t;
        }
    }

    fn official_panel(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new(RichText::new(tr!("official.heading")).strong()).default_open(true).show(ui, |ui| {
            let tb = self.tier_b.clone();
            let busy = self.official_rx.is_some();
            let hib = tb.hiberfil.map(fmt_size).unwrap_or_else(|| tr!("common.none"));
            let rows: [(Official, String, String); 5] = [
                (Official::StorageSettings, tr!("official.storage"), tr!("official.storage_why", old = fmt_size(tb.windows_old), bt = fmt_size(tb.windows_bt))),
                (Official::DiskCleanup, tr!("official.cleanmgr"), tr!("official.cleanmgr_why")),
                (Official::DismAnalyze, tr!("official.dism_analyze"), tr!("official.dism_analyze_why")),
                (Official::DismCleanup, tr!("official.dism_cleanup"), tr!("official.dism_cleanup_why")),
                (Official::HibernateOff, tr!("official.hibernate"), tr!("official.hibernate_why", size = hib)),
            ];
            egui::Grid::new("official").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                for (o, label, why) in rows {
                    let enabled = !busy && (!o.needs_admin() || self.admin);
                    let r = ui.add_enabled(enabled, egui::Button::new(label));
                    let r = if o.needs_admin() && !self.admin { r.on_disabled_hover_text(tr!("common.needs_admin")) } else { r };
                    if r.clicked() {
                        match o {
                            Official::DismCleanup | Official::HibernateOff => self.official_confirm = Some(o),
                            _ => self.run_official(o),
                        }
                    }
                    ui.label(format!("{why}   [{}]", o.command_line()));
                    ui.end_row();
                }
            });
            if busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(tr!("official.running"));
                });
            }
            if !self.official_out.is_empty() {
                egui::ScrollArea::vertical().id_salt("official_out").max_height(90.0).show(ui, |ui| {
                    ui.label(RichText::new(&self.official_out).monospace().small());
                });
            }
        });
    }

    fn run_official(&mut self, o: Official) {
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let (ok, out) = o.run();
            let _ = tx.send((o, ok, out));
            ctx.request_repaint();
        });
        self.official_rx = Some(rx);
        self.log(tr!("official.started", cmd = o.command_line()));
    }

    fn official_confirm_window(&mut self, ctx: &egui::Context) {
        let Some(o) = self.official_confirm else { return };
        let mut close = false;
        egui::Window::new(tr!("official.confirm_title")).collapsible(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(RichText::new(o.command_line()).monospace().strong());
            ui.label(match o {
                Official::DismCleanup => tr!("official.confirm_dism"),
                _ => tr!("official.confirm_hibernate"),
            });
            ui.horizontal(|ui| {
                if ui.button(RichText::new(tr!("official.run")).color(RED).strong()).clicked() {
                    close = true;
                    self.run_official(o);
                }
                if ui.button(tr!("common.cancel")).clicked() {
                    close = true;
                }
            });
        });
        if close {
            self.official_confirm = None;
        }
    }

    fn stage_tab(&mut self, ui: &mut egui::Ui, stage: u8) {
        if self.cands.is_empty() && (self.plan_rx.is_some() || self.scan.is_none() || self.env.is_none()) {
            ui.centered_and_justified(|ui| ui.label(tr!("start.waiting")));
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.heading(stage_title(stage));
            ui.label(stage_desc(stage));
        });
        if stage == 0 {
            self.official_panel(ui);
        }
        let lang = rust_i18n::locale().to_string();
        ui.horizontal_wrapped(|ui| {
            // Unclear items with no AI answer yet, or whose cached reason is in another language.
            let pending: Vec<usize> = (0..self.cands.len())
                .filter(|&i| {
                    let c = &self.cands[i];
                    c.stage == stage
                        && c.deleted.is_none()
                        && c.needs_ai()
                        && !matches!(&c.ai, AiState::Done { lang: l, .. } if *l == lang)
                })
                .collect();
            let running = self.ai_rx.is_some();
            let unclear = self.cands.iter().filter(|c| c.stage == stage && c.needs_ai()).count();
            if ui
                .add_enabled(!running && !pending.is_empty(), egui::Button::new(tr!("stage.ask_ai", n = pending.len())))
                .on_hover_text(tr!("stage.ask_ai_hover", n = unclear))
                .clicked()
            {
                let jobs: Vec<ai::Job> = pending
                    .iter()
                    .map(|&i| {
                        let c = &mut self.cands[i];
                        if !matches!(c.ai, AiState::Done { .. }) {
                            c.ai = AiState::Queued;
                        }
                        ai::Job::from_candidate(i, c)
                    })
                    .collect();
                let (tx, rx) = channel();
                let ctx = ui.ctx().clone();
                ai::spawn(jobs, self.settings.model.clone(), tx, move || ctx.request_repaint());
                self.ai_rx = Some(rx);
                self.log(tr!("log.ai_started", n = pending.len(), stage = stage));
            }
            if running {
                let q = self.cands.iter().filter(|c| c.ai == AiState::Queued).count();
                ui.spinner();
                ui.label(tr!("stage.ai_remaining", n = q));
            }
            ui.separator();
            if ui.button(tr!("stage.tick_rec")).on_hover_text(tr!("stage.tick_rec_hover")).clicked() {
                for c in &mut self.cands {
                    if c.stage == stage && c.tickable && c.recommended() {
                        c.selected = true;
                    }
                }
            }
            if ui.button(tr!("stage.clear")).clicked() {
                for c in &mut self.cands {
                    if c.stage == stage {
                        c.selected = false;
                    }
                }
            }
            ui.label(tr!("stage.filter"));
            ui.add(egui::TextEdit::singleline(&mut self.filter).desired_width(160.0).hint_text(tr!("stage.filter_hint")));
        });
        ui.separator();

        let f = self.filter.to_lowercase();
        let visible: Vec<usize> = (0..self.cands.len())
            .filter(|&i| {
                let c = &self.cands[i];
                c.stage == stage
                    && (f.is_empty() || c.category.to_lowercase().contains(&f) || c.title.to_lowercase().contains(&f) || c.owner.to_lowercase().contains(&f))
            })
            .collect();
        let admin = self.admin;
        let mut unticked: Vec<usize> = Vec::new();
        let mut forget: Vec<usize> = Vec::new();
        let mut hide: Vec<usize> = Vec::new();
        let cands = &mut self.cands;
        let date_col = if stage == 3 { tr!("col.last_build") } else { tr!("col.modified") };
        let owner_col = if stage == 3 { tr!("col.project") } else { tr!("col.owner") };
        let headers = [String::new(), tr!("col.size"), tr!("col.verdict"), tr!("col.category"), tr!("col.path"), owner_col, date_col, tr!("col.reason")];
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(26.0))
            .column(Column::initial(80.0))
            .column(Column::initial(64.0))
            .column(Column::initial(170.0).clip(true))
            .column(Column::initial(440.0).clip(true))
            .column(Column::initial(190.0).clip(true))
            .column(Column::initial(86.0))
            .column(Column::remainder().clip(true))
            .header(22.0, |mut h| {
                for t in headers {
                    h.col(|ui| {
                        ui.strong(t);
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, visible.len(), |mut row| {
                    let idx = visible[row.index()];
                    let c = &mut cands[idx];
                    let enabled = c.tickable && c.deleted.is_none();
                    row.col(|ui| {
                        let was = c.selected;
                        let r = ui.add_enabled(enabled, egui::Checkbox::without_text(&mut c.selected));
                        if c.needs_admin && !admin {
                            r.on_disabled_hover_text(tr!("common.needs_admin_restart"));
                        }
                        if was && !c.selected {
                            unticked.push(idx);
                        }
                    });
                    row.col(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(fmt_size(c.size)));
                    });
                    let (v, reason) = c.verdict();
                    row.col(|ui| {
                        if c.ai == AiState::Queued {
                            ui.spinner();
                        } else {
                            let src = if c.user.is_some() {
                                tr!("src.user")
                            } else if c.rule.sure {
                                tr!("src.rules")
                            } else if matches!(c.ai, AiState::Done { .. }) {
                                tr!("src.rules_ai")
                            } else {
                                tr!("src.unsure")
                            };
                            let mut t = RichText::new(verdict_label(v)).color(verdict_color(v)).strong();
                            if !c.rule.sure && c.user.is_none() && !matches!(c.ai, AiState::Done { .. }) {
                                t = t.italics();
                            }
                            ui.label(t).on_hover_text(src);
                        }
                    });
                    row.col(|ui| {
                        ui.label(&c.category);
                    });
                    row.col(|ui| {
                        let mut t = RichText::new(&c.title);
                        if c.deleted.is_some() {
                            t = t.strikethrough().weak();
                        }
                        let targets: Vec<String> = c
                            .targets
                            .iter()
                            .take(25)
                            .map(|t| format!("{}{}{}", t.path, if t.keep_root { tr!("common.contents_only") } else { String::new() }, t.filter.describe()))
                            .collect();
                        let more = c.targets.len().saturating_sub(25);
                        let r = ui.add(egui::Label::new(t).truncate().sense(Sense::click())).on_hover_text(format!(
                            "{}\n{}{}\n{} • {}\n{}",
                            c.title,
                            targets.join("\n"),
                            if more > 0 { format!("\n… +{more}") } else { String::new() },
                            tr!("common.files", n = fmt_count(c.files as u64)),
                            c.mode.label(),
                            c.match_info
                        ));
                        r.context_menu(|ui| {
                            if ui.button(tr!("menu.open")).clicked() {
                                let p = c.targets.first().map(|t| t.path.clone()).unwrap_or_else(|| c.key.clone());
                                let _ = std::process::Command::new("explorer").arg(&p).spawn();
                                ui.close_menu();
                            }
                            if ui.button(tr!("menu.hide")).on_hover_text(tr!("menu.hide_hover")).clicked() {
                                hide.push(idx);
                                ui.close_menu();
                            }
                            if c.user.is_some() && ui.button(tr!("menu.forget")).clicked() {
                                forget.push(idx);
                                ui.close_menu();
                            }
                        });
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(&c.owner).truncate());
                    });
                    row.col(|ui| {
                        ui.label(fmt_date(c.mtime));
                    });
                    row.col(|ui| {
                        let (text, hover) = match (&c.deleted, &c.ai) {
                            (Some(d), _) => (RichText::new(d).color(GREEN), d.clone()),
                            (None, AiState::Error(e)) => (RichText::new(tr!("stage.ai_error", e = e)).color(RED), e.clone()),
                            _ => (
                                RichText::new(&reason),
                                format!("{reason}\n\n{}: {} — {}\n{}", tr!("src.rules"), verdict_label(c.rule.verdict), c.rule.reason, c.match_info),
                            ),
                        };
                        ui.add(egui::Label::new(text).truncate()).on_hover_text(hover);
                    });
                });
            });
        // J unticked an item: remember "keep" so it is not recommended again.
        for i in unticked {
            let (key, owner) = (self.cands[i].key.clone(), self.cands[i].owner.clone());
            self.reference.lock().unwrap().record(&key, "keep", &owner);
            self.cands[i].user = Some(Verdict::Keep);
            self.log(tr!("log.remember_keep", path = key));
        }
        for i in forget {
            let key = self.cands[i].key.clone();
            self.reference.lock().unwrap().forget(&key);
            self.cands[i].user = None;
            self.log(tr!("log.forget", path = key));
        }
        if !hide.is_empty() {
            for &i in &hide {
                let (key, title) = (self.cands[i].key.clone(), self.cands[i].title.clone());
                self.excluded.add(&key, &title);
                self.log(tr!("log.hidden", path = key));
            }
            hide.sort_unstable();
            for i in hide.into_iter().rev() {
                self.cands.remove(i);
                self.hidden += 1;
            }
        }
    }

    fn info_tab(&mut self, ui: &mut egui::Ui) {
        ui.label(tr!("info.explain"));
        ui.separator();
        let mut hide = None;
        let info = &self.info;
        let headers = [tr!("col.size"), tr!("col.kind"), tr!("col.path"), tr!("col.modified"), tr!("col.note")];
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::initial(80.0))
            .column(Column::initial(200.0).clip(true))
            .column(Column::initial(560.0).clip(true))
            .column(Column::initial(86.0))
            .column(Column::remainder().clip(true))
            .header(22.0, |mut h| {
                for t in headers {
                    h.col(|ui| {
                        ui.strong(t);
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, info.len(), |mut row| {
                    let i = row.index();
                    let it = &info[i];
                    row.col(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(fmt_size(it.size)));
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&it.category).color(BLUE));
                    });
                    row.col(|ui| {
                        let r = ui.add(egui::Label::new(&it.path).truncate().sense(Sense::click())).on_hover_text(&it.path);
                        r.context_menu(|ui| {
                            if ui.button(tr!("menu.show")).clicked() {
                                let _ = std::process::Command::new("explorer").arg(format!("/select,{}", it.path)).spawn();
                                ui.close_menu();
                            }
                            if ui.button(tr!("menu.hide")).clicked() {
                                hide = Some(i);
                                ui.close_menu();
                            }
                        });
                    });
                    row.col(|ui| {
                        ui.label(fmt_date(it.mtime));
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(&it.note).truncate()).on_hover_text(&it.note);
                    });
                });
            });
        if let Some(i) = hide {
            let it = self.info.remove(i);
            self.excluded.add(&it.path, &it.category);
            self.hidden += 1;
            self.log(tr!("log.hidden", path = it.path));
        }
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(tr!("set.language"));
            ui.horizontal(|ui| {
                let cur = self.settings.lang.clone();
                let mut pick = None;
                if ui.radio(cur.is_empty(), tr!("set.lang_auto", lang = settings::windows_ui_lang())).clicked() {
                    pick = Some(String::new());
                }
                for (code, name) in LANGS {
                    if ui.radio(cur == *code, *name).clicked() {
                        pick = Some(code.to_string());
                    }
                }
                if let Some(l) = pick {
                    if l != cur {
                        self.set_lang(&l);
                    }
                }
            });
            ui.label(RichText::new(tr!("set.lang_future")).weak());
            ui.separator();
            ui.heading(tr!("set.startup"));
            if ui.checkbox(&mut self.settings.ask_admin, tr!("set.ask_admin")).changed() {
                self.settings.save();
            }
            ui.separator();
            ui.heading("AI");
            ui.horizontal(|ui| {
                ui.label(tr!("set.model"));
                let before = self.settings.model.clone();
                egui::ComboBox::from_id_salt("model").selected_text(&self.settings.model).width(90.0).show_ui(ui, |ui| {
                    for m in ["haiku", "sonnet", "opus", "default"] {
                        ui.selectable_value(&mut self.settings.model, m.to_string(), m);
                    }
                });
                if before != self.settings.model {
                    self.settings.save();
                }
            });
            ui.label(RichText::new(tr!("set.ai_note")).weak());
            ui.separator();
            ui.heading(tr!("set.hidden", n = self.excluded.items.len()));
            ui.label(tr!("set.hidden_explain"));
            let mut restore = None;
            if self.excluded.items.is_empty() {
                ui.label(RichText::new(tr!("set.hidden_empty")).weak());
            }
            egui::Grid::new("excluded").striped(true).num_columns(3).show(ui, |ui| {
                for e in &self.excluded.items {
                    if ui.button(tr!("set.restore")).clicked() {
                        restore = Some(e.path.clone());
                    }
                    ui.label(&e.at);
                    ui.label(if e.title.is_empty() || e.title == e.path { e.path.clone() } else { format!("{}  ({})", e.title, e.path) });
                    ui.end_row();
                }
            });
            if let Some(p) = restore {
                self.excluded.remove(&p);
                self.plan_dirty = true;
                self.log(tr!("log.restored", path = p));
            }
            ui.separator();
            ui.label(tr!("set.files", path = crate::util::data_dir().join("data").display()));
        });
    }

    fn tree_tab(&mut self, ui: &mut egui::Ui) {
        let Some(s) = &self.scan else {
            ui.centered_and_justified(|ui| ui.label(tr!("tree.scanning")));
            return;
        };
        let t = &s.tree;
        let total = s.total.max(1) as f64;
        let rows = &self.rows;
        let expanded = &self.expanded;
        let mut toggle = None;
        let headers = [tr!("col.name"), tr!("col.size"), tr!("col.pct"), tr!("col.files"), tr!("col.modified")];
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::initial(620.0).at_least(250.0).clip(true))
            .column(Column::initial(90.0))
            .column(Column::initial(150.0))
            .column(Column::initial(100.0))
            .column(Column::remainder().at_least(90.0))
            .header(22.0, |mut h| {
                for title in headers {
                    h.col(|ui| {
                        ui.strong(title);
                    });
                }
            })
            .body(|body| {
                body.rows(20.0, rows.len(), |mut row| {
                    let (n, d) = rows[row.index()];
                    let nd = t.node(n);
                    row.col(|ui| {
                        ui.add_space(d as f32 * 16.0);
                        if nd.is_dir && nd.count > 0 {
                            let icon = if expanded.contains(&n) { "▼" } else { "▶" };
                            if ui.add(egui::Button::new(icon).frame(false).small()).clicked() {
                                toggle = Some(n);
                            }
                        } else {
                            ui.add_space(18.0);
                        }
                        let name = if n == ROOT { "C:\\" } else { t.name(n) };
                        let text = if nd.is_dir { RichText::new(name).strong() } else { RichText::new(name) };
                        let r = ui.add(egui::Label::new(text).sense(Sense::click()).truncate());
                        if r.clicked() && nd.is_dir {
                            toggle = Some(n);
                        }
                    });
                    row.col(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(fmt_size(nd.size)));
                    });
                    row.col(|ui| {
                        let f = nd.size as f64 / total;
                        ui.add(ProgressBar::new(f as f32).desired_width(140.0).text(format!("{:.2}%", f * 100.0)));
                    });
                    row.col(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(fmt_count(nd.files as u64)));
                    });
                    row.col(|ui| {
                        ui.label(fmt_date(nd.mtime));
                    });
                });
            });
        if let Some(n) = toggle {
            if !self.expanded.remove(&n) {
                self.expanded.insert(n);
            }
            self.rows_dirty = true;
        }
    }

    fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        let sel: Vec<&Candidate> = self.cands.iter().filter(|c| c.selected && c.deleted.is_none()).collect();
        let total: u64 = sel.iter().map(|c| c.size).sum();
        let recycle: u64 = sel.iter().filter(|c| c.mode == DelMode::Recycle).map(|c| c.size).sum();
        let n_sel = sel.len();
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("bottom.selected", n = n_sel, size = fmt_size(total))).strong().size(16.0));
            if recycle > 0 {
                ui.label(tr!("bottom.recycle_part", size = fmt_size(recycle)));
            }
            ui.separator();
            let can = n_sel > 0 && self.del_rx.is_none() && self.ai_rx.is_none() && self.plan_rx.is_none();
            if ui.add_enabled(can, egui::Button::new(RichText::new(tr!("bottom.delete")).color(RED).strong())).clicked() {
                self.confirm = true;
                self.check_running();
            }
            if !self.del_done.is_empty() && self.del_rx.is_none() && ui.button(tr!("bottom.last_result")).clicked() {
                self.show_results = true;
            }
        });
    }

    fn selected_indices(&self) -> Vec<usize> {
        (0..self.cands.len()).filter(|&i| self.cands[i].selected && self.cands[i].deleted.is_none() && self.cands[i].tickable).collect()
    }

    fn check_running(&mut self) {
        let sel = self.selected_indices();
        self.running_warn = delete::running_programs(sel.iter().flat_map(|&i| self.cands[i].targets.iter()));
    }

    fn admin_prompt_window(&mut self, ctx: &egui::Context) {
        if !self.admin_prompt {
            return;
        }
        let mut close = false;
        let mut restart = false;
        egui::Window::new(tr!("admin.title")).collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(tr!("admin.body"));
            ui.add_space(6.0);
            ui.checkbox(&mut self.admin_prompt_never, tr!("admin.never"));
            ui.horizontal(|ui| {
                if ui.button(RichText::new(tr!("admin.restart")).strong()).clicked() {
                    restart = true;
                    close = true;
                }
                if ui.button(tr!("admin.continue")).clicked() {
                    close = true;
                }
            });
        });
        if close {
            self.admin_prompt = false;
            if self.admin_prompt_never {
                self.settings.ask_admin = false;
                self.settings.save();
            }
            if restart {
                self.restart_as_admin();
            } else {
                self.log(tr!("admin.declined"));
            }
        }
    }

    fn confirm_window(&mut self, ctx: &egui::Context) {
        if !self.confirm {
            return;
        }
        let sel = self.selected_indices();
        let total: u64 = sel.iter().map(|&i| self.cands[i].size).sum();
        let mut go = false;
        let mut cancel = false;
        let mut recheck = false;
        egui::Window::new(tr!("confirm.title"))
            .collapsible(false)
            .resizable(true)
            .default_size([1000.0, 560.0])
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new(tr!("confirm.question", n = sel.len(), size = fmt_size(total))).strong().size(17.0));
                ui.label(tr!("confirm.note"));
                if !self.running_warn.is_empty() {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style()).stroke(egui::Stroke::new(1.5_f32, ORANGE)).show(ui, |ui| {
                        ui.label(RichText::new(tr!("confirm.running_title")).color(ORANGE).strong());
                        ui.label(self.running_warn.join(", "));
                        ui.label(tr!("confirm.running_body"));
                        if ui.button(tr!("confirm.recheck")).clicked() {
                            recheck = true;
                        }
                    });
                }
                ui.separator();
                egui::ScrollArea::vertical().max_height(380.0).auto_shrink([false, true]).show(ui, |ui| {
                    for (mode, head) in [
                        (DelMode::EmptyRecycleBin, tr!("confirm.group_empty")),
                        (DelMode::Permanent, tr!("confirm.group_permanent")),
                        (DelMode::Recycle, tr!("confirm.group_recycle")),
                    ] {
                        let group: Vec<usize> = sel.iter().copied().filter(|&i| self.cands[i].mode == mode).collect();
                        if group.is_empty() {
                            continue;
                        }
                        let sum: u64 = group.iter().map(|&i| self.cands[i].size).sum();
                        ui.label(
                            RichText::new(tr!("confirm.group", head = head, n = group.len(), size = fmt_size(sum)))
                                .strong()
                                .color(if mode == DelMode::Recycle { BLUE } else { RED }),
                        );
                        egui::Grid::new(format!("confirm_{mode:?}")).striped(true).num_columns(5).show(ui, |ui| {
                            for &i in &group {
                                let c = &self.cands[i];
                                ui.label(fmt_size(c.size));
                                ui.label(tr!("confirm.stage", n = c.stage));
                                ui.label(verdict_label(c.verdict().0));
                                ui.label(&c.category);
                                let extra = if c.targets.len() > 1 { format!("  {}", tr!("confirm.more_paths", n = c.targets.len() - 1)) } else { String::new() };
                                ui.label(format!("{}{extra}", c.title));
                                ui.end_row();
                            }
                        });
                        ui.add_space(6.0);
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button(RichText::new(tr!("confirm.go", n = sel.len())).color(RED).strong()).clicked() {
                        go = true;
                    }
                    if ui.button(tr!("common.cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
        if recheck {
            self.check_running();
        }
        if cancel {
            self.confirm = false;
        }
        if go {
            self.confirm = false;
            let items: Vec<DelItem> = sel
                .iter()
                .map(|&i| {
                    let c = &self.cands[i];
                    DelItem {
                        cand: i,
                        stage: c.stage,
                        title: c.title.clone(),
                        targets: c.targets.clone(),
                        mode: c.mode,
                        stop_service: c.stop_service,
                        size: c.size,
                        verdict: c.verdict().0.as_str().to_string(),
                    }
                })
                .collect();
            let (total_b, free, used) = disk_now();
            self.del_summary = Some(RunSummary { before_free: free, before_used_pct: used, after_free: free, after_used_pct: used, total: total_b });
            self.del_total = items.len();
            self.del_bytes = total;
            self.del_done.clear();
            self.show_results = false;
            let ctl = Arc::new(Ctl::default());
            self.del_ctl = Some(ctl.clone());
            let (tx, rx) = channel();
            let ctx = ctx.clone();
            let lang = rust_i18n::locale().to_string();
            std::thread::spawn(move || {
                rust_i18n::set_locale(&lang);
                let (_, log) = delete::run(&items, ctl, |_, o| {
                    let _ = tx.send(DelMsg::Item(o.clone()));
                    ctx.request_repaint();
                });
                let _ = tx.send(DelMsg::Done(log));
                ctx.request_repaint();
            });
            self.del_rx = Some(rx);
            self.log(tr!("log.del_started", n = sel.len(), size = fmt_size(total)));
        }
    }

    fn progress_window(&mut self, ctx: &egui::Context) {
        let Some(ctl) = self.del_ctl.clone() else { return };
        egui::Window::new(tr!("progress.title")).collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            let freed = ctl.freed.load(Ordering::Relaxed);
            let files = ctl.files.load(Ordering::Relaxed);
            let frac = (freed as f64 / self.del_bytes.max(1) as f64).min(1.0) as f32;
            ui.label(tr!("progress.items", done = self.del_done.len(), total = self.del_total));
            ui.add(ProgressBar::new(frac).desired_width(520.0).text(tr!("progress.bytes", freed = fmt_size(freed), total = fmt_size(self.del_bytes), files = fmt_count(files))));
            let cur = ctl.current.lock().unwrap().clone();
            ui.add(egui::Label::new(RichText::new(cur).weak()).truncate());
            ui.horizontal(|ui| {
                if ctl.cancelled() {
                    ui.spinner();
                    ui.label(tr!("progress.cancelling"));
                } else if ui.button(RichText::new(tr!("progress.cancel")).color(RED)).clicked() {
                    ctl.cancel.store(true, Ordering::Relaxed);
                    self.log(tr!("log.cancel_requested"));
                }
            });
        });
    }

    fn results_window(&mut self, ctx: &egui::Context) {
        if !self.show_results || self.del_rx.is_some() {
            return;
        }
        let mut close = false;
        egui::Window::new(tr!("results.title")).collapsible(false).resizable(true).default_size([900.0, 480.0]).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            let freed: u64 = self.del_done.iter().filter(|o| o.mode != DelMode::Recycle).map(|o| o.stats.freed).sum();
            let recycled: u64 = self.del_done.iter().filter(|o| o.mode == DelMode::Recycle).map(|o| o.stats.freed).sum();
            ui.label(RichText::new(tr!("results.summary", freed = fmt_size(freed), recycled = fmt_size(recycled))).strong().size(16.0));
            if let Some(s) = &self.del_summary {
                ui.label(
                    RichText::new(tr!(
                        "results.disk",
                        before = format!("{:.0}", s.before_used_pct),
                        after = format!("{:.0}", s.after_used_pct),
                        free_before = fmt_size(s.before_free),
                        free_after = fmt_size(s.after_free),
                        total = fmt_size(s.total)
                    ))
                    .color(GREEN)
                    .size(16.0),
                );
            }
            if recycled > 0 {
                ui.label(RichText::new(tr!("results.recycle_note")).weak());
            }
            if delete::dry_run() {
                ui.label(RichText::new(tr!("top.dry_run")).color(RED));
            }
            ui.separator();
            // Only problems: refused, cancelled, or with skipped files (grouped by reason).
            let problems: Vec<&DelOutcome> = self.del_done.iter().filter(|o| o.refused.is_some() || o.cancelled || !o.stats.failures.is_empty()).collect();
            if problems.is_empty() {
                ui.label(RichText::new(tr!("results.all_ok")).color(GREEN));
            } else {
                ui.label(RichText::new(tr!("results.problems", n = problems.len())).color(ORANGE).strong());
                egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                    for o in problems {
                        let why = if o.cancelled {
                            tr!("del.cancelled")
                        } else if let Some(r) = &o.refused {
                            r.clone()
                        } else {
                            let mut by: Vec<(String, usize, String)> = Vec::new();
                            for (p, e) in &o.stats.failures {
                                match by.iter_mut().find(|(r, _, _)| r == e) {
                                    Some(x) => x.1 += 1,
                                    None => by.push((e.clone(), 1, p.clone())),
                                }
                            }
                            by.iter().map(|(r, n, ex)| tr!("results.skipped", n = n, why = r, example = ex)).collect::<Vec<_>>().join("; ")
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&o.path).strong());
                            ui.label("—");
                            ui.label(why);
                        });
                    }
                });
            }
            if let Some(p) = &self.last_log {
                ui.label(RichText::new(tr!("results.log", path = p.display())).weak());
            }
            if ui.button(tr!("common.close")).clicked() {
                close = true;
            }
        });
        if close {
            self.show_results = false;
        }
    }

    fn env_tab(&mut self, ui: &mut egui::Ui) {
        let Some(e) = &self.env else {
            ui.label(tr!("env.detecting"));
            return;
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(tr!("env.tools"));
            egui::Grid::new("tools").striped(true).show(ui, |ui| {
                for t in &e.devtools {
                    ui.label(t.name);
                    ui.label(&t.path);
                    ui.end_row();
                }
            });
            if let Some(tc) = &e.rust_default_toolchain {
                ui.label(tr!("env.rust_default", tc = tc));
            }
            ui.separator();
            ui.label(tr!(
                "env.summary",
                programs = e.programs.len(),
                appx = e.appx.len(),
                winget = self.winget_status,
                procs = e.processes.len(),
                start = e.startmenu.len()
            ));
            ui.label(tr!("env.reference", path = self.reference.lock().unwrap().file_path().display()));
            ui.separator();
            ui.heading(tr!("env.programs"));
            let mut progs: Vec<_> = e.programs.iter().collect();
            progs.sort_by_key(|p| p.name.to_lowercase());
            egui::Grid::new("progs").striped(true).show(ui, |ui| {
                for p in progs {
                    ui.label(&p.name);
                    ui.label(&p.publisher);
                    ui.label(p.source);
                    ui.label(&p.location);
                    ui.end_row();
                }
            });
        });
    }

    fn log_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
            for l in &self.log {
                ui.label(l);
            }
            if let Some(p) = &self.last_log {
                ui.separator();
                ui.label(tr!("results.log", path = p.display()));
            }
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        if self.rows_dirty {
            self.rows_dirty = false;
            self.rebuild_rows();
        }
        egui::TopBottomPanel::top("top").show(ctx, |ui| self.top_panel(ctx, ui));
        if matches!(self.tab, Tab::Stage(_) | Tab::Start) {
            egui::TopBottomPanel::bottom("bottom").show(ctx, |ui| self.bottom_bar(ui));
        }
        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Start => self.start_tab(ui),
            Tab::Stage(s) => self.stage_tab(ui, s),
            Tab::Info => self.info_tab(ui),
            Tab::Tree => self.tree_tab(ui),
            Tab::Environment => self.env_tab(ui),
            Tab::Settings => self.settings_tab(ui),
            Tab::Log => self.log_tab(ui),
        });
        self.confirm_window(ctx);
        self.progress_window(ctx);
        self.results_window(ctx);
        self.official_confirm_window(ctx);
        self.admin_prompt_window(ctx);
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}
