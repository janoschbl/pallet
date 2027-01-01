//! Turning a staged directory into an immutable, content-addressed image.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use crate::store::{ImageRef, Store};

#[derive(Serialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub mode: String,
    pub sha256: String,
}

pub struct Sealed {
    pub image: ImageRef,
    pub files: u64,
    pub bytes: u64,
    pub cfs: Option<crate::cas::Cfs>,
}

/// New builds are sealed as metadata image plus shared object packs (see
/// `cas`); `PALLET_FORMAT=erofs` seals one self-contained erofs image instead.
pub fn cfs_enabled() -> bool {
    std::env::var("PALLET_FORMAT").map_or(true, |f| f != "erofs")
}

/// Per-game build adjustments, loaded from `profiles/<key>.toml`.
///
/// Many servers write into their own install dir on first start (Paperclip
/// unpacking itself, Palworld copying steamclient.so). Doing those steps once
/// here keeps program code off the per-server data disk.
#[derive(Debug, Default, Deserialize)]
pub struct Profile {
    #[serde(default)]
    pub writable: Vec<String>,
    /// Extra pinned downloads placed into the image (e.g. plugin modules).
    #[serde(default)]
    pub file: Vec<ExtraFile>,
    /// Extra pinned archives unpacked next to the game (e.g. missions the publisher ships apart).
    #[serde(default)]
    pub extra: Vec<ExtraArchive>,
    #[serde(default)]
    pub fixup: Vec<Fixup>,
}

#[derive(Debug, Deserialize)]
pub struct ExtraFile {
    pub url: String,
    pub sha256: String,
    pub to: String,
}

#[derive(Debug, Deserialize)]
pub struct ExtraArchive {
    pub url: String,
    pub sha256: String,
    /// `tar_gz`, `tar_xz`, `tar`, `zip`, or `file` for a single file.
    pub archive: String,
    /// A new folder in the image, or the path of the single file.
    pub into: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fixup {
    Copy { from: String, to: String },
    Move { from: String, to: String },
    Chmod { path: String, mode: String },
    Mkdir { path: String },
    Remove { path: String },
    Write { path: String, content: String },
}

impl Profile {
    pub fn load(dir: &Path, key: &str) -> Result<Self> {
        let path = dir.join(format!("{key}.toml"));
        if !path.exists() {
            return Ok(Self::default());
        }
        toml::from_str(&std::fs::read_to_string(&path)?)
            .with_context(|| format!("parsing {}", path.display()))
    }

