#![windows_subsystem = "windows"]

mod ai;
mod app;
mod candidates;
mod delete;
mod env;
mod mft;
mod safety;
mod scan;
mod tree;
mod util;
mod walk;

use util::{fmt_count, fmt_date, fmt_size};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--dry-run") {
        delete::set_dry_run();
    }
    if args.iter().any(|a| a == "--smoke") {
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
        }
        smoke(&args);
        return;
    }
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 820.0])
            .with_maximized(true)
            .with_min_inner_size([900.0, 500.0])
            .with_title("disk-sweeper"),
        ..Default::default()
    };
    let _ = eframe::run_native("disk-sweeper", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))));
}

/// Headless check: scan, detect environment, list candidates (no deletion ever).
/// `--smoke [--walk] [--ai N] [--top N]`
fn smoke(args: &[String]) {
    let num = |flag: &str| -> Option<usize> {
        args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok())
    };
    let force_walk = args.iter().any(|a| a == "--walk");
    let top = num("--top").unwrap_or(15);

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
    println!("\ntop folders:");
    for &c in r.tree.children(tree::ROOT).iter().take(10) {
        println!("  {:>10}  {}", fmt_size(r.tree.node(c).size), r.tree.path(c));
    }

    let t = std::time::Instant::now();
    let env = env_thread.join().unwrap();
    println!(
        "\nenvironment: {} programs, {} appx, dev tools: {}",
        env.programs.len(),
        env.appx.len(),
        env.devtools.iter().map(|t| t.name).collect::<Vec<_>>().join(", ")
    );
    let cands = candidates::find(&r.tree, &env);
    let total: u64 = cands.iter().map(|c| c.size).sum();
    println!(
        "candidates: {} totalling {} (computed in {} ms)\n",
        cands.len(),
        fmt_size(total),
        t.elapsed().as_millis()
    );
    for c in cands.iter().take(top) {
        println!(
            "  {:>10}  {:<28} {}  [{}] {}",
            fmt_size(c.size),
            c.category,
            c.path,
            fmt_date(c.mtime),
            c.match_info
        );
    }

    if let Some(n) = num("--ai") {
        let jobs: Vec<ai::Job> = cands
            .iter()
            .enumerate()
            .take(n)
            .map(|(i, c)| ai::Job::from_candidate(i, c))
            .collect();
        let t = std::time::Instant::now();
        let res = ai::judge_batch(&jobs, "haiku");
        println!("\nAI ({} items, {:.1} s):", jobs.len(), t.elapsed().as_secs_f64());
        for (id, st) in res {
            println!("  {}  {:?}", cands[id].path, st);
        }
    }
}
