//! Pallet node: boots game servers in microVMs straight from Pallet Store
//! artifacts. No per-server build: one generic guest, plus a runtime image,
//! a game image, a data disk and a small config disk per instance.

mod memstore;
mod pager;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(name = "pallet-node", version, about = "Run game servers in microVMs from Pallet Store artifacts")]
struct Cli {
    #[arg(long, env = "PALLET_STORE_URL", default_value = "http://127.0.0.1:8090")]
    store_url: String,
    /// Local store root; images found here are used in place instead of downloaded.
    #[arg(long, env = "PALLET_STORE_ROOT", default_value = "/var/lib/pallet/store")]
    store_root: PathBuf,
    #[arg(long, env = "PALLET_NODE_ROOT", default_value = "/var/lib/pallet/node")]
    root: PathBuf,
    /// Output of the guest flake (kernel, initrd, store disk, cmdline).
    #[arg(long, env = "PALLET_GUEST", default_value = "/etc/pallet/guest.json")]
    guest: PathBuf,
    /// Start scripts written by `pallet export`, one `<game>.sh` per game.
    #[arg(long, env = "PALLET_SCRIPTS", default_value = "/etc/pallet/scripts")]
    scripts: PathBuf,
    /// One start script for every game, instead of those in `--scripts`.
    #[arg(long, env = "PALLET_DISPATCHER")]
    dispatcher: Option<PathBuf>,
    /// Public interface for port forwarding and NAT.
    #[arg(long, env = "PALLET_UPLINK", default_value = "eth0")]
    uplink: String,
    #[command(subcommand)]
    cmd: Cmd,
}

/// The script a guest runs for `game`.
fn start_script(one: Option<&Path>, dir: &Path, game: &str) -> Result<PathBuf> {
    if let Some(p) = one {
        return Ok(p.to_path_buf());
    }
    let p = dir.join(format!("{game}.sh"));
    if !p.is_file() {
        bail!("{} is missing. Write it with `pallet export` or pass --dispatcher", p.display());
    }
    Ok(p)
}

