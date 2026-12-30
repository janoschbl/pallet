//! External pager for `memory_restore_mode=external` (patched cloud-hypervisor):
//! the guest resumes at once with empty RAM registered with a userfaultfd, and
//! this process fills it straight from the memory store.
//!
//! - Fault threads serve every page the guest touches: they decompress the
//!   64 KiB chunk holding it and install the whole chunk (UFFDIO_COPY).
//! - Background threads stream the packs in order and install every chunk the
//!   guest has not touched yet; zero chunks get the shared zero page.
//! - Once everything is in place the ranges are unregistered and the pager
//!   exits; until then it also serves pages the guest gave back (balloon).

use crate::memstore::{Codec, Loc, Store};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Instant;

const PAGE: u64 = 4096;
const FAULT_THREADS: usize = 4;

/// Background tuning (env, for experiments): bytes per pread, preads in flight,
/// and a delay before the background fill starts.
struct Tuning {
    segment: u64,
    io_depth: usize,
    delay_ms: u64,
    /// Compressed bytes from the front of the pack order read and decompressed
    /// while cloud-hypervisor starts, installed before the guest resumes.
    preload: u64,
    /// Background threads (decompress + install); 0 = one per CPU.
    threads: usize,
    /// On a fault, also install this many chunks that follow it in pack order
    /// (the guest likely needs them next), read with the same pread.
    fault_ahead: usize,
}

impl Tuning {
    fn from_env() -> Tuning {
        let get = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        Tuning {
            segment: get("PALLET_PAGER_SEGMENT_KB", 512) << 10,
            io_depth: get("PALLET_PAGER_IO_DEPTH", 2) as usize,
            delay_ms: get("PALLET_PAGER_DELAY_MS", 0),
            preload: get("PALLET_PAGER_PRELOAD_MB", 64) << 20,
            threads: get("PALLET_PAGER_THREADS", 0) as usize,
            fault_ahead: get("PALLET_PAGER_FAULT_AHEAD", 16) as usize,
        }
    }
}

// userfaultfd ioctls (linux/userfaultfd.h).
const UFFDIO_UNREGISTER: libc::c_ulong = 0x8010_aa01;
const UFFDIO_WAKE: libc::c_ulong = 0x8010_aa02;
const UFFDIO_COPY: libc::c_ulong = 0xc028_aa03;
const UFFDIO_ZEROPAGE: libc::c_ulong = 0xc020_aa04;
const UFFD_EVENT_PAGEFAULT: u8 = 0x12;

#[repr(C)]
struct UffdioRange {
    start: u64,
    len: u64,
}

#[repr(C)]
struct UffdioCopy {
    dst: u64,
    src: u64,
    len: u64,
    mode: u64,
    copy: i64,
}

#[repr(C)]
struct UffdioZeropage {
    range: UffdioRange,
    mode: u64,
    zeropage: i64,
}

#[derive(Clone, Copy, Debug)]
struct Range {
    host: u64,
    len: u64,
    /// Offset of the range in the memory file.
    src: u64,
}

#[derive(Debug, serde::Serialize)]
pub struct PagerStats {
    pub connected_after_s: f64,
    /// From the hand-over until every chunk was in place.
    pub filled_s: f64,
    pub faults: u64,
    pub fault_ms_avg: f64,
    pub fault_ms_max: f64,
    pub copied_mb: u64,
    pub zero_mb: u64,
    pub unregistered: bool,
    /// Installing the preloaded front before the guest resumed.
    pub preload_s: f64,
    pub preload_mb: u64,
}

struct Pager {
    uffd: OwnedFd,
    ranges: Vec<Range>,
    chunk: usize,
    size: u64,
    locs: Vec<Option<Loc>>,
    packs: Vec<File>,
    codecs: Vec<Codec>,
    /// Per chunk: 1 once installed (by either path).
    done: Vec<AtomicU8>,
    /// Stored chunks in pack order, and each chunk's index in it.
    order: Vec<(Loc, usize)>,
    order_pos: Vec<u32>,
    gone: AtomicBool,
    finished: AtomicBool,
    faults: AtomicU64,
    /// Faults read from the userfaultfd and not served yet: background
    /// reads wait while there are any, so a fault never queues behind them.
    pending: AtomicU64,
    /// Background preads in flight.
    in_flight: AtomicU64,
    tuning: Tuning,
    t0: Instant,
    fault_ns: AtomicU64,
    fault_ns_max: AtomicU64,
    copied: AtomicU64,
    zeroed: AtomicU64,
    /// (ms since hand-over, chunk) per fault.
    fault_order: Mutex<Vec<(u32, u32)>>,
}

