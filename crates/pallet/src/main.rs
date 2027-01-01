mod add;
mod compile;
mod egg;
mod index;
mod manifest;
mod store;
mod update;
mod vm;
mod web;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use manifest::Catalog;

#[derive(Parser)]
#[command(name = "pallet", version, about = "Describe a game server once, then fetch, seal, boot and test it in a microVM")]
struct Cli {
    /// The catalog folder (the one with games/ and runtimes/).
    #[arg(long, short = 'C', global = true, env = "PALLET_CATALOG")]
    catalog: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write a manifest for a new game from whatever you have
    #[command(after_help = "Accepts a Steam app id or store page, a game name, a Pterodactyl or Pelican egg, a GitHub repository, a direct download, a web page or a local server folder.")]
    Add {
        what: String,
        /// Folder name in the catalog. The default comes from the game's name.
        #[arg(long)]
        key: Option<String>,
        /// Print the manifest, write nothing
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        force: bool,
    },
    /// Find mistakes in manifests
    Check { keys: Vec<String> },
    /// Print the start script a manifest compiles to
    Script { key: String },
    /// Boot games in real microVMs: start, query, stop, start again
    Test {
        #[arg(required = true)]
        keys: Vec<String>,
        /// Set an option, for example `-o max_players=8`
        #[arg(long = "option", short = 'o', value_name = "NAME=VALUE")]
        options: Vec<String>,
        /// Memory of the VM in MB
        #[arg(long)]
        memory: Option<u32>,
        /// Skip the second start
        #[arg(long)]
        once: bool,
        /// Keep the downloaded build. By default it is deleted after the test
        #[arg(long)]
        keep: bool,
        /// Accept the terms of games that have some, under this name
        #[arg(long, value_name = "NAME")]
        accept_terms: Option<String>,
        /// Show the server console
        #[arg(long, short)]
        verbose: bool,
        /// Do not write results/<key>.json
        #[arg(long)]
        no_save: bool,
        #[arg(long, env = "PALLET_STORE_ROOT")]
        store: PathBuf,
        /// Scratch folder for disks and logs
        #[arg(long, env = "PALLET_WORK")]
        work: PathBuf,
        /// Kernel and boot disk of the guest
        #[arg(long, env = "PALLET_GUEST", default_value = "/etc/pallet/guest.json")]
        guest: PathBuf,
    },
    /// Download and seal games without testing them
    Fetch {
        #[arg(required = true)]
        keys: Vec<String>,
        /// Accept the terms of games that have some, under this name
        #[arg(long, value_name = "NAME")]
        accept_terms: Option<String>,
        #[arg(long, env = "PALLET_STORE_ROOT")]
        store: PathBuf,
        #[arg(long, env = "PALLET_WORK")]
        work: PathBuf,
    },
    /// Pin the newest version of every download
    Update {
        keys: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Show the catalog
    List {
        /// Only `verified`, `untested`, `stale`, `failed` or `draft`
        #[arg(long)]
        status: Option<String>,
    },
    /// Write catalog entries for `pallet-store import`, build profiles and start scripts
    Export { out: PathBuf, keys: Vec<String> },
    /// Rewrite index.json and the pictures in docs/assets
    Index {
        /// Fail if anything would change
        #[arg(long)]
        check: bool,
    },
    #[command(name = "__vm", hide = true)]
    Vm { job: PathBuf },
}

fn find_catalog(given: Option<PathBuf>) -> Result<Catalog> {
    if let Some(p) = given {
        return Catalog::open(&p);
    }
    let here = std::env::current_dir()?;
    for d in here.ancestors() {
        if d.join("runtimes/runtimes.toml").exists() {
            return Catalog::open(d);
        }
    }
    bail!("no catalog here. Run this inside the catalog repository or pass --catalog <folder>")
}

pub fn spec_hash(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().take(6).map(|b| format!("{b:02x}")).collect()
}

pub fn today() -> String {
    let days = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() / 86400).unwrap_or(0) as i64;
    // Civil date from a day count (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

fn keys_or_all(c: &Catalog, keys: Vec<String>) -> Result<Vec<String>> {
    if keys.is_empty() {
        c.keys()
    } else {
        Ok(keys)
    }
}

/// Everything `check` looks at: the rules, the compiler, and bash's own parser.
fn check_one(c: &Catalog, key: &str) -> Result<()> {
    let g = c.load(key)?;
    let text = compile::script(key, &g, &c.runtimes[&g.runtime])?;
    let o = std::process::Command::new("bash").args(["-n", "/dev/stdin"]).stdin(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn();
    let mut o = o.context("bash is not installed")?;
    std::io::Write::write_all(&mut o.stdin.take().unwrap(), text.as_bytes())?;
    let o = o.wait_with_output()?;
    if !o.status.success() {
        bail!("{key}: the generated script does not parse\n{}", String::from_utf8_lossy(&o.stderr));
    }
    Ok(())
}

fn main() {
    if let Err(e) = real_main() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn real_main() -> Result<()> {
    let cli = Cli::parse();
    if let Cmd::Vm { job } = &cli.cmd {
        return vm::inside(job);
    }
    let c = find_catalog(cli.catalog)?;
    match cli.cmd {
        Cmd::Vm { .. } => unreachable!(),
        Cmd::Add { what, key, dry_run, force } => add::run(&c, &what, key, dry_run, force),
        Cmd::Check { keys } => {
            let keys = keys_or_all(&c, keys)?;
            let mut bad = 0;
            for k in &keys {
                if let Err(e) = check_one(&c, k) {
                    eprintln!("{e:#}");
                    bad += 1;
                }
            }
            if bad > 0 {
                bail!("{bad} of {} manifests have problems", keys.len());
            }
            println!("{} manifests are fine", keys.len());
            Ok(())
        }
        Cmd::Script { key } => {
            let g = c.load(&key)?;
            print!("{}", compile::script(&key, &g, &c.runtimes[&g.runtime])?);
            Ok(())
        }
        Cmd::Test { keys, options, memory, once, keep, accept_terms, verbose, no_save, store, work, guest } => {
            let options = options.iter().map(|o| o.split_once('=').map(|(a, b)| (a.to_string(), b.to_string())).with_context(|| format!("{o}: write it as NAME=VALUE"))).collect::<Result<Vec<_>>>()?;
            for d in ["logs", "profiles", "vm"] {
                std::fs::create_dir_all(work.join(d))?;
            }
            let s = store::Store { root: store, work };
            let mut failed = 0;
            for key in &keys {
                let r = test_one(&c, &s, key, &options, memory, once, keep, accept_terms.as_deref(), verbose, &guest);
                let out = match r {
                    Ok(o) => o,
                    Err(e) => {
                        eprintln!("{key}: could not be tested\n{e:#}");
                        failed += 1;
                        continue;
                    }
                };
                let sec = |v: Option<f64>| v.map(|v| format!("{v:.1} s")).unwrap_or_else(|| "-".into());
                if out.status == "verified" {
                    println!("{key}: verified. First start {}, second {}, stop {}, {} MB memory, {}", sec(out.first_start), sec(out.second_start), sec(out.stop), out.memory_mb.unwrap_or(0), out.sockets.join(" "));
                } else {
                    println!("{key}: failed. {}", out.reason.as_deref().unwrap_or(""));
                    failed += 1;
                }
                if !no_save {
                    let mut kept = out.clone();
                    kept.reason = kept.reason.map(|r| r.lines().next().unwrap_or("").to_string());
                    std::fs::create_dir_all(c.root.join("results"))?;
                    std::fs::write(c.root.join(format!("results/{key}.json")), serde_json::to_string_pretty(&kept)? + "\n")?;
                }
            }
            if failed > 0 {
                bail!("{failed} of {} failed", keys.len());
            }
            Ok(())
        }
        Cmd::Fetch { keys, accept_terms, store, work } => {
            for d in ["logs", "profiles"] {
                std::fs::create_dir_all(work.join(d))?;
            }
            let s = store::Store { root: store, work };
            for key in &keys {
                let g = c.load(key)?;
                s.ensure_runtime(&g.runtime)?;
                let l = match s.game(key, &store::branch(&g)) {
                    Some(l) => l,
                    None => s.build(key, &g, &c.runtimes[&g.runtime], accept_terms.as_deref())?,
                };
                println!("{key}: build {}, {:.1} GB", l.manifest["version"].as_str().unwrap_or("?"), l.manifest["bytes"].as_u64().unwrap_or(0) as f64 / 1e9);
            }
            Ok(())
        }
        Cmd::Update { keys, dry_run } => update::run(&c, &keys_or_all(&c, keys)?, dry_run),
        Cmd::List { status } => {
            for e in index::entries(&c)? {
                if status.as_ref().is_some_and(|s| *s != e.status) {
                    continue;
                }
                println!("{:<38} {:<9} {:<15} {}", e.key, e.status, e.runtime, e.name);
            }
            Ok(())
        }
        Cmd::Export { out, keys } => {
            for d in ["games", "profiles", "scripts"] {
                std::fs::create_dir_all(out.join(d))?;
            }
            std::fs::write(out.join("index.json"), index::index(&c)?)?;
            for key in keys_or_all(&c, keys)? {
                let g = c.load(&key)?;
                let rt = &c.runtimes[&g.runtime];
                std::fs::write(out.join(format!("scripts/{key}.sh")), compile::script(&key, &g, rt)?)?;
                if g.source.minecraft.is_some() {
                    continue;
                }
                std::fs::create_dir_all(out.join("games").join(&key))?;
                std::fs::write(out.join(format!("games/{key}/game.json")), serde_json::to_string_pretty(&store::entry(&key, &g, rt)?)? + "\n")?;
                if let Some(p) = store::profile(&g)? {
                    std::fs::write(out.join(format!("profiles/{key}.toml")), p)?;
                }
            }
            Ok(())
        }
        Cmd::Index { check } => index::run(&c, check),
    }
}

#[allow(clippy::too_many_arguments)]
fn test_one(c: &Catalog, s: &store::Store, key: &str, options: &[(String, String)], memory: Option<u32>, once: bool, keep: bool, terms: Option<&str>, verbose: bool, guest: &Path) -> Result<vm::Outcome> {
    let g = c.load(key)?;
    let rt = &c.runtimes[&g.runtime];
    let script = compile::script(key, &g, rt)?;
    for (n, o) in &g.options {
        if o.required && !options.iter().any(|(k, _)| k == n) {
            bail!("{key} needs {n}: {}. Pass it with -o {n}=...", o.label.as_deref().unwrap_or("no default"));
        }
    }
    let branch = store::branch(&g);
    s.keep(key);
    let image = match s.game(key, &branch) {
        Some(l) => l,
        None => {
            eprintln!("  downloading {key}");
            s.build(key, &g, rt, terms)?
        }
    };
    // A Minecraft build knows which Java it needs.
    let java = image.manifest["runtime"].as_str().filter(|r| g.source.minecraft.is_some() && !r.is_empty());
    let runtime = s.ensure_runtime(java.unwrap_or(&g.runtime))?;
    let dir = s.work.join("vm").join(key);
    eprintln!("  starting {key}");
    let r = vm::Settings {
        key,
        game: &g,
        script: &script,
        runtime: &runtime,
        image: &image,
        dir: dir.clone(),
        guest: guest.to_path_buf(),
        options: options.to_vec(),
        memory,
        once,
        accept_terms: terms.is_some(),
        verbose,
    }
    .run();
    for n in 1..=2 {
        for f in ["console", "vmm"] {
            let to = s.work.join(format!("logs/{key}.{f}-{n}.log"));
            let _ = std::fs::remove_file(&to);
            let _ = std::fs::rename(dir.join(format!("{f}-{n}.log")), to);
        }
    }
    // What a failed server wrote itself (its logs, crash reports) often explains more than the console.
    let data = s.work.join(format!("logs/{key}.data.img"));
    let _ = std::fs::remove_file(&data);
    if r.is_err() && std::fs::rename(dir.join("data.img"), &data).is_ok() {
        eprintln!("  the server's own files are in {}, look inside with debugfs", data.display());
    }
    let mut out = match r {
        Ok(mut o) => {
            o.status = "verified".into();
            o
        }
        Err(e) => vm::Outcome { status: "failed".into(), reason: Some(format!("{e:#}")), ..Default::default() },
    };
    out.spec = spec_hash(&c.text(key)?);
    out.date = today();
    out.build = image.manifest["version"].as_str().unwrap_or_default().to_string();
    out.files = image.manifest["files"].as_u64().unwrap_or(0);
    out.bytes = image.manifest["bytes"].as_u64().unwrap_or(0);
    let _ = std::fs::remove_dir_all(&dir);
    if !keep {
        s.evict(key, &branch)?;
    }
    Ok(out)
}
