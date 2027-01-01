//! Content-addressed artifacts (composefs).
//!
//! An artifact no longer needs its own image with all file contents. It is a
//! small erofs *metadata image* (directory tree, owners, modes, xattrs) whose
//! regular files are overlayfs metacopy entries redirecting to
//! `<aa>/<rest of sha256>` in an *object pack*. A pack is a plain erofs image
//! holding one file per content hash. Every content is stored in exactly one
//! pack, so `steamclient.so`, the Debian base of the runtimes or a game's
//! unchanged files after an update exist once per store, on disk and in the
//! host page cache.
//!
//! ```text
//! <root>/metas/<sha256>.cfs      metadata image (mkcomposefs --from-file)
//! <root>/packs/<sha256>.erofs    object pack
//! <root>/packs/<sha256>.objects  hashes in that pack, one per line
//! ```
//!
//! The guest mounts `overlay -o ro,lowerdir=<meta>::<pack>::<pack>...` (data-only
//! lower layers, Linux >= 6.5). Packs can be reorganized without touching any
//! metadata image, because a redirect names a hash, not a pack.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::seal::{sha256_file, Owner};
use crate::store::Store;

/// Files up to this size are stored inline in the metadata image.
const INLINE_MAX: u64 = 64;

/// Contents of one pack at most, before compression. mkfs.erofs spools what it reads, so a
/// pack needs up to twice this much free disk while it is written.
const PACK_MAX: u64 = 8 << 30;

/// One fixed modification time for every file (2023-11-14), so images stay
/// reproducible. Not 0: Unturned refuses a steamclient.so older than its
/// 2021 redist date and then loops on a NullReferenceException.
pub const MTIME: u64 = 1_700_000_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cfs {
    /// sha256 of the metadata image.
    pub meta: String,
    pub meta_size: u64,
    /// Packs holding every object the artifact references.
    pub packs: Vec<String>,
    pub objects: u64,
    /// Bytes this artifact added to the store (its objects not found in any pack).
    pub new_bytes: u64,
}

impl Store {
    pub fn meta_path(&self, sha: &str) -> PathBuf {
        self.root.join("metas").join(format!("{sha}.cfs"))
    }

    pub fn pack_path(&self, sha: &str) -> PathBuf {
        self.root.join("packs").join(format!("{sha}.erofs"))
    }
}

