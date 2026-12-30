//! Pallet Store: one way to fetch, version and serve every game server Pallet
//! runs, whether it comes from SteamCMD, a publisher download or a jar, and
//! whether it runs natively, on Java/.NET, or under Wine/Proton.

mod api;
mod builder;
mod cas;
mod catalog;
mod compat;
mod runtime;
mod seal;
mod sources;
mod store;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use builder::{Builder, GameRequest};
use catalog::Source;
use runtime::{RuntimeId, RUNTIMES};
use store::{Kind, Store};

#[derive(Parser)]
#[command(name = "pallet-store", version, about = "Fetch, seal and serve game server images for Pallet")]
struct Cli {
    /// Store directory.
    #[arg(long, env = "PALLET_STORE_ROOT", default_value = "/var/lib/pallet/store")]
    root: PathBuf,
    /// Per-game build profiles (`<key>.toml`).
    #[arg(long, env = "PALLET_STORE_PROFILES", default_value = "/etc/pallet/profiles")]
    profiles: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Import catalog files written by `pallet export` (a game.json or a directory).
    Import { paths: Vec<PathBuf> },
    /// List games, optionally filtered by runtime or source kind.
    Games {
        #[arg(long)]
        runtime: Option<String>,
        #[arg(long)]
        source: Option<String>,
    },
    /// List runtimes and how many games use each.
    Runtimes,
    /// Show the upstream version a build would produce now.
    Resolve {
        key: String,
        #[arg(long, default_value = "public")]
        branch: String,
    },
    /// Download, seal and register a game build.
    Build {
        key: String,
        #[arg(long, default_value = "public")]
        branch: String,
        /// Record that this operator accepted the game's terms.
        #[arg(long)]
        accept_terms: Option<String>,
        /// Remove the staging dir after sealing.
        #[arg(long)]
        drop_staging: bool,
    },
    /// Pull a runtime's OCI image and seal it.
    BuildRuntime { id: String },
    /// Prebuild the Wine/Proton prefix of a runtime's latest build as a read-only layer.
    BuildCompat {
        runtime: String,
        /// Steam app id of the Proton prefix (`.proton-prefix/<appid>`).
        #[arg(long)]
        app_id: Option<u32>,
        /// Rebuild even if a layer for this runtime build exists.
        #[arg(long)]
        force: bool,
    },
    /// Give sealed artifacts a content-addressed form (metadata image plus
    /// shared object packs), verified file by file against the image.
    ConvertCfs {
        ids: Vec<String>,
        /// Every artifact whose image is present.
        #[arg(long)]
        all: bool,
        /// Delete each image after its composefs form verified.
        #[arg(long)]
        drop_image: bool,
    },
    /// List the Minecraft versions mcjars has for a server type (`paper`, `forge`, ...).
    McVersions { server_type: String },
    /// Seal the newest build of every version of the given Minecraft server
    /// types, so no server ever waits for an install. Skips what is sealed.
    McSync {
        /// Server types, e.g. paper forge neoforge fabric vanilla.
        #[arg(required = true)]
        types: Vec<String>,
        /// Builds running at once.
        #[arg(long, default_value_t = 6)]
        jobs: usize,
        /// Only versions containing this text (`1.21`).
        #[arg(long)]
        filter: Option<String>,
        /// Record that this operator accepted the Minecraft EULA.
        #[arg(long)]
        accept_terms: String,
        /// List what would be built.
        #[arg(long)]
        dry_run: bool,
    },
    /// Print a game's sealed builds.
    Show {
        key: String,
        #[arg(long, default_value = "public")]
        branch: String,
    },
    /// Serve the HTTP API.
    Serve {
        #[arg(long, env = "PALLET_STORE_BIND", default_value = "127.0.0.1:8090")]
        bind: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let cli = Cli::parse();
    let store = Store::open(&cli.root)?;
    let builder = Builder { store: store.clone(), profiles: cli.profiles.clone() };

    match cli.cmd {
        Cmd::Import { paths } => {
            let mut games = store.catalog()?;
            for p in &paths {
                let n = catalog::import(p, &mut games).with_context(|| format!("importing {}", p.display()))?;
                println!("{:>4} entries from {}", n, p.display());
            }
            store.save_catalog(&games)?;
            println!("catalog now has {} games", games.len());
        }
        Cmd::Games { runtime, source } => {
            for g in store.catalog()?.values() {
                let kind = match &g.source {
                    Source::Steamcmd { app_id, platform, anonymous } => {
                        format!("steamcmd {app_id}{}{}", platform.as_deref().map(|p| format!(" ({p})")).unwrap_or_default(), if *anonymous { "" } else { " [auth]" })
                    }
                    Source::Archive { version, .. } => format!("archive {version}"),
                    Source::File { version, .. } => format!("file {version}"),
                };
                if runtime.as_deref().is_some_and(|r| r != g.runtime.0) || source.as_deref().is_some_and(|s| !kind.starts_with(s)) {
                    continue;
                }
                let latest = store.available(&Kind::Game, &g.key, Some("public"))?.latest;
                println!("{:<36} {:<16} {:<30} {}", g.key, g.runtime.0, kind, latest.map(|l| l[..12].to_string()).unwrap_or_else(|| "-".into()));
            }
        }
        Cmd::Runtimes => {
            let games = store.catalog()?;
            let mut users: BTreeMap<&str, usize> = BTreeMap::new();
            for g in games.values() {
                *users.entry(g.runtime.0.as_str()).or_default() += 1;
            }
            for r in RUNTIMES {
                let latest = store.available(&Kind::Runtime, r.id, None)?.latest;
                let compat = latest
                    .as_ref()
                    .map(|l| store.refs(&Kind::Compat, r.id, None).map(|c| c.builds.keys().any(|v| v.starts_with(l.as_str()))))
                    .transpose()?
                    .unwrap_or(false);
                println!(
                    "{:<16} {:>3} games  {:<8?} {}{}  {}",
                    r.id,
                    users.get(r.id).unwrap_or(&0),
                    r.family,
                    latest.map(|l| l[..12].to_string()).unwrap_or_else(|| "-".into()),
                    if compat { " +prefix" } else { "" },
                    r.oci
                );
            }
        }
        Cmd::Resolve { key, branch } => {
            let games = store.catalog()?;
            let g = games.get(&key).with_context(|| format!("unknown game {key}"))?;
            println!("{}", builder.resolve(g, &branch).await?);
        }
        Cmd::Build { key, branch, accept_terms, drop_staging } => {
            let games = store.catalog()?;
            let game = games.get(&key).with_context(|| format!("unknown game {key}"))?;
            let m = builder.build_game(GameRequest { game, branch: &branch, accept_terms, drop_staging }).await?;
            println!("{}", serde_json::to_string_pretty(&m)?);
        }
        Cmd::BuildRuntime { id } => {
            let m = builder.build_runtime(&RuntimeId(id)).await?;
            println!("{}", serde_json::to_string_pretty(&m)?);
        }
        Cmd::BuildCompat { runtime, app_id, force } => {
            let m = builder.build_compat(&RuntimeId(runtime), app_id, force).await?;
            println!("{}", serde_json::to_string_pretty(&m)?);
        }
        Cmd::ConvertCfs { mut ids, all, drop_image } => {
            if all {
                for e in std::fs::read_dir(store.root.join("manifests"))? {
                    let name = e?.file_name().to_string_lossy().into_owned();
                    if let Some(id) = name.strip_suffix(".json").filter(|n| store::is_hex_id(n)) {
                        if store.image_path(id).exists() {
                            ids.push(id.to_string());
                        }
                    }
                }
            }
            tokio::task::spawn_blocking(move || cas::convert(&store, &ids, drop_image)).await??;
        }
        Cmd::McVersions { server_type } => {
            for v in sources::mcjars::versions(&server_type.to_ascii_uppercase()).await? {
                println!("{v}");
            }
        }
        Cmd::McSync { types, jobs, filter, accept_terms, dry_run } => {
            mc_sync(&builder, &store, types, jobs, filter, accept_terms, dry_run).await?;
        }
        Cmd::Show { key, branch } => {
            let refs = store.refs(&Kind::Game, &key, Some(&branch))?;
            println!("{}", serde_json::to_string_pretty(&refs)?);
        }
        Cmd::Serve { bind } => {
            let state = Arc::new(api::AppState {
                catalog: store.catalog()?,
                builder,
                jobs: tokio::sync::Mutex::new(HashMap::new()),
                next_job: AtomicU64::new(1),
                build_lock: tokio::sync::Mutex::new(()),
            });
            let listener = tokio::net::TcpListener::bind(&bind).await?;
            tracing::info!("pallet-store listening on {bind}");
            axum::serve(listener, api::router(state)).await?;
        }
    }
    Ok(())
}

async fn mc_sync(
    builder: &Builder,
    store: &Store,
    types: Vec<String>,
    jobs: usize,
    filter: Option<String>,
    accept_terms: String,
    dry_run: bool,
) -> Result<()> {
    use futures_util::StreamExt;
    let games = store.catalog()?;
    let game = games.get(builder::MINECRAFT).context("catalog has no minecraft-java; run import first")?;
    let mut branches = Vec::new();
    for ty in &types {
        let ty = ty.to_ascii_uppercase();
        for v in sources::mcjars::versions(&ty).await? {
            if filter.as_deref().is_some_and(|f| !v.contains(f)) {
                continue;
            }
            branches.push(format!("{}-{v}", ty.to_ascii_lowercase()));
        }
    }
    println!("{} branches", branches.len());
    if dry_run {
        for b in &branches {
            println!("{b}");
        }
        return Ok(());
    }
    let started = std::time::Instant::now();
    let results: Vec<(String, std::result::Result<(f64, u64, bool), String>)> = futures_util::stream::iter(branches)
        .map(|branch| {
            let accept = accept_terms.clone();
            async move {
                let t = std::time::Instant::now();
                let before = builder.store.refs(&Kind::Game, &game.key, Some(&branch)).map(|r| r.builds.len()).unwrap_or(0);
                let r = builder
                    .build_game(GameRequest { game, branch: &branch, accept_terms: Some(accept), drop_staging: true })
                    .await
                    .map(|m| {
                        let fresh = builder.store.refs(&Kind::Game, &game.key, Some(&branch)).map(|r| r.builds.len()).unwrap_or(0) > before;
                        (t.elapsed().as_secs_f64(), m.cfs.map(|c| c.new_bytes).unwrap_or(0), fresh)
                    })
                    .map_err(|e| format!("{e:#}"));
                (branch, r)
            }
        })
        .buffer_unordered(jobs.max(1))
        .collect()
        .await;
    let (mut built, mut skipped, mut failed, mut bytes, mut slowest) = (0, 0, 0, 0u64, (0f64, String::new()));
    for (branch, r) in &results {
        match r {
            Ok((secs, new_bytes, true)) => {
                built += 1;
                bytes += new_bytes;
                if *secs > slowest.0 {
                    slowest = (*secs, branch.clone());
                }
            }
            Ok(_) => skipped += 1,
            Err(e) => {
                failed += 1;
                println!("FAILED {branch}: {e}");
            }
        }
    }
    println!(
        "built {built}, already sealed {skipped}, failed {failed}; {:.1} GB new; {:.0}s total, slowest {} {:.1}s",
        bytes as f64 / 1e9,
        started.elapsed().as_secs_f64(),
        slowest.1,
        slowest.0
    );
    if failed > 0 {
        anyhow::bail!("{failed} builds failed");
    }
    Ok(())
}
