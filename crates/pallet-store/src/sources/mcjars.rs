//! Minecraft server builds from mcjars.app.
//!
//! mcjars publishes an install recipe for every build of every server type
//! (Vanilla, Paper, Purpur, Folia, Fabric, Quilt, Forge, NeoForge, Velocity,
//! ...): groups of `download`, `unzip` and `remove` steps. Forge, NeoForge and
//! Quilt come as pre-installed zips, so no installer ever runs. The steps of
//! one group are independent and run concurrently; groups run in order.
//!
//! A Pallet branch names one build line: `<type>-<minecraft version>`, for
//! example `paper-1.21.1` or `neoforge-1.21.1`, optionally pinned with
//! `@<build>` (`forge-1.20.1@47.4.26`). The newest build is the default.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::{fetch_url_cached, reset_dir};
use crate::store::Store;

const API: &str = "https://versions.mcjars.app/api/v2";

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(super::http)
}

/// GET JSON from the mcjars API. It rate-limits bursts (429), so back off,
/// honouring `Retry-After`, instead of failing a build over it.
async fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T> {
    let mut delay = std::time::Duration::from_millis(500);
    for attempt in 1..=8 {
        let resp = client().get(url).send().await?;
        let status = resp.status();
        if (status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()) && attempt < 8 {
            let wait = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .map(std::time::Duration::from_secs)
                .unwrap_or(delay);
            tokio::time::sleep(wait.min(std::time::Duration::from_secs(30))).await;
            delay *= 2;
            continue;
        }
        return Ok(resp.error_for_status()?.json().await?);
    }
    unreachable!()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Step {
    Download { url: String, file: String },
    Unzip { file: String, location: String },
    Remove { location: String },
}

pub struct Resolved {
    /// Build name: `#130` for Paper, `47.4.26` for Forge.
    pub build: String,
    pub recipe: Vec<Vec<Step>>,
}

#[derive(Deserialize)]
struct BuildsResponse {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    builds: Vec<RawBuild>,
}

#[derive(Deserialize)]
struct RawBuild {
    id: Option<serde_json::Value>,
    name: Option<String>,
    #[serde(rename = "jarUrl")]
    jar_url: Option<String>,
    installation: Option<Vec<Vec<Step>>>,
}

#[derive(Deserialize)]
struct VersionsResponse {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    versions: std::collections::BTreeMap<String, serde_json::Value>,
}

/// `paper-1.21.1@130` -> (`PAPER`, `1.21.1`, Some(`130`)).
pub fn parse_branch(branch: &str) -> Option<(String, String, Option<String>)> {
    let (head, build) = match branch.split_once('@') {
        Some((h, b)) => (h, Some(b.to_string())),
        None => (branch, None),
    };
    let (ty, version) = head.split_once('-')?;
    if ty.is_empty() || version.is_empty() || !ty.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some((ty.to_ascii_uppercase(), version.to_string(), build))
}

fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Every Minecraft version mcjars has for a server type.
pub async fn versions(ty: &str) -> Result<Vec<String>> {
    let r: VersionsResponse = get_json(&format!("{API}/lookups/versions/{}", enc(ty))).await?;
    if !r.success {
        bail!("mcjars knows no server type {ty}");
    }
    Ok(r.versions.into_keys().collect())
}

/// Look up the install recipe of one build (newest unless `build` is given).
pub async fn resolve(ty: &str, version: &str, build: Option<&str>) -> Result<Resolved> {
    let r: BuildsResponse = get_json(&format!("{API}/builds/{}/{}", enc(ty), enc(version)))
        .await
        .with_context(|| format!("mcjars {ty} {version}"))?;
    if !r.success {
        bail!("mcjars has no {ty} {version}");
    }
    let raw = match build {
        None => r.builds.into_iter().next(),
        Some(b) => r.builds.into_iter().find(|x| {
            x.name.as_deref() == Some(b) || x.id.as_ref().is_some_and(|i| i.to_string().trim_matches('"') == b)
        }),
    }
    .with_context(|| format!("mcjars has no {ty} {version} build{}", build.map(|b| format!(" {b}")).unwrap_or_default()))?;
    let recipe = match (raw.installation, raw.jar_url) {
        (Some(i), _) => i,
        (None, Some(url)) => vec![vec![Step::Download { url, file: "server.jar".into() }]],
        (None, None) => bail!("mcjars has no installable file for {ty} {version}"),
    };
    let name = raw.name.unwrap_or_else(|| version.to_string());
    Ok(Resolved { build: name, recipe })
}

/// The Temurin runtime a Minecraft version needs.
pub fn java_runtime(version: &str) -> &'static str {
    // Weekly snapshots: 24w14a is the first 1.20.5 snapshot, 20w45a the first 1.17 one.
    if let Some((yy, rest)) = version.split_once('w') {
        if let (Ok(yy), Some(ww)) = (yy.parse::<u32>(), rest.get(..2).and_then(|w| w.parse::<u32>().ok())) {
            return match (yy, ww) {
                (0..=19, _) => "java-8",
                (20, 0..=44) => "java-8",
                (20..=23, _) | (24, 0..=13) => "java-17",
                (24, _) | (25, _) => "java-21",
                _ => "java-25",
            };
        }
    }
    let mut nums = version.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).map(|s| s.parse::<u32>().unwrap_or(0));
    let (Some(major), minor, patch) = (nums.next(), nums.next().unwrap_or(0), nums.next().unwrap_or(0)) else {
        // Alpha, Beta, Classic and April Fools builds predate Java 17.
        return if version.starts_with(|c: char| c.is_ascii_alphabetic()) && !version.starts_with("Pre") { "java-8" } else { "java-25" };
    };
    // Dotted releases only: "1.20.5-pre1" has the digits of 1.20.5.
    if major >= 26 {
        "java-25"
    } else if major == 1 && (minor > 20 || (minor == 20 && patch >= 5)) {
        "java-21"
    } else if major == 1 && minor >= 17 {
        "java-17"
    } else {
        "java-8"
    }
}

