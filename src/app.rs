use crate::ai::{self, AiMsg, AiState, Verdict};
use crate::candidates::{self, Candidate};
use crate::delete::{self, DelItem, DelOutcome};
use crate::env::{self, EnvInfo};
use crate::scan::{self, Mode, ScanResult};
use crate::tree::ROOT;
use crate::util::{fmt_count, fmt_date, fmt_size};
use eframe::egui::{self, Align, Align2, Color32, Layout, ProgressBar, RichText, Sense};
use egui_extras::{Column, TableBuilder};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Tree,
    Candidates,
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

pub struct App {
    ctx: egui::Context,
    tab: Tab,
    admin: bool,
    force_walk: bool,

    scan_rx: Option<Receiver<ScanResult>>,
    scan_started: Option<Instant>,
    scan: Option<ScanResult>,

    env_rx: Option<Receiver<EnvInfo>>,
    winget_rx: Option<Receiver<Option<Vec<String>>>>,
    winget_early: Option<Option<Vec<String>>>,
    winget_status: String,
    env: Option<EnvInfo>,

    expanded: HashSet<u32>,
    rows: Vec<(u32, u16)>,
    rows_dirty: bool,

    cands: Vec<Candidate>,
    cands_dirty: bool,
    cat_filter: String,

    ai_rx: Option<Receiver<AiMsg>>,
    ai_threshold_mb: u32,
    model: String,

    confirm: bool,
    del_rx: Option<Receiver<DelMsg>>,
    del_total: usize,
    del_done: Vec<DelOutcome>,
    last_log: Option<PathBuf>,

