//! Parallel directory walk (FindFirstFileExW + large fetch, rayon work stealing).
use crate::tree::FlatInput;
use crate::util::{filetime_to_unix, to_wide};
use rayon::prelude::*;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH,
    WIN32_FIND_DATAW,
};

struct Raw {
    id: u32,
    parent: u32,
    name: String,
    size: u64,
    mtime: u32,
    is_dir: bool,
}

struct Ctx<'a> {
    next: AtomicU32,
    out: Mutex<Vec<Vec<Raw>>>,
    errors: AtomicU32,
    exclude: &'a (dyn Fn(&str) -> bool + Sync),
}

/// Cloud-file placeholders (OneDrive etc.) are real folders; links/junctions are not followed.
fn follow_reparse(tag: u32) -> bool {
    (tag & 0xFFFF_0FFF) == 0x9000_001A
}

fn walk_dir(ctx: &Ctx, path: &str, id: u32) {
    let pattern = to_wide(&format!(r"\\?\{path}\*"));
    let mut fd: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let h = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            &mut fd as *mut _ as *mut _,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        ctx.errors.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let mut batch = Vec::new();
    let mut subdirs = Vec::new();
    loop {
        let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
        let nm = &fd.cFileName[..len];
        let dot = b'.' as u16;
        if !(nm == [dot] || nm == [dot, dot]) {
            let name = String::from_utf16_lossy(nm);
            let attrs = fd.dwFileAttributes;
            let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
            let reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
            let mut skip = false;
            let mut child_path = None;
            if is_dir || id == 0 {
                let p = format!("{path}\\{name}");
                if (ctx.exclude)(&p) {
                    skip = true;
                } else {
                    child_path = Some(p);
                }
            }
            if !skip {
                let cid = ctx.next.fetch_add(1, Ordering::Relaxed);
                if is_dir && (!reparse || follow_reparse(fd.dwReserved0)) {
                    if let Some(p) = child_path {
                        subdirs.push((p, cid));
                    }
                }
                let size = ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64;
                let ft = ((fd.ftLastWriteTime.dwHighDateTime as u64) << 32)
                    | fd.ftLastWriteTime.dwLowDateTime as u64;
                batch.push(Raw {
                    id: cid,
                    parent: id,
                    name,
                    size: if is_dir { 0 } else { size },
                    mtime: filetime_to_unix(ft),
                    is_dir,
                });
            }
        }
        if unsafe { FindNextFileW(h, &mut fd) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    ctx.out.lock().unwrap().push(batch);
    subdirs.into_par_iter().for_each(|(p, cid)| walk_dir(ctx, &p, cid));
}

/// Walk C:\ and return flat records plus the number of unreadable folders.
pub fn scan_walk(exclude: &(dyn Fn(&str) -> bool + Sync)) -> (FlatInput, u32) {
    let ctx = Ctx {
        next: AtomicU32::new(1),
        out: Mutex::new(Vec::new()),
        errors: AtomicU32::new(0),
        exclude,
    };
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(
            std::env::var("DISK_SWEEPER_THREADS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or((threads * 2).clamp(8, 48)),
        )
        .build()
        .expect("thread pool");
    pool.install(|| walk_dir(&ctx, "C:", 0));

    let n = ctx.next.load(Ordering::Relaxed) as usize;
    let mut f = FlatInput::with_len(n);
    f.root = 0;
    f.is_dir[0] = true;
    f.valid[0] = true;
    f.parent[0] = 0;
    f.set_name(0, "C:");
    let batches = ctx.out.into_inner().unwrap();
    let total_names: usize = batches.iter().flatten().map(|r| r.name.len()).sum();
    f.names.reserve(total_names);
    for r in batches.into_iter().flatten() {
        let i = r.id as usize;
        f.parent[i] = r.parent;
        f.size[i] = r.size;
        f.mtime[i] = r.mtime;
        f.is_dir[i] = r.is_dir;
        f.valid[i] = true;
        f.set_name(i, &r.name);
    }
    (f, ctx.errors.load(Ordering::Relaxed))
}