enum Fill {
    Done,
    /// The guest's address space is gone (VM exited).
    Gone,
}

impl Pager {
    fn ioctl<T>(&self, req: libc::c_ulong, arg: &mut T) -> std::io::Result<()> {
        // SAFETY: arg is the struct the request expects, valid for the call.
        if unsafe { libc::ioctl(self.uffd.as_raw_fd(), req, arg as *mut T) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// The pieces of chunk `c` in guest memory: (host address, offset in chunk, length).
    fn pieces(&self, c: usize) -> impl Iterator<Item = (u64, usize, u64)> + '_ {
        let start = c as u64 * self.chunk as u64;
        let end = (start + self.chunk as u64).min(self.size);
        self.ranges.iter().filter_map(move |r| {
            let (s, e) = (start.max(r.src), end.min(r.src + r.len));
            (s < e).then(|| (r.host + (s - r.src), (s - start) as usize, e - s))
        })
    }

    /// Install `len` bytes at `dst` from `src` (None = zero page). Pages that are
    /// present already are skipped.
    fn place(&self, dst: u64, src: Option<&[u8]>, len: u64) -> Result<Fill> {
        let mut at = 0u64;
        let mut page_wise = false;
        while at < len {
            let n = if page_wise { PAGE } else { len - at };
            let r = match src {
                Some(data) => {
                    let mut c = UffdioCopy { dst: dst + at, src: data[at as usize..].as_ptr() as u64, len: n, mode: 0, copy: 0 };
                    let r = self.ioctl(UFFDIO_COPY, &mut c);
                    (r, c.copy)
                }
                None => {
                    let mut z = UffdioZeropage { range: UffdioRange { start: dst + at, len: n }, mode: 0, zeropage: 0 };
                    let r = self.ioctl(UFFDIO_ZEROPAGE, &mut z);
                    (r, z.zeropage)
                }
            };
            match r {
                (Ok(()), _) => at += n,
                (Err(e), done) => match e.raw_os_error() {
                    // Partly present (a racing fault, or a page the guest gave
                    // back and touched again): skip what is done, then go page by page.
                    Some(libc::EEXIST) => {
                        if done > 0 {
                            at += done as u64;
                        } else if page_wise {
                            at += PAGE;
                        }
                        page_wise = true;
                    }
                    Some(libc::EAGAIN) => {
                        if done > 0 {
                            at += done as u64;
                        }
                    }
                    Some(libc::ESRCH) | Some(libc::ENOENT) => return Ok(Fill::Gone),
                    _ => return Err(e).context("installing guest pages"),
                },
            }
        }
        Ok(Fill::Done)
    }

    fn fill_chunk(&self, c: usize, data: Option<&[u8]>) -> Result<Fill> {
        for (host, off, len) in self.pieces(c) {
            if let Fill::Gone = self.place(host, data.map(|d| &d[off..]), len)? {
                return Ok(Fill::Gone);
            }
        }
        self.done[c].store(1, Ordering::Release);
        Ok(Fill::Done)
    }

    fn decompress(&self, loc: &Loc, src: &[u8], out: &mut [u8], zd: &mut zstd::bulk::Decompressor) -> Result<()> {
        let got = match self.codecs[loc.pack] {
            Codec::Zstd => zd.decompress_to_buffer(src, out)?,
            Codec::Lz4 => lz4::block::decompress_to_buffer(src, Some(out.len() as i32), out)?,
        };
        if got != out.len() {
            bail!("chunk at {} of pack {} is short", loc.offset, loc.pack);
        }
        Ok(())
    }

    fn chunk_of(&self, addr: u64) -> Option<usize> {
        let r = self.ranges.iter().find(|r| addr >= r.host && addr < r.host + r.len)?;
        Some(((r.src + (addr - r.host)) / self.chunk as u64) as usize)
    }

    /// Serve page faults until the fill is finished (and unregistered) or the VM is gone.
    fn fault_loop(&self) -> Result<()> {
        let mut zd = zstd::bulk::Decompressor::new()?;
        let (mut zbuf, mut out) = (Vec::new(), vec![0u8; self.chunk]);
        let mut msgs = [[0u8; 32]; 16];
        loop {
            if self.gone.load(Ordering::Acquire) || self.finished.load(Ordering::Acquire) {
                return Ok(());
            }
            let mut pfd = libc::pollfd { fd: self.uffd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd.
            let n = unsafe { libc::poll(&mut pfd, 1, 50) };
            if n <= 0 {
                continue;
            }
            if pfd.revents & (libc::POLLHUP | libc::POLLERR) != 0 && pfd.revents & libc::POLLIN == 0 {
                self.gone.store(true, Ordering::Release);
                return Ok(());
            }
            // SAFETY: reading whole uffd_msg structs into a buffer of that size.
            let got = unsafe { libc::read(self.uffd.as_raw_fd(), msgs.as_mut_ptr().cast(), std::mem::size_of_val(&msgs)) };
            if got < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e).context("reading userfaultfd");
            }
            if got == 0 {
                self.gone.store(true, Ordering::Release);
                return Ok(());
            }
            let msgs = &msgs[..got as usize / 32];
            self.pending.fetch_add(msgs.len() as u64, Ordering::AcqRel);
            for msg in msgs {
                self.pending.fetch_sub(1, Ordering::AcqRel);
                if msg[0] != UFFD_EVENT_PAGEFAULT {
                    continue;
                }
                let t = Instant::now();
                let addr = u64::from_le_bytes(msg[16..24].try_into().unwrap()) & !(PAGE - 1);
                let Some(c) = self.chunk_of(addr) else {
                    bail!("fault at {addr:#x} outside guest RAM");
                };
                let fill = match self.locs[c] {
                    None => self.fill_chunk(c, None)?,
                    Some(loc) => {
                        // The faulting chunk plus the ones after it in pack order, one pread.
                        let p = self.order_pos[c] as usize;
                        let mut end = p + 1;
                        while end < self.order.len() && end <= p + self.tuning.fault_ahead && self.order[end].0.pack == loc.pack && self.order[end].0.offset >= loc.offset {
                            end += 1;
                        }
                        let last = self.order[end - 1].0;
                        zbuf.resize((last.offset + last.len as u64 - loc.offset) as usize, 0);
                        self.packs[loc.pack].read_exact_at(&mut zbuf, loc.offset)?;
                        let mut fill = Fill::Done;
                        for (k, (l, cc)) in self.order[p..end].iter().enumerate() {
                            if k > 0 && self.done[*cc].load(Ordering::Acquire) != 0 {
                                continue;
                            }
                            let len = ((self.size - *cc as u64 * self.chunk as u64).min(self.chunk as u64)) as usize;
                            self.decompress(l, &zbuf[(l.offset - loc.offset) as usize..][..l.len as usize], &mut out[..len], &mut zd)?;
                            fill = self.fill_chunk(*cc, Some(&out[..len]))?;
                            if let Fill::Gone = fill {
                                break;
                            }
                        }
                        fill
                    }
                };
                if let Fill::Gone = fill {
                    self.gone.store(true, Ordering::Release);
                    return Ok(());
                }
                // The faulting page may have been present already (EEXIST path): wake its waiters.
                let _ = self.ioctl(UFFDIO_WAKE, &mut UffdioRange { start: addr, len: PAGE });
                let ns = t.elapsed().as_nanos() as u64;
                self.faults.fetch_add(1, Ordering::Relaxed);
                self.fault_ns.fetch_add(ns, Ordering::Relaxed);
                self.fault_ns_max.fetch_max(ns, Ordering::Relaxed);
                self.fault_order.lock().unwrap().push((self.t0.elapsed().as_millis() as u32, c as u32));
            }
        }
    }