/// A relative path that stays inside the staging dir. Recipes come from a third party.
fn safe_rel(p: &str) -> Result<&str> {
    if p.is_empty() || p.starts_with('/') || p.split('/').any(|c| c == "..") {
        bail!("recipe path escapes the install dir: {p}");
    }
    Ok(p)
}

/// Run a recipe inside `root`. Returns the blobs that were used, so a caller
/// that sealed the result can drop them.
pub async fn stage(store: &Store, root: &Path, recipe: &[Vec<Step>]) -> Result<Vec<PathBuf>> {
    reset_dir(root)?;
    let mut blobs = Vec::new();
    for group in recipe {
        let t = std::time::Instant::now();
        let tasks = group.iter().map(|step| run_step(store, root, step));
        for r in futures_util::future::join_all(tasks).await {
            blobs.extend(r?);
        }
        tracing::debug!(steps = group.len(), ms = t.elapsed().as_millis() as u64, "recipe group");
    }
    Ok(blobs)
}

async fn run_step(store: &Store, root: &Path, step: &Step) -> Result<Option<PathBuf>> {
    match step {
        Step::Download { url, file } => {
            if !url.starts_with("https://") {
                bail!("recipe download is not https: {url}");
            }
            let dest = root.join(safe_rel(file)?);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // A concurrent build may drop the blob between lookup and link.
            for attempt in 0..3 {
                let (blob, _) = fetch_url_cached(store, client(), url).await?;
                let _ = std::fs::remove_file(&dest);
                match std::fs::hard_link(&blob, &dest).or_else(|_| std::fs::copy(&blob, &dest).map(|_| ())) {
                    Ok(()) => return Ok(Some(blob)),
                    Err(e) if attempt < 2 && e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e).with_context(|| format!("placing {file}")),
                }
            }
            unreachable!()
        }
        Step::Unzip { file, location } => {
            let zip_path = root.join(safe_rel(file)?);
            let target = root.join(safe_rel(location)?);
            tokio::task::spawn_blocking(move || -> Result<()> {
                std::fs::create_dir_all(&target)?;
                zip::ZipArchive::new(std::fs::File::open(&zip_path)?)?.extract(&target)?;
                Ok(())
            })
            .await??;
            Ok(None)
        }
        Step::Remove { location } => {
            let p = root.join(safe_rel(location)?);
            match std::fs::symlink_metadata(&p) {
                Ok(m) if m.is_dir() => std::fs::remove_dir_all(&p)?,
                Ok(_) => std::fs::remove_file(&p)?,
                Err(_) => {}
            }
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branches() {
        assert_eq!(parse_branch("paper-1.21.1"), Some(("PAPER".into(), "1.21.1".into(), None)));
        assert_eq!(parse_branch("forge-1.20.1@47.4.26"), Some(("FORGE".into(), "1.20.1".into(), Some("47.4.26".into()))));
        assert_eq!(parse_branch("velocity_ctd-3.3.0-SNAPSHOT").unwrap().1, "3.3.0-SNAPSHOT");
        assert_eq!(parse_branch("public"), None);
    }

    #[test]
    fn java() {
        for (v, j) in [
            ("1.7.10", "java-8"), ("1.12.2", "java-8"), ("1.16.5", "java-8"), ("1.17", "java-17"), ("1.20.4", "java-17"),
            ("1.20.5", "java-21"), ("1.21.1", "java-21"), ("26.1", "java-25"), ("26.3-rc-3", "java-25"),
            ("1.20.5-pre1", "java-21"), ("15w14a", "java-8"), ("20w45a", "java-17"), ("24w13a", "java-17"),
            ("24w14a", "java-21"), ("25w10a", "java-21"), ("26w14a", "java-25"), ("b1.7.3", "java-8"),
        ] {
            assert_eq!(java_runtime(v), j, "{v}");
        }
    }
}
