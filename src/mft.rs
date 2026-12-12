//! MFT fast path (administrator only) via the `ntfs-reader` crate's low-memory `MftScan`.
use crate::tree::FlatInput;
use ntfs_reader::{MftScan, Volume};

const ROOT_RECORD: usize = 5;

pub fn scan_mft() -> Result<FlatInput, String> {
    let volume = Volume::new(r"\\.\C:").map_err(|e| format!("open volume: {e}"))?;
    let mut scan = MftScan::new(volume).map_err(|e| format!("read $MFT: {e}"))?;
    let n = scan.record_count() as usize;
    if n <= ROOT_RECORD {
        return Err("empty $MFT".into());
    }
    let mut out = FlatInput::with_len(n);
    out.names.reserve(n * 14);
    // The root (record 5) is not yielded by files(); it only needs to exist as the BFS start.
    out.valid[ROOT_RECORD] = true;
    out.is_dir[ROOT_RECORD] = true;
    out.parent[ROOT_RECORD] = ROOT_RECORD as u32;
    out.set_name(ROOT_RECORD, "C:");
    while let Some(chunk) = scan.next_chunk().map_err(|e| format!("read $MFT chunk: {e}"))? {
        for file in chunk.files() {
            let i = file.number() as usize;
            if i >= n {
                continue;
            }
            let Some(name) = file.best_name() else { continue };
            let is_dir = file.is_directory();
            out.parent[i] = name.parent_number() as u32;
            out.set_name(i, &name.to_os_string().to_string_lossy());
            out.is_dir[i] = is_dir;
            if !is_dir {
                out.size[i] = file.data_streams().find(|s| s.name.is_none()).map(|s| s.size).unwrap_or(0);
            }
            if let Some(si) = file.standard_information() {
                let t = si.modified().unix_timestamp();
                out.mtime[i] = t.clamp(0, u32::MAX as i64) as u32;
            }
            out.valid[i] = true;
        }
    }
    out.root = ROOT_RECORD as u32;
    Ok(out)
}
