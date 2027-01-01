//! Build pipeline: resolve → stage → fixups → seal → commit.

use anyhow::{bail, Context, Result};
use std::path::PathBuf;

use crate::catalog::{Game, Source};
use crate::runtime::RuntimeId;
use crate::seal::{seal, seal_consuming, Owner, Profile};
use crate::sources::{archive, mcjars, oci, steamcmd};
use crate::store::{Kind, Manifest, Store};

/// The catalog game whose branches are mcjars build lines.
pub const MINECRAFT: &str = "minecraft-java";

pub struct Builder {
    pub store: Store,
    pub profiles: PathBuf,
}

pub struct GameRequest<'a> {
    pub game: &'a Game,
    pub branch: &'a str,
    /// Who accepted the game's terms, required when the catalog lists any.
    pub accept_terms: Option<String>,
    /// Delete the staging dir after sealing (saves disk, loses SteamCMD deltas).
    pub drop_staging: bool,
}

impl Builder {
    /// Upstream version a build would produce right now.
    pub async fn resolve(&self, game: &Game, branch: &str) -> Result<String> {
        if game.key == MINECRAFT {
            if let Some((ty, version, build)) = mcjars::parse_branch(branch) {
                return Ok(mcjars::resolve(&ty, &version, build.as_deref()).await?.build);
            }
        }
        match &game.source {
            Source::Steamcmd { app_id, .. } => steamcmd::latest_build(*app_id, branch).await,
            Source::Archive { version, .. } | Source::File { version, .. } => Ok(version.clone()),
        }
    }

    pub async fn build_game(&self, req: GameRequest<'_>) -> Result<Manifest> {
        let game = req.game;
        if game.key == MINECRAFT {
            if let Some((ty, version, build)) = mcjars::parse_branch(req.branch) {
                return self.build_minecraft(game, req.branch, &ty, &version, build.as_deref(), req.accept_terms).await;
            }
        }
        let branch = game
            .branch(req.branch)
            .with_context(|| format!("{} has no branch {}", game.key, req.branch))?;
        if branch.password_required {
            bail!("branch {} of {} is password protected", branch.id, game.key);
        }
        if game.legal.is_some() && req.accept_terms.is_none() {
            let url = game.legal.as_ref().and_then(|l| l.terms_url.clone()).unwrap_or_default();
            bail!("{} requires accepting its terms first ({url}); pass --accept-terms <name>", game.key);
        }

        let dir = self.store.game_staging(&game.key, &branch.id);
        tracing::info!(game = %game.key, branch = %branch.id, "staging");
        let version = match &game.source {
            Source::Steamcmd { app_id, platform, anonymous } => {
                let v = steamcmd::install(&dir, *app_id, &branch.id, platform.as_deref(), *anonymous).await?;
                steamcmd::add_steamclient(&dir)?;
                v
            }
            Source::Archive { version, url, sha256, archive_type, subdir } => {
                archive::stage_archive(&self.store, &dir, url, sha256, archive_type, subdir.as_deref()).await?;
                version.clone()
            }
            Source::File { version, url, sha256, filename, subdir } => {
                archive::stage_file(&self.store, &dir, url, sha256, filename, subdir.as_deref()).await?;
                version.clone()
            }
        };

        let profile = Profile::load(&self.profiles, &game.key)?;
        for f in &profile.file {
            if f.to.split('/').any(|c| c == "..") || f.to.starts_with('/') {
                bail!("profile file target escapes the image: {}", f.to);
            }
            let (blob, _) = crate::sources::fetch_blob(&self.store, &crate::sources::http(), &f.url, Some(&f.sha256), None).await?;
            let to = dir.join(&f.to);
            std::fs::create_dir_all(to.parent().unwrap())?;
            std::fs::copy(blob, to)?;
        }
        for x in &profile.extra {
            archive::add_archive(&self.store, &dir, &x.url, &x.sha256, &x.archive, &x.into).await?;
        }
        profile.apply(&dir)?;

        tracing::info!(game = %game.key, %version, "sealing");
        let store = self.store.clone();
        let staged = dir.clone();
        let sealed = tokio::task::spawn_blocking(move || {
            let seal = if req.drop_staging { seal_consuming } else { seal };
            seal(&store, &staged, Owner::Force(1000, 1000), &[])
        })
        .await??;

        let manifest = Manifest {
            schema: 1,
            id: sealed.image.sha256.clone(),
            kind: Kind::Game,
            key: game.key.clone(),
            branch: Some(branch.id.clone()),
            version,
            source: serde_json::to_value(&game.source)?,
            runtime: Some(game.runtime.clone()),
            executable: Some(game.executable.clone()),
            writable: profile.writable,
            oci_config: None,
            legal_accepted: req.accept_terms,
            files: sealed.files,
            bytes: sealed.bytes,
            image: sealed.image,
            cfs: sealed.cfs,
            created_at: chrono::Utc::now(),
            store_version: env!("CARGO_PKG_VERSION").into(),
        };
        self.store.commit(&manifest)?;
        Ok(manifest)
    }