    /// Install every chunk the guest has not touched yet, in pack order.
    fn background(&self) -> Result<()> {
        let order = &self.order;
        let mut segments: Vec<&[(Loc, usize)]> = Vec::new();
        let mut start = 0;
        for i in 1..=order.len() {
            if i == order.len() || order[i].0.pack != order[start].0.pack || order[i].0.offset + order[i].0.len as u64 - order[start].0.offset > self.tuning.segment {
                segments.push(&order[start..i]);
                start = i;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(self.tuning.delay_ms));
        segments.par_iter().try_for_each_init(
            || (Vec::new(), vec![0u8; self.chunk], zstd::bulk::Decompressor::new()),
            |(buf, out, zd), seg| -> Result<()> {
                if self.gone.load(Ordering::Acquire) {
                    return Ok(());
                }
                if seg.iter().all(|(_, c)| self.done[*c].load(Ordering::Acquire) != 0) {
                    return Ok(());
                }
                let zd = zd.as_mut().map_err(|e| anyhow::anyhow!("zstd: {e}"))?;
                let (first, last) = (&seg[0].0, &seg[seg.len() - 1].0);
                buf.resize((last.offset + last.len as u64 - first.offset) as usize, 0);
                // Keep the disk queue short and yield it to faults.
                loop {
                    if self.pending.load(Ordering::Acquire) == 0 {
                        let n = self.in_flight.fetch_add(1, Ordering::AcqRel);
                        if n < self.tuning.io_depth as u64 {
                            break;
                        }
                        self.in_flight.fetch_sub(1, Ordering::AcqRel);
                    }
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                let read = self.packs[first.pack].read_exact_at(buf, first.offset);
                self.in_flight.fetch_sub(1, Ordering::AcqRel);
                read?;
                // The same stored chunk can fill several positions; decompress it once.
                let mut prev: Option<u64> = None;
                for (loc, c) in seg.iter() {
                    if self.done[*c].load(Ordering::Acquire) != 0 {
                        continue;
                    }
                    let len = ((self.size - *c as u64 * self.chunk as u64).min(self.chunk as u64)) as usize;
                    if prev != Some(loc.offset) || len != self.chunk {
                        let src = &buf[(loc.offset - first.offset) as usize..][..loc.len as usize];
                        self.decompress(loc, src, &mut out[..len], zd)?;
                        prev = Some(loc.offset);
                    }
                    if let Fill::Gone = self.fill_chunk(*c, Some(&out[..len]))? {
                        self.gone.store(true, Ordering::Release);
                        return Ok(());
                    }
                    self.copied.fetch_add(len as u64, Ordering::Relaxed);
                }
                Ok(())
            },
        )?;
        // Zero chunks last, in runs: they map the shared zero page and cost no RAM.
        let mut c = 0;
        while c < self.locs.len() && !self.gone.load(Ordering::Acquire) {
            if self.locs[c].is_some() {
                c += 1;
                continue;
            }
            let run_start = c;
            while c < self.locs.len() && self.locs[c].is_none() {
                c += 1;
            }
            let (s, e) = (run_start as u64 * self.chunk as u64, (c as u64 * self.chunk as u64).min(self.size));
            for r in &self.ranges {
                let (a, b) = (s.max(r.src), e.min(r.src + r.len));
                if a < b {
                    if let Fill::Gone = self.place(r.host + (a - r.src), None, b - a)? {
                        self.gone.store(true, Ordering::Release);
                        return Ok(());
                    }
                }
            }
            for d in &self.done[run_start..c] {
                d.store(1, Ordering::Release);
            }
            self.zeroed.fetch_add(e - s, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Stored chunks with their positions, in pack order.
fn pack_order(locs: &[Option<Loc>]) -> Vec<(Loc, usize)> {
    let mut order: Vec<(Loc, usize)> = locs.iter().enumerate().filter_map(|(c, l)| l.map(|l| (l, c))).collect();
    order.sort_by_key(|(l, _)| (l.pack, l.offset));
    order
}

/// Read and decompress the front of the pack order: (chunk, data) pairs.
fn preload(locs: &[Option<Loc>], packs: &[File], codecs: &[Codec], chunk: usize, size: u64, budget: u64) -> Result<Vec<(usize, Vec<u8>)>> {
    let order = pack_order(locs);
    let mut n = 0;
    let mut bytes = 0u64;
    while n < order.len() && bytes < budget {
        bytes += order[n].0.len as u64;
        n += 1;
    }
    // One pread per run of neighbouring chunks of one pack, at most 1 MiB.
    let mut parts: Vec<&[(Loc, usize)]> = Vec::new();
    let mut start = 0;
    for i in 1..=n {
        if i == n || {
            let (first, prev, cur) = (&order[start].0, &order[i - 1].0, &order[i].0);
            cur.pack != first.pack || cur.offset > prev.offset + prev.len as u64 + (64 << 10) || cur.offset + cur.len as u64 - first.offset > 1 << 20
        } {
            parts.push(&order[start..i]);
            start = i;
        }
    }
    parts
        .par_iter()
        .map_init(zstd::bulk::Decompressor::new, |zd, part| -> Result<Vec<(usize, Vec<u8>)>> {
            let zd = zd.as_mut().map_err(|e| anyhow::anyhow!("zstd: {e}"))?;
            let (first, last) = (&part[0].0, &part[part.len() - 1].0);
            let mut buf = vec![0u8; (last.offset + last.len as u64 - first.offset) as usize];
            packs[first.pack].read_exact_at(&mut buf, first.offset)?;
            part.iter()
                .map(|(loc, c)| {
                    let len = ((size - *c as u64 * chunk as u64).min(chunk as u64)) as usize;
                    let mut out = vec![0u8; len];
                    let src = &buf[(loc.offset - first.offset) as usize..][..loc.len as usize];
                    let got = match codecs[loc.pack] {
                        Codec::Zstd => zd.decompress_to_buffer(src, &mut out[..])?,
                        Codec::Lz4 => lz4::block::decompress_to_buffer(src, Some(len as i32), &mut out)?,
                    };
                    if got != len {
                        bail!("chunk at {} of pack {} is short", loc.offset, loc.pack);
                    }
                    Ok((*c, out))
                })
                .collect()
        })
        .collect::<Result<Vec<_>>>()
        .map(|v| v.into_iter().flatten().collect())
}

/// Receive the userfaultfd and range table from cloud-hypervisor.
fn receive(listener: &UnixListener) -> Result<(std::os::unix::net::UnixStream, OwnedFd, Vec<Range>)> {
    let (stream, _) = listener.accept()?;
    let mut buf = vec![0u8; 16 + 32 * 64];
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    // SAFETY: CMSG_SPACE is a pure size computation.
    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut control = vec![0u8; space];
    // SAFETY: zeroed msghdr is valid; its pointers outlive the call.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    // SAFETY: msg describes valid buffers.
    let n = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if n < 16 || &buf[..8] != b"PLUFFD01" {
        bail!("bad hand-over message from cloud-hypervisor");
    }
    // SAFETY: the kernel filled the control buffer; CMSG_FIRSTHDR checks its length.
    let fd = unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() || (*cmsg).cmsg_type != libc::SCM_RIGHTS {
            bail!("no userfaultfd in the hand-over message");
        }
        OwnedFd::from_raw_fd(std::ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<RawFd>()))
    };
    let count = u64::from_le_bytes(buf[8..16].try_into().unwrap()) as usize;
    if n as usize != 16 + count * 32 {
        bail!("hand-over message has {n} bytes for {count} ranges");
    }
    let ranges = (0..count)
        .map(|i| {
            let f = |k: usize| u64::from_le_bytes(buf[16 + i * 32 + k * 8..][..8].try_into().unwrap());
            if f(3) != PAGE {
                bail!("range {i} has page size {}, only 4 KiB pages are supported", f(3));
            }
            Ok(Range { host: f(0), len: f(1), src: f(2) })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((stream, fd, ranges))
}

/// Listen on `socket`, take over guest RAM from cloud-hypervisor and fill it
/// from the memory store per `map`. Writes stats (and the order in which the
/// guest faulted chunks: u32 LE ms since hand-over and chunk number per
/// fault) next to the socket.
pub fn serve(store: &Store, map: &Path, socket: &Path) -> Result<PagerStats> {
    let (chunk, size, locs, packs) = store.locate(map)?;
    let tuning = Tuning::from_env();
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).with_context(|| format!("binding {}", socket.display()))?;
    let t_listen = Instant::now();
    // Decompress the front of the pack while cloud-hypervisor starts up.
    let (handover, early) = std::thread::scope(|s| {
        let early = s.spawn(|| preload(&locs, &packs, &store.codecs, chunk, size, tuning.preload));
        (receive(&listener), early.join())
    });
    let (mut stream, uffd, ranges) = handover?;
    let early = early.map_err(|_| anyhow::anyhow!("preload panicked"))??;
    let t0 = Instant::now();
    if ranges.iter().map(|r| r.len).sum::<u64>() != size {
        bail!("guest RAM ranges do not add up to the memory file size {size}");
    }
    let order = pack_order(&locs);
    let mut order_pos = vec![u32::MAX; locs.len()];
    for (i, (_, c)) in order.iter().enumerate() {
        order_pos[*c] = i as u32;
    }
    let pager = Pager {
        order,
        order_pos,
        uffd,
        ranges,
        chunk,
        size,
        done: (0..locs.len()).map(|_| AtomicU8::new(0)).collect(),
        locs,
        packs,
        codecs: store.codecs.clone(),
        gone: AtomicBool::new(false),
        finished: AtomicBool::new(false),
        faults: AtomicU64::new(0),
        pending: AtomicU64::new(0),
        in_flight: AtomicU64::new(0),
        tuning,
        t0,
        fault_ns: AtomicU64::new(0),
        fault_ns_max: AtomicU64::new(0),
        copied: AtomicU64::new(0),
        zeroed: AtomicU64::new(0),
        fault_order: Mutex::new(Vec::new()),
    };
    let early_mb = early.iter().map(|(_, d)| d.len() as u64).sum::<u64>() >> 20;
    early.par_iter().try_for_each(|(c, data)| -> Result<()> {
        pager.fill_chunk(*c, Some(data))?;
        pager.copied.fetch_add(data.len() as u64, Ordering::Relaxed);
        Ok(())
    })?;
    drop(early);
    let preload_s = t0.elapsed().as_secs_f64();
    stream.write_all(&[1])?;

    let mut filled_s = 0.0;
    let mut unregistered = false;
    std::thread::scope(|s| -> Result<()> {
        let faulters: Vec<_> = (0..FAULT_THREADS).map(|_| s.spawn(|| pager.fault_loop())).collect();
        let bg = rayon::ThreadPoolBuilder::new()
            .num_threads(pager.tuning.threads)
            .build()
            .map_err(anyhow::Error::from)
            .and_then(|pool| pool.install(|| pager.background()));
        filled_s = t0.elapsed().as_secs_f64();
        if bg.is_ok() && !pager.gone.load(Ordering::Acquire) {
            // Everything is in place: stop intercepting, the guest's RAM is ordinary memory now.
            unregistered = pager.ranges.iter().all(|r| pager.ioctl(UFFDIO_UNREGISTER, &mut UffdioRange { start: r.host, len: r.len }).is_ok());
            if unregistered {
                pager.finished.store(true, Ordering::Release);
            }
        }
        let report = |stats: &PagerStats| {
            let dir = socket.parent().unwrap_or(Path::new("."));
            let _ = std::fs::write(dir.join("pager.json"), serde_json::to_vec_pretty(stats).unwrap_or_default());
            let order = pager.fault_order.lock().unwrap();
            let _ = std::fs::write(dir.join("pager-faults.bin"), order.iter().flat_map(|(t, c)| [t.to_le_bytes(), c.to_le_bytes()]).flatten().collect::<Vec<u8>>());
        };
        report(&stats(&pager, t_listen, t0, filled_s, unregistered, preload_s, early_mb));
        // Without unregistering, keep serving (pages the guest hands back and
        // touches again) until the VM exits.
        for f in faulters {
            f.join().map_err(|_| anyhow::anyhow!("fault thread panicked"))??;
        }
        bg
    })?;
    Ok(stats(&pager, t_listen, t0, filled_s, unregistered, preload_s, early_mb))
}

fn stats(p: &Pager, t_listen: Instant, t0: Instant, filled_s: f64, unregistered: bool, preload_s: f64, preload_mb: u64) -> PagerStats {
    let faults = p.faults.load(Ordering::Relaxed);
    PagerStats {
        connected_after_s: (t0 - t_listen).as_secs_f64(),
        filled_s,
        faults,
        fault_ms_avg: p.fault_ns.load(Ordering::Relaxed) as f64 / faults.max(1) as f64 / 1e6,
        fault_ms_max: p.fault_ns_max.load(Ordering::Relaxed) as f64 / 1e6,
        copied_mb: p.copied.load(Ordering::Relaxed) >> 20,
        zero_mb: p.zeroed.load(Ordering::Relaxed) >> 20,
        unregistered,
        preload_s,
        preload_mb,
    }
}
