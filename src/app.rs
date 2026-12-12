use crate::ai::{self, AiMsg, AiState, Verdict};
use crate::delete::{self, Ctl, DelItem, DelOutcome};
use crate::env::{self, EnvInfo};
use crate::reference::Reference;
use crate::scan::{self, ScanResult};
use crate::settings::{self, ExcludeList, Settings, Sort, SortKey, LANGS};
use crate::stages::{self, stage_desc, stage_title, Candidate, InfoItem, Kind, Mode as DelMode, Plan, TierB};
use egui_phosphor::regular as icon;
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

/// The logo (assets/icon.png, made from assets/disk-sweeper2.png by tools/make_icon.py).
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

const YELLOW: Color32 = Color32::from_rgb(225, 185, 50);
const GREY: Color32 = Color32::from_rgb(150, 150, 150);

/// Delete green, hold yellow, keep blue (info items are grey).
fn verdict_color(v: Verdict) -> Color32 {
    match v {
        Verdict::Delete => GREEN,
        Verdict::Hold => YELLOW,
        Verdict::Keep => BLUE,
    }
}

fn kind_icon(k: Kind) -> &'static str {
    match k {
        Kind::Cache => icon::DATABASE,
        Kind::Browser => icon::BROWSER,
        Kind::Build => icon::HAMMER,
        Kind::Leftover => icon::GHOST,
        Kind::Toolchain => icon::WRENCH,
        Kind::Temp => icon::CLOCK_COUNTER_CLOCKWISE,
        Kind::Logs => icon::FILE_TEXT,
        Kind::RecycleBin => icon::TRASH,
        Kind::Windows => icon::WINDOWS_LOGO,
        Kind::BigFile => icon::HARD_DRIVES,
    }
}

fn stage_icon(s: u8) -> &'static str {
    [icon::BROOM, icon::APP_WINDOW, icon::TOOLBOX, icon::CODE][s.min(3) as usize]
}

/// Small coloured pill (verdict, DRY RUN).
fn badge(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.15))
        .stroke(egui::Stroke::new(1.0_f32, color))
        .corner_radius(9.0)
        .inner_margin(egui::Margin::symmetric(8, 1))
        .show(ui, |ui| ui.label(RichText::new(text).color(color).strong().size(12.5)));
}

/// Width of the verdict pill and of the size column, so they line up in every card.
const BADGE_W: f32 = 64.0;
const SIZE_W: f32 = 86.0;
const ICON_W: f32 = 30.0;
/// Checkbox column, the same on every card (Info cards leave it empty).
const CHECK_W: f32 = 22.0;

/// Verdict pill with a fixed width, text centred.
fn verdict_pill(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(BADGE_W, 20.0), Sense::hover());
    let p = ui.painter();
    // darker (light mode) / lighter (dark mode) text so it reads on the tinted fill
    let ink = if ui.visuals().dark_mode {
        color.lerp_to_gamma(Color32::WHITE, 0.35)
    } else {
        color.lerp_to_gamma(Color32::BLACK, 0.45)
    };
    p.rect(rect, 10.0, color.gamma_multiply(0.22), egui::Stroke::new(1.0_f32, color), egui::StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, text, egui::FontId::proportional(13.0), ink);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
    resp
}

/// "" follows Windows; "light" / "dark" force one.
fn apply_theme(ctx: &egui::Context, theme: &str) {
    ctx.set_theme(match theme {
        "dark" => egui::ThemePreference::Dark,
        "light" => egui::ThemePreference::Light,
        _ => egui::ThemePreference::System,
    });
}

/// "1 item" / "3 items" (en), "3개" (ko).
fn count_items(n: usize) -> String {
    settings::count(n as u64, settings::Noun::Item)
}

/// Item-kind icon centred in a fixed-width box.
fn icon_box(ui: &mut egui::Ui, ic: &str, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ICON_W, ICON_W), Sense::hover());
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, ic, egui::FontId::proportional(22.0), color);
}

/// Card first line: name (fills the space, truncated), verdict pill, size (right-aligned column).
fn card_line1(
    ui: &mut egui::Ui,
    name: RichText,
    size: u64,
    pill: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    ui.horizontal(|ui| {
        let name_w = (ui.available_width() - BADGE_W - SIZE_W - 2.0 * ui.spacing().item_spacing.x).max(80.0);
        let r = ui
            .allocate_ui_with_layout(egui::vec2(name_w, 22.0), Layout::left_to_right(Align::Center), |ui| {
                let r = ui.add(egui::Label::new(name).truncate().selectable(false).sense(Sense::click()));
                ui.allocate_space(egui::vec2(ui.available_width(), 0.0)); // keep the column width
                r
            })
            .inner;
        ui.allocate_ui_with_layout(egui::vec2(BADGE_W, 22.0), Layout::left_to_right(Align::Center), |ui| {
            pill(ui);
            ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
        });
        ui.allocate_ui_with_layout(egui::vec2(SIZE_W, 22.0), Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(fmt_size(size)).size(15.5).strong());
            ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
        });
        r
    })
    .inner
}