    pub fn apply(&self, root: &Path) -> Result<()> {
        let inside = |p: &str| -> Result<std::path::PathBuf> {
            if p.split('/').any(|c| c == "..") || p.starts_with('/') {
                bail!("fixup path escapes the image: {p}");
            }
            Ok(root.join(p))
        };
        for step in &self.fixup {
            match step {
                Fixup::Copy { from, to } => {
                    let to = inside(to)?;
                    if let Some(parent) = to.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::copy(inside(from)?, &to).with_context(|| format!("fixup copy {from}"))?;
                }
                Fixup::Move { from, to } => {
                    let to = inside(to)?;
                    if let Some(parent) = to.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::rename(inside(from)?, &to).with_context(|| format!("fixup move {from}"))?;
                }
                Fixup::Chmod { path, mode } => {
                    let mode = u32::from_str_radix(mode, 8)?;
                    std::fs::set_permissions(inside(path)?, std::fs::Permissions::from_mode(mode))?;
                }
                Fixup::Mkdir { path } => std::fs::create_dir_all(inside(path)?)?,
                Fixup::Write { path, content } => {
                    let p = inside(path)?;
                    if let Some(parent) = p.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(p, content)?;
                }
                Fixup::Remove { path } => {
                    let p = inside(path)?;
                    if p.is_dir() {
                        std::fs::remove_dir_all(p)?;
                    } else if p.exists() {
                        std::fs::remove_file(p)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Hashes already known for a file, keyed by (device, inode, size, mtime). A
/// download hashed while streaming is linked into staging under another name;
/// the key follows the inode, so sealing does not read it again.
static HASHES: std::sync::Mutex<Option<std::collections::HashMap<(u64, u64, u64, i64), String>>> = std::sync::Mutex::new(None);

fn hash_key(path: &Path) -> Option<(u64, u64, u64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some((m.dev(), m.ino(), m.len(), m.mtime_nsec() + m.mtime() * 1_000_000_000))
}

pub fn remember_hash(path: &Path, sha: &str) {
    if let Some(key) = hash_key(path) {
        HASHES.lock().unwrap().get_or_insert_with(Default::default).insert(key, sha.to_string());
    }
}

pub fn sha256_file(path: &Path) -> Result<String> {
    if let Some(sha) = hash_key(path).and_then(|k| HASHES.lock().unwrap().as_ref().and_then(|h| h.get(&k).cloned())) {
        return Ok(sha);
    }
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Who owns the files inside a sealed image.
pub enum Owner {
    /// Keep the staged ownership (runtimes flattened from OCI images).
    Keep,
    /// Force one uid/gid. Game images belong to the `container` user (1000),
    /// as `/home/container` does in the Pterodactyl containers.
    Force(u32, u32),
}

/// Seal `dir` into `<store>/images/<sha256>.erofs` and write the file list.
/// `skip` names top-level entries that stay out of the image (e.g. SteamCMD's
/// own `steamapps` bookkeeping).
pub fn seal(store: &Store, dir: &Path, owner: Owner, skip: &[&str]) -> Result<Sealed> {
    seal_in(store, dir, owner, skip, &[], false)
}

/// `seal` that deletes `dir` while it goes, which halves the disk a large game needs.
pub fn seal_consuming(store: &Store, dir: &Path, owner: Owner, skip: &[&str]) -> Result<Sealed> {
    let sealed = seal_in(store, dir, owner, skip, &[], true);
    // Also after an error: a half-deleted folder must not pass for a finished download.
    let gone = std::fs::remove_dir_all(dir);
    let sealed = sealed?;
    gone?;
    Ok(sealed)
}

/// `seal` with extra mkfs.erofs options (e.g. `-Ededupe` for prefixes, whose
/// DLLs repeat across system32, syswow64 and winsxs).
pub fn seal_with(store: &Store, dir: &Path, owner: Owner, skip: &[&str], extra: &[&str]) -> Result<Sealed> {
    seal_in(store, dir, owner, skip, extra, false)
}

fn seal_in(store: &Store, dir: &Path, owner: Owner, skip: &[&str], extra: &[&str], consume: bool) -> Result<Sealed> {
    let mut entries = Vec::new();
    let mut bytes = 0u64;
    for entry in walkdir::WalkDir::new(dir).sort_by_file_name() {
        let entry = entry?;
        let rel = entry.path().strip_prefix(dir)?;
        if rel.as_os_str().is_empty() || !entry.file_type().is_file() {
            continue;
        }
        if rel.components().next().is_some_and(|c| skip.contains(&c.as_os_str().to_string_lossy().as_ref())) {
            continue;
        }
        let meta = entry.metadata()?;
        bytes += meta.len();
        entries.push(FileEntry {
            path: rel.to_string_lossy().into_owned(),
            size: meta.len(),
            mode: format!("{:o}", meta.permissions().mode() & 0o7777),
            sha256: sha256_file(entry.path())?,
        });
    }

    if cfs_enabled() {
        let known = entries.iter().map(|e| (e.path.clone(), (e.size, e.sha256.clone()))).collect();
        let tree = crate::cas::scan(dir, &owner, skip, Some(&known))?;
        let cfs = if consume { crate::cas::commit_consuming(store, &tree)? } else { crate::cas::commit(store, &tree)? };
        crate::store::write_json(&store.files_path(&cfs.meta), &entries)?;
        return Ok(Sealed {
            image: ImageRef { format: "composefs".into(), sha256: cfs.meta.clone(), size: cfs.meta_size },
            files: entries.len() as u64,
            bytes,
            cfs: Some(cfs),
        });
    }

    let tmp = store.root.join("images").join(format!(".building-{}.erofs", crate::cas::uniq()));
    let mut cmd = Command::new(std::env::var("PALLET_MKFS_EROFS").unwrap_or_else(|_| "mkfs.erofs".into()));
    cmd.arg("-zlz4hc").arg(format!("-T{}", crate::cas::MTIME)).args(extra);
    if let Owner::Force(uid, gid) = owner {
        cmd.arg(format!("--force-uid={uid}")).arg(format!("--force-gid={gid}"));
    }
    for name in skip {
        cmd.arg(format!("--exclude-path={name}"));
    }
    cmd.arg(&tmp).arg(dir);
    let out = cmd.output().context("running mkfs.erofs (install erofs-utils)")?;
    if !out.status.success() {
        bail!("mkfs.erofs failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    let id = sha256_file(&tmp)?;
    let size = std::fs::metadata(&tmp)?.len();
    std::fs::rename(&tmp, store.image_path(&id))?;
    crate::store::write_json(&store.files_path(&id), &entries)?;
    Ok(Sealed {
        image: ImageRef { format: "erofs".into(), sha256: id, size },
        files: entries.len() as u64,
        bytes,
        cfs: None,
    })
}
