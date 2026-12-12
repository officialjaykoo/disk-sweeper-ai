use crate::ai::{self, AiMsg, AiState, Verdict};
use crate::delete::{self, DelItem, DelOutcome};
use crate::env::{self, EnvInfo};
use crate::reference::Reference;
use crate::scan::{self, ScanResult};
use crate::stages::{self, Candidate, InfoItem, Mode as DelMode, Plan, TierB, STAGES};
use crate::tree::ROOT;
use crate::util::{fmt_count, fmt_date, fmt_size};
use crate::winclean::Official;
use eframe::egui::{self, Align, Align2, Color32, Layout, ProgressBar, RichText, Sense};
use egui_extras::{Column, TableBuilder};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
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
    Log,
}

enum DelMsg {
    Item(DelOutcome),
    Done(PathBuf),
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

pub struct App {
    ctx: egui::Context,
    tab: Tab,
    admin: bool,
    force_walk: bool,

    scan_rx: Option<Receiver<ScanResult>>,
    scan_started: Option<Instant>,
    scan: Option<Arc<ScanResult>>,

    env_rx: Option<Receiver<EnvInfo>>,
    winget_rx: Option<Receiver<Option<Vec<String>>>>,
    winget_early: Option<Option<Vec<String>>>,
    winget_status: String,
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
    filter: String,

    ai_rx: Option<Receiver<AiMsg>>,
    model: String,

    confirm: bool,
    del_rx: Option<Receiver<DelMsg>>,
    del_total: usize,
    del_done: Vec<DelOutcome>,
    last_log: Option<PathBuf>,

    official_confirm: Option<Official>,
    official_rx: Option<Receiver<(Official, bool, String)>>,
    official_out: String,

