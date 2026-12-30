//! Memory store: template snapshots (guest RAM images) packed as deduplicated,
//! zstd-compressed chunks, and activated into a sparse RAM file that
//! cloud-hypervisor maps copy-on-write (`memory_restore_mode=mmap`).
//!
//! Layout under `<root>/memstore`:
//!
//! - `packs/<name>.pack`: compressed chunks, back to back.
//! - `packs/<name>.codec`: `lz4` if the chunks are lz4 blocks; zstd without it.
//! - `packs/<name>.idx`: one 44-byte record per chunk in the pack:
//!   blake3 hash (32), offset (u64 LE), compressed length (u32 LE).
//! - a map per template (`memory.map` in the template dir): magic, chunk size
//!   (u32), file size (u64), chunk count (u64), then one hash per chunk; the
//!   all-zero hash marks a chunk of zeros, which is never stored.
//!
//! A chunk is stored once across all packs, so identical pages of different
//! templates (kernel, Wine, Proton, the same game on two maps) share storage.

use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

const MAGIC: &[u8; 8] = b"PLMEM001";
const ZERO: [u8; 32] = [0; 32];
const PAGE: usize = 4096;
/// Chunks read and compressed per parallel batch while packing.
const BATCH: usize = 4096;
/// Bytes of a pack read with one pread while activating.
const SEGMENT: u64 = 8 << 20;

/// How the chunks of a pack are compressed. lz4 decompresses about three
/// times faster than zstd, zstd packs about a third smaller.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Codec {
    Zstd,
    Lz4,
}

#[derive(Clone, Copy)]
pub(crate) struct Loc {
    pub(crate) pack: usize,
    pub(crate) offset: u64,
    pub(crate) len: u32,
}

pub struct Store {
    dir: PathBuf,
    packs: Vec<PathBuf>,
    pub(crate) codecs: Vec<Codec>,
    chunks: HashMap<[u8; 32], Loc>,
}

#[derive(Debug, serde::Serialize)]
pub struct PackStats {
    pub file_mb: u64,
    pub chunk_kb: usize,
    pub chunks: u64,
    pub zero_chunks: u64,
    pub dup_chunks: u64,
    pub new_chunks: u64,
    pub new_raw_mb: u64,
    pub new_stored_mb: u64,
    pub seconds: f64,
}

#[derive(Debug, serde::Serialize)]
pub struct ActivateStats {
    pub file_mb: u64,
    pub resident_mb: u64,
    pub read_mb: u64,
    pub seconds: f64,
    /// Thread-seconds spent in each step, summed over all threads.
    pub read_s: f64,
    pub decompress_s: f64,
    pub copy_s: f64,
}