    /// Any Minecraft server type and version, sealed from the mcjars install
    /// recipe. Branch `paper-1.21.1` becomes `refs/games/minecraft-java/paper-1.21.1`;
    /// the artifact records which Java runtime that Minecraft version needs.
    async fn build_minecraft(
        &self,
        game: &Game,
        branch: &str,
        ty: &str,
        version: &str,
        build: Option<&str>,
        accept_terms: Option<String>,
    ) -> Result<Manifest> {
        if game.legal.is_some() && accept_terms.is_none() {
            let url = game.legal.as_ref().and_then(|l| l.terms_url.clone()).unwrap_or_default();
            bail!("{} requires accepting its terms first ({url}); pass --accept-terms <name>", game.key);
        }
        let started = std::time::Instant::now();
        let resolved = mcjars::resolve(ty, version, build).await?;
        if let Some(id) = self.store.refs(&Kind::Game, &game.key, Some(branch))?.builds.get(&resolved.build) {
            if let Some(m) = self.store.manifest(id)?.filter(|_| self.store.present(id)) {
                return Ok(m);
            }
        }
        let dir = self.store.game_staging(&game.key, branch);
        let root = dir.join("minecraft-java");
        tracing::info!(%branch, build = %resolved.build, "staging");
        let blobs = mcjars::stage(&self.store, &root, &resolved.recipe).await?;
        tracing::info!(%branch, ms = started.elapsed().as_millis() as u64, "staged");

        let profile = Profile::load(&self.profiles, &game.key)?;
        profile.apply(&dir)?;

        let (store, staged) = (self.store.clone(), dir.clone());
        let sealed = tokio::task::spawn_blocking(move || seal(&store, &staged, Owner::Force(1000, 1000), &[])).await??;
        // The sealed pack holds everything; the blobs only served this build.
        std::fs::remove_dir_all(&dir)?;
        for blob in blobs {
            let _ = std::fs::remove_file(blob);
        }

        let manifest = Manifest {
            schema: 1,
            id: sealed.image.sha256.clone(),
            kind: Kind::Game,
            key: game.key.clone(),
            branch: Some(branch.to_string()),
            version: resolved.build.clone(),
            source: serde_json::json!({ "kind": "mcjars", "type": ty, "minecraft": version, "build": resolved.build }),
            runtime: Some(RuntimeId(mcjars::java_runtime(version).to_string())),
            executable: Some(game.executable.clone()),
            writable: profile.writable,
            oci_config: None,
            legal_accepted: accept_terms,
            files: sealed.files,
            bytes: sealed.bytes,
            image: sealed.image,
            cfs: sealed.cfs,
            created_at: chrono::Utc::now(),
            store_version: env!("CARGO_PKG_VERSION").into(),
        };
        self.store.commit(&manifest)?;
        tracing::info!(%branch, build = %resolved.build, ms = started.elapsed().as_millis() as u64, "sealed");
        Ok(manifest)
    }

    pub async fn build_runtime(&self, id: &RuntimeId) -> Result<Manifest> {
        let def = id.def().with_context(|| format!("unknown runtime {id}"))?;
        let dir = self.store.runtime_staging(def.id);
        tracing::info!(runtime = def.id, image = def.oci, "pulling");
        let (digest, config) = oci::stage(&self.store, &dir, def.oci).await?;
        // The sandbox binds the game onto /home/container and mounts tmpfs on
        // /tmp and /run; make sure those exist even in images that lack them.
        for (d, mode) in [("home/container", 0o755), ("tmp", 0o1777), ("run", 0o755)] {
            let p = dir.join(d);
            if !p.exists() {
                std::fs::create_dir_all(&p)?;
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode))?;
                if d == "home/container" {
                    std::os::unix::fs::chown(&p, Some(1000), Some(1000))?;
                }
            }
        }
        // Docker bind-mounts these at run time; give the sandbox real files to bind onto.
        for f in ["etc/resolv.conf", "etc/hosts", "etc/hostname"] {
            let p = dir.join(f);
            if std::fs::symlink_metadata(&p).is_err() {
                std::fs::create_dir_all(p.parent().unwrap())?;
                std::fs::write(&p, "")?;
            }
        }
        let store = self.store.clone();
        let staged = dir.clone();
        let sealed = tokio::task::spawn_blocking(move || seal(&store, &staged, Owner::Keep, &[])).await??;
        std::fs::remove_dir_all(&dir)?;
        let manifest = Manifest {
            schema: 1,
            id: sealed.image.sha256.clone(),
            kind: Kind::Runtime,
            key: def.id.to_string(),
            branch: None,
            version: digest,
            source: serde_json::json!({ "kind": "oci", "image": def.oci }),
            runtime: None,
            executable: None,
            writable: vec![],
            oci_config: Some(config),
            legal_accepted: None,
            files: sealed.files,
            bytes: sealed.bytes,
            image: sealed.image,
            cfs: sealed.cfs,
            created_at: chrono::Utc::now(),
            store_version: env!("CARGO_PKG_VERSION").into(),
        };
        self.store.commit(&manifest)?;
        Ok(manifest)
    }
}