/// A name part that is unique per call, so concurrent builds in one process
/// never share a temporary file.
pub fn uniq() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!("{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// Which pack holds each object.
pub struct PackIndex {
    pub owner: HashMap<String, String>,
}

impl PackIndex {
    pub fn load(store: &Store) -> Result<Self> {
        let dir = store.root.join("packs");
        std::fs::create_dir_all(&dir)?;
        let mut owner = HashMap::new();
        for e in std::fs::read_dir(&dir)? {
            let p = e?.path();
            if p.extension().is_some_and(|x| x == "objects") {
                let pack = p.file_stem().unwrap().to_string_lossy().into_owned();
                for line in std::fs::read_to_string(&p)?.lines() {
                    owner.insert(line.to_string(), pack.clone());
                }
            }
        }
        Ok(Self { owner })
    }
}

/// One regular file's content: where to read it and its hash.
#[derive(Clone)]
struct Object {
    hash: String,
    size: u64,
    src: PathBuf,
}

/// The tree of one artifact as a composefs dump file, plus its objects.
pub struct Tree {
    dump: String,
    objects: Vec<Object>,
}

/// Walk `root` into dump lines. `known` maps relative paths to sha256 (from
/// the artifact's files.json) so a conversion does not hash everything twice.
pub fn scan(root: &Path, owner: &Owner, skip: &[&str], known: Option<&HashMap<String, (u64, String)>>) -> Result<Tree> {
    let mut dump = String::new();
    let mut objects = Vec::new();
    let walk = walkdir::WalkDir::new(root).sort_by_file_name().into_iter().filter_entry(|e| {
        let rel = e.path().strip_prefix(root).unwrap_or(e.path());
        !rel.components().next().is_some_and(|c| skip.contains(&c.as_os_str().to_string_lossy().as_ref()))
    });
    for entry in walk {
        let entry = entry?;
        let rel = entry.path().strip_prefix(root)?;
        let meta = std::fs::symlink_metadata(entry.path())?;
        let ft = meta.file_type();
        let (uid, gid) = match owner {
            Owner::Force(u, g) => (*u, *g),
            Owner::Keep => (meta.uid(), meta.gid()),
        };
        let path = format!("/{}", rel.to_string_lossy());
        let (mut size, mut payload, mut content) = (0u64, "-".to_string(), "-".to_string());
        if ft.is_file() {
            size = meta.len();
            if size > INLINE_MAX {
                let rel_s = rel.to_string_lossy();
                let hash = match known.and_then(|k| k.get(rel_s.as_ref())) {
                    Some((s, h)) if *s == size => h.clone(),
                    _ => sha256_file(entry.path())?,
                };
                payload = format!("{}/{}", &hash[..2], &hash[2..]);
                objects.push(Object { hash, size, src: entry.path().to_path_buf() });
            } else if size > 0 {
                content = escape(&std::fs::read(entry.path())?);
            }
        } else if ft.is_symlink() {
            let target = std::fs::read_link(entry.path())?;
            let bytes = target.as_os_str().as_encoded_bytes();
            size = bytes.len() as u64;
            payload = escape(bytes);
        }
        let rdev = if ft.is_block_device() || ft.is_char_device() { meta.rdev() } else { 0 };
        // nlink 1 throughout: hardlinks become separate entries for the same
        // object, and 1 on a directory tells `find` not to trust the count.
        let mut line = format!(
            "{} {size} {:o} 1 {uid} {gid} {rdev} {MTIME}.0 {payload} {content} -",
            escape(path.as_bytes()),
            meta.mode()
        );
        for (k, v) in xattrs(entry.path())? {
            line.push(' ');
            line.push_str(&escape_xattr(&k));
            line.push('=');
            line.push_str(&escape_xattr(&v));
        }
        dump.push_str(&line);
        dump.push('\n');
    }
    Ok(Tree { dump, objects })
}

fn xattrs(path: &Path) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut out = Vec::new();
    let Ok(names) = xattr::list(path) else { return Ok(out) };
    for name in names {
        let name_b = name.as_encoded_bytes().to_vec();
        // Overlay's own attributes are never part of an artifact.
        if name_b.starts_with(b"trusted.overlay.") || name_b.starts_with(b"user.overlay.") {
            continue;
        }
        if let Some(v) = xattr::get(path, &name)? {
            out.push((name_b, v));
        }
    }
    out.sort();
    Ok(out)
}

/// composefs-dump(5) escaping: everything but printable ASCII as \xNN, and a
/// lone "-" (which means "empty") escaped too.
fn escape(bytes: &[u8]) -> String {
    if bytes == b"-" {
        return "\\x2d".into();
    }
    let mut s = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_graphic() && b != b'\\' {
            s.push(b as char);
        } else {
            s.push_str(&format!("\\x{b:02x}"));
        }
    }
    s
}

fn escape_xattr(bytes: &[u8]) -> String {
    escape(bytes).replace('=', "\\x3d")
}

/// Store the objects of `tree` that no pack has yet as one new pack, then
/// write its metadata image. Returns the composefs description.
pub fn commit(store: &Store, tree: &Tree) -> Result<Cfs> {
    commit_in(store, tree, false, PACK_MAX)
}

/// `commit` that deletes each source file as soon as its pack is written, so a large
/// game needs little more disk than its own size. The tree is unusable afterwards.
pub fn commit_consuming(store: &Store, tree: &Tree) -> Result<Cfs> {
    commit_in(store, tree, true, PACK_MAX)
}