    log: Vec<String>,
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for path in [r"C:\Windows\Fonts\malgun.ttf", r"C:\Windows\Fonts\gulim.ttc"] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert("kr".into(), Arc::new(egui::FontData::from_owned(bytes)));
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(fam).or_default().push("kr".into());
            }
            break;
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
        let mut app = App {
            ctx: cc.egui_ctx.clone(),
            tab: Tab::Start,
            admin: crate::util::is_admin(),
            force_walk: false,
            scan_rx: None,
            scan_started: None,
            scan: None,
            env_rx: None,
            winget_rx: None,
            winget_early: None,
            winget_status: "running `winget list`…".into(),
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
            filter: String::new(),
            ai_rx: None,
            model: "haiku".into(),
            confirm: false,
            del_rx: None,
            del_total: 0,
            del_done: Vec::new(),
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
        // `--tab start|stage0..stage3|info|tree|env|log` opens that tab first.
        let args: Vec<String> = std::env::args().collect();
        if let Some(t) = args.iter().position(|a| a == "--tab").and_then(|i| args.get(i + 1)) {
            app.tab = match t.as_str() {
                "stage0" => Tab::Stage(0),
                "stage1" => Tab::Stage(1),
                "stage2" => Tab::Stage(2),
                "stage3" => Tab::Stage(3),
                "info" => Tab::Info,
                "tree" => Tab::Tree,
                "env" => Tab::Environment,
                "log" => Tab::Log,
                _ => Tab::Start,
            };
        }
        let n = app.reference.lock().unwrap().doc.entries.len();
        app.log(format!("reference list: {n} entries ({})", app.reference.lock().unwrap().file_path().display()));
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
        self.log("scan started".into());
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

    fn poll(&mut self) {
        if let Some(rx) = &self.scan_rx {
            if let Ok(r) = rx.try_recv() {
                self.scan_rx = None;
                self.log(format!(
                    "scan finished: {:?} mode, {:.2} s, {} files{}",
                    r.mode,
                    r.elapsed.as_secs_f64(),
                    fmt_count(r.tree.file_count()),
                    r.note.as_ref().map(|n| format!(" ({n})")).unwrap_or_default()
                ));
                self.scan = Some(Arc::new(r));
                if self.winget_rx.is_none() && self.winget_status.starts_with("running") {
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
                self.log(format!("environment: {} programs, {} appx packages, {} dev tools", e.programs.len(), e.appx.len(), e.devtools.len()));
                self.env = Some(e);
                self.plan_dirty = true;
            }
        }
        if let Some(rx) = &self.winget_rx {
            if let Ok(w) = rx.try_recv() {
                self.winget_rx = None;
                self.winget_status = match &w {
                    Some(l) => format!("winget: {} entries", l.len()),
                    None => "winget not available".into(),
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
                let conflicts = self
                    .cands
                    .iter()
                    .filter(|c| c.needs_ai() && c.ai.verdict().is_some_and(|v| v != c.rule.verdict))
                    .count();
                self.log(format!("AI judgment finished ({errs} errors, {conflicts} disagree with the rules → hold)"));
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
                            let moved = if o.mode == DelMode::Recycle { "moved to Recycle Bin" } else { "freed" };
                            c.deleted = Some(match (&o.refused, o.complete) {
                                (Some(r), _) => format!("refused: {r}"),
                                (None, true) => format!("done, {moved} {}", fmt_size(o.stats.freed)),
                                (None, false) => format!("partly done, {moved} {}, {} skipped", fmt_size(o.stats.freed), o.stats.failures.len()),
                            });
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
                let freed: u64 = self.del_done.iter().filter(|o| o.mode != DelMode::Recycle).map(|o| o.stats.freed).sum();
                let recycled: u64 = self.del_done.iter().filter(|o| o.mode == DelMode::Recycle).map(|o| o.stats.freed).sum();
                let skipped: usize = self.del_done.iter().map(|o| o.stats.failures.len()).sum();
                self.log(format!(
                    "deletion finished: freed {}, moved to Recycle Bin {}, {} items skipped; log: {}",
                    fmt_size(freed),
                    fmt_size(recycled),
                    skipped,
                    p.display()
                ));
                self.last_log = Some(p);
            }
        }
        if let Some(rx) = &self.official_rx {
            if let Ok((o, ok, out)) = rx.try_recv() {
                self.official_rx = None;
                self.official_out = format!("{} → {}\n{}", o.command_line(), if ok { "ok" } else { "failed" }, out);
                self.log(format!("{} finished ({})", o.command_line(), if ok { "ok" } else { "failed" }));
            }
        }
        if self.plan_dirty && self.plan_rx.is_none() && self.ai_rx.is_none() && self.del_rx.is_none() {
            if let (Some(s), Some(e)) = (&self.scan, &self.env) {
                self.plan_dirty = false;
                let (s, e, r, admin) = (s.clone(), e.clone(), self.reference.clone(), self.admin);
                let (tx, rx) = channel();
                let ctx = self.ctx.clone();
                std::thread::spawn(move || {
                    let reference = r.lock().unwrap();
                    let _ = tx.send(stages::build(&s.tree, &e, &reference, s.recycle, admin));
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
                if matches!(ai, AiState::Done { .. }) {
                    c.ai = ai.clone();
                }
            }
        }
        let mut parts = Vec::new();
        for s in 0..4u8 {
            let v: Vec<&Candidate> = list.iter().filter(|c| c.stage == s).collect();
            parts.push(format!("stage {s}: {} items {}", v.len(), gb(v.iter().filter(|c| c.recommended()).map(|c| c.size).sum())));
        }
        self.log(format!("plan built in {} ms — {}", p.build_ms, parts.join(", ")));
        self.cands = list;
        self.info = p.info;
        self.tier_b = p.tier_b;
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

    fn top_panel(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("disk-sweeper");
            if delete::dry_run() {
                ui.label(RichText::new("DRY RUN: nothing will be deleted").color(RED).strong());
            }
            ui.separator();
            let scanning = self.scan_rx.is_some();
            if ui.add_enabled(!scanning && self.del_rx.is_none(), egui::Button::new("⟳ Scan C:")).clicked() {
                self.start_scan(ctx);
            }
            ui.checkbox(&mut self.force_walk, "force walk mode");
            ui.separator();
            if self.admin {
                ui.label(RichText::new("Administrator: MFT mode and Windows cleanup available").color(GREEN));
            } else {
                ui.label(RichText::new("Not elevated: walk mode; Windows folders need admin").color(ORANGE));
                if ui.button("Restart as administrator").clicked() && crate::util::relaunch_as_admin() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            if scanning {
                ui.separator();
                ui.spinner();
                let secs = self.scan_started.map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0);
                ui.label(format!("scanning… {secs:.1} s"));
            } else if self.plan_rx.is_some() {
                ui.separator();
                ui.spinner();
                ui.label("building cleanup plan…");
            }
        });
        if let Some(s) = &self.scan {
            let used = s.used();
            let frac = used as f32 / s.total.max(1) as f32;
            ui.add(ProgressBar::new(frac).text(format!(
                "C:  {} used of {} ({:.0}%)  —  {} free",
                fmt_size(used),
                fmt_size(s.total),
                frac * 100.0,
                fmt_size(s.free)
            )));
            let listed = s.tree.node(ROOT).size;
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Scanned in {:.2} s ({})",
                        s.elapsed.as_secs_f64(),
                        if s.mode == scan::Mode::Mft { "MFT" } else { "parallel walk" }
                    ))
                    .strong(),
                );
                ui.label(format!(
                    "• listed {} in {} files • not listed (system/protected/unreadable): {} • unreadable folders: {}",
                    fmt_size(listed),
                    fmt_count(s.tree.file_count()),
                    fmt_size(used.saturating_sub(listed)),
                    s.errors,
                ));
                if let Some(n) = &s.note {
                    ui.label(RichText::new(n).weak());
                }
            });
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Start, "Start");
            for s in 0..4u8 {
                let (rec, _, n, _) = self.stage_sums(s);
                ui.selectable_value(&mut self.tab, Tab::Stage(s), format!("Stage {s} ({n} · {})", gb(rec)));
            }
            ui.selectable_value(&mut self.tab, Tab::Info, format!("Info only ({})", self.info.len()));
            ui.selectable_value(&mut self.tab, Tab::Tree, "Folder tree");
            ui.selectable_value(&mut self.tab, Tab::Environment, "Environment");
            ui.selectable_value(&mut self.tab, Tab::Log, "Log");
        });
    }

    fn start_tab(&mut self, ui: &mut egui::Ui) {
        if self.cands.is_empty() && (self.plan_rx.is_some() || self.scan.is_none() || self.env.is_none()) {
            ui.centered_and_justified(|ui| ui.label("Scanning C: and detecting installed programs…"));
            return;
        }
        let mut go = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("Reclaimable space per stage");
            ui.label("\"Recommended\" = items whose final verdict is delete (rules, the reference list, your own past decisions, and AI only where rules were unsure). Nothing is ticked for you: open a stage, tick, confirm.");
            ui.add_space(6.0);
            egui::Grid::new("start").striped(true).num_columns(6).spacing([24.0, 8.0]).show(ui, |ui| {
                for h in ["Stage", "Recommended", "All listed", "Items", "Delete mode", ""] {
                    ui.strong(h);
                }
                ui.end_row();
                let (mut tr, mut ta) = (0, 0);
                for s in 0..4u8 {
                    let (rec, all, n, admin) = self.stage_sums(s);
                    tr += rec;
                    ta += all;
                    ui.label(RichText::new(STAGES[s as usize].0).strong()).on_hover_text(STAGES[s as usize].1);
                    ui.label(RichText::new(gb(rec)).color(RED).strong().size(16.0));
                    let mut t = gb(all);
                    if admin > 0 && !self.admin {
                        t.push_str(&format!("  (+{} needs admin)", gb(admin)));
                    }
                    ui.label(t);
                    ui.label(n.to_string());
                    ui.label(match s {
                        0 | 3 => "permanent",
                        _ => "Recycle Bin",
                    });
                    if ui.button("Open").clicked() {
                        go = Some(Tab::Stage(s));
                    }
                    ui.end_row();
                }
                ui.strong("Total");
                ui.label(RichText::new(gb(tr)).color(RED).strong().size(16.0));
                ui.label(gb(ta));
                ui.end_row();
            });
            ui.add_space(10.0);
            ui.separator();
            ui.heading("Windows: official tools only (Stage 0, tier b)");
            let tb = &self.tier_b;
            ui.label(format!(
                "Windows.old: {} • $WINDOWS.~BT: {} • hiberfil.sys: {} • WinSxS: use DISM analyze to see what it can reclaim",
                fmt_size(tb.windows_old),
                fmt_size(tb.windows_bt),
                tb.hiberfil.map(fmt_size).unwrap_or_else(|| "none".into())
            ));
            ui.add_space(6.0);
            let info_total: u64 = self.info.iter().map(|i| i.size).sum();
            ui.heading("Information only (never deleted here)");
            ui.label(format!(
                "{} items, {} — virtual disks, AI model weights, old installers in Downloads.",
                self.info.len(),
                gb(info_total)
            ));
            if ui.button("Show info items").clicked() {
                go = Some(Tab::Info);
            }
            ui.add_space(6.0);
            ui.label(RichText::new("Stage 1 and 2 move items to the Recycle Bin: the space comes back after you empty it (Stage 0 has that item after a rescan).").weak());
        });
        if let Some(t) = go {
            self.tab = t;
        }
    }

    fn official_panel(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new(RichText::new("Windows system files — official tools only (tier b)").strong())
            .default_open(true)
            .show(ui, |ui| {
                let tb = self.tier_b.clone();
                let busy = self.official_rx.is_some();
                let rows: [(Official, String, String); 5] = [
                    (Official::StorageSettings, "Open Storage settings".into(), format!("Windows.old ({}) and $WINDOWS.~BT ({}): remove via Settings › System › Storage › Temporary files › \"Previous Windows installation(s)\".", fmt_size(tb.windows_old), fmt_size(tb.windows_bt))),
                    (Official::DiskCleanup, "Open Disk Cleanup".into(), "Classic cleanmgr; \"Clean up system files\" also removes old updates and upgrade logs.".into()),
                    (Official::DismAnalyze, "Analyze WinSxS".into(), "DISM /AnalyzeComponentStore: reports how much the component store can shrink (read-only).".into()),
                    (Official::DismCleanup, "Clean up WinSxS…".into(), "DISM /StartComponentCleanup: removes superseded components. Takes minutes; old updates can no longer be uninstalled.".into()),
                    (Official::HibernateOff, "Turn off hibernation…".into(), format!("powercfg -h off deletes hiberfil.sys ({}); disables hibernate and Fast Startup. Optional.", tb.hiberfil.map(fmt_size).unwrap_or_else(|| "not present".into()))),
                ];
                egui::Grid::new("official").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    for (o, label, why) in rows {
                        let enabled = !busy && (!o.needs_admin() || self.admin);
                        let r = ui.add_enabled(enabled, egui::Button::new(label));
                        let r = if o.needs_admin() && !self.admin { r.on_disabled_hover_text("needs administrator") } else { r };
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
                        ui.label("running…");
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
        self.log(format!("running {}", o.command_line()));
    }

    fn official_confirm_window(&mut self, ctx: &egui::Context) {
        let Some(o) = self.official_confirm else { return };
        let mut close = false;
        egui::Window::new("Run Windows tool?").collapsible(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(RichText::new(o.command_line()).monospace().strong());
            ui.label(match o {
                Official::DismCleanup => "Removes superseded Windows components. Can take several minutes; installed updates can no longer be uninstalled afterwards.",
                _ => "Turns hibernation (and Fast Startup) off and deletes hiberfil.sys. Undo with `powercfg -h on`.",
            });
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Run").color(RED).strong()).clicked() {
                    close = true;
                    self.run_official(o);
                }
                if ui.button("Cancel").clicked() {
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
            ui.centered_and_justified(|ui| ui.label("Waiting for the scan, environment detection and plan…"));
            return;
        }
        let (title, desc) = STAGES[stage as usize];
        ui.horizontal_wrapped(|ui| {
            ui.heading(title);
            ui.label(desc);
        });
        if stage == 0 {
            self.official_panel(ui);
        }
        ui.horizontal_wrapped(|ui| {
            let pending: Vec<usize> = (0..self.cands.len())
                .filter(|&i| {
                    let c = &self.cands[i];
                    c.stage == stage && c.deleted.is_none() && c.needs_ai() && !matches!(c.ai, AiState::Done { .. })
                })
                .collect();
            let running = self.ai_rx.is_some();
            let unclear = self.cands.iter().filter(|c| c.stage == stage && c.needs_ai()).count();
            if ui
                .add_enabled(!running && !pending.is_empty(), egui::Button::new(format!("Ask AI about unclear items ({})", pending.len())))
                .on_hover_text(format!(
                    "Only items the rules could not settle ({unclear} in this stage) go to the local `claude -p` CLI: path, size, date, match info and the rule's lean. No file contents. Verdicts are cached per path + size so they do not flip; if AI disagrees with the rules the item becomes hold."
                ))
                .clicked()
            {
                let jobs: Vec<ai::Job> = pending
                    .iter()
                    .map(|&i| {
                        let c = &mut self.cands[i];
                        c.ai = AiState::Queued;
                        ai::Job::from_candidate(i, c)
                    })
                    .collect();
                let (tx, rx) = channel();
                let ctx = ui.ctx().clone();
                ai::spawn(jobs, self.model.clone(), tx, move || ctx.request_repaint());
                self.ai_rx = Some(rx);
                self.log(format!("AI judgment started for {} unclear items (stage {stage})", pending.len()));
            }
            egui::ComboBox::from_id_salt("model").selected_text(&self.model).width(80.0).show_ui(ui, |ui| {
                for m in ["haiku", "sonnet", "opus", "default"] {
                    ui.selectable_value(&mut self.model, m.to_string(), m);
                }
            });
            if running {
                let q = self.cands.iter().filter(|c| c.ai == AiState::Queued).count();
                ui.spinner();
                ui.label(format!("AI: {q} remaining"));
            }
            ui.separator();
            if ui.button("Tick recommended").on_hover_text("ticks every item in this stage whose final verdict is delete").clicked() {
                for c in &mut self.cands {
                    if c.stage == stage && c.tickable && c.recommended() {
                        c.selected = true;
                    }
                }
            }
            if ui.button("Clear ticks").clicked() {
                for c in &mut self.cands {
                    if c.stage == stage {
                        c.selected = false;
                    }
                }
            }
            ui.label("filter:");
            ui.add(egui::TextEdit::singleline(&mut self.filter).desired_width(160.0).hint_text("path / owner / category"));
        });
        ui.separator();

        let f = self.filter.to_lowercase();
        let visible: Vec<usize> = (0..self.cands.len())
            .filter(|&i| {
                let c = &self.cands[i];
                c.stage == stage
                    && (f.is_empty()
                        || c.category.to_lowercase().contains(&f)
                        || c.title.to_lowercase().contains(&f)
                        || c.owner.to_lowercase().contains(&f))
            })
            .collect();
        let admin = self.admin;
        let mut unticked: Vec<usize> = Vec::new();
        let mut forget: Vec<usize> = Vec::new();
        let cands = &mut self.cands;
        let date_col = if stage == 3 { "Last build" } else { "Modified" };
        let owner_col = if stage == 3 { "Project" } else { "Owner" };
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(26.0))
            .column(Column::initial(80.0))
            .column(Column::initial(64.0))
            .column(Column::initial(170.0).clip(true))
            .column(Column::initial(470.0).clip(true))
            .column(Column::initial(200.0).clip(true))
            .column(Column::initial(86.0))
            .column(Column::remainder().clip(true))
            .header(22.0, |mut h| {
                for t in ["", "Size", "Verdict", "Category", "Path", owner_col, date_col, "Reason"] {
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
                            r.on_disabled_hover_text("needs administrator: use \"Restart as administrator\"");
                        } else if !c.tickable {
                            r.on_disabled_hover_text("information only");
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
                                "your decision"
                            } else if c.rule.sure {
                                "rules"
                            } else if matches!(c.ai, AiState::Done { .. }) {
                                "rules + AI"
                            } else {
                                "rules (unsure)"
                            };
                            let mut t = RichText::new(v.as_str()).color(verdict_color(v)).strong();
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
                            .map(|t| format!("{}{}{}", t.path, if t.keep_root { "  (contents)" } else { "" }, t.filter.describe()))
                            .collect();
                        let more = c.targets.len().saturating_sub(25);
                        let r = ui.add(egui::Label::new(t).truncate().sense(Sense::click())).on_hover_text(format!(
                            "{}\n{}{}\n{} files • {}\n{}",
                            c.title,
                            targets.join("\n"),
                            if more > 0 { format!("\n… {more} more") } else { String::new() },
                            fmt_count(c.files as u64),
                            c.mode.label(),
                            c.match_info
                        ));
                        r.context_menu(|ui| {
                            if ui.button("Open in Explorer").clicked() {
                                let p = c.targets.first().map(|t| t.path.clone()).unwrap_or_else(|| c.key.clone());
                                let _ = std::process::Command::new("explorer").arg(&p).spawn();
                                ui.close_menu();
                            }
                            if c.user.is_some() && ui.button("Forget my decision").clicked() {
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
                            (None, AiState::Error(e)) => (RichText::new(format!("AI error: {e}")).color(RED), e.clone()),
                            _ => (RichText::new(&reason), format!("{reason}\n\nrule: {} — {}\nmatch: {}", c.rule.verdict.as_str(), c.rule.reason, c.match_info)),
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
            self.log(format!("remembered: keep {key}"));
        }
        for i in forget {
            let key = self.cands[i].key.clone();
            self.reference.lock().unwrap().forget(&key);
            self.cands[i].user = None;
            self.log(format!("forgot decision for {key}"));
        }
    }

    fn info_tab(&mut self, ui: &mut egui::Ui) {
        ui.label("Large items that are only shown, never deleted from here. Remove them with their own tool if you want.");
        ui.separator();
        let info = &self.info;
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
                for t in ["Size", "Kind", "Path", "Modified", "Note"] {
                    h.col(|ui| {
                        ui.strong(t);
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, info.len(), |mut row| {
                    let it = &info[row.index()];
                    row.col(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(fmt_size(it.size)));
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&it.category).color(BLUE));
                    });
                    row.col(|ui| {
                        let r = ui.add(egui::Label::new(&it.path).truncate().sense(Sense::click())).on_hover_text(&it.path);
                        r.context_menu(|ui| {
                            if ui.button("Show in Explorer").clicked() {
                                let _ = std::process::Command::new("explorer").arg(format!("/select,{}", it.path)).spawn();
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
    }

    fn tree_tab(&mut self, ui: &mut egui::Ui) {
        let Some(s) = &self.scan else {
            ui.centered_and_justified(|ui| ui.label("Scanning C: …"));
            return;
        };
        let t = &s.tree;
        let total = s.total.max(1) as f64;
        let rows = &self.rows;
        let expanded = &self.expanded;
        let mut toggle = None;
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
                for title in ["Name", "Size", "% of disk", "Files", "Modified"] {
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
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Selected (all stages): {} items, {}", sel.len(), fmt_size(total))).strong().size(16.0));
            if recycle > 0 {
                ui.label(format!("({} of it goes to the Recycle Bin)", fmt_size(recycle)));
            }
            ui.separator();
            let can = !sel.is_empty() && self.del_rx.is_none() && self.ai_rx.is_none() && self.plan_rx.is_none();
            if ui.add_enabled(can, egui::Button::new(RichText::new("Delete selected…").color(RED).strong())).clicked() {
                self.confirm = true;
            }
            if self.del_rx.is_some() {
                ui.spinner();
                ui.label(format!("deleting {}/{}…", self.del_done.len(), self.del_total));
            } else if !self.del_done.is_empty() {
                let freed: u64 = self.del_done.iter().map(|o| o.stats.freed).sum();
                let skipped: usize = self.del_done.iter().map(|o| o.stats.failures.len()).sum();
                ui.label(format!("last run: {} done, {} skipped (see Log tab). Rescan to refresh sizes.", fmt_size(freed), skipped));
            }
        });
    }

    fn confirm_window(&mut self, ctx: &egui::Context) {
        if !self.confirm {
            return;
        }
        let sel: Vec<usize> = (0..self.cands.len())
            .filter(|&i| self.cands[i].selected && self.cands[i].deleted.is_none() && self.cands[i].tickable)
            .collect();
        let total: u64 = sel.iter().map(|&i| self.cands[i].size).sum();
        let mut go = false;
        let mut cancel = false;
        egui::Window::new("Confirm deletion")
            .collapsible(false)
            .resizable(true)
            .default_size([1000.0, 560.0])
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new(format!("Delete these {} items ({})?", sel.len(), fmt_size(total))).strong().size(17.0));
                ui.label("Locked or in-use files are skipped and reported. A log is written to C:\\disk-sweeper\\logs.");
                ui.separator();
                egui::ScrollArea::vertical().max_height(400.0).auto_shrink([false, true]).show(ui, |ui| {
                    for (mode, head) in [
                        (DelMode::EmptyRecycleBin, "Empty the Recycle Bin (permanent)"),
                        (DelMode::Permanent, "Delete permanently (not recoverable)"),
                        (DelMode::Recycle, "Move to the Recycle Bin (recoverable until you empty it)"),
                    ] {
                        let group: Vec<usize> = sel.iter().copied().filter(|&i| self.cands[i].mode == mode).collect();
                        if group.is_empty() {
                            continue;
                        }
                        let sum: u64 = group.iter().map(|&i| self.cands[i].size).sum();
                        ui.label(RichText::new(format!("{head}: {} items, {}", group.len(), fmt_size(sum))).strong().color(if mode == DelMode::Recycle { BLUE } else { RED }));
                        egui::Grid::new(format!("confirm_{mode:?}")).striped(true).num_columns(5).show(ui, |ui| {
                            for &i in &group {
                                let c = &self.cands[i];
                                ui.label(fmt_size(c.size));
                                ui.label(format!("stage {}", c.stage));
                                ui.label(c.verdict().0.as_str());
                                ui.label(&c.category);
                                let extra = if c.targets.len() > 1 { format!("  (+{} more paths)", c.targets.len() - 1) } else { String::new() };
                                ui.label(format!("{}{extra}", c.title));
                                ui.end_row();
                            }
                        });
                        ui.add_space(6.0);
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button(RichText::new(format!("Delete {} items", sel.len())).color(RED).strong()).clicked() {
                        go = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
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
            self.del_total = items.len();
            self.del_done.clear();
            let (tx, rx) = channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let (_, log) = delete::run(&items, |_, o| {
                    let _ = tx.send(DelMsg::Item(o.clone()));
                    ctx.request_repaint();
                });
                let _ = tx.send(DelMsg::Done(log));
                ctx.request_repaint();
            });
            self.del_rx = Some(rx);
            self.log(format!("deleting {} confirmed items ({})", sel.len(), fmt_size(total)));
        }
    }

    fn env_tab(&mut self, ui: &mut egui::Ui) {
        let Some(e) = &self.env else {
            ui.label("detecting…");
            return;
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("Dev tools");
            egui::Grid::new("tools").striped(true).show(ui, |ui| {
                for t in &e.devtools {
                    ui.label(t.name);
                    ui.label(&t.path);
                    ui.end_row();
                }
            });
            if let Some(tc) = &e.rust_default_toolchain {
                ui.label(format!("rustup default toolchain: {tc}"));
            }
            ui.separator();
            ui.label(format!(
                "{} installed programs (registry), {} Appx packages, {}, {} running processes, {} Start-menu entries",
                e.programs.len(),
                e.appx.len(),
                self.winget_status,
                e.processes.len(),
                e.startmenu.len()
            ));
            ui.label(format!("reference list: {}", self.reference.lock().unwrap().file_path().display()));
            ui.separator();
            ui.heading("Installed programs");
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
            if !self.del_done.is_empty() {
                ui.separator();
                ui.heading("Last deletion");
                if let Some(p) = &self.last_log {
                    ui.label(format!("log file: {}", p.display()));
                }
                for o in &self.del_done {
                    ui.label(format!(
                        "{}  [{}]  {}  {}",
                        o.path,
                        o.mode.label(),
                        fmt_size(o.stats.freed),
                        match (&o.refused, o.complete) {
                            (Some(r), _) => format!("REFUSED: {r}"),
                            (None, true) => "ok".into(),
                            (None, false) => format!("{} skipped", o.stats.failures.len()),
                        }
                    ));
                    for (p, e) in o.stats.failures.iter().take(50) {
                        ui.label(RichText::new(format!("    skipped {p}: {e}")).color(ORANGE));
                    }
                    if o.stats.failures.len() > 50 {
                        ui.label(format!("    … {} more in the log file", o.stats.failures.len() - 50));
                    }
                }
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
            Tab::Log => self.log_tab(ui),
        });
        self.confirm_window(ctx);
        self.official_confirm_window(ctx);
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}