impl Store {
    pub fn open(root: &Path) -> Result<Store> {
        let dir = root.join("memstore");
        std::fs::create_dir_all(dir.join("packs"))?;
        let mut store = Store { dir, packs: Vec::new(), codecs: Vec::new(), chunks: HashMap::new() };
        let mut idx: Vec<PathBuf> = std::fs::read_dir(store.dir.join("packs"))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "idx"))
            .collect();
        idx.sort();
        for p in idx {
            let pack = store.packs.len();
            store.packs.push(p.with_extension("pack"));
            let codec = std::fs::read_to_string(p.with_extension("codec")).unwrap_or_default();
            store.codecs.push(if codec.trim() == "lz4" { Codec::Lz4 } else { Codec::Zstd });
            let data = std::fs::read(&p)?;
            for r in data.chunks_exact(44) {
                let hash: [u8; 32] = r[..32].try_into().unwrap();
                let offset = u64::from_le_bytes(r[32..40].try_into().unwrap());
                let len = u32::from_le_bytes(r[40..44].try_into().unwrap());
                store.chunks.entry(hash).or_insert(Loc { pack, offset, len });
            }
        }
        Ok(store)
    }

    /// Delete pack `name` (its chunks must not be needed by another map).
    pub fn remove_pack(root: &Path, name: &str) -> Result<()> {
        let base = root.join("memstore/packs").join(name);
        for ext in ["pack", "idx", "codec"] {
            match std::fs::remove_file(base.with_extension(ext)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Where each chunk of the memory file described by `map` is stored
    /// (None for a zero chunk), with the chunk size, the file size and the
    /// opened packs.
    pub(crate) fn locate(&self, map: &Path) -> Result<(usize, u64, Vec<Option<Loc>>, Vec<File>)> {
        let m = std::fs::read(map).with_context(|| format!("opening {}", map.display()))?;
        if m.len() < 28 || &m[..8] != MAGIC {
            bail!("{} is not a memory map", map.display());
        }
        let chunk = u32::from_le_bytes(m[8..12].try_into().unwrap()) as usize;
        let size = u64::from_le_bytes(m[12..20].try_into().unwrap());
        let locs = m[28..]
            .chunks_exact(32)
            .enumerate()
            .map(|(i, h)| {
                if h == ZERO {
                    return Ok(None);
                }
                Ok(Some(*self.chunks.get(h).with_context(|| format!("chunk {i} missing from the memory store"))?))
            })
            .collect::<Result<Vec<_>>>()?;
        let packs = self.packs.iter().map(File::open).collect::<std::io::Result<_>>()?;
        Ok((chunk, size, locs, packs))
    }

    /// Pack `memory` into a new pack `name` (only chunks no pack has yet) and
    /// write the template's chunk map to `map`. Chunks listed in `order` (chunk
    /// numbers, e.g. the order a restoring guest touched them) are stored
    /// first, in that order, the rest after them in file order: a pager that
    /// streams the pack front to back then delivers what the guest needs first.
    pub fn pack(&mut self, memory: &Path, name: &str, map: &Path, chunk: usize, codec: Codec, level: i32, order: &[u32]) -> Result<PackStats> {
        let t0 = Instant::now();
        if chunk % PAGE != 0 || chunk == 0 {
            bail!("chunk size must be a multiple of {PAGE}");
        }
        let src = File::open(memory).with_context(|| format!("opening {}", memory.display()))?;
        let size = src.metadata()?.len();
        let n = size.div_ceil(chunk as u64) as usize;
        let pack_path = self.dir.join("packs").join(format!("{name}.pack"));
        let idx_path = pack_path.with_extension("idx");
        if pack_path.exists() {
            bail!("pack {name} exists");
        }
        let pack_no = self.packs.len();
        let mut seen = vec![false; n];
        let mut seq: Vec<usize> = Vec::with_capacity(n);
        for c in order.iter().copied().chain(0..n as u32) {
            let c = c as usize;
            if c < n && !seen[c] {
                seen[c] = true;
                seq.push(c);
            }
        }
        let (mut f, mut stored, mut idx) = (File::create(&pack_path)?, 0u64, Vec::<u8>::new());
        let known: HashSet<[u8; 32]> = self.chunks.keys().copied().collect();
        let claimed = Mutex::new(HashSet::<[u8; 32]>::new());
        let mut hashes: Vec<[u8; 32]> = vec![ZERO; n];
        let (mut zero, mut dup, mut new, mut new_raw) = (0u64, 0u64, 0u64, 0u64);

        for batch in seq.chunks(BATCH) {
            // Per chunk: None = zero chunk, else (hash, compressed bytes if this
            // chunk stores it, raw length).
            type Packed = Option<([u8; 32], Option<Vec<u8>>, u64)>;
            let results: Vec<Result<Packed>> = batch
                .par_iter()
                .map(|&i| {
                    let off = i as u64 * chunk as u64;
                    let len = (size - off).min(chunk as u64) as usize;
                    let mut buf = vec![0u8; len];
                    src.read_exact_at(&mut buf, off)?;
                    if buf.iter().all(|b| *b == 0) {
                        return Ok(None);
                    }
                    let hash = *blake3::hash(&buf).as_bytes();
                    if known.contains(&hash) || !claimed.lock().unwrap().insert(hash) {
                        return Ok(Some((hash, None, len as u64)));
                    }
                    let z = match codec {
                        Codec::Zstd => zstd::bulk::compress(&buf, level)?,
                        Codec::Lz4 => lz4::block::compress(&buf, Some(lz4::block::CompressionMode::HIGHCOMPRESSION(level)), false)?,
                    };
                    Ok(Some((hash, Some(z), len as u64)))
                })
                .collect();
            // Write in sequence order, so the pack follows `seq`.
            for (&i, r) in batch.iter().zip(results) {
                match r? {
                    None => zero += 1,
                    Some((h, None, _)) => {
                        dup += 1;
                        hashes[i] = h;
                    }
                    Some((h, Some(z), raw)) => {
                        f.write_all(&z)?;
                        idx.extend_from_slice(&h);
                        idx.extend_from_slice(&stored.to_le_bytes());
                        idx.extend_from_slice(&(z.len() as u32).to_le_bytes());
                        stored += z.len() as u64;
                        new += 1;
                        new_raw += raw;
                        hashes[i] = h;
                    }
                }
            }
        }
        f.sync_all()?;
        std::fs::write(&idx_path, &idx)?;
        if codec == Codec::Lz4 {
            std::fs::write(pack_path.with_extension("codec"), "lz4\n")?;
        }
        // Register the new pack so later packs in this process dedupe against it.
        self.packs.push(pack_path);
        self.codecs.push(codec);
        for r in idx.chunks_exact(44) {
            let hash: [u8; 32] = r[..32].try_into().unwrap();
            let offset = u64::from_le_bytes(r[32..40].try_into().unwrap());
            let len = u32::from_le_bytes(r[40..44].try_into().unwrap());
            self.chunks.insert(hash, Loc { pack: pack_no, offset, len });
        }

        let mut m = Vec::with_capacity(28 + hashes.len() * 32);
        m.extend_from_slice(MAGIC);
        m.extend_from_slice(&(chunk as u32).to_le_bytes());
        m.extend_from_slice(&size.to_le_bytes());
        m.extend_from_slice(&(hashes.len() as u64).to_le_bytes());
        for h in &hashes {
            m.extend_from_slice(h);
        }
        std::fs::write(map, m)?;
        Ok(PackStats {
            file_mb: size >> 20,
            chunk_kb: chunk / 1024,
            chunks: n as u64,
            zero_chunks: zero,
            dup_chunks: dup,
            new_chunks: new,
            new_raw_mb: new_raw >> 20,
            new_stored_mb: stored >> 20,
            seconds: t0.elapsed().as_secs_f64(),
        })
    }

    /// Rebuild the memory file described by `map` at `out`. Chunks are
    /// decompressed in parallel.
    ///
    /// On tmpfs, zero pages stay holes and take no RAM. With `direct`, every
    /// stored chunk is decompressed straight into place, zero pages inside it
    /// included: no copy and no zero scan, for a few percent more RAM. On
    /// hugetlbfs (2 MiB pages, no small holes) chunks always go straight into
    /// place, and if `out` exists already (a preallocated file) it is filled in
    /// place, so no page is allocated while activating.
    pub fn activate(&self, map: &Path, out: &Path, direct: bool) -> Result<ActivateStats> {
        let t0 = Instant::now();
        let mut m = Vec::new();
        File::open(map).with_context(|| format!("opening {}", map.display()))?.read_to_end(&mut m)?;
        if m.len() < 28 || &m[..8] != MAGIC {
            bail!("{} is not a memory map", map.display());
        }
        let chunk = u32::from_le_bytes(m[8..12].try_into().unwrap()) as usize;
        let size = u64::from_le_bytes(m[12..20].try_into().unwrap());
        let n = u64::from_le_bytes(m[20..28].try_into().unwrap()) as usize;
        let hashes: Vec<[u8; 32]> = m[28..].chunks_exact(32).map(|h| h.try_into().unwrap()).take(n).collect();
        let packs: Vec<File> = self.packs.iter().map(File::open).collect::<std::io::Result<_>>()?;

        let huge = is_hugetlbfs(out.parent().unwrap_or(Path::new(".")))?;
        let direct = direct || huge;
        let tmp = out.with_extension("part");
        let f = if huge && out.exists() {
            std::fs::rename(out, &tmp)?;
            OpenOptions::new().read(true).write(true).open(&tmp)?
        } else {
            let f = OpenOptions::new().create(true).read(true).write(true).truncate(true).open(&tmp)?;
            f.set_len(size)?;
            f
        };
        if f.metadata()?.len() != size {
            bail!("{} has the wrong size for this memory map", tmp.display());
        }
        // Copy through a shared mapping: concurrent write() calls to one tmpfs
        // file serialize on the inode lock, page faults on a mapping do not.
        // SAFETY: the file has this size and nothing else maps it.
        let dst = unsafe { memmap2::MmapMut::map_mut(&f)? };
        let base = dst.as_ptr() as usize;

        // Group the chunks by where they are stored: each stored chunk with every
        // position it fills (a chunk can repeat within one memory file).
        let mut stored: HashMap<(usize, u64), (Loc, Vec<usize>)> = HashMap::new();
        for (i, h) in hashes.iter().enumerate().filter(|(_, h)| **h != ZERO) {
            let loc = *self.chunks.get(h).with_context(|| format!("chunk {i} missing from the memory store"))?;
            stored.entry((loc.pack, loc.offset)).or_insert((loc, Vec::new())).1.push(i);
        }
        let mut order: Vec<(Loc, Vec<usize>)> = stored.into_values().collect();
        order.sort_by_key(|(l, _)| (l.pack, l.offset));
        // Read in large sequential segments (one pread each) instead of one
        // small random read per chunk: SATA/QLC SSDs are slow at the latter.
        let mut segments: Vec<&[(Loc, Vec<usize>)]> = Vec::new();
        let mut start = 0;
        for i in 1..=order.len() {
            let split = i == order.len() || {
                let (first, cur) = (&order[start].0, &order[i].0);
                cur.pack != first.pack || cur.offset + cur.len as u64 - first.offset > SEGMENT
            };
            if split {
                segments.push(&order[start..i]);
                start = i;
            }
        }

        let (read_ns, decompress_ns, copy_ns) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
        let lap = |t: &mut Instant, sum: &AtomicU64| {
            sum.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
            *t = Instant::now();
        };
        let totals: Vec<Result<(u64, u64)>> = segments
            .par_iter()
            .map_init(
                || (Vec::new(), vec![0u8; chunk], zstd::bulk::Decompressor::new()),
                |(buf, scratch, zd), seg| {
                    let zd = zd.as_mut().map_err(|e| anyhow::anyhow!("zstd: {e}"))?;
                    let mut t = Instant::now();
                    let (first, last) = (&seg[0].0, &seg[seg.len() - 1].0);
                    buf.resize((last.offset + last.len as u64 - first.offset) as usize, 0);
                    packs[first.pack].read_exact_at(buf, first.offset)?;
                    lap(&mut t, &read_ns);
                    let mut resident = 0u64;
                    for (loc, targets) in seg.iter() {
                        let src = &buf[(loc.offset - first.offset) as usize..][..loc.len as usize];
                        let off = targets[0] as u64 * chunk as u64;
                        let len = (size - off).min(chunk as u64) as usize;
                        // SAFETY: every position is filled by exactly one task and
                        // off + len <= size, the mapping's length.
                        let place = unsafe { std::slice::from_raw_parts_mut((base + off as usize) as *mut u8, len) };
                        let into: &mut [u8] = if direct && len == chunk { place } else { &mut scratch[..] };
                        let got = match self.codecs[loc.pack] {
                            Codec::Zstd => zd.decompress_to_buffer(src, into)?,
                            Codec::Lz4 => lz4::block::decompress_to_buffer(src, Some(chunk as i32), into)?,
                        };
                        if got < len {
                            bail!("chunk at {} of pack {} is short", loc.offset, loc.pack);
                        }
                        lap(&mut t, &decompress_ns);
                        let data: &[u8] = if direct && len == chunk { place } else { &scratch[..len] };
                        for (k, &i) in targets.iter().enumerate() {
                            let off = i as u64 * chunk as u64;
                            if direct {
                                if !(k == 0 && len == chunk) {
                                    // SAFETY: as above, position i belongs to this task.
                                    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), (base + off as usize) as *mut u8, len) };
                                }
                                resident += len as u64;
                                continue;
                            }
                            // Write only non-zero pages so tmpfs keeps the rest as holes.
                            for (p, page) in data.chunks(PAGE).enumerate() {
                                if page.iter().any(|b| *b != 0) {
                                    // SAFETY: as above, off + p*PAGE + page.len() <= size.
                                    unsafe { std::ptr::copy_nonoverlapping(page.as_ptr(), (base + off as usize + p * PAGE) as *mut u8, page.len()) };
                                    resident += page.len() as u64;
                                }
                            }
                        }
                        lap(&mut t, &copy_ns);
                    }
                    Ok((resident, buf.len() as u64))
                },
            )
            .collect();
        let (mut resident, mut read) = (0u64, 0u64);
        for t in totals {
            let (r, z) = t?;
            resident += r;
            read += z;
        }
        drop(dst);
        std::fs::rename(&tmp, out)?;
        let s = |a: &AtomicU64| a.load(Ordering::Relaxed) as f64 / 1e9;
        Ok(ActivateStats {
            file_mb: size >> 20,
            resident_mb: resident >> 20,
            read_mb: read >> 20,
            seconds: t0.elapsed().as_secs_f64(),
            read_s: s(&read_ns),
            decompress_s: s(&decompress_ns),
            copy_s: s(&copy_ns),
        })
    }
}