#[derive(clap::Args, Clone)]
struct UpArgs {
    name: String,
    #[arg(long)]
    game: String,
    #[arg(long, default_value = "public")]
    branch: String,
    /// Use another runtime than the catalog's (to test consolidation).
    #[arg(long)]
    runtime: Option<String>,
    #[arg(long, default_value_t = 2048)]
    mem: u32,
    #[arg(long, default_value_t = 2)]
    cpus: u32,
    #[arg(long, default_value_t = 20)]
    disk_gb: u32,
    /// Operator accepting the game's terms (sets the catalog's EULA variable).
    #[arg(long)]
    accept_terms: Option<String>,
    /// Extra environment, KEY=VALUE.
    #[arg(long = "env")]
    env: Vec<String>,
    /// Do not attach the runtime's prebuilt Wine/Proton prefix (the dispatcher builds one on the data disk).
    #[arg(long)]
    no_compat: bool,
    /// Attach full erofs images even where an artifact has a composefs form.
    #[arg(long)]
    no_cfs: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create (if needed) and start an instance.
    Up(UpArgs),
    /// Stop an instance; its data disk is kept.
    Down { name: String },
    /// Stop and delete an instance including its data.
    Rm { name: String },
    /// List instances.
    Ls,
    /// Send a line to the game console (stdin of the dispatcher: text console or RCON).
    Send { name: String, line: String },
    /// Start an instance, wait until the game reports ready, measure, stop.
    Bench {
        #[command(flatten)]
        up: UpArgs,
        #[arg(long, default_value_t = 900)]
        timeout: u64,
        /// Keep the instance running after the measurement.
        #[arg(long)]
        keep: bool,
        /// Record when a console line first contains NEEDLE, as NAME=NEEDLE.
        #[arg(long = "mark")]
        marks: Vec<String>,
    },
    /// Boot a game until ready and snapshot it as the template for `spawn`.
    Template {
        #[command(flatten)]
        up: UpArgs,
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
    /// Start a new server by restoring the game's template snapshot.
    Spawn {
        name: String,
        #[arg(long)]
        game: String,
    },
    /// Pack a raw guest memory file into the memory store (dedupe + zstd).
    MemPack {
        memory: PathBuf,
        /// Name of the new pack.
        #[arg(long)]
        name: String,
        /// Where to write the chunk map.
        #[arg(long)]
        map: PathBuf,
        #[arg(long, default_value_t = 64)]
        chunk_kb: usize,
        #[arg(long, value_enum, default_value_t = memstore::Codec::Zstd)]
        codec: memstore::Codec,
        /// zstd level, or lz4 HC level.
        #[arg(long, default_value_t = 3)]
        level: i32,
        /// Store these chunks first, in this order: a pager's fault log
        /// (pager-faults.bin: u32 ms, u32 chunk per fault).
        #[arg(long)]
        order: Option<PathBuf>,
    },
    /// Rebuild a memory file from the memory store.
    MemActivate {
        map: PathBuf,
        out: PathBuf,
        /// Decompress chunks straight into place, zero pages included.
        #[arg(long)]
        direct: bool,
    },
    /// Fill a restoring guest's RAM from the memory store (cloud-hypervisor
    /// `memory_restore_mode=external` connects to `socket`).
    MemPager { map: PathBuf, socket: PathBuf },
    /// Check a memory file against its chunk map.
    MemVerify { map: PathBuf, file: PathBuf },
    /// Keep a game's template memory in RAM, so `spawn` skips activation.
    Warm { game: String },
    /// Drop a game's template memory from RAM.
    Cool { game: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PortAlloc {
    name: String,
    env: Option<String>,
    proto: String,
    port: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Instance {
    name: String,
    game: String,
    branch: String,
    artifact: String,
    runtime: String,
    runtime_artifact: String,
    /// Prebuilt Wine/Proton prefix stacked under /home/container (vdf).
    #[serde(default)]
    compat_artifact: Option<String>,
    /// Shared object packs attached after the other disks (composefs artifacts).
    #[serde(default)]
    packs: Vec<String>,
    index: u32,
    mem: u32,
    cpus: u32,
    ports: Vec<PortAlloc>,
    running: bool,
}

struct Node {
    cli: Cli,
    http: reqwest::Client,
}

impl Node {
    fn inst_dir(&self, name: &str) -> PathBuf {
        self.cli.root.join("instances").join(name)
    }

    fn load(&self, name: &str) -> Result<Option<Instance>> {
        let p = self.inst_dir(name).join("instance.json");
        if !p.exists() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(&std::fs::read(p)?)?))
    }

    fn save(&self, inst: &Instance) -> Result<()> {
        let dir = self.inst_dir(&inst.name);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("instance.json"), serde_json::to_vec_pretty(inst)?)?;
        Ok(())
    }

    fn all(&self) -> Result<Vec<Instance>> {
        let dir = self.cli.root.join("instances");
        let mut out = Vec::new();
        if dir.exists() {
            for e in std::fs::read_dir(dir)? {
                let name = e?.file_name().to_string_lossy().into_owned();
                if let Some(i) = self.load(&name)? {
                    out.push(i);
                }
            }
        }
        out.sort_by_key(|i| i.index);
        Ok(out)
    }

    async fn api(&self, path: &str) -> Result<Value> {
        let url = format!("{}{}", self.cli.store_url, path);
        let v: Value = self.http.get(&url).send().await?.json().await.with_context(|| format!("GET {url}"))?;
        if v["success"] != Value::Bool(true) {
            bail!("{url}: {}", v["error"]);
        }
        Ok(v["data"].clone())
    }

    /// Compat layer (prebuilt prefix) made for exactly this runtime build, if any.
    /// Proton prefixes are per app id, Wine prefixes per runtime build only.
    async fn compat_for(&self, runtime: &str, runtime_artifact: &str, app_id: Option<u64>) -> Option<String> {
        let refs = self.api(&format!("/api/v1/compat/{runtime}/builds")).await.ok()?;
        let builds = refs["builds"].as_object()?;
        app_id
            .and_then(|app| builds.get(&format!("{runtime_artifact}:{app}")))
            .or_else(|| builds.get(runtime_artifact))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }

    /// Path of an artifact's image, downloading it when the store is remote.
    async fn image(&self, id: &str) -> Result<PathBuf> {
        self.fetch("images", &format!("{id}.erofs"), id, &format!("/api/v1/artifacts/{id}/image")).await
    }

    /// Disk for one artifact: its composefs metadata image when it has one
    /// (plus the packs it needs), otherwise its full image.
    async fn layer(&self, id: &str, manifest: &Value, no_cfs: bool, packs: &mut Vec<String>) -> Result<PathBuf> {
        match manifest.get("cfs").filter(|c| c.is_object() && !no_cfs) {
            Some(cfs) => {
                let meta = cfs["meta"].as_str().context("cfs.meta")?;
                for p in cfs["packs"].as_array().into_iter().flatten().filter_map(|p| p.as_str()) {
                    if !packs.iter().any(|q| q == p) {
                        packs.push(p.to_string());
                    }
                }
                self.fetch("metas", &format!("{meta}.cfs"), meta, &format!("/api/v1/metas/{meta}")).await
            }
            None => self.image(id).await,
        }
    }

    /// A content-addressed file from the local store, the node cache, or the store API.
    async fn fetch(&self, dir: &str, file: &str, sha: &str, route: &str) -> Result<PathBuf> {
        let local = self.cli.store_root.join(dir).join(file);
        if local.exists() {
            return Ok(local);
        }
        let cached = self.cli.root.join(dir).join(file);
        if cached.exists() {
            return Ok(cached);
        }
        std::fs::create_dir_all(cached.parent().unwrap())?;
        let url = format!("{}{route}", self.cli.store_url);
        let mut resp = self.http.get(&url).send().await?.error_for_status()?;
        let tmp = cached.with_extension("part");
        let mut f = tokio::fs::File::create(&tmp).await?;
        use tokio::io::AsyncWriteExt;
        while let Some(chunk) = resp.chunk().await? {
            f.write_all(&chunk).await?;
        }
        f.flush().await?;
        let out = Command::new("sha256sum").arg(&tmp).output()?;
        let got = String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap_or_default().to_string();
        if got != sha {
            bail!("downloaded {file} hash {got} does not match {sha}");
        }
        std::fs::rename(&tmp, &cached)?;
        Ok(cached)
    }

    /// Ask the store to build a branch and wait for the sealed artifact id.
    async fn seal_on_demand(&self, game: &str, branch: &str, accept_terms: Option<&str>) -> Result<String> {
        let url = format!("{}/api/v1/games/{game}/{branch}/builds", self.cli.store_url);
        let started: Value = self.http.post(&url).json(&serde_json::json!({ "accept_terms": accept_terms })).send().await?.json().await?;
        let job = started["job"].as_u64().with_context(|| format!("store refused to build {game}/{branch}: {}", started["error"]))?;
        loop {
            let j = self.api(&format!("/api/v1/jobs/{job}")).await?;
            match j["state"].as_str() {
                Some("done") => return j["artifact"].as_str().map(str::to_string).context("finished job has no artifact"),
                Some("failed") => bail!("building {game}/{branch} failed: {}", j["error"].as_str().unwrap_or("unknown error")),
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    }

    async fn up(&self, a: &UpArgs) -> Result<Instance> {
        let game = self.api(&format!("/api/v1/games/{}", a.game)).await?;
        let refs = self.api(&format!("/api/v1/games/{}/{}/builds", a.game, a.branch)).await?;
        let artifact = match refs["latest"].as_str() {
            Some(id) => id.to_string(),
            // A Minecraft build line nobody asked for yet is sealed on first use.
            None if a.game == "minecraft-java" && a.branch != "public" => self.seal_on_demand(&a.game, &a.branch, a.accept_terms.as_deref()).await?,
            None => bail!("{} has no sealed build; run pallet-store build", a.game),
        };
        let manifest = self.api(&format!("/api/v1/artifacts/{artifact}")).await?;
        let runtime = a.runtime.clone().unwrap_or_else(|| manifest["runtime"].as_str().unwrap_or("steamrt-debian").to_string());
        let rrefs = self.api(&format!("/api/v1/runtimes/{runtime}/builds")).await?;
        let runtime_artifact = rrefs["latest"].as_str().with_context(|| format!("runtime {runtime} has no sealed build; run pallet-store build-runtime {runtime}"))?.to_string();
        let rmanifest = self.api(&format!("/api/v1/artifacts/{runtime_artifact}")).await?;
        let compat_artifact = if a.no_compat {
            None
        } else {
            self.compat_for(&runtime, &runtime_artifact, manifest["source"]["app_id"].as_u64()).await
        };
        let cmanifest = match &compat_artifact {
            Some(id) => Some(self.api(&format!("/api/v1/artifacts/{id}")).await?),
            None => None,
        };

        let existing = self.load(&a.name)?;
        let index = match &existing {
            Some(i) => i.index,
            None => {
                let used: Vec<u32> = self.all()?.iter().map(|i| i.index).collect();
                (1..250).find(|n| !used.contains(n)).context("no free instance slot")?
            }
        };
        let ports: Vec<PortAlloc> = game["ports"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|p| {
                let env = p["environment"].as_str().map(str::to_string);
                // A fixed port given with --env VAR=PORT wins over the slot's range
                // (some games only listen on publisher-fixed ports).
                let fixed = env.as_ref().and_then(|e| {
                    a.env.iter().find_map(|kv| kv.strip_prefix(&format!("{e}=")).and_then(|v| v.parse::<u16>().ok()))
                });
                PortAlloc {
                    name: p["name"].as_str().unwrap_or("port").to_string(),
                    env,
                    proto: p["protocol"].as_str().unwrap_or("udp").to_string(),
                    port: fixed.unwrap_or(30000 + (index * 10) as u16 + p["allocation_index"].as_u64().unwrap_or(0) as u16),
                }
            })
            .collect();
        let port_of = |idx: u64| 30000 + (index * 10) as u16 + idx as u16;

        let dir = self.inst_dir(&a.name);
        std::fs::create_dir_all(dir.join("config"))?;

        // Secrets survive restarts so configs written on first boot stay valid.
        let secrets_path = dir.join("secrets.json");
        let secrets: BTreeMap<String, String> = if secrets_path.exists() {
            serde_json::from_slice(&std::fs::read(&secrets_path)?)?
        } else {
            let s = BTreeMap::from([("control".to_string(), random_secret()?), ("player".to_string(), random_secret()?)]);
            std::fs::write(&secrets_path, serde_json::to_vec(&s)?)?;
            s
        };

        let mut env: BTreeMap<String, String> = BTreeMap::new();
        // Runtime image environment first (JAVA_HOME, WINE settings ...).
        let mut runtime_path = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string();
        for kv in rmanifest["oci_config"]["Env"].as_array().cloned().unwrap_or_default() {
            if let Some((k, v)) = kv.as_str().and_then(|s| s.split_once('=')) {
                match k {
                    "PATH" => runtime_path = v.to_string(),
                    "HOME" | "USER" | "HOSTNAME" => {}
                    _ => {
                        env.insert(k.to_string(), v.to_string());
                    }
                }
            }
        }
        env.insert("RUNTIME_PATH".into(), runtime_path);
        env.insert("STEAM_GAME_KEY".into(), a.game.clone());
        env.insert("SERVER_PORT".into(), port_of(0).to_string());
        env.insert("SERVER_IP".into(), "0.0.0.0".into());
        env.insert("SERVER_MEMORY".into(), a.mem.saturating_sub(256).to_string());
        env.insert("AUTO_UPDATE".into(), "0".into());
        env.insert("RUNTIME_CONTROL_SECRET".into(), secrets["control"].clone());
        env.insert("RCON_PASS".into(), secrets["control"].clone());
        env.insert("RUNTIME_PLAYER_SECRET".into(), secrets["player"].clone());
        if let Some(app) = manifest["source"]["app_id"].as_u64() {
            env.insert("SRCDS_APPID".into(), app.to_string());
        }
        for (k, v) in game["env"].as_object().cloned().unwrap_or_default() {
            if let Some(val) = v.get("value").and_then(|x| x.as_str()) {
                env.insert(k, val.to_string());
            } else if let Some(idx) = v.get("allocation_index").and_then(|x| x.as_u64()) {
                env.insert(k, port_of(idx).to_string());
            }
        }
        for p in &ports {
            if let Some(e) = &p.env {
                env.insert(e.clone(), p.port.to_string());
            }
        }
        if let (Some(who), Some(var)) = (&a.accept_terms, game["legal"]["environment"].as_str()) {
            let value = game["legal"]["accepted_value"].as_str().unwrap_or("TRUE");
            env.insert(var.to_string(), value.to_string());
            env.insert("PALLET_TERMS_ACCEPTED_BY".into(), who.clone());
        }
        for kv in &a.env {
            let (k, v) = kv.split_once('=').context("--env expects KEY=VALUE")?;
            env.insert(k.into(), v.into());
        }
        env.insert("PALLET_IP".into(), format!("10.20.{index}.2/24"));
        env.insert("PALLET_GW".into(), format!("10.20.{index}.1"));
        env.insert("PALLET_DNS".into(), "1.1.1.1 9.9.9.9".into());

        let mut text = String::new();
        for (k, v) in &env {
            text.push_str(&format!("{k}='{}'\n", v.replace('\'', r"'\''")));
        }
        std::fs::write(dir.join("config/instance.env"), text)?;
        let script = start_script(self.cli.dispatcher.as_deref(), &self.cli.scripts, &a.game)?;
        std::fs::copy(&script, dir.join("config/runtime-dispatcher.sh")).with_context(|| format!("copying {}", script.display()))?;
        run("truncate", &["-s", "16M", path(&dir.join("config.img"))])?;
        run("mkfs.ext4", &["-q", "-F", "-d", path(&dir.join("config")), path(&dir.join("config.img"))])?;

        let data = dir.join("data.img");
        if !data.exists() {
            run("truncate", &["-s", &format!("{}G", a.disk_gb), path(&data)])?;
            run("mkfs.ext4", &["-q", "-F", path(&data)])?;
        }

        let guest: Value = serde_json::from_slice(&std::fs::read(&self.cli.guest).context("reading guest.json")?)?;
        let mut packs = Vec::new();
        let runtime_img = self.layer(&runtime_artifact, &rmanifest, a.no_cfs, &mut packs).await?;
        let game_img = self.layer(&artifact, &manifest, a.no_cfs, &mut packs).await?;
        let compat_img = match (&compat_artifact, &cmanifest) {
            (Some(id), Some(m)) => Some(self.layer(id, m, a.no_cfs, &mut packs).await?),
            _ => None,
        };
        let mut pack_paths = Vec::new();
        for p in &packs {
            pack_paths.push(self.fetch("packs", &format!("{p}.erofs"), p, &format!("/api/v1/packs/{p}")).await?);
        }

        let inst = Instance {
            name: a.name.clone(),
            game: a.game.clone(),
            branch: a.branch.clone(),
            artifact: artifact.clone(),
            runtime: runtime.clone(),
            runtime_artifact: runtime_artifact.clone(),
            compat_artifact: compat_artifact.clone(),
            packs: packs.clone(),
            index,
            mem: a.mem,
            cpus: a.cpus,
            ports,
            running: true,
        };

        let tap = make_tap(index)?;
        let console = dir.join("console.log");
        let _ = std::fs::remove_file(&console);
        let unit = reset_unit(&a.name);
        let disk = |p: &Path, ro: bool| format!("path={},image_type=raw,readonly={}", p.display(), if ro { "on" } else { "off" });
        let status = Command::new("systemd-run")
            .args(["--unit", &unit, "--collect", "--property=KillMode=mixed", "--"])
            .arg(std::env::var("PALLET_CLOUD_HYPERVISOR").unwrap_or_else(|_| "cloud-hypervisor".into()))
            .args(["--kernel", guest["kernel"].as_str().context("guest kernel")?])
            // The fast-boot guest has no initrd: the kernel mounts the erofs root itself.
            .args(guest["initrd"].as_str().map(|i| vec!["--initramfs", i]).unwrap_or_default())
            .args(["--cmdline", guest["cmdline"].as_str().context("guest cmdline")?])
            .args(["--cpus", &format!("boot={}", a.cpus)])
            .args(["--memory", &format!("size={}M,mergeable=on", a.mem)])
            // Lets `template` take the guest's page cache back before snapshotting,
            // and returns pages the guest frees later to the host.
            .args(["--balloon", "size=0,deflate_on_oom=on,free_page_reporting=on"])
            .arg("--disk")
            .arg(disk(Path::new(guest["store_disk"].as_str().context("guest store disk")?), true))
            .arg(disk(&runtime_img, true))
            .arg(disk(&game_img, true))
            .arg(disk(&data, false))
            .arg(disk(&dir.join("config.img"), true))
            // vdf: the guest init stacks it under the game image when present.
            .args(compat_img.iter().map(|p| disk(p, true)))
            // Object packs, found by serial: the guest stacks them as data-only
            // layers under the composefs metadata images on vdb, vdc and vdf.
            .args(pack_paths.iter().map(|p| format!("{},serial=pallet-pack", disk(p, true))))
            .args(["--net", &format!("tap={tap},mac=02:50:4c:00:{:02x}:{:02x},num_queues=4", index / 256, index % 256)])
            .args(["--serial", &format!("file={}", console.display())])
            // A pty-backed virtio console carries `pallet-node send` input into the game.
            .args(["--console", if guest["console"].as_str() == Some("pty") { "pty" } else { "off" }])
            .args(["--api-socket", &format!("path={}", dir.join("api.sock").display())])
            .args(["--seccomp", "true"])
            .status()?;
        if !status.success() {
            bail!("systemd-run failed");
        }
        self.save(&inst)?;
        self.apply_firewall()?;
        Ok(inst)
    }

    fn down(&self, name: &str) -> Result<()> {
        let mut inst = self.load(name)?.with_context(|| format!("no instance {name}"))?;
        let _ = Command::new("systemctl").args(["stop", &format!("pallet-vm-{name}")]).output();
        let _ = Command::new("systemctl").args(["stop", &format!("pallet-pager-{name}")]).output();
        let _ = Command::new("ip").args(["link", "del", &format!("pl{}", inst.index)]).output();
        inst.running = false;
        self.save(&inst)?;
        self.apply_firewall()
    }

    /// Host side of the guest's virtio console, as reported by cloud-hypervisor.
    /// One request to an instance's cloud-hypervisor API socket; returns the body.
    fn ch_api(&self, name: &str, method: &str, route: &str, body: Option<&Value>, timeout: Duration) -> Result<String> {
        use std::io::{Read, Write};
        let sock = self.inst_dir(name).join("api.sock");
        let mut s = std::os::unix::net::UnixStream::connect(&sock).with_context(|| format!("{name} is not running"))?;
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        s.write_all(
            format!("{method} /api/v1/{route} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                .as_bytes(),
        )?;
        // cloud-hypervisor keeps the connection open, so stop at Content-Length instead of EOF.
        s.set_read_timeout(Some(timeout))?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let resp = loop {
            let n = s.read(&mut chunk).with_context(|| route.to_string())?;
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let want = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()));
                // 204 No Content (pause, snapshot) has neither a body nor a length.
                if n == 0 || want.is_some_and(|w| body.len() >= w) || head.starts_with("HTTP/1.1 204") {
                    break text;
                }
            } else if n == 0 {
                break text;
            }
        };
        let (head, body) = resp.split_once("\r\n\r\n").unwrap_or((&resp, ""));
        if !head.starts_with("HTTP/1.1 2") {
            bail!("{method} {route}: {}", resp.trim());
        }
        Ok(body.to_string())
    }

    fn console_pty(&self, name: &str) -> Result<PathBuf> {
        let body = self.ch_api(name, "GET", "vm.info", None, Duration::from_secs(5))?;
        let info: Value = serde_json::from_str(body.trim()).context("vm.info")?;
        match (info["config"]["console"]["mode"].as_str(), info["config"]["console"]["file"].as_str()) {
            (Some("Pty"), Some(f)) => Ok(PathBuf::from(f)),
            _ => bail!("{name} has no console (start it with a guest whose \"console\" is \"pty\")"),
        }
    }

    fn send(&self, name: &str, line: &str) -> Result<()> {
        use std::io::Write;
        let pty = self.console_pty(name)?;
        run("stty", &["-F", path(&pty), "raw", "-echo"])?;
        let mut f = std::fs::OpenOptions::new().write(true).open(&pty)?;
        f.write_all(format!("{}\n", line.trim_end_matches('\n')).as_bytes())?;
        Ok(())
    }

    /// Rewrite the whole nftables table from the instance list.
    fn apply_firewall(&self) -> Result<()> {
        let mut rules = String::new();
        for i in self.all()?.iter().filter(|i| i.running) {
            for p in &i.ports {
                let proto = if p.proto == "tcp" { "tcp" } else { "udp" };
                rules.push_str(&format!(
                    "    iifname \"{}\" {proto} dport {} dnat to 10.20.{}.2:{}\n",
                    self.cli.uplink, p.port, i.index, p.port
                ));
            }
        }
        let script = format!(
            "table ip pallet-node {{}}\ndelete table ip pallet-node\ntable ip pallet-node {{\n  chain prerouting {{\n    type nat hook prerouting priority dstnat;\n{rules}  }}\n  chain postrouting {{\n    type nat hook postrouting priority srcnat;\n    ip saddr 10.20.0.0/16 oifname \"{}\" masquerade\n  }}\n}}\n",
            self.cli.uplink
        );
        let mut child = Command::new("nft").arg("-f").arg("-").stdin(std::process::Stdio::piped()).spawn()?;
        use std::io::Write;
        child.stdin.take().unwrap().write_all(script.as_bytes())?;
        if !child.wait()?.success() {
            bail!("nft failed");
        }
        Ok(())
    }

    async fn bench(&self, a: &UpArgs, timeout: u64, keep: bool, extra_marks: &[String]) -> Result<Value> {
        let mut needles: Vec<(String, String)> = vec![
            ("agent".into(), "PALLET: agent start".into()),
            ("agent".into(), "[Pallet] agent start".into()),
            ("launch".into(), "PALLET: launching".into()),
            ("launch".into(), "[Pallet] launching".into()),
            ("prefix_init".into(), "initializing the private Windows prefix".into()),
            ("prefix_update".into(), "updating the private Windows prefix".into()),
        ];
        for m in extra_marks {
            let (k, v) = m.split_once('=').context("--mark expects NAME=NEEDLE")?;
            needles.push((k.to_string(), v.to_string()));
        }
        let t0 = Instant::now();
        let inst = self.up(a).await?;
        let console = self.inst_dir(&a.name).join("console.log");
        let mut marks: BTreeMap<String, f64> = BTreeMap::new();
        let mut outcome = "timeout";
        let mut last_mem: Option<u64> = None;
        let mut fail_line = None;
        let deadline = Duration::from_secs(timeout);
        while t0.elapsed() < deadline {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let text = std::fs::read_to_string(&console).unwrap_or_default();
            let now = t0.elapsed().as_secs_f64();
            for (key, needle) in &needles {
                if !marks.contains_key(key) && text.contains(needle.as_str()) {
                    marks.insert(key.clone(), now);
                }
            }
            for line in text.lines() {
                if let Some(mb) = mem_line(line) {
                    last_mem = Some(mb);
                }
                if fail_line.is_none() && line.contains("SteamCMD runtime:") && !line.contains("listener ready") {
                    fail_line = Some(line.trim().to_string());
                }
            }
            // PALLET_READY_NEEDLE: a game line that marks ready better than its bound port
            // (Arma Reforger binds UDP long before the world is loaded).
            // PALLET_READY_A2S=1: ready when the game answers a Steam A2S_INFO query on its
            // query port (Icarus, Ground Branch: Wine games whose stdout is invisible and
            // whose gameplay socket is owned by Steam networking, so no marker ever appears).
            // PALLET_READY_UDP=1: ready when the query port is bound, for games that open it
            // but never answer (Ground Branch waits on a Steam login).
            let ready = if std::env::var("PALLET_READY_A2S").is_ok_and(|v| !v.is_empty() && v != "0") {
                a2s_answers(&inst)
            } else if std::env::var("PALLET_READY_UDP").is_ok_and(|v| !v.is_empty() && v != "0") {
                udp_query_bound(&inst)
            } else {
                match std::env::var("PALLET_READY_NEEDLE") {
                    Ok(n) if !n.is_empty() => text.contains(n.as_str()),
                    _ => text.contains("SteamCMD runtime: gameplay listener ready on port") || text.contains("Full Startup:"),
                }
            };
            if ready {
                marks.insert("ready".into(), now);
                outcome = "ready";
                break;
            }
            if text.contains("PALLET: dispatcher exited") || text.contains("[Pallet] dispatcher exited") {
                outcome = "exited";
                break;
            }
            if !unit_active(&format!("pallet-vm-{}", a.name)) && now > 5.0 {
                outcome = "vm-stopped";
                break;
            }
        }
        if outcome == "ready" {
            // Let it settle, then sample memory.
            tokio::time::sleep(Duration::from_secs(20)).await;
            let text = std::fs::read_to_string(&console).unwrap_or_default();
            for line in text.lines() {
                if let Some(mb) = mem_line(line) {
                    last_mem = Some(mb);
                }
            }
        }
        let tcp_probe: Vec<Value> = inst
            .ports
            .iter()
            .filter(|p| p.proto == "tcp")
            .map(|p| {
                let ok = std::net::TcpStream::connect_timeout(&format!("10.20.{}.2:{}", inst.index, p.port).parse().unwrap(), Duration::from_secs(2)).is_ok();
                serde_json::json!({ "port": p.port, "name": p.name, "open": ok })
            })
            .collect();
        let vm_rss_mb = unit_rss_mb(&format!("pallet-vm-{}", a.name));
        let text = std::fs::read_to_string(&console).unwrap_or_default();
        let tail: Vec<String> = text
            .lines()
            .filter(|l| !l.starts_with('[') && !l.trim().is_empty() && mem_line(l).is_none() && !l.trim_start().starts_with("Starting") && !l.trim_start().starts_with("Stopping"))
            .rev()
            .take(25)
            .map(|l| l.chars().take(220).collect())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let size = |id: &str| std::fs::metadata(self.cli.store_root.join("images").join(format!("{id}.erofs"))).map(|m| m.len()).unwrap_or(0);
        let pack_size: u64 = inst.packs.iter().map(|p| std::fs::metadata(self.cli.store_root.join("packs").join(format!("{p}.erofs"))).map(|m| m.len()).unwrap_or(0)).sum();
        let data_used = std::fs::metadata(self.inst_dir(&a.name).join("data.img")).map(|m| m.blocks() * 512).unwrap_or(0);
        if !keep {
            self.down(&a.name)?;
        }
        let result = serde_json::json!({
            "game": a.game,
            "runtime": inst.runtime,
            "outcome": outcome,
            "seconds": marks,
            "guest_mem_used_mb": last_mem,
            "vm_rss_mb": vm_rss_mb,
            "game_image_mb": size(&inst.artifact) / 1_000_000,
            "runtime_image_mb": size(&inst.runtime_artifact) / 1_000_000,
            "compat_artifact": inst.compat_artifact,
            "compat_image_mb": inst.compat_artifact.as_deref().map(|c| size(c) / 1_000_000),
            "data_disk_used_mb": data_used / 1_000_000,
            "packs": inst.packs.len(),
            "packs_mb": pack_size / 1_000_000,
            "tcp_probe": tcp_probe,
            "first_runtime_message": fail_line,
            "artifact": inst.artifact,
            "mem_limit_mb": a.mem,
            "cpus": a.cpus,
            "at": chrono::Utc::now(),
            "console_tail": tail,
        });
        let dir = self.cli.root.join("bench");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(format!("{}.json", a.game)), serde_json::to_vec_pretty(&result)?)?;
        Ok(result)
    }

