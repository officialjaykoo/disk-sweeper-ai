//! Direct NTFS master file table reader (needs administrator rights).
use crate::tree::FlatInput;
use crate::util::filetime_to_unix;
use rayon::prelude::*;
use std::fs::File;
use std::os::windows::fs::FileExt;

const REF_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
const CHUNK: u64 = 32 * 1024 * 1024;

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

struct Geometry {
    sector: u64,
    cluster: u64,
    mft_lcn: u64,
    rec_size: usize,
}

fn read_boot(vol: &File) -> Result<Geometry, String> {
    let mut b = vec![0u8; 4096];
    vol.seek_read(&mut b, 0).map_err(|e| format!("read boot sector: {e}"))?;
    if &b[3..11] != b"NTFS    " {
        return Err("C: is not NTFS".into());
    }
    let sector = u16le(&b, 0x0B) as u64;
    let spc_raw = b[0x0D];
    let spc = if spc_raw > 0x80 { 1u64 << (256 - spc_raw as u32) } else { spc_raw as u64 };
    let cluster = sector * spc;
    let mft_lcn = u64le(&b, 0x30);
    let cpr = b[0x40] as i8;
    let rec_size = if cpr > 0 { cpr as u64 * cluster } else { 1u64 << (-(cpr as i32)) } as usize;
    if sector < 512 || cluster == 0 || !(512..=65536).contains(&rec_size) {
        return Err("unexpected NTFS geometry".into());
    }
    Ok(Geometry { sector, cluster, mft_lcn, rec_size })
}

/// Apply the update-sequence fixups in place. Returns false for a torn/invalid record.
pub fn fixup(rec: &mut [u8]) -> bool {
    if rec.len() < 48 || &rec[0..4] != b"FILE" {
        return false;
    }
    let usa_off = u16le(rec, 4) as usize;
    let usa_cnt = u16le(rec, 6) as usize;
    if usa_cnt < 2 || usa_off + usa_cnt * 2 > rec.len() {
        return false;
    }
    let stride = rec.len() / (usa_cnt - 1);
    if stride < 2 {
        return false;
    }
    let usn = [rec[usa_off], rec[usa_off + 1]];
    for i in 1..usa_cnt {
        let end = i * stride - 2;
        if end + 2 > rec.len() || rec[end..end + 2] != usn {
            return false;
        }
        rec[end] = rec[usa_off + i * 2];
        rec[end + 1] = rec[usa_off + i * 2 + 1];
    }
    true
}

/// Iterate attributes: (type, offset, length) for a fixed-up record.
fn attrs(rec: &[u8]) -> impl Iterator<Item = (u32, usize, usize)> + '_ {
    let mut off = u16le(rec, 0x14) as usize;
    std::iter::from_fn(move || {
        if off + 16 > rec.len() {
            return None;
        }
        let typ = u32le(rec, off);
        if typ == 0xFFFF_FFFF {
            return None;
        }
        let len = u32le(rec, off + 4) as usize;
        if len < 16 || off + len > rec.len() {
            return None;
        }
        let r = (typ, off, len);
        off += len;
        Some(r)
    })
}

/// Resident value slice of an attribute.
fn resident_value(rec: &[u8], off: usize, len: usize) -> Option<&[u8]> {
    if rec[off + 8] != 0 || len < 24 {
        return None;
    }
    let vlen = u32le(rec, off + 0x10) as usize;
    let voff = u16le(rec, off + 0x14) as usize;
    if voff + vlen > len {
        return None;
    }
    Some(&rec[off + voff..off + voff + vlen])
}

/// Decode a data run list into (lcn, clusters); sparse runs get lcn = -1.
pub fn decode_runs(rec: &[u8], off: usize, len: usize) -> Vec<(i64, u64)> {
    let mut runs = Vec::new();
    if len < 0x40 {
        return runs;
    }
    let mut p = off + u16le(rec, off + 0x20) as usize;
    let end = off + len;
    let mut lcn: i64 = 0;
    while p < end && rec[p] != 0 {
        let h = rec[p];
        let ls = (h & 0x0F) as usize;
        let os = (h >> 4) as usize;
        p += 1;
        if ls == 0 || ls > 8 || os > 8 || p + ls + os > end {
            break;
        }
        let mut length: u64 = 0;
        for i in 0..ls {
            length |= (rec[p + i] as u64) << (8 * i);
        }
        p += ls;
        if os == 0 {
            runs.push((-1, length));
        } else {
            let mut delta: i64 = 0;
            for i in 0..os {
                delta |= (rec[p + i] as i64) << (8 * i);
            }
            let shift = 64 - 8 * os as u32;
            delta = (delta << shift) >> shift; // sign-extend
            lcn += delta;
            runs.push((lcn, length));
        }
        p += os;
    }
    runs
}

