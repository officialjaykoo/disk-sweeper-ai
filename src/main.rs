#![windows_subsystem = "windows"]

// UI strings live in locales/app.yml (Korean + English). `tr!` = translated String.
rust_i18n::i18n!("locales", fallback = "en");

/// Display name: window title, top bar, README.
pub const APP_NAME: &str = "Disk Sweeper AI";

macro_rules! tr {
    ($($t:tt)*) => {
        rust_i18n::t!($($t)*).to_string()
    };
}

mod ai;
mod app;
mod bcu;
mod cli;
mod delete;
mod env;
mod instance;
mod mft;
mod reference;
mod safety;
mod scan;
mod settings;
mod stages;
mod tree;
mod util;
mod walk;
mod winclean;

use util::{fmt_count, fmt_date, fmt_size};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--dry-run") {
        delete::set_dry_run();
    }
    let lang_arg = args.iter().position(|a| a == "--lang").and_then(|i| args.get(i + 1)).cloned();
    // `scan` / `delete` / `exclude`: command line for scripts and AI agents (see CLAUDE.md).
    if args.get(1).is_some_and(|c| cli::COMMANDS.contains(&c.as_str())) {
        settings::apply_lang(lang_arg.as_deref().unwrap_or("en"));
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
        }
        let code = cli::run(&args);
        use std::io::Write;
        let _ = std::io::stdout().flush();
        std::process::exit(code);
    }
    if args.iter().any(|a| a == "--smoke") {
        // Headless output defaults to English unless --lang is given.
        settings::apply_lang(lang_arg.as_deref().unwrap_or("en"));
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
        }
        smoke(&args);
        return;
    }
    // Unknown GUI options (a typo of --dry-run, say): stop with a message, open nothing.
    if let Err(why) = util::check_gui_args(&args) {
        match lang_arg.as_deref() {
            Some(l @ ("ko" | "en")) => settings::apply_lang(l),
            _ => settings::apply_lang(settings::Settings::load().effective_lang()),
        }
        util::message_box(APP_NAME, &tr!("args.bad", why = why));
        std::process::exit(cli::USAGE);
    }
    // One window at a time: a second launch raises the running one instead.
    if !instance::acquire(&args) {
        return;
    }
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1400.0, 820.0])
        .with_min_inner_size([900.0, 500.0])
        .with_title(APP_NAME);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(app::LOGO_PNG) {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    // A GUI app has no console: record panics and a failed window in logs\error.log.
    std::panic::set_hook(Box::new(|info| {
        let bt = std::backtrace::Backtrace::force_capture();
        write_error_log(&format!("panic: {info}\n{bt}"));
    }));
    if let Err(e) = eframe::run_native(APP_NAME, options, Box::new(|cc| Ok(Box::new(app::App::new(cc))))) {
        write_error_log(&format!("window error: {e}"));
    }
}

fn write_error_log(msg: &str) {
    let dir = delete::log_dir();
    let _ = std::fs::create_dir_all(&dir);
    let line = format!("[{}] {msg}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("error.log")) {
        let _ = f.write_all(line.as_bytes());
    }
    eprintln!("{msg}");
}

