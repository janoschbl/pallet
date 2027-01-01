//! `pallet test`: boot a manifest in a real microVM and watch what happens.
//!
//! Needs no root. `pasta` gives the test its own user and network namespace,
//! in which this program creates the tap device and starts cloud-hypervisor.
//! The test starts the server, waits until it is ready, asks it for its status
//! over the network, stops it, starts it again on the same data and stops it
//! once more. Only a server that passes all of that counts as verified.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::manifest::{opt_var, port_var, Game};
use crate::store::Layer;

const GUEST: &str = "10.20.1.2";

#[derive(Serialize, Deserialize, Debug, Clone)]
struct Job {
    dir: PathBuf,
    args: Vec<String>,
    udp: Vec<u16>,
    tcp: Vec<u16>,
}

#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq)]
pub struct Query {
    pub name: String,
    pub map: String,
    pub players: u8,
    pub max_players: u8,
}

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
struct Probe {
    query: BTreeMap<u16, Query>,
    tcp: Vec<u16>,
}

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct Outcome {
    /// `verified` or `failed`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// First 12 digits of the sha256 of game.toml. Another hash means the result is stale.
    pub spec: String,
    pub date: String,
    #[serde(default)]
    pub build: String,
    #[serde(default)]
    pub files: u64,
    #[serde(default)]
    pub bytes: u64,
    /// Seconds from starting the VM to ready, first and second start.
    #[serde(default)]
    pub first_start: Option<f64>,
    #[serde(default)]
    pub second_start: Option<f64>,
    #[serde(default)]
    pub stop: Option<f64>,
    #[serde(default)]
    pub memory_mb: Option<u64>,
    #[serde(default)]
    pub data_mb: Option<u64>,
    #[serde(default)]
    pub ready: Option<String>,
    #[serde(default)]
    pub sockets: Vec<String>,
    #[serde(default)]
    pub query: Option<Query>,
}

pub struct Settings<'a> {
    pub key: &'a str,
    pub game: &'a Game,
    pub script: &'a str,
    pub runtime: &'a Layer,
    pub image: &'a Layer,
    pub dir: PathBuf,
    pub guest: PathBuf,
    pub options: Vec<(String, String)>,
    pub memory: Option<u32>,
    pub once: bool,
    pub accept_terms: bool,
    pub verbose: bool,
}

struct Run {
    ready: f64,
    how: String,
    stop: f64,
    memory: Option<u64>,
    sockets: Vec<String>,
    query: Option<Query>,
}

fn quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', r"'\''"))
}