#[derive(Default, Debug)]
pub struct Parsed {
    pub rec: u32,
    pub base: u32,
    pub is_dir: bool,
    pub name: Option<(String, u8, u32)>, // name, namespace, parent
    pub size: Option<u64>,
    pub mtime: Option<u32>,
}

pub fn parse_record(rec: &mut [u8], rec_no: u32) -> Option<Parsed> {
    if !fixup(rec) {
        return None;
    }
    let flags = u16le(rec, 0x16);
    if flags & 1 == 0 {
        return None;
    }
    let base_ref = u64le(rec, 0x20) & REF_MASK;
    let mut p = Parsed {
        rec: rec_no,
        base: if base_ref == 0 { rec_no } else { base_ref as u32 },
        is_dir: flags & 2 != 0,
        ..Default::default()
    };
    for (typ, off, len) in attrs(rec) {
        let name_len = rec[off + 9];
        match typ {
            0x10 => {
                if let Some(v) = resident_value(rec, off, len) {
                    if v.len() >= 16 {
                        p.mtime = Some(filetime_to_unix(u64le(v, 8)));
                    }
                }
            }
            0x30 => {
                if let Some(v) = resident_value(rec, off, len) {
                    if v.len() < 0x42 {
                        continue;
                    }
                    let parent = (u64le(v, 0) & REF_MASK) as u32;
                    let nlen = v[0x40] as usize;
                    let ns = v[0x41];
                    if 0x42 + nlen * 2 > v.len() {
                        continue;
                    }
                    let better = match &p.name {
                        None => true,
                        Some((_, old_ns, _)) => *old_ns == 2 && ns != 2,
                    };
                    if better {
                        let w: Vec<u16> = (0..nlen).map(|i| u16le(v, 0x42 + i * 2)).collect();
                        p.name = Some((String::from_utf16_lossy(&w), ns, parent));
                    }
                }
            }
            0x80 if name_len == 0 => {
                if rec[off + 8] == 0 {
                    p.size = Some(u32le(rec, off + 0x10) as u64);
                } else if len >= 0x40 && u64le(rec, off + 0x10) == 0 {
                    p.size = Some(u64le(rec, off + 0x30));
                }
            }
            _ => {}
        }
    }
    Some(p)
}

fn read_record(vol: &File, g: &Geometry, runs: &[(i64, u64)], rec_no: u64) -> Option<Vec<u8>> {
    let byte = rec_no * g.rec_size as u64;
    let mut vcn_start = 0u64;
    for &(lcn, len) in runs {
        let run_bytes = len * g.cluster;
        if byte < vcn_start + run_bytes {
            if lcn < 0 {
                return None;
            }
            let disk = lcn as u64 * g.cluster + (byte - vcn_start);
            let aligned = disk / g.sector * g.sector;
            let pre = (disk - aligned) as usize;
            let total = (pre + g.rec_size).div_ceil(g.sector as usize) * g.sector as usize;
            let mut buf = vec![0u8; total];
            vol.seek_read(&mut buf, aligned).ok()?;
            return Some(buf[pre..pre + g.rec_size].to_vec());
        }
        vcn_start += run_bytes;
    }
    None
}