/// Headless check: scan, detect environment, build the stage plan (no deletion ever).
/// `--smoke [--walk] [--top N] [--ai N] [--lang ko|en]`
fn smoke(args: &[String]) {
    let num = |flag: &str| -> Option<usize> {
        args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok())
    };
    let force_walk = args.iter().any(|a| a == "--walk");
    let top = num("--top").unwrap_or(5);
    let gb = |b: u64| format!("{:.2} GB", b as f64 / 1024f64.powi(3));

    let env_thread = std::thread::spawn(env::detect);
    let r = scan::scan(force_walk);
    println!("mode: {:?}  ({})", r.mode, r.note.clone().unwrap_or_default());
    println!("scan time: {:.2} s", r.elapsed.as_secs_f64());
    println!(
        "listed: {} in {} files; disk used {} of {} ({} free); unreadable folders: {}; recycle bin: {}",
        fmt_size(r.tree.node(tree::ROOT).size),
        fmt_count(r.tree.file_count()),
        fmt_size(r.used()),
        fmt_size(r.total),
        fmt_size(r.free),
        r.errors,
        fmt_size(r.recycle)
    );
    let env = env_thread.join().unwrap();
    println!(
        "environment: {} programs, {} appx, dev tools: {}",
        env.programs.len(),
        env.appx.len(),
        env.devtools.iter().map(|t| t.name).collect::<Vec<_>>().join(", ")
    );
    let reference = reference::Reference::load();
    println!("reference list: {} entries ({})", reference.doc.entries.len(), reference.file_path().display());
    let excluded = settings::ExcludeList::load().keys();
    let mut plan = stages::build(&r.tree, &env, &reference, &excluded, r.recycle, util::is_admin());
    println!("plan built in {} ms ({} hidden by \"don't show again\")", plan.build_ms, plan.hidden);

    if let Some(n) = num("--ai") {
        let jobs: Vec<ai::Job> = plan
            .cands
            .iter()
            .enumerate()
            .filter(|(_, c)| c.needs_ai() && !matches!(&c.ai, ai::AiState::Done { lang, .. } if *lang == rust_i18n::locale().to_string()))
            .take(n)
            .map(|(i, c)| ai::Job::from_candidate(i, c))
            .collect();
        println!("asking AI about {} unclear items…", jobs.len());
        let t = std::time::Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        ai::spawn(jobs, "haiku".into(), tx, || {});
        for m in rx {
            match m {
                ai::AiMsg::Result { id, state } => plan.cands[id].ai = state,
                ai::AiMsg::Finished => break,
            }
        }
        println!("AI done in {:.1} s", t.elapsed().as_secs_f64());
    }

    let mut total_rec = 0;
    for s in 0..4u8 {
        let v: Vec<&stages::Candidate> = plan.cands.iter().filter(|c| c.stage == s).collect();
        let rec: u64 = v.iter().filter(|c| c.recommended() && c.tickable).map(|c| c.size).sum();
        let all: u64 = v.iter().map(|c| c.size).sum();
        let admin: u64 = v.iter().filter(|c| c.needs_admin && !c.tickable).map(|c| c.size).sum();
        let unclear = v.iter().filter(|c| c.needs_ai()).count();
        total_rec += rec;
        println!(
            "\n== {} — recommended {}, listed {} in {} items{}{}",
            stages::stage_title(s),
            gb(rec),
            gb(all),
            v.len(),
            if admin > 0 { format!(", {} needs admin", gb(admin)) } else { String::new() },
            if unclear > 0 { format!(", {unclear} unclear (AI)") } else { String::new() }
        );
        for c in v.iter().take(top) {
            let (verdict, reason) = c.verdict();
            println!(
                "  {:>9}  {:<6} {:<28} {}\n             owner: {} | {} | {}",
                fmt_size(c.size),
                verdict.as_str(),
                c.category,
                c.title,
                c.owner,
                fmt_date(c.mtime),
                reason
            );
        }
    }
    println!("\nTOTAL recommended: {}", gb(total_rec));
    let tb = &plan.tier_b;
    println!(
        "\ntier (b), official tools only: Windows.old {}, $WINDOWS.~BT {}, hiberfil.sys {}",
        fmt_size(tb.windows_old),
        fmt_size(tb.windows_bt),
        tb.hiberfil.map(fmt_size).unwrap_or_else(|| "none".into())
    );
    let it: u64 = plan.info.iter().map(|i| i.size).sum();
    println!("\ninfo only ({} items, {}):", plan.info.len(), gb(it));
    for i in plan.info.iter().take(top.max(5)) {
        println!("  {:>9}  {:<28} {}", fmt_size(i.size), i.category, i.path);
    }
}
