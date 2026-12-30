//! Game definitions.
//!
//! `pallet export` writes one `game.json` per manifest of the catalog, and
//! `pallet-store import` reads them. Every game resolves to
//! exactly one [`Source`] (where the files come from) and one [`RuntimeId`]
//! (which userland it runs on).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::runtime::RuntimeId;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Game {
    pub key: String,
    pub name: String,
    pub source: Source,
    pub runtime: RuntimeId,
    /// Docker image the game runs on in Pterodactyl today. Kept so the
    /// runtime image can be built from exactly the same userland.
    pub legacy_image: Option<String>,
    pub executable: String,
    pub branches: Vec<Branch>,
    pub ports: Vec<Port>,
    pub env: BTreeMap<String, EnvValue>,
    pub stop: String,
    pub legal: Option<Legal>,
    pub status: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// `steamcmd +app_update <app_id>`; `platform` forces a Windows depot.
    Steamcmd {
        app_id: u32,
        platform: Option<String>,
        anonymous: bool,
    },
    /// Pinned publisher download (tar.gz, tar.xz, zip) verified by sha256.
    Archive {
        version: String,
        url: String,
        sha256: String,
        archive_type: String,
        subdir: Option<String>,
    },
    /// A single pinned file, e.g. a server jar.
    File {
        version: String,
        url: String,
        sha256: String,
        filename: String,
        subdir: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Branch {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub password_required: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Port {
    pub name: String,
    pub environment: Option<String>,
    pub protocol: String,
    #[serde(default)]
    pub allocation_index: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EnvValue {
    Value { value: String },
    Allocation { allocation_index: u32 },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Legal {
    pub environment: Option<String>,
    pub accepted_value: Option<String>,
    pub terms_url: Option<String>,
    pub label: Option<String>,
}

impl Game {
    pub fn branch(&self, id: &str) -> Option<&Branch> {
        self.branches.iter().find(|b| b.id == id)
    }
}

/// Raw `game.json` entry. Only the fields Pallet Store needs.
#[derive(Deserialize)]
struct RawGame {
    key: String,
    name: String,
    #[serde(default)]
    app_id: Option<u32>,
    #[serde(default)]
    anonymous_login: Option<bool>,
    #[serde(default)]
    steamcmd_platform: Option<String>,
    #[serde(default)]
    branches: Vec<Branch>,
    #[serde(default)]
    ports: Vec<Port>,
    #[serde(default)]
    runtime_environment: BTreeMap<String, EnvValue>,
    runtime: RawRuntime,
    #[serde(default)]
    installer: Option<RawInstaller>,
    #[serde(default)]
    legal_acceptance: Option<Legal>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Deserialize)]
struct RawRuntime {
    image: String,
    executable: String,
    #[serde(default)]
    stop: String,
}

#[derive(Deserialize)]
struct RawInstaller {
    kind: String,
    version: String,
    source_url: String,
    sha256: String,
    #[serde(default)]
    archive_type: Option<String>,
    #[serde(default)]
    artifact_type: Option<String>,
    #[serde(default)]
    install_subdirectory: Option<String>,
}

fn convert(raw: RawGame) -> Result<Game> {
    let source = match raw.installer {
        Some(i) if i.kind == "publisher_archive" => Source::Archive {
            version: i.version,
            url: i.source_url,
            sha256: i.sha256,
            archive_type: i.archive_type.unwrap_or_else(|| "tar_gz".into()),
            subdir: i.install_subdirectory,
        },
        Some(i) if i.kind == "standalone_java" => {
            let filename = i
                .source_url
                .rsplit('/')
                .next()
                .filter(|f| !f.is_empty())
                .unwrap_or("server.jar")
                .to_string();
            let _ = i.artifact_type;
            Source::File {
                version: i.version,
                url: i.source_url,
                sha256: i.sha256,
                filename,
                subdir: i.install_subdirectory,
            }
        }
        Some(i) => bail!("{}: unknown installer kind {}", raw.key, i.kind),
        None => match raw.app_id {
            Some(app_id) if app_id > 0 => Source::Steamcmd {
                app_id,
                platform: raw.steamcmd_platform.filter(|p| p != "linux"),
                anonymous: raw.anonymous_login.unwrap_or(true),
            },
            _ => bail!("{}: neither app_id nor installer", raw.key),
        },
    };
    let branches = if raw.branches.is_empty() {
        vec![Branch { id: "public".into(), name: "Stable".into(), password_required: false }]
    } else {
        raw.branches
    };
    Ok(Game {
        runtime: RuntimeId::from_legacy_image(&raw.runtime.image),
        legacy_image: Some(raw.runtime.image),
        key: raw.key,
        name: raw.name,
        source,
        executable: raw.runtime.executable,
        branches,
        ports: raw.ports,
        env: raw.runtime_environment,
        stop: raw.runtime.stop,
        legal: raw.legal_acceptance,
        status: raw.status,
    })
}

/// Import every game found at `path`: a `steam-games.json` bundle, a single
/// `game.json`, or a directory tree containing `games/<key>/game.json`.
/// Later sources win, so pass the bundle first and per-game files after it.
pub fn import(path: &Path, into: &mut BTreeMap<String, Game>) -> Result<usize> {
    let mut count = 0;
    let mut add = |raw: RawGame, into: &mut BTreeMap<String, Game>| match convert(raw) {
        Ok(g) => {
            into.insert(g.key.clone(), g);
            count += 1;
        }
        Err(e) => tracing::warn!("skipped: {e:#}"),
    };
    if path.is_dir() {
        for entry in walkdir::WalkDir::new(path).max_depth(3) {
            let entry = entry?;
            if entry.file_name() == "game.json" {
                let text = std::fs::read_to_string(entry.path())?;
                let raw: RawGame = serde_json::from_str(&text)
                    .with_context(|| format!("parsing {}", entry.path().display()))?;
                add(raw, into);
            }
        }
    } else {
        let text = std::fs::read_to_string(path)?;
        let value: serde_json::Value = serde_json::from_str(&text)?;
        if let Some(list) = value.get("games").and_then(|g| g.as_array()) {
            for item in list {
                add(serde_json::from_value(item.clone())?, into);
            }
        } else {
            add(serde_json::from_value(value)?, into);
        }
    }
    Ok(count)
}