/// Runs of the $MFT's own unnamed $DATA, following an $ATTRIBUTE_LIST if present.
fn mft_runs(vol: &File, g: &Geometry) -> Result<(Vec<(i64, u64)>, u64), String> {
    let mut rec0 = read_record(vol, g, &[(g.mft_lcn as i64, 16)], 0).ok_or("read $MFT record")?;
    if !fixup(&mut rec0) {
        return Err("bad $MFT record 0".into());
    }
    let mut runs = Vec::new();
    let mut size = 0u64;
    let mut attr_list: Option<Vec<u8>> = None;
    for (typ, off, len) in attrs(&rec0) {
        if typ == 0x80 && rec0[off + 9] == 0 && rec0[off + 8] == 1 {
            if u64le(&rec0, off + 0x10) == 0 {
                size = u64le(&rec0, off + 0x30);
            }
            runs.extend(decode_runs(&rec0, off, len));
        }
        if typ == 0x20 {
            match resident_value(&rec0, off, len) {
                Some(v) => attr_list = Some(v.to_vec()),
                None => return Err("$MFT has a non-resident attribute list".into()),
            }
        }
    }
    if let Some(list) = attr_list {
        // Extents of $DATA living in other records, in VCN order.
        let mut ext: Vec<(u64, u64)> = Vec::new();
        let mut p = 0;
        while p + 0x1A <= list.len() {
            let typ = u32le(&list, p);
            let rlen = u16le(&list, p + 4) as usize;
            if rlen == 0 {
                break;
            }
            let nlen = list[p + 6];
            let vcn = u64le(&list, p + 8);
            let r = u64le(&list, p + 0x10) & REF_MASK;
            if typ == 0x80 && nlen == 0 && r != 0 {
                ext.push((vcn, r));
            }
            p += rlen;
        }
        ext.sort();
        for (_, r) in ext {
            let mut rec = read_record(vol, g, &runs, r).ok_or("read $MFT extension record")?;
            if !fixup(&mut rec) {
                return Err("bad $MFT extension record".into());
            }
            for (typ, off, len) in attrs(&rec) {
                if typ == 0x80 && rec[off + 9] == 0 && rec[off + 8] == 1 {
                    runs.extend(decode_runs(&rec, off, len));
                }
            }
        }
    }
    if runs.is_empty() || size == 0 {
        return Err("could not locate $MFT data".into());
    }
    Ok((runs, size))
}

#[derive(Default)]
struct Rec {
    in_use: bool,
    is_dir: bool,
    ns: u8,
    has_name: bool,
}

