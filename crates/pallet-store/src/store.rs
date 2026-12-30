//! On-disk layout of a Pallet Store.
//!
//! ```text
//! <root>/
//!   catalog.json                    imported game definitions
//!   blobs/sha256/<hex>              downloaded archives and OCI layers
//!   staging/games/<key>/<branch>/   SteamCMD install dirs, reused for delta updates
//!   staging/runtimes/<id>/          flattened OCI rootfs
//!   images/<hex>.erofs              sealed read-only images, named by content hash
//!   manifests/<hex>.json            what an image contains and how to run it
//!   manifests/<hex>.files.json      per-file size, mode and sha256
//!   refs/games/<key>/<branch>.json  version -> image id, plus "latest"
//!   refs/runtimes/<id>.json
//!   refs/compat/<runtime>.json      runtime artifact (+ ":<appid>") -> prebuilt prefix image
//!   staging/compat/<runtime>/       home dir the prefix was built in
//!   metas/<hex>.cfs                 composefs metadata images (see cas.rs)
//!   packs/<hex>.erofs, .objects     object packs shared by all artifacts
//! ```

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::catalog::Game;
use crate::runtime::RuntimeId;

#[derive(Clone)]
pub struct Store {
    pub root: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Game,
    Runtime,
    /// Prebuilt Wine/Proton prefix for one exact runtime artifact.
    Compat,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    /// sha256 of the image file; also the artifact id.
    pub id: String,
    pub kind: Kind,
    pub key: String,
    pub branch: Option<String>,
    /// Steam build id, publisher version, or OCI digest.
    pub version: String,
    pub source: serde_json::Value,
    pub runtime: Option<RuntimeId>,
    pub executable: Option<String>,
    /// Paths the server writes to; the guest overlays these onto its data disk.
    #[serde(default)]
    pub writable: Vec<String>,
    /// OCI config of a runtime (Env, WorkingDir, User, Entrypoint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oci_config: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legal_accepted: Option<String>,
    pub files: u64,
    pub bytes: u64,
    pub image: ImageRef,
    /// Content-addressed form: metadata image plus object packs. When set,
    /// nodes attach these instead of `image` (which may then be gone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cfs: Option<crate::cas::Cfs>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub store_version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImageRef {
    pub format: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Refs {
    pub latest: Option<String>,
    /// version -> artifact id
    pub builds: BTreeMap<String, String>,
}

impl Store {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        for dir in ["blobs/sha256", "staging/games", "staging/runtimes", "images", "manifests", "refs/games", "refs/runtimes", "refs/compat", "metas", "packs"] {
            std::fs::create_dir_all(root.join(dir))
                .with_context(|| format!("creating {}", root.join(dir).display()))?;
        }
        Ok(Self { root })
    }

    pub fn blob_path(&self, sha256: &str) -> PathBuf {
        self.root.join("blobs/sha256").join(sha256)
    }

    pub fn game_staging(&self, key: &str, branch: &str) -> PathBuf {
        self.root.join("staging/games").join(key).join(branch)
    }

    pub fn runtime_staging(&self, id: &str) -> PathBuf {
        self.root.join("staging/runtimes").join(id)
    }

    pub fn image_path(&self, id: &str) -> PathBuf {
        self.root.join("images").join(format!("{id}.erofs"))
    }

    pub fn manifest_path(&self, id: &str) -> PathBuf {
        self.root.join("manifests").join(format!("{id}.json"))
    }

    pub fn files_path(&self, id: &str) -> PathBuf {
        self.root.join("manifests").join(format!("{id}.files.json"))
    }

    pub fn compat_staging(&self, key: &str) -> PathBuf {
        self.root.join("staging/compat").join(key)
    }

    fn refs_path(&self, kind: &Kind, key: &str, branch: Option<&str>) -> PathBuf {
        match kind {
            Kind::Game => self.root.join("refs/games").join(key).join(format!("{}.json", branch.unwrap_or("public"))),
            Kind::Runtime => self.root.join("refs/runtimes").join(format!("{key}.json")),
            Kind::Compat => self.root.join("refs/compat").join(format!("{key}.json")),
        }
    }

    pub fn catalog(&self) -> Result<BTreeMap<String, Game>> {
        let path = self.root.join("catalog.json");
        if !path.exists() {
            return Ok(BTreeMap::new());
        }
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    pub fn save_catalog(&self, games: &BTreeMap<String, Game>) -> Result<()> {
        write_json(&self.root.join("catalog.json"), games)
    }

    pub fn manifest(&self, id: &str) -> Result<Option<Manifest>> {
        if !is_hex_id(id) {
            return Ok(None);
        }
        let path = self.manifest_path(id);
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(&std::fs::read(path)?)?))
    }

    pub fn refs(&self, kind: &Kind, key: &str, branch: Option<&str>) -> Result<Refs> {
        let path = self.refs_path(kind, key, branch);
        if !path.exists() {
            return Ok(Refs::default());
        }
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    /// Whether every file of an artifact is still on disk. A manifest alone proves
    /// nothing: packs are deleted to free space, and refs outlive them.
    pub fn present(&self, id: &str) -> bool {
        match self.manifest(id) {
            Ok(Some(m)) => match &m.cfs {
                Some(c) => self.meta_path(&c.meta).exists() && c.packs.iter().all(|p| self.pack_path(p).exists()),
                None => self.image_path(id).exists(),
            },
            _ => false,
        }
    }

    /// The refs a node can boot from now, without the builds whose files are gone.
    pub fn available(&self, kind: &Kind, key: &str, branch: Option<&str>) -> Result<Refs> {
        let mut refs = self.refs(kind, key, branch)?;
        refs.builds.retain(|_, id| self.present(id));
        refs.latest = refs.latest.filter(|id| self.present(id));
        Ok(refs)
    }

    /// Record a sealed image and point the version and "latest" at it.
    pub fn commit(&self, manifest: &Manifest) -> Result<()> {
        write_json(&self.manifest_path(&manifest.id), manifest)?;
        let mut refs = self.refs(&manifest.kind, &manifest.key, manifest.branch.as_deref())?;
        refs.builds.insert(manifest.version.clone(), manifest.id.clone());
        refs.latest = Some(manifest.id.clone());
        write_json(&self.refs_path(&manifest.kind, &manifest.key, manifest.branch.as_deref()), &refs)
    }
}

pub fn is_hex_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
