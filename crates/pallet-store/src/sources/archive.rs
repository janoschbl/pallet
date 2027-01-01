//! Pinned publisher downloads: archives (tar.gz, tar.xz, zip) and single files.

use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

use super::{fetch_blob, http, reset_dir};
use crate::store::Store;

pub async fn stage_archive(store: &Store, dir: &Path, url: &str, sha256: &str, archive_type: &str, subdir: Option<&str>) -> Result<()> {
    let (blob, _) = fetch_blob(store, &http(), url, Some(sha256), None).await?;
    reset_dir(dir)?;
    let target = match subdir {
        Some(s) => dir.join(s),
        None => dir.to_path_buf(),
    };
    unpack(blob, target, archive_type).await
}

/// Unpack one more pinned archive into a folder the game does not have yet, or put one pinned file there.
pub async fn add_archive(store: &Store, dir: &Path, url: &str, sha256: &str, archive_type: &str, into: &str) -> Result<()> {
    if into.is_empty() || into.starts_with('/') || into.split('/').any(|c| matches!(c, "" | "." | "..")) {
        bail!("extra download target escapes the image: {into:?}");
    }
    let target = dir.join(into);
    if target.symlink_metadata().is_ok() {
        bail!("the game already has {into}, an extra download needs a new name");
    }
    let (blob, _) = fetch_blob(store, &http(), url, Some(sha256), None).await?;
    if archive_type == "file" {
        std::fs::create_dir_all(target.parent().unwrap_or(dir))?;
        std::fs::copy(blob, target)?;
        return Ok(());
    }
    unpack(blob, target, archive_type).await
}

async fn unpack(blob: PathBuf, target: PathBuf, archive_type: &str) -> Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_extra_archive_lands_in_its_own_new_folder() {
        let tmp = std::env::temp_dir().join(format!("pallet-extra-{}", std::process::id()));
        let store = Store::open(tmp.join("store")).unwrap();
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        let mut head = tar::Header::new_gnu();
        head.set_size(2);
        head.set_mode(0o644);
        tar.append_data(&mut head, "repo-1/mission/init.c", &b"ok"[..]).unwrap();
        let sha = "a".repeat(64);
        let blob = store.blob_path(&sha);
        std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
        std::fs::write(blob, tar.into_inner().unwrap().finish().unwrap()).unwrap();
        let game = tmp.join("game");
        std::fs::create_dir_all(game.join("addons")).unwrap();
        let add = |into: &'static str| add_archive(&store, &game, "https://example.invalid/x", &sha, "tar_gz", into);
        add("missions").await.unwrap();
        assert_eq!(std::fs::read(game.join("missions/mission/init.c")).unwrap(), b"ok");
        let one = |into: &'static str| add_archive(&store, &game, "https://example.invalid/x", &sha, "file", into);
        one("maps/default.dat").await.unwrap();
        assert!(game.join("maps/default.dat").is_file() && one("maps/default.dat").await.is_err());
        for bad in ["addons", "missions", "../out", "/abs", "", ".", "a/../../b", "a//b"] {
            assert!(add(bad).await.is_err(), "{bad:?} was accepted");
        }
        assert!(game.join("addons").is_dir() && !tmp.join("out").exists());
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
