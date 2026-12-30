//! OCI source: flattens a (digest-pinned) container image into a rootfs.
//!
//! This is how runtimes are built: the same image Pterodactyl starts today
//! becomes a read-only L1 layer, so libraries and tool versions match exactly.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

use super::{fetch_blob, http, reset_dir};
use crate::store::Store;

pub struct ImageRef {
    pub registry: String,
    pub repository: String,
    pub reference: String,
}

pub fn parse(image: &str) -> Result<ImageRef> {
    let (name, reference) = match image.split_once('@') {
        Some((n, digest)) => (n, digest.to_string()),
        None => match image.rsplit_once(':') {
            Some((n, tag)) if !tag.contains('/') => (n, tag.to_string()),
            _ => (image, "latest".to_string()),
        },
    };
    // Drop a tag that precedes a digest: repo:tag@sha256:...
    let name = match name.rsplit_once(':') {
        Some((n, tag)) if !tag.contains('/') => n,
        _ => name,
    };
    let (registry, repository) = match name.split_once('/') {
        Some((host, rest)) if host.contains('.') || host.contains(':') => (host.to_string(), rest.to_string()),
        _ => ("registry-1.docker.io".to_string(), name.to_string()),
    };
    if repository.is_empty() {
        bail!("cannot parse image reference {image}");
    }
    Ok(ImageRef { registry, repository, reference })
}

const ACCEPT: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

/// Anonymous pull token, following the registry's WWW-Authenticate challenge.
async fn token(client: &reqwest::Client, img: &ImageRef) -> Result<Option<String>> {
    let resp = client.get(format!("https://{}/v2/", img.registry)).send().await?;
    if resp.status() != reqwest::StatusCode::UNAUTHORIZED {
        return Ok(None);
    }
    answer(client, &resp, &img.repository).await
}

/// The anonymous token a 401 answer asks for.
pub async fn answer(client: &reqwest::Client, resp: &reqwest::Response, repository: &str) -> Result<Option<String>> {
    let challenge = resp.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    let field = |name: &str| {
        challenge
            .split(&format!("{name}=\""))
            .nth(1)
            .and_then(|s| s.split('"').next())
            .map(str::to_string)
    };
    let realm = field("realm").context("registry sent no token realm")?;
    let mut url = reqwest::Url::parse(&realm)?;
    url.query_pairs_mut().append_pair("scope", &format!("repository:{repository}:pull"));
    if let Some(service) = field("service") {
        url.query_pairs_mut().append_pair("service", &service);
    }
    let body: Value = client.get(url).send().await?.error_for_status()?.json().await?;
    Ok(body
        .get("token")
        .or_else(|| body.get("access_token"))
        .and_then(|t| t.as_str())
        .map(str::to_string))
}

async fn get_json(client: &reqwest::Client, url: &str, token: Option<&str>) -> Result<Value> {
    let mut req = client.get(url).header("accept", ACCEPT);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    Ok(req.send().await?.error_for_status().with_context(|| format!("GET {url}"))?.json().await?)
}

/// Pull `image` and flatten all layers into `dir`. Returns (manifest digest,
/// image config) for the runtime manifest.
pub async fn stage(store: &Store, dir: &Path, image: &str) -> Result<(String, Value)> {
    let client = http();
    let img = parse(image)?;
    let token = token(&client, &img).await?;
    let base = format!("https://{}/v2/{}", img.registry, img.repository);

    let mut manifest = get_json(&client, &format!("{base}/manifests/{}", img.reference), token.as_deref()).await?;
    let mut digest = img.reference.clone();
    if let Some(list) = manifest.get("manifests").and_then(|m| m.as_array()) {
        let pick = list
            .iter()
            .find(|m| {
                let p = &m["platform"];
                p["os"] == "linux" && p["architecture"] == "amd64"
            })
            .context("image has no linux/amd64 variant")?;
        digest = pick["digest"].as_str().context("manifest digest")?.to_string();
        manifest = get_json(&client, &format!("{base}/manifests/{digest}"), token.as_deref()).await?;
    }

    let config_digest = manifest["config"]["digest"].as_str().context("config digest")?;
    let config_sha = config_digest.trim_start_matches("sha256:");
    let (config_blob, _) = fetch_blob(store, &client, &format!("{base}/blobs/{config_digest}"), Some(config_sha), token.as_deref()).await?;
    let config: Value = serde_json::from_slice(&std::fs::read(config_blob)?)?;

    reset_dir(dir)?;
    let layers = manifest["layers"].as_array().context("manifest layers")?.clone();
    for layer in layers {
        let layer_digest = layer["digest"].as_str().context("layer digest")?.to_string();
        let sha = layer_digest.trim_start_matches("sha256:").to_string();
        let media = layer["mediaType"].as_str().unwrap_or_default().to_string();
        let (blob, _) = fetch_blob(store, &client, &format!("{base}/blobs/{layer_digest}"), Some(&sha), token.as_deref()).await?;
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(move || apply_layer(&blob, &media, &dir)).await??;
    }
    Ok((digest, config["config"].clone()))
}