/// Check a memory file against its map: every chunk must hash to the map's
/// entry (zero chunks to all zeros). Returns the number of bad chunks.
pub fn verify(map: &Path, file: &Path) -> Result<u64> {
    let m = std::fs::read(map).with_context(|| format!("opening {}", map.display()))?;
    if m.len() < 28 || &m[..8] != MAGIC {
        bail!("{} is not a memory map", map.display());
    }
    let chunk = u32::from_le_bytes(m[8..12].try_into().unwrap()) as usize;
    let size = u64::from_le_bytes(m[12..20].try_into().unwrap());
    let f = File::open(file)?;
    if f.metadata()?.len() != size {
        bail!("{} is not {size} bytes", file.display());
    }
    // pread, not mmap: a read fault on a tmpfs hole would allocate a page.
    let bad = m[28..]
        .par_chunks_exact(32)
        .enumerate()
        .map_init(
            || vec![0u8; chunk],
            |buf, (i, h)| -> Result<bool> {
                let off = i as u64 * chunk as u64;
                let data = &mut buf[..(size - off).min(chunk as u64) as usize];
                f.read_exact_at(data, off)?;
                Ok(if *h == ZERO { data.iter().any(|b| *b != 0) } else { blake3::hash(data).as_bytes() != h })
            },
        )
        .collect::<Result<Vec<bool>>>()?
        .into_iter()
        .filter(|b| *b)
        .count();
    Ok(bad as u64)
}

fn is_hugetlbfs(dir: &Path) -> Result<bool> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid C string and st a properly sized out-parameter.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("statfs {}", dir.display()));
    }
    Ok(st.f_type as i64 == libc::HUGETLBFS_MAGIC as i64)
}