    fn template_dir(&self, game: &str) -> PathBuf {
        self.cli.root.join("templates").join(game)
    }

    /// Boot the game once until it reports ready, then pause and snapshot the VM.
    /// The snapshot (memory + device state) and the data disk at that moment form
    /// the template every `spawn` restores from.
    async fn template(&self, a: &UpArgs, timeout: u64) -> Result<Value> {
        let r = self.bench(a, timeout, true, &[]).await?;
        if r["outcome"] != "ready" {
            let _ = self.down(&a.name);
            bail!("{} did not get ready ({}), no template made", a.game, r["outcome"]);
        }
        let tpl = self.template_dir(&a.game);
        self.cool(&a.game)?;
        let _ = std::fs::remove_dir_all(&tpl);
        std::fs::create_dir_all(tpl.join("snap"))?;
        // Inflate the balloon to everything but the guest's used memory plus headroom:
        // the guest drops its page cache, and those pages snapshot as zeros.
        let unit = format!("pallet-vm-{}", a.name);
        let rss_before = unit_rss_mb(&unit);
        let used = r["guest_mem_used_mb"].as_u64().unwrap_or(a.mem as u64 / 2);
        let balloon_mb = (a.mem as u64).saturating_sub(used + 1024);
        self.ch_api(&a.name, "PUT", "vm.resize", Some(&serde_json::json!({ "desired_balloon": balloon_mb << 20 })), Duration::from_secs(30))?;
        let mut last = rss_before.unwrap_or(0);
        let t_b = Instant::now();
        // The guest starts giving pages back after a few seconds; wait until it stops.
        while t_b.elapsed() < Duration::from_secs(60) {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let now = unit_rss_mb(&unit).unwrap_or(0);
            if t_b.elapsed() > Duration::from_secs(8) && last.abs_diff(now) < 32 {
                break;
            }
            last = now;
        }
        let rss_after = unit_rss_mb(&unit);
        let t0 = Instant::now();
        self.ch_api(&a.name, "PUT", "vm.pause", None, Duration::from_secs(30))?;
        let dest = serde_json::json!({ "destination_url": format!("file://{}", tpl.join("snap").display()) });
        self.ch_api(&a.name, "PUT", "vm.snapshot", Some(&dest), Duration::from_secs(600))?;
        let snapshot_s = t0.elapsed().as_secs_f64();
        // The guest stays paused until it is killed, so the data disk matches the snapshot.
        self.down(&a.name)?;
        let dir = self.inst_dir(&a.name);
        for f in ["data.img", "config.img", "secrets.json", "instance.json"] {
            run("cp", &["--sparse=always", path(&dir.join(f)), path(&tpl.join(f))])?;
        }
        std::fs::remove_dir_all(&dir)?;
        // Pack the guest memory into the memory store.
        let raw = tpl.join("snap/memory-ranges");
        let pack_name = format!("{}-{}", a.game, chrono::Utc::now().format("%Y%m%d%H%M%S"));
        let map = tpl.join("memory.map");
        let mut packed = memstore::Store::open(&self.cli.root)?.pack(&raw, &pack_name, &map, 64 * 1024, memstore::Codec::Zstd, 3, &[])?;
        // Record the order in which a restored guest needs its memory: resume
        // once with the pager serving faults only, then pack again in that order,
        // so a pager streaming the pack delivers what the guest needs first.
        let order = self.record_touch_order(&a.game, &format!("{}-order", a.name)).await;
        let order_stats = match &order {
            Ok(chunks) => {
                memstore::Store::remove_pack(&self.cli.root, &pack_name)?;
                packed = memstore::Store::open(&self.cli.root)?.pack(&raw, &pack_name, &map, 64 * 1024, memstore::Codec::Zstd, 3, chunks)?;
                serde_json::json!({ "faults": chunks.len() })
            }
            Err(e) => serde_json::json!({ "error": format!("{e:#}") }),
        };
        std::fs::remove_file(&raw)?;
        let meta = serde_json::json!({
            "game": a.game,
            "boot_ready_s": r["seconds"]["ready"],
            "snapshot_s": snapshot_s,
            "memory": packed,
            "touch_order": order_stats,
            "balloon_mb": balloon_mb,
            "vm_rss_mb_before_balloon": rss_before,
            "vm_rss_mb_after_balloon": rss_after,
            "mem_mb": a.mem,
            "cpus": a.cpus,
            "at": chrono::Utc::now(),
        });
        std::fs::write(tpl.join("template.json"), serde_json::to_vec_pretty(&meta)?)?;
        Ok(meta)
    }