/// One sidebar entry: icon, title and an optional second line. Returns true when clicked.
fn nav_item(ui: &mut egui::Ui, selected: bool, ic: &str, title: &str, sub: Option<&str>) -> bool {
    let h = if sub.is_some() { 46.0 } else { 32.0 };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, title));
    let v = ui.visuals();
    let bg = if selected {
        v.selection.bg_fill
    } else if resp.hovered() {
        v.widgets.hovered.weak_bg_fill
    } else {
        Color32::TRANSPARENT
    };
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 6.0, bg);
    let fg = if selected { v.selection.stroke.color } else { v.text_color() };
    p.text(rect.left_center() + egui::vec2(10.0 + ICON_W / 2.0, 0.0), Align2::CENTER_CENTER, ic, egui::FontId::proportional(20.0), fg);
    let x = rect.left() + 10.0 + ICON_W + 8.0;
    match sub {
        Some(sub) => {
            p.text(egui::pos2(x, rect.top() + 15.0), Align2::LEFT_CENTER, title, egui::FontId::proportional(14.5), fg);
            let sc = if selected { fg } else { v.weak_text_color() };
            p.text(egui::pos2(x, rect.bottom() - 13.0), Align2::LEFT_CENTER, sub, egui::FontId::proportional(12.0), sc);
        }
        None => {
            p.text(egui::pos2(x, rect.center().y), Align2::LEFT_CENTER, title, egui::FontId::proportional(14.5), fg);
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Card text: a short name for the first line and the path for the second.
fn card_text(c: &Candidate) -> (String, String) {
    let leaf = |p: &str| p.trim_end_matches('\\').rsplit('\\').next().unwrap_or(p).to_string();
    if c.stage == 3 {
        return (format!("{} · {}", leaf(&c.owner), c.category), c.key.clone());
    }
    // Stage 0 categories already name the thing ("Windows logs", "Microsoft Edge cache").
    if c.stage == 0 {
        return (c.category.clone(), c.title.clone());
    }
    if let Some((who, path)) = c.title.split_once(": ") {
        if !who.contains('\\') {
            return (format!("{who} · {}", c.category), path.to_string());
        }
    }
    // `…\.gradle\{cache parts}`: name the tool, not the placeholder.
    let mut name = leaf(&c.title);
    if name.starts_with('{') || name.starts_with('*') {
        name = if c.owner.is_empty() { leaf(c.title.rsplit_once('\\').map(|(p, _)| p).unwrap_or(&c.title)) } else { c.owner.clone() };
    }
    (format!("{name} · {}", c.category), c.title.clone())
}

/// Second card line: path (dim) then the reason.
fn card_line2(ui: &egui::Ui, path: &str, reason: &str, reason_color: Option<Color32>) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let font = egui::FontId::proportional(12.5);
    job.append(path, 0.0, egui::TextFormat { font_id: font.clone(), color: ui.visuals().weak_text_color(), ..Default::default() });
    job.append(
        &format!("    {reason}"),
        0.0,
        egui::TextFormat { font_id: font, color: reason_color.unwrap_or(ui.visuals().text_color()), ..Default::default() },
    );
    job
}

const CARD_H: f32 = 54.0;

/// Verdict order for sorting: delete, hold, keep (info items come after).
fn verdict_rank(v: Verdict) -> u8 {
    match v {
        Verdict::Delete => 0,
        Verdict::Hold => 1,
        Verdict::Keep => 2,
    }
}

/// Sort a list in place. Ties keep their order, then go largest first.
fn sort_list<T>(items: &mut [T], sort: Sort, key: impl Fn(&T) -> (String, u64, u8, String, u32)) {
    use std::cmp::Ordering;
    items.sort_by(|a, b| {
        let (na, sa, va, ka, da) = key(a);
        let (nb, sb, vb, kb, db) = key(b);
        let o = match sort.key {
            SortKey::Name => na.to_lowercase().cmp(&nb.to_lowercase()),
            SortKey::Size => sa.cmp(&sb),
            SortKey::Verdict => va.cmp(&vb),
            SortKey::Kind => ka.to_lowercase().cmp(&kb.to_lowercase()),
            SortKey::Date => da.cmp(&db),
        };
        let o = if sort.desc { o.reverse() } else { o };
        if o == Ordering::Equal {
            sb.cmp(&sa)
        } else {
            o
        }
    });
}

/// Paint the card background and return the inner rect (left accent bar in `accent`).
fn card_frame(ui: &mut egui::Ui, accent: Color32, ticked: bool) -> (egui::Rect, egui::Response) {
    let (full, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), CARD_H), Sense::click());
    let rect = full.shrink2(egui::vec2(0.0, 2.0)); // small gap between cards
    let v = ui.visuals();
    let fill = if resp.hovered() {
        v.widgets.hovered.weak_bg_fill
    } else if ticked {
        v.selection.bg_fill.gamma_multiply(0.25)
    } else {
        v.faint_bg_color
    };
    ui.painter().rect_filled(rect, 6.0, fill);
    let bar = egui::Rect::from_min_size(rect.min, egui::vec2(4.0, rect.height()));
    ui.painter().rect_filled(bar, egui::CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 }, accent);
    let mut inner = rect.shrink2(egui::vec2(10.0, 5.0));
    inner.max.x -= 12.0; // keep the size column clear of the floating scrollbar
    (inner, resp)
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
    /// Maximize on the first frame: a window created maximized keeps its start size at
    /// 125% display scaling, so the bottom bar ends up behind the taskbar.
    maximized: bool,
    /// Dark mode last applied to the Windows title bar.
    title_dark: Option<bool>,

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
    /// Keys of the candidates sent to the AI; an AI result id indexes this list.
    ai_keys: Vec<String>,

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
    // Phosphor icons (bundled with egui-phosphor; not a system font).
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
}

