//! Where files come from. Each source stages a directory that `seal` turns
//! into an image.

pub mod archive;
pub mod mcjars;
pub mod oci;
pub mod steamcmd;

use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

use crate::store::Store;

pub fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("pallet-store/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("http client")
}

/// Stream `url` into the blob store, verifying `expected` when given.
/// Returns the blob path; an already present blob is not downloaded again.
pub async fn fetch_blob(
    store: &Store,
    client: &reqwest::Client,
    url: &str,
    expected: Option<&str>,
    bearer: Option<&str>,
) -> Result<(PathBuf, String)> {
    if let Some(sha) = expected {
        let path = store.blob_path(sha);
        if path.exists() {
            return Ok((path, sha.to_string()));
        }
    }
    // Hosts rate-limit bursts (429) and hiccup (5xx): back off, honouring Retry-After.
    let mut delay = std::time::Duration::from_millis(500);
    let mut attempt = 0;
    let mut bearer = bearer.map(str::to_string);
    let resp = loop {
        attempt += 1;
        let mut req = client.get(url);
        if let Some(token) = &bearer {
            req = req.bearer_auth(token);
        }
        let resp = req.send().await?;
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
        // A direct link to an image layer: registries want an anonymous token first.
        if status == reqwest::StatusCode::UNAUTHORIZED && bearer.is_none() {
            if let Some(repo) = url.split_once("/v2/").and_then(|(_, r)| r.split_once("/blobs/")) {
                bearer = oci::answer(client, &resp, repo.0).await?;
                if bearer.is_some() {
                    continue;
                }
            }
        }
        break resp.error_for_status().with_context(|| format!("GET {url}"))?;
    };
    let tmp = store.root.join("blobs").join(format!(".download-{}", rand_suffix()));
    let mut file = tokio::io::BufWriter::with_capacity(1 << 20, tokio::fs::File::create(&tmp).await?);
    let mut hasher = Sha256::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    drop(file);
    let got = hex::encode(hasher.finalize());
    if let Some(sha) = expected {
        if sha != got {
            let _ = tokio::fs::remove_file(&tmp).await;
            bail!("sha256 mismatch for {url}: expected {sha}, got {got}");
        }
    }
    let path = store.blob_path(&got);
    tokio::fs::rename(&tmp, &path).await?;
    crate::seal::remember_hash(&path, &got);
    Ok((path, got))
}

/// `fetch_blob` for URLs whose content never changes (Mojang objects, mcjars
/// build files): the URL is remembered, so a second build that needs the same
/// URL does not download or hash it again.
pub async fn fetch_url_cached(store: &Store, client: &reqwest::Client, url: &str) -> Result<(PathBuf, String)> {
    let index = store.root.join("blobs/url").join(hex::encode(Sha256::digest(url.as_bytes())));
    if let Ok(sha) = tokio::fs::read_to_string(&index).await {
        let sha = sha.trim().to_string();
        let path = store.blob_path(&sha);
        if path.exists() {
            crate::seal::remember_hash(&path, &sha);
            return Ok((path, sha));
        }
    }
    let (path, sha) = fetch_blob(store, client, url, None, None).await?;
    tokio::fs::create_dir_all(index.parent().unwrap()).await?;
    tokio::fs::write(&index, &sha).await?;
    Ok((path, sha))
}

fn rand_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{}-{nanos}", std::process::id())
}

pub fn reset_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    std::fs::create_dir_all(dir)?;
    Ok(())
}