pub fn scan_mft() -> Result<FlatInput, String> {
    let vol = File::open(r"\\.\C:").map_err(|e| format!("open \\\\.\\C: ({e})"))?;
    let g = read_boot(&vol)?;
    let (runs, mft_size) = mft_runs(&vol, &g)?;
    let total_recs = (mft_size / g.rec_size as u64) as usize;

    let mut out = FlatInput::with_len(total_recs);
    let mut meta: Vec<Rec> = (0..total_recs).map(|_| Rec::default()).collect();
    out.names.reserve(total_recs * 16);

    // Reader thread streams chunks; this thread parses them with rayon.
    let (tx, rx) = std::sync::mpsc::sync_channel::<(u64, Vec<u8>)>(3);
    let rec_size = g.rec_size;
    let reader = {
        let vol = vol.try_clone().map_err(|e| e.to_string())?;
        let cluster = g.cluster;
        std::thread::spawn(move || -> Result<(), String> {
            let mut stream_pos = 0u64; // byte offset within $MFT
            for (lcn, len) in runs {
                let run_bytes = len * cluster;
                if lcn < 0 {
                    stream_pos += run_bytes;
                    continue;
                }
                let mut done = 0u64;
                while done < run_bytes && stream_pos + done < mft_size {
                    let want = (run_bytes - done).min(CHUNK).min(mft_size - (stream_pos + done));
                    let want = want.div_ceil(cluster) * cluster;
                    let mut buf = vec![0u8; want as usize];
                    vol.seek_read(&mut buf, lcn as u64 * cluster + done)
                        .map_err(|e| format!("read MFT: {e}"))?;
                    if tx.send((stream_pos + done, buf)).is_err() {
                        return Ok(());
                    }
                    done += want;
                }
                stream_pos += run_bytes;
            }
            Ok(())
        })
    };

    for (pos, mut buf) in rx {
        let first = (pos / rec_size as u64) as u32;
        let parsed: Vec<Parsed> = buf
            .par_chunks_exact_mut(rec_size)
            .enumerate()
            .filter_map(|(k, r)| parse_record(r, first + k as u32))
            .collect();
        for p in parsed {
            let rec = p.rec as usize;
            let base = p.base as usize;
            if rec >= total_recs || base >= total_recs {
                continue;
            }
            if rec == base {
                meta[base].in_use = true;
                meta[base].is_dir = p.is_dir;
                out.is_dir[base] = p.is_dir;
                if let Some(t) = p.mtime {
                    out.mtime[base] = t;
                }
            }
            if let Some(s) = p.size {
                out.size[base] = s;
            }
            if let Some((name, ns, parent)) = p.name {
                let m = &mut meta[base];
                if !m.has_name || (m.ns == 2 && ns != 2) {
                    m.has_name = true;
                    m.ns = ns;
                    out.parent[base] = parent;
                    out.set_name(base, &name);
                }
            }
        }
    }
    reader.join().map_err(|_| "reader thread panicked".to_string())??;

    for (i, m) in meta.iter().enumerate() {
        out.valid[i] = m.in_use && m.has_name && (i >= 16 || i == 5);
        if m.is_dir {
            out.size[i] = 0;
        }
    }
    if total_recs <= 5 || !out.valid[5] {
        return Err("root directory record missing".into());
    }
    out.root = 5;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(typ: u32, value: &[u8], name_len: u8) -> Vec<u8> {
        let voff = 0x18usize;
        let len = (voff + value.len()).div_ceil(8) * 8;
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&typ.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[9] = name_len;
        a[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[0x14..0x16].copy_from_slice(&(voff as u16).to_le_bytes());
        a[voff..voff + value.len()].copy_from_slice(value);
        a
    }

    fn fname(parent: u64, name: &str, ns: u8) -> Vec<u8> {
        let w: Vec<u16> = name.encode_utf16().collect();
        let mut v = vec![0u8; 0x42 + w.len() * 2];
        v[0..8].copy_from_slice(&(parent | (1 << 48)).to_le_bytes());
        v[0x40] = w.len() as u8;
        v[0x41] = ns;
        for (i, c) in w.iter().enumerate() {
            v[0x42 + i * 2..0x44 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        v
    }

    fn record(flags: u16, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        r[0..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&0x30u16.to_le_bytes()); // usa offset
        r[6..8].copy_from_slice(&3u16.to_le_bytes()); // usn + 2 sectors
        r[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
        r[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        let mut off = 0x38;
        for a in attrs {
            r[off..off + a.len()].copy_from_slice(a);
            off += a.len();
        }
        r[off..off + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        // Fixup: usn 0x0707, saved original sector tails.
        r[0x30..0x32].copy_from_slice(&[7, 7]);
        for i in 1..3 {
            let end = i * 512 - 2;
            let orig = [r[end], r[end + 1]];
            r[0x30 + i * 2..0x32 + i * 2].copy_from_slice(&orig);
            r[end..end + 2].copy_from_slice(&[7, 7]);
        }
        r
    }

    #[test]
    fn parses_synthetic_record() {
        let mut si = vec![0u8; 48];
        let ft: u64 = (1_700_000_000 + 11_644_473_600) * 10_000_000;
        si[8..16].copy_from_slice(&ft.to_le_bytes());
        let mut rec = record(
            1,
            &[
                attr(0x10, &si, 0),
                attr(0x30, &fname(5, "PROGRA~1", 2), 0),
                attr(0x30, &fname(5, "nul", 1), 0),
                attr(0x80, b"hello world", 0),
            ],
        );
        let p = parse_record(&mut rec, 42).expect("parsed");
        assert_eq!(p.base, 42);
        assert!(!p.is_dir);
        assert_eq!(p.name.as_ref().unwrap().0, "nul");
        assert_eq!(p.name.as_ref().unwrap().2, 5);
        assert_eq!(p.size, Some(11));
        assert_eq!(p.mtime, Some(1_700_000_000));
    }

    #[test]
    fn torn_record_rejected() {
        let mut rec = record(1, &[]);
        rec[510] = 0; // break the sector tail
        assert!(parse_record(&mut rec, 1).is_none());
    }

    #[test]
    fn runs_decode() {
        // attribute header with runlist at 0x40: 0x21 len=0x18 lcn=+0x5634, 0x11 len=0x10 lcn=-0x10
        let mut a = vec![0u8; 0x50];
        a[0x20..0x22].copy_from_slice(&0x40u16.to_le_bytes());
        a[0x40..0x44].copy_from_slice(&[0x21, 0x18, 0x34, 0x56]);
        a[0x44..0x47].copy_from_slice(&[0x11, 0x10, 0xF0]);
        let r = decode_runs(&a, 0, a.len());
        assert_eq!(r, vec![(0x5634, 0x18), (0x5634 - 0x10, 0x10)]);
    }
}