    /// RAM copy of a template's memory (hot tier), named after its chunk map
    /// so a rebuilt template never reuses a stale copy.
    fn hot_memory(&self, game: &str) -> Result<PathBuf> {
        let map = std::fs::read(self.template_dir(game).join("memory.map")).with_context(|| format!("no packed template memory for {game}"))?;
        let id = blake3::hash(&map).to_hex();
        Ok(hot_dir()?.join(format!("{game}-{}.mem", &id[..16])))
    }

    /// Put a template's memory into RAM (decompressing it from the memory
    /// store) unless it is there already. Returns the activation stats if it ran.
    fn warm(&self, game: &str) -> Result<Option<memstore::ActivateStats>> {
        let hot = self.hot_memory(game)?;
        if hot.exists() {
            return Ok(None);
        }
        let direct = std::env::var("PALLET_MEM_DIRECT").is_ok_and(|v| v == "1");
        let stats = memstore::Store::open(&self.cli.root)?.activate(&self.template_dir(game).join("memory.map"), &hot, direct)?;
        Ok(Some(stats))
    }

    /// Drop a template's RAM copy. Running clones keep their mapping of it.
    fn cool(&self, game: &str) -> Result<()> {
        let prefix = format!("{game}-");
        for e in std::fs::read_dir(hot_dir()?)? {
            let p = e?.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if name.strip_prefix(&prefix).is_some_and(|rest| rest.len() == 20 && rest.ends_with(".mem")) {
                std::fs::remove_file(&p)?;
            }
        }
        Ok(())
    }

