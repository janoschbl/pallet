//! Pinned publisher downloads: archives (tar.gz, tar.xz, zip) and single files.

use anyhow::{bail, Result};
use std::path::Path;

use super::{fetch_blob, http, reset_dir};
use crate::store::Store;

pub async fn stage_archive(store: &Store, dir: &Path, url: &str, sha256: &str, archive_type: &str, subdir: Option<&str>) -> Result<()> {
    let (blob, _) = fetch_blob(store, &http(), url, Some(sha256), None).await?;
    reset_dir(dir)?;
    let target = match subdir {
        Some(s) => dir.join(s),
        None => dir.to_path_buf(),
    };
    std::fs::create_dir_all(&target)?;
    let archive_type = archive_type.to_string();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let file = std::fs::File::open(&blob)?;
        match archive_type.as_str() {
            "tar_gz" | "tgz" => tar::Archive::new(flate2::read::GzDecoder::new(file)).unpack(&target)?,
            "tar_xz" => tar::Archive::new(xz2::read::XzDecoder::new(file)).unpack(&target)?,
            "tar" => tar::Archive::new(file).unpack(&target)?,
            "zip" => zip::ZipArchive::new(file)?.extract(&target)?,
            other => bail!("unsupported archive type {other}"),
        }
        flatten_single_root(&target)
    })
    .await??;
    Ok(())
}

pub async fn stage_file(store: &Store, dir: &Path, url: &str, sha256: &str, filename: &str, subdir: Option<&str>) -> Result<()> {
    let (blob, _) = fetch_blob(store, &http(), url, Some(sha256), None).await?;
    reset_dir(dir)?;
    let target = match subdir {
        Some(s) => dir.join(s),
        None => dir.to_path_buf(),
    };
    std::fs::create_dir_all(&target)?;
    std::fs::copy(blob, target.join(filename))?;
    Ok(())
}

/// Publisher archives often wrap everything in one folder (`factorio/`).
/// The catalog's `install_subdirectory` already names that folder, so a
/// single wrapping directory with the same role is lifted one level up.
fn flatten_single_root(target: &Path) -> Result<()> {
    let entries: Vec<_> = std::fs::read_dir(target)?.collect::<Result<_, _>>()?;
    if entries.len() != 1 || !entries[0].file_type()?.is_dir() {
        return Ok(());
    }
    let inner = entries[0].path();
    let tmp = target.with_extension("flatten");
    std::fs::rename(&inner, &tmp)?;
    std::fs::remove_dir(target)?;
    std::fs::rename(&tmp, target)?;
    Ok(())
}