fn commit_in(store: &Store, tree: &Tree, consume: bool, pack_max: u64) -> Result<Cfs> {
    let mut index = PackIndex::load(store)?;
    let mut fresh: BTreeMap<&str, &Object> = BTreeMap::new();
    for o in &tree.objects {
        if !index.owner.contains_key(&o.hash) {
            fresh.insert(&o.hash, o);
        }
    }
    let new_bytes = fresh.values().map(|o| o.size).sum();
    let mut sources: HashMap<&str, Vec<&Path>> = HashMap::new();
    if consume {
        for o in &tree.objects {
            sources.entry(&o.hash).or_default().push(&o.src);
        }
    }
    let discard = |sources: &mut HashMap<&str, Vec<&Path>>, hash: &str| -> Result<()> {
        for p in sources.remove(hash).unwrap_or_default() {
            std::fs::remove_file(p).with_context(|| format!("deleting {}", p.display()))?;
        }
        Ok(())
    };
    for o in &tree.objects {
        if index.owner.contains_key(&o.hash) {
            discard(&mut sources, &o.hash)?;
        }
    }
    let mut groups: Vec<(u64, Vec<&Object>)> = Vec::new();
    for o in fresh.into_values() {
        match groups.last_mut() {
            Some((size, group)) if *size + o.size <= pack_max => {
                *size += o.size;
                group.push(o);
            }
            _ => groups.push((o.size, vec![o])),
        }
    }
    for (_, group) in groups {
        let pack = write_pack(store, group.iter().copied())?;
        for o in group {
            index.owner.insert(o.hash.clone(), pack.clone());
            discard(&mut sources, &o.hash)?;
        }
    }
    let packs: BTreeSet<String> = tree.objects.iter().map(|o| index.owner[&o.hash].clone()).collect();
    let (meta, meta_size) = write_meta(store, &tree.dump)?;
    Ok(Cfs {
        meta,
        meta_size,
        packs: packs.into_iter().collect(),
        objects: tree.objects.iter().map(|o| &o.hash).collect::<BTreeSet<_>>().len() as u64,
        new_bytes,
    })
}

/// Seal objects into `packs/<sha256>.erofs`, streamed as a tarball into
/// mkfs.erofs so no copy of the objects lands on disk.
fn write_pack<'a>(store: &Store, objects: impl Iterator<Item = &'a Object>) -> Result<String> {
    let objects: Vec<&Object> = objects.collect();
    // Jars, zips and media are compressed already: lz4hc would spend seconds
    // on them (a 60 MB server jar) and save nothing, and a plain pack is read
    // without a decompression step on the node.
    let compress = !objects.iter().all(|o| already_compressed(&o.src));
    let dir = store.root.join("packs");
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".building-{}.erofs", uniq()));
    let mut mkfs = Command::new(std::env::var("PALLET_MKFS_EROFS").unwrap_or_else(|_| "mkfs.erofs".into()));
    mkfs.arg("--tar=f");
    if compress {
        mkfs.arg("-zlz4hc")
            // Inline compressed tails: 2 % smaller on the java-25 objects, no slower.
            .arg("-Eztailpacking");
    }
    let mut child = mkfs
        .arg("-T0")
        .arg(&tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("running mkfs.erofs")?;
    let mut list = String::new();
    let mut dirs = BTreeSet::new();
    let stdin = child.stdin.take().unwrap();
    // mkfs.erofs parses every numeric field, so none may stay NUL-filled.
    let header = |kind: tar::EntryType, mode: u32, size: u64| -> Result<tar::Header> {
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(kind);
        h.set_mode(mode);
        h.set_size(size);
        h.set_mtime(0);
        h.set_uid(0);
        h.set_gid(0);
        h.set_device_major(0)?;
        h.set_device_minor(0)?;
        Ok(h)
    };
    let written = (|| -> Result<()> {
        let mut tar = tar::Builder::new(std::io::BufWriter::with_capacity(1 << 20, stdin));
        for o in objects {
            let d = &o.hash[..2];
            if dirs.insert(d.to_string()) {
                let mut h = header(tar::EntryType::Directory, 0o755, 0)?;
                tar.append_data(&mut h, format!("{d}/"), std::io::empty())?;
            }
            let f = std::fs::File::open(&o.src).with_context(|| format!("reading {}", o.src.display()))?;
            if f.metadata()?.len() != o.size {
                bail!("{} changed while packing", o.src.display());
            }
            let mut h = header(tar::EntryType::Regular, 0o644, o.size)?;
            tar.append_data(&mut h, format!("{d}/{}", &o.hash[2..]), f)?;
            list.push_str(&o.hash);
            list.push('\n');
        }
        tar.into_inner()?.flush()?;
        Ok(())
    })();
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp);
        bail!("mkfs.erofs --tar failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let sha = sha256_file(&tmp)?;
    std::fs::write(dir.join(format!("{sha}.objects")), list)?;
    std::fs::rename(&tmp, store.pack_path(&sha))?;
    tracing::info!(pack = %&sha[..12], size = std::fs::metadata(store.pack_path(&sha))?.len(), "pack written");
    Ok(sha)
}