fn sh(cmd: &str, args: &[&str]) -> Result<()> {
    let o = Command::new(cmd).args(args).output().with_context(|| format!("{cmd} is not installed"))?;
    if !o.status.success() {
        bail!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(())
}

fn available_mb() -> u64 {
    let t = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    t.lines().find_map(|l| l.strip_prefix("MemAvailable:")).and_then(|v| v.trim().split(' ').next()?.parse::<u64>().ok()).unwrap_or(0) / 1024
}

fn hex(n: usize) -> Result<String> {
    let mut b = vec![0u8; n];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

impl Settings<'_> {
    fn environment(&self) -> Result<String> {
        let mut path = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string();
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        for kv in self.runtime.manifest["oci_config"]["Env"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
            match kv.split_once('=') {
                Some(("PATH", v)) => path = v.into(),
                Some(("HOME" | "USER" | "HOSTNAME", _)) | None => {}
                Some((k, v)) => drop(env.insert(k.into(), v.into())),
            }
        }
        let memory = self.memory.unwrap_or(self.game.size.memory);
        let mut set = |k: &str, v: String| drop(env.insert(k.to_string(), v));
        set("RUNTIME_PATH", path);
        set("STEAM_GAME_KEY", self.key.into());
        set("SERVER_IP", "0.0.0.0".into());
        set("SERVER_MEMORY", (memory - 256).to_string());
        set("RUNTIME_CONTROL_SECRET", hex(12)?);
        set("RUNTIME_PLAYER_SECRET", hex(6)?);
        set("PALLET_IP", format!("{GUEST}/24"));
        set("PALLET_GW", "10.20.1.1".into());
        set("PALLET_DNS", "1.1.1.1 9.9.9.9".into());
        for (n, p) in self.ports() {
            set(&port_var(&n), p.to_string());
        }
        for (n, o) in &self.game.options {
            set(&opt_var(n), o.default_text());
        }
        for (n, v) in &self.options {
            if !self.game.options.contains_key(n) {
                bail!("{} has no option {n}", self.key);
            }
            set(&opt_var(n), v.clone());
        }
        Ok(env.iter().map(|(k, v)| format!("{k}={}\n", quote(v))).collect())
    }

    fn ports(&self) -> Vec<(String, u16)> {
        self.game.slots().into_iter().map(|(n, slot)| { let p = self.game.ports[&n].full().fixed.unwrap_or(30010 + slot); (n, p) }).collect()
    }

    pub fn run(&self) -> Result<Outcome> {
        if self.game.terms.is_some() && !self.accept_terms {
            bail!("{} has terms you must accept first: {} (then pass --accept-terms <your name>)", self.key, self.game.terms.as_ref().unwrap().url);
        }
        let memory = self.memory.unwrap_or(self.game.size.memory) as u64;
        // Other work on this computer may give memory back in a while.
        let t0 = Instant::now();
        while available_mb() < memory + 1024 && t0.elapsed() < Duration::from_secs(900) {
            if t0.elapsed() < Duration::from_secs(5) {
                eprintln!("  waiting for {memory} MB of free memory");
            }
            std::thread::sleep(Duration::from_secs(5));
        }
        if available_mb() < memory + 1024 {
            bail!("{} needs {memory} MB for its VM, this computer has {} MB available. Try --memory", self.key, available_mb());
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        std::fs::create_dir_all(self.dir.join("config"))?;
        std::fs::write(self.dir.join("config/instance.env"), self.environment()?)?;
        std::fs::write(self.dir.join("config/runtime-dispatcher.sh"), self.script)?;
        let p = |n: &str| self.dir.join(n).to_string_lossy().into_owned();
        sh("truncate", &["-s", "16M", &p("config.img")])?;
        sh("mkfs.ext4", &["-q", "-F", "-d", &p("config"), &p("config.img")])?;
        sh("truncate", &["-s", &format!("{}G", self.game.size.disk), &p("data.img")])?;
        sh("mkfs.ext4", &["-q", "-F", &p("data.img")])?;

        let mut o = Outcome::default();
        let first = self.start(1)?;
        o.first_start = Some(first.ready);
        o.stop = Some(first.stop);
        o.memory_mb = first.memory;
        o.ready = Some(first.how);
        o.sockets = first.sockets;
        o.query = first.query;
        if !self.once {
            let second = self.start(2).context("second start on the same data")?;
            o.second_start = Some(second.ready);
            o.memory_mb = o.memory_mb.max(second.memory);
        }
        use std::os::unix::fs::MetadataExt;
        o.data_mb = Some(std::fs::metadata(self.dir.join("data.img"))?.blocks() * 512 / 1_000_000);
        Ok(o)
    }

    fn start(&self, n: u32) -> Result<Run> {
        self.boot(n).map_err(|e| {
            let text = std::fs::read(self.dir.join(format!("console-{n}.log"))).unwrap_or_default();
            if String::from_utf8_lossy(&text).contains("Out of memory: Killed") {
                return anyhow::anyhow!("start {n}: {} MB of memory are not enough, raise size.memory\n{e:#}", self.memory.unwrap_or(self.game.size.memory));
            }
            e
        })
    }

    fn boot(&self, n: u32) -> Result<Run> {
        let guest: serde_json::Value = serde_json::from_slice(&std::fs::read(&self.guest).with_context(|| format!("reading {}", self.guest.display()))?)?;
        let g = |k: &str| guest[k].as_str().map(str::to_string).with_context(|| format!("{} has no {k}", self.guest.display()));
        let console = self.dir.join(format!("console-{n}.log"));
        let sock = self.dir.join("api.sock");
        for f in [&console, &sock, &self.dir.join("probe.json")] {
            let _ = std::fs::remove_file(f);
        }
        let disk = |p: &Path, ro: bool| format!("path={},image_type=raw,readonly={}", p.display(), if ro { "on" } else { "off" });
        let mut a: Vec<String> = vec!["--kernel".into(), g("kernel")?];
        if let Ok(i) = g("initrd") {
            a.extend(["--initramfs".into(), i]);
        }
        let memory = self.memory.unwrap_or(self.game.size.memory);
        a.extend(["--cmdline".into(), g("cmdline")?]);
        a.extend(["--cpus".into(), format!("boot={}", self.game.size.cpus)]);
        a.extend(["--memory".into(), format!("size={memory}M,mergeable=on")]);
        a.extend(["--balloon".into(), "size=0,deflate_on_oom=on,free_page_reporting=on".into()]);
        a.push("--disk".into());
        a.push(disk(Path::new(&g("store_disk")?), true));
        a.push(disk(&self.runtime.meta, true));
        a.push(disk(&self.image.meta, true));
        a.push(disk(&self.dir.join("data.img"), false));
        a.push(disk(&self.dir.join("config.img"), true));
        let mut packs: Vec<&PathBuf> = self.runtime.packs.iter().collect();
        packs.extend(self.image.packs.iter().filter(|p| !self.runtime.packs.contains(p)));
        a.extend(packs.into_iter().map(|p| format!("{},serial=pallet-pack", disk(p, true))));
        a.extend(["--net".into(), "tap=pl1,mac=02:50:4c:00:00:01,num_queues=4".into()]);
        a.extend(["--serial".into(), format!("file={}", console.display())]);
        a.extend(["--console".into(), "pty".into(), "--api-socket".into(), format!("path={}", sock.display()), "--seccomp".into(), "true".into()]);

        let ports = self.ports();
        let of = |want: &str| -> Vec<u16> { ports.iter().filter(|(n, _)| matches!(self.game.ports[n].full().proto.as_str(), p if p == want || p == "both")).map(|(_, p)| *p).collect() };
        let job = Job { dir: self.dir.clone(), args: a, udp: of("udp"), tcp: of("tcp") };
        std::fs::write(self.dir.join("job.json"), serde_json::to_vec_pretty(&job)?)?;

        let pasta = std::env::var("PALLET_PASTA").unwrap_or_else(|_| "pasta".into());
        let log = std::fs::File::create(self.dir.join(format!("vmm-{n}.log")))?;
        let child = Command::new(pasta)
            .args(["--config-net", "-q", "-t", "none", "-u", "none", "--"])
            .arg(self_exe()?)
            .arg("__vm")
            .arg(self.dir.join("job.json"))
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .context("pasta is not installed (package passt), or set PALLET_PASTA")?;
        let mut vm = Vm { child, sock };
        let r = self.watch(&mut vm, &console, n);
        drop(vm);
        r
    }

    fn watch(&self, vm: &mut Vm, console: &Path, n: u32) -> Result<Run> {
        let t0 = Instant::now();
        let limit = Duration::from_secs(self.game.ready.timeout.unwrap_or(180) as u64);
        let read = || String::from_utf8_lossy(&std::fs::read(console).unwrap_or_default()).into_owned();
        let mut shown = 0;
        let mut show = |text: &str| {
            if self.verbose && text.len() > shown {
                print!("{}", text.get(shown..).unwrap_or(""));
                let _ = std::io::stdout().flush();
                shown = text.len();
            }
        };
        let how = loop {
            std::thread::sleep(Duration::from_millis(250));
            let text = read();
            show(&text);
            if let Some(l) = text.lines().find(|l| l.contains("[pallet] ready after")) {
                break l.split('(').nth(1).unwrap_or("").trim_end().trim_end_matches(')').to_string();
            }
            let ended = vm.child.try_wait()?.is_some();
            if ended || t0.elapsed() > limit {
                let sockets = sockets(&text);
                let open = if sockets.is_empty() { "it opened no ports".into() } else { format!("it opened {}", sockets.join(", ")) };
                let what = if ended { format!("start {n}: the server ended before it was ready") } else { format!("start {n}: not ready after {} s", limit.as_secs()) };
                // A VM that never came up explains itself on the outside.
                let text = if text.trim().is_empty() { std::fs::read_to_string(self.dir.join(format!("vmm-{n}.log"))).unwrap_or_default() } else { text };
                bail!("{what}, {open}\n{}", tail(&text, 14));
            }
            if available_mb() < 1500 {
                bail!("start {n}: stopped the VM, this computer is running out of memory");
            }
        };
        let ready = t0.elapsed().as_secs_f64();
        // Let it settle, so that late sockets, late crashes and real memory use are seen.
        std::thread::sleep(Duration::from_secs(if n == 1 { 32 } else { 5 }));
        let text = read();
        show(&text);
        if vm.child.try_wait()?.is_some() {
            bail!("start {n}: the server was ready but ended within the next seconds\n{}", tail(&text, 14));
        }
        let probe: Probe = std::fs::read(self.dir.join("probe.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let t1 = Instant::now();
        vm.type_line("__pallet_stop__")?;
        let limit = Duration::from_secs(self.game.stop.timeout.unwrap_or(60) as u64 + 60);
        while vm.child.try_wait()?.is_none() {
            if t1.elapsed() > limit {
                bail!("start {n}: the server did not stop within {} s\n{}", limit.as_secs(), tail(&read(), 10));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let text = read();
        show(&text);
        if !text.contains("[pallet] stopped") {
            bail!("start {n}: the VM went down without a clean stop\n{}", tail(&text, 10));
        }
        if text.contains("Out of memory: Killed process") {
            bail!("start {n}: {} MB of memory are not enough, raise size.memory", self.memory.unwrap_or(self.game.size.memory));
        }
        let memory = text.lines().filter_map(|l| l.split("[Pallet] memory ").nth(1)?.split(' ').next()?.parse().ok()).max();
        Ok(Run { ready, how, stop: t1.elapsed().as_secs_f64(), memory, sockets: sockets(&text), query: probe.query.into_values().next() })
    }
}

/// The path of this program, also when an update replaced the file in the meantime.
fn self_exe() -> Result<PathBuf> {
    let p = std::env::current_exe()?;
    Ok(p.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(PathBuf::from).unwrap_or(p))
}

fn sockets(text: &str) -> Vec<String> {
    text.lines().filter_map(|l| l.split("[pallet] listening ").nth(1)).map(|s| s.trim().to_string()).collect()
}

fn tail(text: &str, n: usize) -> String {
    let l: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty() && !l.contains("[Pallet] memory")).collect();
    l[l.len().saturating_sub(n)..].iter().map(|l| format!("    {}", l.chars().take(200).collect::<String>())).collect::<Vec<_>>().join("\n")
}

struct Vm {
    child: Child,
    sock: PathBuf,
}

impl Vm {
    /// Type a line into the server console, which is a pty of cloud-hypervisor.
    fn type_line(&self, line: &str) -> Result<()> {
        let info = api(&self.sock, "GET", "vm.info")?;
        let v: serde_json::Value = serde_json::from_str(&info).context("vm.info")?;
        let pty = v["config"]["console"]["file"].as_str().context("the VM has no console")?;
        sh("stty", &["-F", pty, "raw", "-echo"])?;
        writeln!(std::fs::OpenOptions::new().write(true).open(pty)?, "{line}")?;
        Ok(())
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = api(&self.sock, "PUT", "vmm.shutdown");
            for _ in 0..50 {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

fn api(sock: &Path, method: &str, route: &str) -> Result<String> {
    let mut s = std::os::unix::net::UnixStream::connect(sock).context("the VM is not running")?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(s, "{method} /api/v1/{route} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n")?;
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 8192]);
    loop {
        let n = s.read(&mut chunk)?;
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            if n == 0 {
                bail!("{route}: no answer");
            }
            continue;
        };
        let want = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
        if n == 0 || body.len() >= want {
            return Ok(body.to_string());
        }
    }
}

// ---- inside the namespace ----

/// Entry point of the hidden `__vm` command that pasta starts.
pub fn inside(job: &Path) -> Result<()> {
    let job: Job = serde_json::from_slice(&std::fs::read(job)?)?;
    sh("ip", &["tuntap", "add", "pl1", "mode", "tap", "multi_queue"])?;
    sh("ip", &["addr", "add", "10.20.1.1/24", "dev", "pl1"])?;
    sh("ip", &["link", "set", "pl1", "up"])?;
    std::fs::write("/proc/sys/net/ipv4/ip_forward", "1")?;
    let mut nft = Command::new("nft").args(["-f", "-"]).stdin(Stdio::piped()).spawn().context("nft is not installed")?;
    nft.stdin.take().unwrap().write_all(b"table ip pallet { chain post { type nat hook postrouting priority srcnat; ip saddr 10.20.1.0/24 oifname != \"pl1\" masquerade; }; }\n")?;
    if !nft.wait()?.success() {
        bail!("nft failed");
    }
    let mut vmm = Command::new(std::env::var("PALLET_CLOUD_HYPERVISOR").unwrap_or_else(|_| "cloud-hypervisor".into())).args(&job.args).spawn().context("cloud-hypervisor is not installed")?;
    loop {
        if vmm.try_wait()?.is_some() {
            return Ok(());
        }
        let mut p = Probe::default();
        for port in &job.udp {
            if let Some(q) = query(*port) {
                p.query.insert(*port, q);
            }
        }
        for port in &job.tcp {
            let a: SocketAddr = format!("{GUEST}:{port}").parse()?;
            if TcpStream::connect_timeout(&a, Duration::from_millis(400)).is_ok() {
                p.tcp.push(*port);
            }
        }
        if !p.query.is_empty() || !p.tcp.is_empty() {
            let f = job.dir.join("probe.json");
            std::fs::write(f.with_extension("new"), serde_json::to_vec(&p)?)?;
            std::fs::rename(f.with_extension("new"), f)?;
        }
        // Rare: some servers log every connection.
        for _ in 0..80 {
            if vmm.try_wait()?.is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Steam's A2S_INFO, the request every server browser sends.
fn query(port: u16) -> Option<Query> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.set_read_timeout(Some(Duration::from_millis(700))).ok()?;
    let mut ask = b"\xff\xff\xff\xffTSource Engine Query\0".to_vec();
    let mut b = [0u8; 1500];
    for _ in 0..2 {
        s.send_to(&ask, (GUEST, port)).ok()?;
        let n = s.recv(&mut b).ok()?;
        match b.get(4)? {
            b'A' if n >= 9 => ask.extend_from_slice(&b[5..9].to_vec()),
            b'I' => return info(&b[6..n]),
            _ => return None,
        }
    }
    None
}

fn info(b: &[u8]) -> Option<Query> {
    let mut parts = b.splitn(5, |c| *c == 0);
    let text = |p: Option<&[u8]>| p.map(|x| String::from_utf8_lossy(x).into_owned());
    let (name, map) = (text(parts.next())?, text(parts.next())?);
    let (_folder, _game) = (parts.next()?, parts.next()?);
    let rest = parts.next()?; // app id (2 bytes), players, maximum
    Some(Query { name, map, players: *rest.get(2)?, max_players: *rest.get(3)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_query_answer() {
        let q = info(b"My server\0de_dust2\0csgo\0Counter-Strike\0\xda\x02\x03\x0c\0dl").unwrap();
        assert_eq!((q.name.as_str(), q.map.as_str(), q.players, q.max_players), ("My server", "de_dust2", 3, 12));
        assert!(info(b"cut off\0").is_none());
    }
}