    log: Vec<String>,
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for path in [r"C:\Windows\Fonts\malgun.ttf", r"C:\Windows\Fonts\gulim.ttc"] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert("kr".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(fam).or_default().push("kr".into());
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        let mut app = App {
            ctx: cc.egui_ctx.clone(),
            tab: Tab::Tree,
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
            expanded: HashSet::from([ROOT]),
            rows: Vec::new(),
            rows_dirty: true,
            cands: Vec::new(),
            cands_dirty: false,
            cat_filter: String::new(),
            ai_rx: None,
            ai_threshold_mb: 100,
            model: "haiku".into(),
            confirm: false,
            del_rx: None,
            del_total: 0,
            del_done: Vec::new(),
            last_log: None,
            log: Vec::new(),
        };
        let ctx = cc.egui_ctx.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(env::detect());
            ctx.request_repaint();
        });
        app.env_rx = Some(rx);
        // `--tab candidates|env|log` opens that tab first (handy for shortcuts and screenshots).
        let args: Vec<String> = std::env::args().collect();
        if let Some(t) = args.iter().position(|a| a == "--tab").and_then(|i| args.get(i + 1)) {
            app.tab = match t.as_str() {
                "candidates" => Tab::Candidates,
                "env" => Tab::Environment,
                "log" => Tab::Log,
                _ => Tab::Tree,
            };
        }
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
        self.scan_rx.is_some() || self.ai_rx.is_some() || self.del_rx.is_some() || self.env_rx.is_some() || self.winget_rx.is_some()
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
                self.scan = Some(r);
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
                self.cands_dirty = true;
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
                self.cands_dirty = true;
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
                        self.cands_dirty = true;
                    }
                    None => self.winget_early = Some(w),
                }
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
                self.log(format!("AI judgment finished ({errs} errors)"));
            }
        }
        if let Some(rx) = &self.del_rx {
            let mut done = None;
            while let Ok(m) = rx.try_recv() {
                match m {
                    DelMsg::Item(o) => {
                        if let Some(c) = self.cands.get_mut(o.cand) {
                            c.selected = false;
                            c.deleted = Some(match (&o.refused, o.complete) {
                                (Some(r), _) => format!("refused: {r}"),
                                (None, true) => format!("deleted, freed {}", fmt_size(o.stats.freed)),
                                (None, false) => format!("partly deleted, freed {}, {} skipped", fmt_size(o.stats.freed), o.stats.failures.len()),
                            });
                        }
                        self.del_done.push(o);
                    }
                    DelMsg::Done(p) => done = Some(p),
                }
            }
            if let Some(p) = done {
                self.del_rx = None;
                let freed: u64 = self.del_done.iter().map(|o| o.stats.freed).sum();
                let skipped: usize = self.del_done.iter().map(|o| o.stats.failures.len()).sum();
                self.log(format!("deletion finished: freed {}, {} items skipped; log: {}", fmt_size(freed), skipped, p.display()));
                self.last_log = Some(p);
            }
        }
        if self.cands_dirty && self.scan.is_some() && self.env.is_some() && self.ai_rx.is_none() && self.del_rx.is_none() {
            self.cands_dirty = false;
            self.recompute_candidates();
        }
    }

    fn recompute_candidates(&mut self) {
        let (Some(s), Some(e)) = (&self.scan, &self.env) else { return };
        let old: HashMap<String, (bool, AiState)> =
            self.cands.drain(..).map(|c| (c.path.clone(), (c.selected, c.ai))).collect();
        let mut list = candidates::find(&s.tree, e);
        let cache = ai::load_cache();
        for c in &mut list {
            if let Some((sel, ai)) = old.get(&c.path) {
                c.selected = *sel && c.tickable;
                c.ai = ai.clone();
            }
            if c.ai == AiState::None {
                c.ai = ai::cached_state(&cache, &ai::Job::from_candidate(0, c));
            }
        }
        let total: u64 = list.iter().map(|c| c.size).sum();
        self.log(format!("{} candidates, {} total", list.len(), fmt_size(total)));
        self.cands = list;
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
                ui.label(RichText::new("Administrator: MFT mode available").color(GREEN));
            } else {
                ui.label(RichText::new("Not elevated: parallel walk mode").color(ORANGE));
                if ui.button("Restart as administrator (MFT)").clicked() && crate::util::relaunch_as_admin() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            if scanning {
                ui.separator();
                ui.spinner();
                let secs = self.scan_started.map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0);
                ui.label(format!("scanning… {secs:.1} s"));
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
                ui.label(RichText::new(format!(
                    "Scanned in {:.2} s ({})",
                    s.elapsed.as_secs_f64(),
                    if s.mode == Mode::Mft { "MFT" } else { "parallel walk" }
                ))
                .strong());
                ui.label(format!(
                    "• listed {} in {} files • not listed (system/protected/unreadable): {} • unreadable folders: {} • Recycle Bin: {}",
                    fmt_size(listed),
                    fmt_count(s.tree.file_count()),
                    fmt_size(used.saturating_sub(listed)),
                    s.errors,
                    fmt_size(s.recycle)
                ));
                if let Some(n) = &s.note {
                    ui.label(RichText::new(n).weak());
                }
            });
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Tree, "Folder tree");
            let n = self.cands.iter().filter(|c| c.deleted.is_none()).count();
            ui.selectable_value(&mut self.tab, Tab::Candidates, format!("Candidates ({n})"));
            ui.selectable_value(&mut self.tab, Tab::Environment, "Environment");
            ui.selectable_value(&mut self.tab, Tab::Log, "Log");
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

    fn candidates_tab(&mut self, ui: &mut egui::Ui) {
        if self.scan.is_none() || self.env.is_none() {
            ui.centered_and_justified(|ui| ui.label("Waiting for scan and environment detection…"));
            return;
        }
        let threshold = self.ai_threshold_mb as u64 * 1024 * 1024;
        ui.horizontal_wrapped(|ui| {
            ui.label("AI threshold:");
            ui.add(egui::Slider::new(&mut self.ai_threshold_mb, 10..=5000).logarithmic(true).suffix(" MB"));
            egui::ComboBox::from_label("model")
                .selected_text(&self.model)
                .show_ui(ui, |ui| {
                    for m in ["haiku", "sonnet", "opus", "default"] {
                        ui.selectable_value(&mut self.model, m.to_string(), m);
                    }
                });
            let pending: Vec<usize> = self
                .cands
                .iter()
                .enumerate()
                .filter(|(_, c)| c.deleted.is_none() && c.size >= threshold && !matches!(c.ai, AiState::Done { .. }))
                .map(|(i, _)| i)
                .collect();
            let running = self.ai_rx.is_some();
            if ui
                .add_enabled(!running && !pending.is_empty(), egui::Button::new(format!("Run AI judgment ({} items)", pending.len())))
                .on_hover_text("Calls the local `claude -p` CLI with path, size, date and match info only (no file contents). Results are cached.")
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
                self.log(format!("AI judgment started for {} items", pending.len()));
            }
            if running {
                let q = self.cands.iter().filter(|c| c.ai == AiState::Queued).count();
                ui.spinner();
                ui.label(format!("AI: {q} remaining"));
            }
            ui.separator();
            if ui.button("Tick all AI \"delete\"").clicked() {
                for c in &mut self.cands {
                    if c.tickable && !c.flag_only && c.deleted.is_none() && c.ai.verdict() == Some(Verdict::Delete) {
                        c.selected = true;
                    }
                }
            }
            if ui.button("Clear ticks").clicked() {
                for c in &mut self.cands {
                    c.selected = false;
                }
            }
            ui.label("filter:");
            ui.add(egui::TextEdit::singleline(&mut self.cat_filter).desired_width(140.0).hint_text("category / path"));
        });
        ui.separator();

        let filter = self.cat_filter.to_lowercase();
        let visible: Vec<usize> = (0..self.cands.len())
            .filter(|&i| {
                let c = &self.cands[i];
                filter.is_empty() || c.category.to_lowercase().contains(&filter) || c.path.to_lowercase().contains(&filter)
            })
            .collect();
        let cands = &mut self.cands;
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(26.0))
            .column(Column::initial(80.0))
            .column(Column::initial(190.0).clip(true))
            .column(Column::initial(520.0).clip(true))
            .column(Column::initial(90.0))
            .column(Column::initial(64.0))
            .column(Column::remainder().clip(true))
            .header(22.0, |mut h| {
                for title in ["", "Size", "Category", "Path", "Modified", "AI", "Reason / match"] {
                    h.col(|ui| {
                        ui.strong(title);
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, visible.len(), |mut row| {
                    let c = &mut cands[visible[row.index()]];
                    let enabled = c.tickable && c.deleted.is_none();
                    row.col(|ui| {
                        let r = ui.add_enabled(enabled, egui::Checkbox::without_text(&mut c.selected));
                        if !c.tickable {
                            r.on_disabled_hover_text("flag only: not deletable from here");
                        }
                    });
                    row.col(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(fmt_size(c.size)));
                    });
                    row.col(|ui| {
                        let t = RichText::new(&c.category);
                        ui.label(if c.flag_only { t.color(ORANGE) } else { t });
                    });
                    row.col(|ui| {
                        let mut t = RichText::new(&c.path);
                        if c.deleted.is_some() {
                            t = t.strikethrough().weak();
                        }
                        ui.add(egui::Label::new(t).truncate()).on_hover_text(format!(
                            "{}\n{} files{}\nmatch: {}",
                            c.path,
                            fmt_count(c.files as u64),
                            if c.keep_root { "\ncontents only (folder itself is kept)" } else { "" },
                            c.match_info
                        ));
                    });
                    row.col(|ui| {
                        ui.label(fmt_date(c.mtime));
                    });
                    row.col(|ui| match &c.ai {
                        AiState::Done { verdict, cached, .. } => {
                            let col = match verdict {
                                Verdict::Delete => RED,
                                Verdict::Hold => ORANGE,
                                Verdict::Keep => GREEN,
                            };
                            ui.label(RichText::new(verdict.as_str()).color(col).strong())
                                .on_hover_text(if *cached { "cached verdict" } else { "fresh verdict" });
                        }
                        AiState::Queued => {
                            ui.spinner();
                        }
                        AiState::Error(_) => {
                            ui.label(RichText::new("error").color(RED));
                        }
                        AiState::None => {
                            ui.label(RichText::new("—").weak());
                        }
                    });
                    row.col(|ui| {
                        let (text, hover) = match (&c.deleted, &c.ai) {
                            (Some(d), _) => (RichText::new(d).color(GREEN), d.clone()),
                            (None, AiState::Done { reason, .. }) => (RichText::new(reason), format!("{reason}\nmatch: {}", c.match_info)),
                            (None, AiState::Error(e)) => (RichText::new(e).color(RED), e.clone()),
                            _ => (RichText::new(&c.match_info).weak(), c.match_info.clone()),
                        };
                        ui.add(egui::Label::new(text).truncate()).on_hover_text(hover);
                    });
                });
            });
    }

    fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        let sel: Vec<&Candidate> = self.cands.iter().filter(|c| c.selected && c.deleted.is_none()).collect();
        let total: u64 = sel.iter().map(|c| c.size).sum();
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Selected: {} items, {}", sel.len(), fmt_size(total))).strong().size(16.0));
            ui.separator();
            let can = !sel.is_empty() && self.del_rx.is_none() && self.ai_rx.is_none();
            if ui
                .add_enabled(can, egui::Button::new(RichText::new("Delete selected…").color(RED).strong()))
                .clicked()
            {
                self.confirm = true;
            }
            if let Some(_rx) = &self.del_rx {
                ui.spinner();
                ui.label(format!("deleting {}/{}…", self.del_done.len(), self.del_total));
            } else if !self.del_done.is_empty() {
                let freed: u64 = self.del_done.iter().map(|o| o.stats.freed).sum();
                let skipped: usize = self.del_done.iter().map(|o| o.stats.failures.len()).sum();
                ui.label(format!("last deletion: freed {}, {} skipped (see Log tab). Rescan to refresh sizes.", fmt_size(freed), skipped));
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
            .default_size([960.0, 520.0])
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new(format!("Permanently delete these {} items ({})?", sel.len(), fmt_size(total))).strong().size(17.0));
                ui.label("They are deleted permanently (NOT moved to the Recycle Bin). Locked or in-use files are skipped and reported. A log is written to C:\\disk-sweeper\\logs.");
                ui.separator();
                egui::ScrollArea::vertical().max_height(380.0).auto_shrink([false, true]).show(ui, |ui| {
                    egui::Grid::new("confirm_grid").striped(true).num_columns(4).show(ui, |ui| {
                        ui.strong("Size");
                        ui.strong("AI");
                        ui.strong("Category");
                        ui.strong("Path");
                        ui.end_row();
                        for &i in &sel {
                            let c = &self.cands[i];
                            ui.label(fmt_size(c.size));
                            ui.label(c.ai.verdict().map(|v| v.as_str()).unwrap_or("—"));
                            ui.label(&c.category);
                            ui.label(if c.keep_root { format!("{}  (contents only)", c.path) } else { c.path.clone() });
                            ui.end_row();
                        }
                    });
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button(RichText::new(format!("Delete {} items permanently", sel.len())).color(RED).strong()).clicked() {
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
                        path: c.path.clone(),
                        size: c.size,
                        verdict: c.ai.verdict().map(|v| v.as_str()).unwrap_or("none").to_string(),
                        keep_root: c.keep_root,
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
                        "{}  freed {}  {}",
                        o.path,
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
        if self.tab == Tab::Candidates {
            egui::TopBottomPanel::bottom("bottom").show(ctx, |ui| self.bottom_bar(ui));
        }
        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Tree => self.tree_tab(ui),
            Tab::Candidates => self.candidates_tab(ui),
            Tab::Environment => self.env_tab(ui),
            Tab::Log => self.log_tab(ui),
        });
        self.confirm_window(ctx);
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}