fn already_compressed(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("jar" | "zip" | "gz" | "tgz" | "xz" | "zst" | "bz2")
    )
}

fn write_meta(store: &Store, dump: &str) -> Result<(String, u64)> {
    let dir = store.root.join("metas");
    std::fs::create_dir_all(&dir)?;
    let src = dir.join(format!(".dump-{}", uniq()));
    let tmp = dir.join(format!(".building-{}.cfs", uniq()));
    std::fs::write(&src, dump)?;
    let out = Command::new(std::env::var("PALLET_MKCOMPOSEFS").unwrap_or_else(|_| "mkcomposefs".into()))
        .arg("--from-file")
        .arg(&src)
        .arg(&tmp)
        .output()
        .context("running mkcomposefs (install composefs)")?;
    let _ = std::fs::remove_file(&src);
    if !out.status.success() {
        bail!("mkcomposefs failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let sha = sha256_file(&tmp)?;
    let size = std::fs::metadata(&tmp)?.len();
    std::fs::rename(&tmp, store.meta_path(&sha))?;
    Ok((sha, size))
}

/// A read-only mount that goes away with the value.
pub struct Mount(pub PathBuf);

impl Mount {
    pub fn erofs(image: &Path, at: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&at)?;
        run_mount(&["-t", "erofs", "-o", "ro,loop", &image.to_string_lossy(), &at.to_string_lossy()])?;
        Ok(Self(at))
    }

    /// The artifact as the guest sees it: metadata image over its packs.
    pub fn composed(meta: &Mount, packs: &[Mount], at: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&at)?;
        let mut lower = meta.0.to_string_lossy().into_owned();
        for p in packs {
            lower.push_str("::");
            lower.push_str(&p.0.to_string_lossy());
        }
        let opts = format!("ro,lowerdir={lower},metacopy=on,redirect_dir=on");
        run_mount(&["-t", "overlay", "overlay", "-o", &opts, &at.to_string_lossy()])?;
        Ok(Self(at))
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        let _ = Command::new("umount").arg(&self.0).status();
        let _ = std::fs::remove_dir(&self.0);
    }
}