/// Unpack one layer, honouring OCI whiteouts (`.wh.<name>` deletes a path,
/// `.wh..wh..opq` empties the directory before this layer's entries land).
fn apply_layer(blob: &Path, media: &str, root: &Path) -> Result<()> {
    let file = std::fs::File::open(blob)?;
    let reader: Box<dyn std::io::Read> = if media.ends_with("gzip") || media.ends_with("tar.gzip") || media.contains("tar+gzip") {
        Box::new(flate2::read::GzDecoder::new(file))
    } else if media.contains("zstd") {
        bail!("zstd layers are not supported yet ({media})");
    } else {
        Box::new(file)
    };
    let mut archive = tar::Archive::new(reader);
    archive.set_preserve_permissions(true);
    archive.set_preserve_ownerships(nix_is_root());
    archive.set_overwrite(true);
    archive.set_unpack_xattrs(false);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            continue;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name == ".wh..wh..opq" {
            let dir = root.join(path.parent().unwrap_or(Path::new("")));
            if dir.is_dir() {
                for child in std::fs::read_dir(&dir)? {
                    remove_any(&child?.path())?;
                }
            }
            continue;
        }
        if let Some(hidden) = name.strip_prefix(".wh.") {
            remove_any(&root.join(path.parent().unwrap_or(Path::new(""))).join(hidden))?;
            continue;
        }
        let dest = root.join(&path);
        if dest.is_dir() && !entry.header().entry_type().is_dir() {
            std::fs::remove_dir_all(&dest)?;
        }
        // Absolute symlinks in earlier layers (e.g. /lib64 -> /usr/lib) must resolve
        // inside `root`, not on the build host, so resolve the parent ourselves.
        let dest = resolve_in_root(root, &path)?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if entry.header().entry_type().is_hard_link() {
            let target = entry.link_name()?.context("hard link without target")?.into_owned();
            let src = resolve_in_root(root, &target)?;
            remove_any(&dest)?;
            std::fs::hard_link(&src, &dest).with_context(|| format!("hard link {} -> {}", dest.display(), src.display()))?;
        } else {
            entry.unpack(&dest)?;
        }
    }
    Ok(())
}

/// Join `path` onto `root` the way a chroot would: symlinks met on the way
/// (absolute ones included) are followed inside `root`. The last component is
/// kept as is, so symlinks themselves can still be created or replaced.
fn resolve_in_root(root: &Path, path: &Path) -> Result<PathBuf> {
    let mut pending: Vec<std::ffi::OsString> = path.components()
        .filter_map(|c| match c { Component::Normal(n) => Some(n.to_os_string()), _ => None })
        .collect();
    pending.reverse();
    let mut cur = root.to_path_buf();
    let mut hops = 0;
    while let Some(part) = pending.pop() {
        let next = cur.join(&part);
        if pending.is_empty() {
            return Ok(next);
        }
        match std::fs::symlink_metadata(&next) {
            Ok(m) if m.file_type().is_symlink() => {
                hops += 1;
                if hops > 40 {
                    bail!("too many symlinks resolving {}", path.display());
                }
                let target = std::fs::read_link(&next)?;
                if target.is_absolute() {
                    cur = root.to_path_buf();
                }
                for c in target.components().rev() {
                    match c {
                        Component::Normal(n) => pending.push(n.to_os_string()),
                        Component::ParentDir => pending.push("..".into()),
                        _ => {}
                    }
                }
            }
            _ => {
                if part == ".." {
                    if cur != root { cur.pop(); }
                } else {
                    cur = next;
                }
            }
        }
    }
    Ok(cur)
}

fn remove_any(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path)?,
        Ok(_) => std::fs::remove_file(path)?,
        Err(_) => {}
    }
    Ok(())
}

fn nix_is_root() -> bool {
    std::fs::metadata("/proc/self").map(|m| {
        use std::os::unix::fs::MetadataExt;
        m.uid() == 0
    }).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn parses_references() {
        let r = parse("ghcr.io/ptero-eggs/yolks:java_21@sha256:abc").unwrap();
        assert_eq!((r.registry.as_str(), r.repository.as_str(), r.reference.as_str()), ("ghcr.io", "ptero-eggs/yolks", "sha256:abc"));
        let r = parse("ghcr.io/ptero-eggs/steamcmd:debian").unwrap();
        assert_eq!((r.repository.as_str(), r.reference.as_str()), ("ptero-eggs/steamcmd", "debian"));
        let r = parse("mcr.microsoft.com/dotnet/runtime@sha256:a3").unwrap();
        assert_eq!((r.registry.as_str(), r.repository.as_str()), ("mcr.microsoft.com", "dotnet/runtime"));
    }
}