    /// Resume a template with a pager that only serves faults (no background
    /// fill) for ORDER_RECORD_S and return the chunks in the order the guest
    /// first touched them.
    async fn record_touch_order(&self, game: &str, name: &str) -> Result<Vec<u32>> {
        const ORDER_RECORD_S: u64 = 60;
        let delay = (ORDER_RECORD_S * 1000).to_string();
        let r = self.spawn_with(name, game, "external", &[("PALLET_PAGER_DELAY_MS", &delay), ("PALLET_PAGER_PRELOAD_MB", "0")]).await;
        let log = self.inst_dir(name).join("snap/pager-faults.bin");
        let t = Instant::now();
        while r.is_ok() && !log.exists() && t.elapsed() < Duration::from_secs(ORDER_RECORD_S + 60) {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let order = std::fs::read(&log).map(|d| d.chunks_exact(8).map(|r| u32::from_le_bytes(r[4..8].try_into().unwrap())).collect::<Vec<u32>>());
        let _ = self.down(name);
        let _ = std::fs::remove_dir_all(self.inst_dir(name));
        r?;
        Ok(order.context("the pager wrote no fault log")?)
    }

    /// New server from a game's template: copy its data disk and resume the
    /// snapshot. If the template's memory is hot (in RAM), map it copy-on-write
    /// as guest memory (`mmap`); otherwise resume at once with empty RAM that a
    /// pager fills from the memory store (`external`). PALLET_RESTORE_MODE
    /// forces a mode. The clone keeps the template's guest address and ports,
    /// so one clone per template runs at a time.
    async fn spawn(&self, name: &str, game: &str) -> Result<Value> {
        let mode = match std::env::var("PALLET_RESTORE_MODE") {
            Ok(m) => m,
            Err(_) if self.hot_memory(game)?.exists() => "mmap".into(),
            Err(_) => "external".into(),
        };
        self.spawn_with(name, game, &mode, &[]).await
    }

    /// `spawn` with an explicit restore mode and extra pager settings
    /// (PALLET_PAGER_* variables, see pager.rs).
    async fn spawn_with(&self, name: &str, game: &str, mode: &str, pager_env: &[(&str, &str)]) -> Result<Value> {
        let t0 = Instant::now();
        let tpl = self.template_dir(game);
        let mut inst: Instance = serde_json::from_slice(&std::fs::read(tpl.join("instance.json")).with_context(|| format!("no template for {game}; run pallet-node template"))?)?;
        if self.load(name)?.is_some() {
            bail!("instance {name} exists");
        }
        if let Some(other) = self.all()?.iter().find(|i| i.running && i.index == inst.index) {
            bail!("{} runs on the template's address 10.20.{}.2; stop it first", other.name, inst.index);
        }
        let dir = self.inst_dir(name);
        let snap = dir.join("snap");
        std::fs::create_dir_all(&snap)?;
        for f in ["data.img", "config.img", "secrets.json"] {
            run("cp", &["--sparse=always", path(&tpl.join(f)), path(&dir.join(f))])?;
        }
        let mut config: Value = serde_json::from_slice(&std::fs::read(tpl.join("snap/config.json"))?)?;
        for d in config["disks"].as_array_mut().into_iter().flatten() {
            let file = Path::new(d["path"].as_str().unwrap_or_default()).file_name().and_then(|f| f.to_str()).unwrap_or_default().to_string();
            if file == "data.img" || file == "config.img" {
                d["path"] = Value::String(path(&dir.join(&file)).to_string());
            }
        }
        config["serial"]["file"] = Value::String(path(&dir.join("console.log")).to_string());
        std::fs::write(snap.join("config.json"), serde_json::to_vec(&config)?)?;
        std::fs::copy(tpl.join("snap/state.json"), snap.join("state.json"))?;
        let activated = if mode == "external" {
            // No RAM copy first: a pager fills guest RAM from the memory store
            // while the guest already runs.
            let sock = snap.join("uffd.sock");
            let pager = format!("pallet-pager-{name}");
            let _ = Command::new("systemctl").args(["reset-failed", &pager]).output();
            let exe = std::env::current_exe()?;
            let map = tpl.join("memory.map");
            let tuning: Vec<String> = std::env::vars()
                .filter(|(k, _)| k.starts_with("PALLET_PAGER_"))
                .chain(pager_env.iter().map(|(k, v)| (k.to_string(), v.to_string())))
                .map(|(k, v)| format!("--setenv={k}={v}"))
                .collect();
            let mut args = vec!["--unit", &pager, "--collect"];
            args.extend(tuning.iter().map(String::as_str));
            // PALLET_MEM_STORE_ROOT: take the memory store (and map) from another node root.
            let store_root = std::env::var("PALLET_MEM_STORE_ROOT").map(PathBuf::from).unwrap_or_else(|_| self.cli.root.clone());
            let map = if store_root != self.cli.root { store_root.join("memory.map") } else { map };
            args.extend(["--", path(&exe), "--root", path(&store_root), "mem-pager", path(&map), path(&sock)]);
            run("systemd-run", &args)?;
            let t = Instant::now();
            while !sock.exists() {
                if t.elapsed() > Duration::from_secs(10) {
                    bail!("pager for {name} did not start");
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            None
        } else {
            let a = self.warm(game)?;
            std::os::unix::fs::symlink(self.hot_memory(game)?, snap.join("memory-ranges"))?;
            a
        };
        let prepare_s = t0.elapsed().as_secs_f64();

        make_tap(inst.index)?;
        let unit = reset_unit(name);
        let status = Command::new("systemd-run")
            .args(["--unit", &unit, "--collect", "--property=KillMode=mixed", "--"])
            .arg(std::env::var("PALLET_CLOUD_HYPERVISOR").unwrap_or_else(|_| "cloud-hypervisor".into()))
            .args(["--api-socket", &format!("path={}", dir.join("api.sock").display())])
            // mmap needs the patched cloud-hypervisor (fastboot/cloud-hypervisor-mmap-restore.patch).
            .args(["--restore", &format!("source_url=file://{},memory_restore_mode={mode},resume=true", snap.display())])
            .status()?;
        if !status.success() {
            bail!("systemd-run failed");
        }
        inst.name = name.to_string();
        inst.running = true;
        self.save(&inst)?;
        self.apply_firewall()?;

        // Give the game its memory back; the guest refills it on demand.
        let deflate = serde_json::json!({ "desired_balloon": 0 });
        for _ in 0..100 {
            if self.ch_api(name, "PUT", "vm.resize", Some(&deflate), Duration::from_secs(5)).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Ready = the game's first TCP port accepts connections again.
        // PALLET_SPAWN_PROBE_S=0 skips this for games whose TCP port never opens
        // (ARK SotF's RCON); the caller probes readiness itself.
        let probe_s: u64 = std::env::var("PALLET_SPAWN_PROBE_S").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
        let probe = inst.ports.iter().find(|p| p.proto == "tcp" && probe_s > 0).map(|p| format!("10.20.{}.2:{}", inst.index, p.port));
        let mut ready_s = None;
        if let Some(addr) = &probe {
            let addr: std::net::SocketAddr = addr.parse()?;
            while t0.elapsed() < Duration::from_secs(probe_s) {
                if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
                    ready_s = Some(t0.elapsed().as_secs_f64());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        Ok(serde_json::json!({
            "name": name,
            "game": game,
            "prepare_s": prepare_s,
            "activated": activated,
            "ready_s": ready_s,
            "restore_mode": mode,
            "probe": probe,
            "ports": inst.ports,
        }))
    }
}

/// Hot tier: a tmpfs (4 KiB pages, so zero pages of a template stay holes).
fn hot_dir() -> Result<PathBuf> {
    let dir = PathBuf::from(std::env::var("PALLET_MEM_HOT").unwrap_or_else(|_| "/run/pallet-mem".into()));
    std::fs::create_dir_all(&dir)?;
    let mounts = std::fs::read_to_string("/proc/mounts")?;
    if !mounts.lines().any(|l| l.split_whitespace().nth(1) == Some(path(&dir))) {
        run("mount", &["-t", "tmpfs", "-o", "mode=700,huge=never", "pallet-mem", path(&dir)])?;
    }
    Ok(dir)
}

/// Host tap for an instance slot, with the gateway address the guest expects.
fn make_tap(index: u32) -> Result<String> {
    let tap = format!("pl{index}");
    let _ = Command::new("ip").args(["link", "del", &tap]).output();
    run("ip", &["tuntap", "add", &tap, "mode", "tap", "vnet_hdr", "multi_queue"])?;
    run("ip", &["addr", "replace", &format!("10.20.{index}.1/24"), "dev", &tap])?;
    run("ip", &["link", "set", &tap, "up"])?;
    run("sysctl", &["-qw", "net.ipv4.ip_forward=1"])?;
    Ok(tap)
}

/// Stop a leftover VM unit of this instance and return the unit name.
fn reset_unit(name: &str) -> String {
    let unit = format!("pallet-vm-{name}");
    let _ = Command::new("systemctl").args(["stop", &unit]).output();
    let _ = Command::new("systemctl").args(["reset-failed", &unit]).output();
    unit
}

/// Guest memory sample, in either log format of the guest init.
fn mem_line(line: &str) -> Option<u64> {
    if let Some(rest) = line.split("PALLET: mem used_mb=").nth(1) {
        return rest.split_whitespace().next()?.parse().ok();
    }
    line.split("[Pallet] memory ").nth(1)?.split_whitespace().next()?.parse().ok()
}

/// True if the guest answers an A2S_INFO query (answering a challenge if asked) on its
/// QUERY_PORT, else on its first port. Same probe as `a2s_info` in pallet-dash.py.
fn a2s_answers(inst: &Instance) -> bool {
    let port = inst.ports.iter().find(|p| p.env.as_deref() == Some("QUERY_PORT")).or(inst.ports.first()).map(|p| p.port);
    let Some(port) = port else { return false };
    let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else { return false };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(300)));
    let addr = format!("10.20.{}.2:{}", inst.index, port);
    let req = b"\xff\xff\xff\xffTSource Engine Query\x00";
    let mut buf = [0u8; 1400];
    if sock.send_to(req, &addr).is_err() {
        return false;
    }
    let Ok(n) = sock.recv(&mut buf) else { return false };
    if n >= 9 && buf[4] == b'A' {
        let mut again = req.to_vec();
        again.extend_from_slice(&buf[5..9]);
        if sock.send_to(&again, &addr).is_err() {
            return false;
        }
        let Ok(n2) = sock.recv(&mut buf) else { return false };
        return n2 >= 5 && buf[4] == b'I';
    }
    n >= 5 && buf[4] == b'I'
}

/// A UDP port is bound when a datagram to it is not answered with ICMP port unreachable.
fn udp_query_bound(inst: &Instance) -> bool {
    let port = inst.ports.iter().find(|p| p.env.as_deref() == Some("QUERY_PORT")).or(inst.ports.first()).map(|p| p.port);
    let Some(port) = port else { return false };
    let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else { return false };
    if sock.connect(format!("10.20.{}.2:{}", inst.index, port)).is_err() {
        return false;
    }
    let _ = sock.set_read_timeout(Some(Duration::from_millis(150)));
    let mut buf = [0u8; 16];
    // The first send provokes the ICMP error, the second send or the recv reports it.
    for _ in 0..2 {
        if sock.send(b"x").is_err() || matches!(sock.recv(&mut buf), Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused) {
            return false;
        }
    }
    true
}

fn unit_active(unit: &str) -> bool {
    Command::new("systemctl").args(["is-active", "--quiet", unit]).status().map(|s| s.success()).unwrap_or(false)
}

fn unit_rss_mb(unit: &str) -> Option<u64> {
    let out = Command::new("systemctl").args(["show", "-p", "MainPID", "--value", unit]).output().ok()?;
    let pid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb: u64 = status.lines().find(|l| l.starts_with("VmRSS:"))?.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

fn random_secret() -> Result<String> {
    let mut buf = [0u8; 24];
    use std::io::Read;
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    Ok(buf.iter().map(|b| ABC[*b as usize % ABC.len()] as char).collect())
}

fn path(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

fn run(cmd: &str, args: &[&str]) -> Result<()> {
    let out = Command::new(cmd).args(args).output().with_context(|| format!("running {cmd}"))?;
    if !out.status.success() {
        bail!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    std::fs::create_dir_all(cli.root.join("instances"))?;
    let node = Node { http: reqwest::Client::new(), cli };
    match &node.cli.cmd {
        Cmd::Up(a) => {
            let i = node.up(a).await?;
            println!("{}", serde_json::to_string_pretty(&i)?);
        }
        Cmd::Down { name } => node.down(name)?,
        Cmd::Rm { name } => {
            let _ = node.down(name);
            std::fs::remove_dir_all(node.inst_dir(name))?;
            node.apply_firewall()?;
        }
        Cmd::Ls => {
            for i in node.all()? {
                let ports: Vec<String> = i.ports.iter().map(|p| format!("{}/{}", p.port, p.proto)).collect();
                println!("{:<14} {:<28} {:<16} {:<8} {}", i.name, i.game, i.runtime, if i.running { "running" } else { "stopped" }, ports.join(" "));
            }
        }
        Cmd::Send { name, line } => node.send(name, line)?,
        Cmd::Bench { up, timeout, keep, marks } => {
            let r = node.bench(up, *timeout, *keep, marks).await?;
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
        Cmd::Template { up, timeout } => {
            let r = node.template(up, *timeout).await?;
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
        Cmd::MemPack { memory, name, map, chunk_kb, codec, level, order } => {
            let order: Vec<u32> = match order {
                Some(p) => std::fs::read(p)?.chunks_exact(8).map(|r| u32::from_le_bytes(r[4..8].try_into().unwrap())).collect(),
                None => Vec::new(),
            };
            let mut store = memstore::Store::open(&node.cli.root)?;
            let r = store.pack(memory, name, map, chunk_kb * 1024, *codec, *level, &order)?;
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
        Cmd::MemActivate { map, out, direct } => {
            let r = memstore::Store::open(&node.cli.root)?.activate(map, out, *direct)?;
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
        Cmd::MemPager { map, socket } => {
            let r = pager::serve(&memstore::Store::open(&node.cli.root)?, map, socket)?;
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
        Cmd::MemVerify { map, file } => {
            let bad = memstore::verify(map, file)?;
            println!("{}", serde_json::json!({ "bad_chunks": bad }));
            if bad > 0 {
                bail!("{bad} chunks differ from the map");
            }
        }
        Cmd::Warm { game } => {
            let r = node.warm(game)?;
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
        Cmd::Cool { game } => node.cool(game)?,
        Cmd::Spawn { name, game } => {
            let r = node.spawn(name, game).await?;
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_game_has_its_own_start_script() {
        let dir = std::env::temp_dir().join(format!("pallet-scripts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("valheim.sh"), "true").unwrap();
        assert_eq!(start_script(None, &dir, "valheim").unwrap(), dir.join("valheim.sh"));
        assert!(start_script(None, &dir, "rust").unwrap_err().to_string().contains("pallet export"));
        assert_eq!(start_script(Some(Path::new("/x.sh")), &dir, "rust").unwrap(), PathBuf::from("/x.sh"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