/// The candidate with this key (keys, not list positions, link results to candidates).
fn find_cand<'a>(cands: &'a mut [Candidate], key: &str) -> Option<&'a mut Candidate> {
    cands.iter_mut().find(|c| c.key == key)
}

/// An AI answer goes to the candidate whose key was sent as job `id` (if it is still listed).
fn apply_ai_result(cands: &mut [Candidate], keys: &[String], id: usize, state: AiState) {
    if let Some(c) = keys.get(id).and_then(|k| find_cand(cands, k)) {
        c.ai = state;
    }
}

/// Show one delete result on its card. Returns (key, owner) to remember as J's "delete".
fn apply_outcome(cands: &mut [Candidate], o: &delete::DelOutcome) -> Option<(String, String)> {
    let c = find_cand(cands, &o.key)?;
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
    (o.refused.is_none() && o.stats.freed > 0 && c.mode != DelMode::EmptyRecycleBin).then(|| (c.key.clone(), c.owner.clone()))
}

fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / 1024f64.powi(3))
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        let settings = Settings::load();
        let args: Vec<String> = std::env::args().collect();
        let arg = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
        // `--lang ko|en` for this run only (not saved); otherwise Settings / Windows language.
        match arg("--lang").as_deref() {
            Some(l @ ("ko" | "en")) => settings::apply_lang(l),
            _ => settings::apply_lang(settings.effective_lang()),
        }
        // Theme: Settings (Windows / light / dark); `--theme dark|light` overrides it for this run.
        let theme = match arg("--theme").as_deref() {
            Some(t @ ("dark" | "light")) => t.to_string(),
            _ => settings.theme.clone(),
        };
        apply_theme(&cc.egui_ctx, &theme);
        let admin = crate::util::is_admin();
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
            maximized: false,
            title_dark: None,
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
            ai_keys: Vec::new(),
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

    /// A delete may start only when nothing else is changing the candidate list.
    fn can_start_delete(&self) -> bool {
        self.del_rx.is_none() && self.ai_rx.is_none() && self.plan_rx.is_none() && self.scan_rx.is_none()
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
        // A new plan replaces the list: never while a delete runs or the confirm window is open.
        if let (Some(rx), false) = (&self.plan_rx, self.del_rx.is_some() || self.confirm) {
            if let Ok(p) = rx.try_recv() {
                self.plan_rx = None;
                self.apply_plan(p);
            }
        }
        if let Some(rx) = &self.ai_rx {
            let mut finished = false;
            while let Ok(m) = rx.try_recv() {
                match m {
                    AiMsg::Result { id, state } => apply_ai_result(&mut self.cands, &self.ai_keys, id, state),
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
                        if let Some((k, owner)) = apply_outcome(&mut self.cands, &o) {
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
        if self.plan_dirty && self.plan_rx.is_none() && self.ai_rx.is_none() && self.del_rx.is_none() && !self.confirm {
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
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if let Some(logo) = &self.logo {
                ui.add(egui::Image::new((logo.id(), egui::vec2(30.0, 30.0))));
            }
            ui.label(RichText::new(crate::APP_NAME).size(20.0).strong());
            if delete::dry_run() {
                badge(ui, &tr!("top.dry_run"), RED);
            }
            ui.separator();
            let scanning = self.scan_rx.is_some();
            if ui.add_enabled(!scanning && self.del_rx.is_none(), egui::Button::new(format!("{}  {}", icon::ARROWS_CLOCKWISE, tr!("top.scan")))).clicked() {
                self.start_scan(ctx);
            }
            ui.checkbox(&mut self.force_walk, tr!("top.force_walk"));
            ui.separator();
            if self.admin {
                ui.label(RichText::new(format!("{} {}", icon::SHIELD_CHECK, tr!("top.admin_yes"))).color(GREEN));
            } else {
                ui.label(RichText::new(format!("{} {}", icon::SHIELD_WARNING, tr!("top.admin_no"))).color(ORANGE))
                    .on_hover_text(tr!("top.admin_no_hover"));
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
        ui.add_space(2.0);
        // Always visible: how full C: is and how much can be reclaimed.
        ui.horizontal(|ui| {
            let (total, free, used_pct) = disk_now();
            let color = if used_pct >= 90.0 {
                RED
            } else if used_pct >= 80.0 {
                YELLOW
            } else {
                GREEN
            };
            let rec: u64 = (0..4).map(|s| self.stage_sums(s).0).sum();
            let rec_text = RichText::new(format!("{}  {}", icon::SPARKLE, tr!("top.reclaimable", size = gb(rec)))).size(17.0).strong().color(GREEN);
            let w = (ui.available_width() - 330.0).max(240.0);
            let text = tr!(
                "top.disk",
                used = fmt_size(total.saturating_sub(free)),
                total = fmt_size(total),
                pct = format!("{used_pct:.0}"),
                free = fmt_size(free)
            );
            ui.label(RichText::new(icon::HARD_DRIVE).size(22.0));
            ui.add(
                ProgressBar::new((used_pct / 100.0) as f32)
                    .desired_width(w)
                    .desired_height(24.0)
                    .fill(color)
                    .text(RichText::new(text).strong().color(if used_pct >= 40.0 { Color32::WHITE } else { ui.visuals().strong_text_color() })),
            );
            ui.add_space(8.0);
            ui.label(rec_text).on_hover_text(tr!("top.reclaimable_hover"));
        });
        if let Some(s) = &self.scan {
            let used = s.used();
            let listed = s.tree.node(ROOT).size;
            ui.horizontal_wrapped(|ui| {
                let mode = if s.mode == scan::Mode::Mft { tr!("top.mode_mft") } else { tr!("top.mode_walk") };
                ui.label(RichText::new(tr!("top.scanned", secs = format!("{:.2}", s.elapsed.as_secs_f64()), mode = mode)).size(12.5).strong());
                ui.label(
                    RichText::new(tr!(
                        "top.listed",
                        listed = fmt_size(listed),
                        files = fmt_count(s.tree.file_count()),
                        unlisted = fmt_size(used.saturating_sub(listed)),
                        errors = s.errors
                    ))
                    .size(12.5)
                    .weak(),
                );
                if let Some(n) = &s.note {
                    ui.label(RichText::new(n).size(12.5).weak());
                }
            });
        }
        ui.add_space(2.0);
    }

    /// Left navigation: stages first, then the tools.
    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        let stage_sub: Vec<String> = (0..4u8)
            .map(|s| {
                let (rec, _, n, _) = self.stage_sums(s);
                tr!("nav.stage_sub", size = gb(rec), items = count_items(n))
            })
            .collect();
        let info_size: u64 = self.info.iter().map(|i| i.size).sum();
        let info_sub = tr!("nav.info_sub", items = count_items(self.info.len()), size = gb(info_size));
        let mut go = None;
        if nav_item(ui, self.tab == Tab::Start, icon::HOUSE, &tr!("tab.start"), None) {
            go = Some(Tab::Start);
        }
        ui.add_space(4.0);
        for s in 0..4u8 {
            if nav_item(ui, self.tab == Tab::Stage(s), stage_icon(s), &stage_title(s), Some(&stage_sub[s as usize])) {
                go = Some(Tab::Stage(s));
            }
        }
        if nav_item(ui, self.tab == Tab::Info, icon::INFO, &tr!("nav.info"), Some(&info_sub)) {
            go = Some(Tab::Info);
        }
        ui.add_space(10.0);
        ui.separator();
        ui.label(RichText::new(tr!("nav.tools")).small().weak());
        for (tab, ic, title) in [
            (Tab::Tree, icon::TREE_STRUCTURE, tr!("tab.tree")),
            (Tab::Environment, icon::DESKTOP, tr!("tab.env")),
            (Tab::Settings, icon::GEAR, tr!("tab.settings")),
            (Tab::Log, icon::SCROLL, tr!("tab.log")),
        ] {
            if nav_item(ui, self.tab == tab, ic, &title, None) {
                go = Some(tab);
            }
        }
        if let Some(t) = go {
            self.tab = t;
        }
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
                    ui.label(RichText::new(gb(rec)).color(GREEN).strong().size(16.0));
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
                ui.label(RichText::new(gb(tr_)).color(GREEN).strong().size(16.0));
                ui.label(gb(ta));
                ui.end_row();
            });
            if self.hidden > 0 {
                ui.label(RichText::new(tr!("start.hidden", items = count_items(self.hidden))).weak());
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
            ui.label(tr!("start.info", items = count_items(self.info.len()), size = gb(info_total)));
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
        egui::CollapsingHeader::new(RichText::new(tr!("official.heading")).strong()).default_open(false).show(ui, |ui| {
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
                    ui.add(egui::Label::new(why.clone()).truncate()).on_hover_text(format!("{why}\n[{}]", o.command_line()));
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
                // Results are matched back by key, so hiding a card or a new plan cannot misplace them.
                self.ai_keys.clear();
                let mut jobs: Vec<ai::Job> = Vec::new();
                for &i in &pending {
                    let c = &mut self.cands[i];
                    if !matches!(c.ai, AiState::Done { .. }) {
                        c.ai = AiState::Queued;
                    }
                    jobs.push(ai::Job::from_candidate(self.ai_keys.len(), c));
                    self.ai_keys.push(c.key.clone());
                }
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
                    if c.stage == stage && c.bulk_tick() {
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
        let mut visible: Vec<usize> = (0..self.cands.len())
            .filter(|&i| {
                let c = &self.cands[i];
                c.stage == stage
                    && (f.is_empty() || c.category.to_lowercase().contains(&f) || c.title.to_lowercase().contains(&f) || c.owner.to_lowercase().contains(&f))
            })
            .collect();
        let sort = self.sort_bar(ui, &format!("stage{stage}"), &[SortKey::Name, SortKey::Size, SortKey::Verdict, SortKey::Kind, SortKey::Date]);
        let cs = &self.cands;
        sort_list(&mut visible, sort, |&i| {
            let c = &cs[i];
            (card_text(c).0, c.size, verdict_rank(c.verdict().0), c.category.clone(), c.mtime)
        });
        let admin = self.admin;
        // While a delete runs the list is frozen: no ticking, hiding or forgetting.
        let deleting = self.del_rx.is_some();
        let mut unticked: Vec<usize> = Vec::new();
        let mut forget: Vec<usize> = Vec::new();
        let mut hide: Vec<usize> = Vec::new();
        let cands = &mut self.cands;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, CARD_H, visible.len(), |ui, range| {
            for row in range {
                let idx = visible[row];
                let c = &mut cands[idx];
                let (v, reason) = c.verdict();
                let enabled = c.tickable && c.deleted.is_none() && !deleting;
                let accent = if c.deleted.is_some() { GREY } else { verdict_color(v) };
                let (inner, card) = card_frame(ui, accent, c.selected);
                let (name, path) = card_text(c);
                let date_word = if stage == 3 { tr!("card.last_build") } else { tr!("card.modified") };
                let targets: Vec<String> = c
                    .targets
                    .iter()
                    .take(25)
                    .map(|t| format!("{}{}{}", t.path, if t.keep_root { tr!("common.contents_only") } else { String::new() }, t.filter.describe()))
                    .collect();
                let more = c.targets.len().saturating_sub(25);
                let hover = format!(
                    "{}\n{}{}\n{} • {} • {} {}\n{}: {}\n\n{}\n{}: {} — {}\n{}",
                    c.title,
                    targets.join("\n"),
                    if more > 0 { format!("\n… +{more}") } else { String::new() },
                    tr!("common.files", files = settings::count(c.files as u64, settings::Noun::File)),
                    c.mode.label(),
                    date_word,
                    fmt_date(c.mtime),
                    if stage == 3 { tr!("card.project") } else { tr!("card.owner") },
                    c.owner,
                    reason,
                    tr!("src.rules"),
                    verdict_label(c.rule.verdict),
                    c.rule.reason,
                    c.match_info
                );
                let mut menu = |r: egui::Response, c: &mut Candidate| {
                    r.context_menu(|ui| {
                        if ui.button(tr!("menu.open")).clicked() {
                            let p = c.targets.first().map(|t| t.path.clone()).unwrap_or_else(|| c.key.clone());
                            let _ = std::process::Command::new("explorer").arg(&p).spawn();
                            ui.close_menu();
                        }
                        if ui.add_enabled(!deleting, egui::Button::new(tr!("menu.hide"))).on_hover_text(tr!("menu.hide_hover")).clicked() {
                            hide.push(idx);
                            ui.close_menu();
                        }
                        if c.user.is_some() && ui.add_enabled(!deleting, egui::Button::new(tr!("menu.forget"))).clicked() {
                            forget.push(idx);
                            ui.close_menu();
                        }
                    });
                };
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner), |ui| {
                    ui.horizontal_centered(|ui| {
                        let was = c.selected;
                        let (slot, _) = ui.allocate_exact_size(egui::vec2(CHECK_W, 22.0), Sense::hover());
                        // child UI that does not move the parent cursor: the slot keeps exactly CHECK_W
                        let mut slot_ui = ui.new_child(egui::UiBuilder::new().max_rect(slot).layout(Layout::left_to_right(Align::Center)));
                        let r = slot_ui.add_enabled(enabled, egui::Checkbox::without_text(&mut c.selected));
                        if c.needs_admin && !admin {
                            r.on_disabled_hover_text(tr!("common.needs_admin_restart"));
                        }
                        if was && !c.selected {
                            unticked.push(idx);
                        }
                        icon_box(ui, kind_icon(c.kind), BLUE);
                        ui.vertical(|ui| {
                            let mut t = RichText::new(&name).size(15.5).strong();
                            if c.deleted.is_some() {
                                t = t.strikethrough().weak();
                            }
                            let queued = c.ai == AiState::Queued;
                            let src = if c.user.is_some() {
                                tr!("src.user")
                            } else if c.rule.sure {
                                tr!("src.rules")
                            } else if matches!(c.ai, AiState::Done { .. }) {
                                tr!("src.rules_ai")
                            } else {
                                tr!("src.unsure")
                            };
                            let r = card_line1(ui, t, c.size, |ui| {
                                if queued {
                                    ui.spinner();
                                } else {
                                    verdict_pill(ui, &verdict_label(v), verdict_color(v)).on_hover_text(src);
                                }
                            });
                            menu(r.on_hover_text(&hover), c);
                            let job = match (&c.deleted, &c.ai) {
                                (Some(d), _) => card_line2(ui, &path, d, Some(GREEN)),
                                (None, AiState::Error(e)) => card_line2(ui, &path, &tr!("stage.ai_error", e = e), Some(RED)),
                                _ => card_line2(ui, &path, &reason, None),
                            };
                            let r = ui.add(egui::Label::new(job).truncate().selectable(false).sense(Sense::click()));
                            menu(r.on_hover_text(&hover), c);
                        });
                    });
                });
                menu(card, c);
            }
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

    /// "Sort: name / size / verdict / kind / date" with an arrow on the active one.
    /// Returns the sort to use; a click is saved per list in settings.json.
    fn sort_bar(&mut self, ui: &mut egui::Ui, list: &str, keys: &[SortKey]) -> Sort {
        let mut sort = self.settings.sort_for(list);
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} {}", icon::SORT_DESCENDING, tr!("sort.label"))).weak());
            for &k in keys {
                let label = match k {
                    SortKey::Name => tr!("sort.name"),
                    SortKey::Size => tr!("sort.size"),
                    SortKey::Verdict => tr!("sort.verdict"),
                    SortKey::Kind => tr!("sort.kind"),
                    SortKey::Date => tr!("sort.date"),
                };
                let active = sort.key == k;
                let text = if active { format!("{label} {}", if sort.desc { icon::CARET_DOWN } else { icon::CARET_UP }) } else { label };
                if ui.selectable_label(active, text).clicked() {
                    sort.click(k);
                    changed = true;
                }
            }
        });
        if changed {
            self.settings.sort.insert(list.to_string(), sort);
            self.settings.save();
        }
        sort
    }

    fn info_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.heading(tr!("nav.info"));
            ui.label(tr!("info.explain"));
        });
        let sort = self.sort_bar(ui, "info", &[SortKey::Name, SortKey::Size, SortKey::Kind, SortKey::Date]);
        ui.separator();
        let mut hide = None;
        let info = &self.info;
        let leaf_of = |p: &str| p.trim_end_matches('\\').rsplit('\\').next().unwrap_or(p).to_string();
        let mut order: Vec<usize> = (0..info.len()).collect();
        sort_list(&mut order, sort, |&i| (leaf_of(&info[i].path), info[i].size, 3, info[i].category.clone(), info[i].mtime));
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, CARD_H, order.len(), |ui, range| {
            for row in range {
                let i = order[row];
                let it = &info[i];
                let (inner, card) = card_frame(ui, GREY, false);
                let leaf = it.path.trim_end_matches('\\').rsplit('\\').next().unwrap_or(&it.path).to_string();
                let hover = format!("{}\n{} {}\n\n{}", it.path, tr!("card.modified"), fmt_date(it.mtime), it.note);
                let menu = |r: egui::Response, hide: &mut Option<usize>| {
                    r.context_menu(|ui| {
                        if ui.button(tr!("menu.show")).clicked() {
                            let _ = std::process::Command::new("explorer").arg(format!("/select,{}", it.path)).spawn();
                            ui.close_menu();
                        }
                        if ui.button(tr!("menu.hide")).clicked() {
                            *hide = Some(i);
                            ui.close_menu();
                        }
                    });
                };
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner), |ui| {
                    ui.horizontal_centered(|ui| {
                        // same columns as the stage cards (no checkbox here)
                        ui.allocate_exact_size(egui::vec2(CHECK_W, 22.0), Sense::hover());
                        icon_box(ui, kind_icon(Kind::BigFile), GREY);
                        ui.vertical(|ui| {
                            let t = RichText::new(format!("{leaf} · {}", it.category)).size(15.5).strong();
                            let r = card_line1(ui, t, it.size, |ui| {
                                verdict_pill(ui, &tr!("verdict.info"), GREY);
                            });
                            menu(r.on_hover_text(&hover), &mut hide);
                            let r = ui.add(egui::Label::new(card_line2(ui, &it.path, &it.note, None)).truncate().selectable(false).sense(Sense::click()));
                            menu(r.on_hover_text(&hover), &mut hide);
                        });
                    });
                });
                menu(card, &mut hide);
            }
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
            ui.heading(tr!("set.theme"));
            ui.horizontal(|ui| {
                let cur = self.settings.theme.clone();
                for (code, label) in [("", tr!("set.theme_system")), ("light", tr!("set.theme_light")), ("dark", tr!("set.theme_dark"))] {
                    if ui.radio(cur == code, label).clicked() && cur != code {
                        self.settings.theme = code.to_string();
                        self.settings.save();
                        apply_theme(ui.ctx(), code);
                    }
                }
            });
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
            ui.label(RichText::new(tr!("bottom.selected", items = count_items(n_sel), size = fmt_size(total))).strong().size(16.0));
            if recycle > 0 {
                ui.label(tr!("bottom.recycle_part", size = fmt_size(recycle)));
            }
            ui.separator();
            let can = n_sel > 0 && self.can_start_delete();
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
        let can_go = self.can_start_delete() && !sel.is_empty();
        let mut go = false;
        let mut cancel = false;
        let mut recheck = false;
        egui::Window::new(tr!("confirm.title"))
            .collapsible(false)
            .resizable(true)
            .default_size([1000.0, 560.0])
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new(tr!("confirm.question", items = count_items(sel.len()), size = fmt_size(total))).strong().size(17.0));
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
                            RichText::new(tr!("confirm.group", head = head, items = count_items(group.len()), size = fmt_size(sum)))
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
                                let extra = if c.targets.len() > 1 { format!("  {}", tr!("confirm.more_paths", paths = settings::count((c.targets.len() - 1) as u64, settings::Noun::Path))) } else { String::new() };
                                ui.label(format!("{}{extra}", c.title));
                                ui.end_row();
                            }
                        });
                        ui.add_space(6.0);
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.add_enabled(can_go, egui::Button::new(RichText::new(tr!("confirm.go", items = count_items(sel.len()))).color(RED).strong())).clicked() {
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
        // Checked again at the click: nothing else may be changing the list.
        if go && !self.can_start_delete() {
            go = false;
            self.log(tr!("log.del_blocked"));
        }
        if go {
            self.confirm = false;
            let items: Vec<DelItem> = sel
                .iter()
                .map(|&i| {
                    let c = &self.cands[i];
                    DelItem {
                        key: c.key.clone(),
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
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if !self.maximized {
            self.maximized = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
        // Keep the Windows title bar in step with the theme (also when Windows switches it).
        let dark = ctx.style().visuals.dark_mode;
        if self.title_dark != Some(dark) {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = frame.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    crate::util::set_dark_title_bar(w.hwnd.get(), dark);
                    self.title_dark = Some(dark);
                }
            }
        }
        self.poll();
        if self.rows_dirty {
            self.rows_dirty = false;
            self.rebuild_rows();
        }
        egui::TopBottomPanel::top("top").show(ctx, |ui| self.top_panel(ctx, ui));
        // The menu gets its own background so it reads apart from the content.
        let side_fill = if ctx.style().visuals.dark_mode { Color32::from_gray(22) } else { Color32::from_gray(236) };
        egui::SidePanel::left("nav")
            .resizable(false)
            .exact_width(290.0)
            .frame(egui::Frame::side_top_panel(&ctx.style()).fill(side_fill))
            .show(ctx, |ui| self.sidebar(ui));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_clicks_have_two_states() {
        let mut s = Sort::default();
        assert_eq!(s, Sort { key: SortKey::Size, desc: true }); // default: largest first
        s.click(SortKey::Size);
        assert!(!s.desc);
        s.click(SortKey::Size);
        assert!(s.desc); // back to descending, no "unsorted" state
        s.click(SortKey::Name);
        assert_eq!(s, Sort { key: SortKey::Name, desc: false }); // A-Z first
        s.click(SortKey::Date);
        assert_eq!(s, Sort { key: SortKey::Date, desc: true }); // newest first
        s.click(SortKey::Verdict);
        assert_eq!(s, Sort { key: SortKey::Verdict, desc: false }); // delete first
    }

    #[test]
    fn sort_order_and_ties() {
        // (name, size, verdict rank, kind, date)
        let rows = vec![
            ("b", 10u64, verdict_rank(Verdict::Hold), "x", 1u32),
            ("a", 30, verdict_rank(Verdict::Delete), "y", 3),
            ("나", 20, verdict_rank(Verdict::Delete), "x", 2),
            ("가", 5, verdict_rank(Verdict::Keep), "x", 2),
        ];
        let run = |key, desc| {
            let mut idx: Vec<usize> = (0..rows.len()).collect();
            sort_list(&mut idx, Sort { key, desc }, |&i| {
                let r = rows[i];
                (r.0.to_string(), r.1, r.2, r.3.to_string(), r.4)
            });
            idx.iter().map(|&i| rows[i].0).collect::<Vec<_>>()
        };
        assert_eq!(run(SortKey::Size, true), ["a", "나", "b", "가"]);
        assert_eq!(run(SortKey::Name, false), ["a", "b", "가", "나"]);
        // delete -> hold -> keep; equal verdicts: largest first
        assert_eq!(run(SortKey::Verdict, false), ["a", "나", "b", "가"]);
        // same kind "x": largest first
        assert_eq!(run(SortKey::Kind, false), ["나", "b", "가", "a"]);
        // same date 2: largest first
        assert_eq!(run(SortKey::Date, true), ["a", "나", "가", "b"]);
    }

    /// P1-1: results follow the key, not the list position, after a card is hidden or the list
    /// is rebuilt in another order while a delete or an AI run is going on.
    #[test]
    fn results_follow_keys_not_positions() {
        let mk = |k: &str| stages::test_candidate(k, Kind::Leftover, true, Verdict::Delete);
        let mut cands = vec![mk(r"C:\a"), mk(r"C:\b"), mk(r"C:\c")];
        // Delete started for b (index 1) ...
        let mut stats = delete::Stats::default();
        stats.freed = 5;
        let o = DelOutcome { key: r"C:\b".into(), path: "b".into(), mode: DelMode::Recycle, stats, complete: true, refused: None, cancelled: false };
        // ... then a hides "a": b moves to index 0, c to index 1.
        cands.remove(0);
        let rec = apply_outcome(&mut cands, &o);
        assert_eq!(rec, Some((r"C:\b".to_string(), "owner".to_string())));
        assert!(cands[0].key == r"C:\b" && cands[0].deleted.is_some());
        assert!(cands[1].deleted.is_none(), "result landed on the wrong card");
        // A card that is gone gets nothing (and nothing is remembered).
        let gone = DelOutcome { key: r"C:\zzz".into(), ..o.clone() };
        assert_eq!(apply_outcome(&mut cands, &gone), None);

        // AI: job 0 = c, job 1 = a; the list is then rebuilt as [a, c] (a re-added, new order).
        let keys = vec![r"C:\c".to_string(), r"C:\a".to_string()];
        let mut cands = vec![mk(r"C:\a"), mk(r"C:\c")];
        let done = |v| AiState::Done { verdict: v, reason: String::new(), cached: false, lang: "en".into() };
        apply_ai_result(&mut cands, &keys, 0, done(Verdict::Keep));
        apply_ai_result(&mut cands, &keys, 1, done(Verdict::Delete));
        apply_ai_result(&mut cands, &keys, 7, done(Verdict::Hold)); // unknown id: ignored
        assert_eq!(cands[0].ai.verdict(), Some(Verdict::Delete)); // a
        assert_eq!(cands[1].ai.verdict(), Some(Verdict::Keep)); // c
    }
}