fn run_mount(args: &[&str]) -> Result<()> {
    let out = Command::new("mount").args(args).output().context("running mount")?;
    if !out.status.success() {
        bail!("mount {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Hashes recorded at seal time, keyed by relative path.
pub fn known_hashes(store: &Store, id: &str) -> Result<HashMap<String, (u64, String)>> {
    #[derive(Deserialize)]
    struct F {
        path: String,
        size: u64,
        sha256: String,
    }
    let p = store.files_path(id);
    if !p.exists() {
        return Ok(HashMap::new());
    }
    let files: Vec<F> = serde_json::from_slice(&std::fs::read(p)?)?;
    Ok(files.into_iter().map(|f| (f.path, (f.size, f.sha256))).collect())
}

/// Compare the composed view of `cfs` with `expected` (the dump of the
/// source). Every file is read and hashed again, so a match means the
/// artifact is reproduced exactly: tree, owners, modes, xattrs and contents.
pub fn verify(store: &Store, cfs: &Cfs, expected: &Tree, scratch: &Path) -> Result<()> {
    let meta = Mount::erofs(&store.meta_path(&cfs.meta), scratch.join("meta"))?;
    let packs: Vec<Mount> = cfs
        .packs
        .iter()
        .enumerate()
        .map(|(i, p)| Mount::erofs(&store.pack_path(p), scratch.join(format!("pack{i}"))))
        .collect::<Result<_>>()?;
    let view = Mount::composed(&meta, &packs, scratch.join("view"))?;
    let got = scan(&view.0, &Owner::Keep, &[], None)?;
    drop(view);
    if got.dump != expected.dump {
        let a: Vec<&str> = expected.dump.lines().collect();
        let b: Vec<&str> = got.dump.lines().collect();
        let first = a.iter().zip(&b).find(|(x, y)| x != y);
        bail!("composed view differs from source ({} vs {} entries), first difference: {:?}", a.len(), b.len(), first);
    }
    Ok(())
}

/// Give existing erofs artifacts a composefs form. Objects found in two or
/// more of them go into one shared pack first, so a game does not need
/// another game's pack just for `steamclient.so`. Each artifact is verified
/// against its image before its manifest changes; `drop_image` then deletes
/// the image, unless a running VM still has it attached.
pub fn convert(store: &Store, ids: &[String], drop_image: bool) -> Result<()> {
    let scratch = store.root.join("tmp").join(format!("convert-{}", std::process::id()));
    std::fs::create_dir_all(&scratch)?;
    let mut todo = Vec::new();
    for id in ids {
        let m = store.manifest(id)?.with_context(|| format!("no artifact {id}"))?;
        if m.cfs.is_some() {
            tracing::info!(id = %&id[..12], key = %m.key, "already converted");
        } else if !store.image_path(id).exists() {
            tracing::warn!(id = %&id[..12], key = %m.key, "image missing, skipped");
        } else {
            todo.push(m);
        }
    }
    // Smallest first: dropped images free room for the bigger packs.
    todo.sort_by_key(|m| m.image.size);
    let known: Vec<HashMap<String, (u64, String)>> = todo.iter().map(|m| known_hashes(store, &m.id)).collect::<Result<_>>()?;

    struct Seen {
        size: u64,
        first: usize,
        path: String,
        count: usize,
        last: usize,
    }
    let index = PackIndex::load(store)?;
    let mut seen: HashMap<&str, Seen> = HashMap::new();
    for (i, k) in known.iter().enumerate() {
        for (path, (size, hash)) in k {
            if *size <= INLINE_MAX || index.owner.contains_key(hash) {
                continue;
            }
            let e = seen.entry(hash).or_insert(Seen { size: *size, first: i, path: path.clone(), count: 0, last: usize::MAX });
            if e.last != i {
                e.count += 1;
                e.last = i;
            }
        }
    }
    let shared: Vec<(&str, &Seen)> = seen.iter().filter(|(_, s)| s.count >= 2).map(|(h, s)| (*h, s)).collect();
    if !shared.is_empty() {
        let bytes: u64 = shared.iter().map(|(_, s)| s.size).sum();
        tracing::info!(objects = shared.len(), bytes, "writing shared pack");
        let mut mounts: BTreeMap<usize, Mount> = BTreeMap::new();
        for (_, s) in &shared {
            if !mounts.contains_key(&s.first) {
                let id = &todo[s.first].id;
                mounts.insert(s.first, Mount::erofs(&store.image_path(id), scratch.join(format!("src{}", s.first)))?);
            }
        }
        let mut objects: Vec<Object> = shared
            .iter()
            .map(|(h, s)| Object { hash: h.to_string(), size: s.size, src: mounts[&s.first].0.join(&s.path) })
            .collect();
        objects.sort_by(|a, b| a.hash.cmp(&b.hash));
        write_pack(store, objects.iter())?;
    }

    for m in &todo {
        let image = store.image_path(&m.id);
        let need = m.image.size + (256 << 20);
        let free = free_bytes(&store.root)?;
        if free < need {
            bail!("{} needs about {} MB free for its pack, {} MB left; stopping", m.key, need >> 20, free >> 20);
        }
        // Hash every file from the image itself (not files.json), so the
        // verification below compares against the real contents.
        let src = Mount::erofs(&image, scratch.join("src"))?;
        let tree = scan(&src.0, &Owner::Keep, &[], None)?;
        let cfs = commit(store, &tree)?;
        drop(src);
        verify(store, &cfs, &tree, &scratch).with_context(|| format!("verifying {}", m.key))?;
        let mut m2 = m.clone();
        tracing::info!(
            key = %m.key, kind = ?m.kind, image_mb = m.image.size >> 20, meta_kb = cfs.meta_size >> 10,
            new_mb = cfs.new_bytes >> 20, packs = cfs.packs.len(), "converted and verified"
        );
        m2.cfs = Some(cfs);
        crate::store::write_json(&store.manifest_path(&m.id), &m2)?;
        if drop_image {
            if attached(&image) {
                tracing::info!(key = %m.key, "image attached to a running VM, kept");
            } else {
                std::fs::remove_file(&image)?;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&scratch);
    Ok(())
}

fn free_bytes(path: &Path) -> Result<u64> {
    let out = Command::new("df").arg("--output=avail").arg("-B1").arg(path).output()?;
    String::from_utf8_lossy(&out.stdout).lines().nth(1).and_then(|l| l.trim().parse().ok()).context("df")
}

/// Whether a running process (cloud-hypervisor) names this file on its command line.
fn attached(image: &Path) -> bool {
    let needle = image.to_string_lossy().into_owned();
    let Ok(procs) = std::fs::read_dir("/proc") else { return true };
    procs.flatten().any(|p| {
        std::fs::read(p.path().join("cmdline")).is_ok_and(|c| String::from_utf8_lossy(&c).contains(&needle))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_packs_and_deletes_what_is_packed() {
        let tool = std::env::var("PALLET_MKFS_EROFS").unwrap_or_else(|_| "mkfs.erofs".into());
        if Command::new(tool).arg("--version").output().is_err() || Command::new("mkcomposefs").arg("--version").output().is_err() {
            eprintln!("skipped: needs mkfs.erofs and mkcomposefs");
            return;
        }
        let root = std::env::temp_dir().join(format!("pallet-cas-{}", uniq()));
        let (one, two) = (root.join("one"), root.join("two"));
        for d in [&one, &two] {
            std::fs::create_dir_all(d.join("sub")).unwrap();
            for i in 0..10u8 {
                std::fs::write(d.join(format!("f{i}")), vec![i; 1000]).unwrap();
            }
            std::fs::write(d.join("sub/same-as-f0"), vec![0u8; 1000]).unwrap();
            std::fs::write(d.join("tiny"), "x").unwrap();
        }
        let scan = |d: &Path| scan(d, &Owner::Force(1000, 1000), &[], None).unwrap();
        let store = |n: &str| {
            let s = Store { root: root.join(n) };
            std::fs::create_dir_all(&s.root).unwrap();
            s
        };
        let (split, whole) = (store("split"), store("whole"));
        let kept = commit(&whole, &scan(&two)).unwrap();
        assert_eq!(kept.packs.len(), 1);
        assert!(two.join("f3").is_file() && two.join("sub/same-as-f0").is_file());

        let cfs = commit_in(&split, &scan(&one), true, 3000).unwrap();
        assert_eq!((cfs.packs.len(), cfs.objects, cfs.new_bytes), (4, 10, 10_000));
        // The image names contents, not packs, so the split does not change it.
        assert_eq!(cfs.meta, kept.meta);
        let left: Vec<_> = walkdir::WalkDir::new(&one).into_iter().flatten().filter(|e| e.file_type().is_file()).map(|e| e.file_name().to_owned()).collect();
        assert_eq!(left, ["tiny"]);
        assert_eq!(PackIndex::load(&split).unwrap().owner.len(), 10);

        // A second build of the same files needs no new pack.
        let again = commit_consuming(&split, &scan(&two)).unwrap();
        assert_eq!((again.packs, again.new_bytes), (cfs.packs, 0));
        assert!(!two.join("f3").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
