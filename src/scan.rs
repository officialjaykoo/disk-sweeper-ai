use crate::safety::safety;
use crate::tree::{build, Tree};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Mft,
    Walk,
}

pub struct ScanResult {
    pub tree: Tree,
    pub mode: Mode,
    pub elapsed: Duration,
    pub errors: u32,
    pub total: u64,
    pub free: u64,
    pub recycle: u64,
    /// Why MFT mode was not used (if it was tried or skipped).
    pub note: Option<String>,
}

impl ScanResult {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }
}

pub fn scan(force_walk: bool) -> ScanResult {
    let t0 = Instant::now();
    let exclude = |p: &str| safety().is_excluded(p);
    let mut note = None;
    let mut result = None;
    if force_walk {
        note = Some("walk mode forced".into());
    } else if !crate::util::is_admin() {
        note = Some("not elevated: using parallel walk (Run as administrator for MFT mode)".into());
    } else {
        match crate::mft::scan_mft() {
            Ok(flat) => {
                let t = build(flat, exclude);
                let (total, free) = crate::util::disk_space("C:\\");
                let listed = t.node(crate::tree::ROOT).size;
                // Sanity check: a broken parse must never be shown as truth.
                if t.file_count() < 1000 || listed == 0 || listed > (total - free) + (total - free) / 5 {
                    note = Some(format!(
                        "MFT result looked wrong ({} files, {} listed); fell back to walk",
                        t.file_count(),
                        crate::util::fmt_size(listed)
                    ));
                } else {
                    result = Some((t, Mode::Mft, 0));
                }
            }
            Err(e) => note = Some(format!("MFT read failed ({e}); fell back to walk")),
        }
    }
    let (tree, mode, errors) = result.unwrap_or_else(|| {
        let (flat, errors) = crate::walk::scan_walk(&exclude);
        let tw = t0.elapsed();
        let t = build(flat, exclude);
        if std::env::var("DISK_SWEEPER_TIMING").is_ok() {
            println!("walk {:.2}s, build {:.2}s", tw.as_secs_f64(), (t0.elapsed() - tw).as_secs_f64());
        }
        (t, Mode::Walk, errors)
    });
    let elapsed = t0.elapsed();
    let (total, free) = crate::util::disk_space("C:\\");
    ScanResult {
        tree,
        mode,
        elapsed,
        errors,
        total,
        free,
        recycle: crate::util::recycle_bin_size("C:\\"),
        note,
    }
}
