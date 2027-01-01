//! The format: `games/<key>/game.toml`.
//!
//! One file says where a server comes from, which userland it needs, which
//! ports and options it has, how it starts, how to tell it is up, and how it
//! stops. Unknown fields are errors, so a typo never passes silently.

use anyhow::{bail, Context, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const FORMAT: u32 = 1;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Game {
    /// Format version.
    pub pallet: u32,
    pub name: String,
    /// Steam app of the *game* (not the server), used for artwork and links.
    #[serde(default)]
    pub store_app: Option<u32>,
    #[serde(default)]
    #[allow(dead_code)]
    pub site: Option<String>,
    pub runtime: String,
    /// What nobody can automate: `steam-account`, `token` or `client-files`.
    #[serde(default)]
    pub needs: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    /// Written by `pallet add`: the file is a guess until a human or a test confirms it.
    #[serde(default)]
    pub draft: bool,
    pub source: Source,
    #[serde(default)]
    pub ports: IndexMap<String, Port>,
    #[serde(default)]
    pub options: IndexMap<String, Opt>,
    pub launch: Launch,
    /// Values read from a file the game ships, usable as `${read.<name>}`.
    #[serde(default)]
    pub read: IndexMap<String, ReadRule>,
    /// More pinned archives next to the source, unpacked before the `image` steps.
    #[serde(default)]
    pub extra: Vec<Extra>,
    /// Steps on the image before it is sealed. They run once per build.
    #[serde(default)]
    pub image: Vec<ImageStep>,
    /// Commands that create first-start files.
    #[serde(default)]
    pub prepare: Vec<Prepare>,
    #[serde(default)]
    pub file: Vec<FileRule>,
    #[serde(default)]
    pub ready: Ready,
    pub stop: Stop,
    #[serde(default)]
    pub size: Size,
    #[serde(default)]
    pub terms: Option<Terms>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// Steam app of the dedicated server.
    #[serde(default)]
    pub steam: Option<u32>,
    /// Take the Windows depot.
    #[serde(default)]
    pub windows: bool,
    /// Steam branches a customer may pick, the default first. None means `public`.
    #[serde(default)]
    pub branches: Vec<String>,
    /// `owner/repo`; the release asset matches `asset` (a regular expression).
    #[serde(default)]
    pub github: Option<String>,
    #[serde(default)]
    pub asset: Option<String>,
    /// Any Minecraft server type, installed from the recipes of mcjars.app.
    #[serde(default)]
    pub minecraft: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    /// Folder inside the image the download is unpacked into.
    #[serde(default)]
    pub into: Option<String>,
    /// `tar_gz`, `tar_xz`, `zip`, `file`; guessed from the URL when absent.
    #[serde(default)]
    pub archive: Option<String>,
    /// Where `pallet update` reads the newest version. `url` then holds `{version}`.
    #[serde(default)]
    pub latest: Option<Latest>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Latest {
    pub url: String,
    /// Regular expression with one group around the version.
    pub find: String,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Extra {
    pub url: String,
    pub sha256: String,
    /// `tar_gz`, `tar_xz`, `zip`, or `file` for a single file.
    pub archive: String,
    /// A new folder in the image, or the path of the single file.
    pub into: String,
}

impl Source {
    pub fn resolved_url(&self) -> Option<String> {
        let v = self.version.as_deref().unwrap_or("");
        self.url.as_ref().map(|u| u.replace("{version}", v))
    }
    pub fn archive_kind(&self) -> String {
        let url = self.resolved_url().unwrap_or_default();
        self.archive.clone().unwrap_or_else(|| crate::update::archive_of(url.split(['?', '#']).next().unwrap_or("")).unwrap_or("tar_gz").into())
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum Port {
    Proto(String),
    Full(PortFull),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortFull {
    pub proto: String,
    /// The game only works on this port.
    #[serde(default)]
    pub fixed: Option<u16>,
    /// Must be this many above the game port.
    #[serde(default)]
    pub offset: Option<u16>,
    /// Used inside the VM only, never forwarded.
    #[serde(default)]
    pub private: bool,
}

impl Port {
    pub fn full(&self) -> PortFull {
        match self {
            Port::Proto(p) => PortFull { proto: p.clone(), fixed: None, offset: None, private: false },
            Port::Full(f) => f.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opt {
    #[serde(default)]
    pub default: Option<toml::Value>,
    #[serde(default)]
    pub min: Option<i64>,
    /// Largest number, or longest text.
    #[serde(default)]
    pub max: Option<i64>,
    #[serde(default)]
    pub choices: Vec<String>,
    /// Letters, digits, dot, dash and underscore only.
    #[serde(default)]
    pub word: bool,
    /// Entered by the customer, never shown in logs.
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptKind {
    Int,
    Bool,
    Text,
}

impl Opt {
    pub fn kind(&self) -> OptKind {
        match self.default {
            Some(toml::Value::Integer(_)) => OptKind::Int,
            Some(toml::Value::Boolean(_)) => OptKind::Bool,
            _ => OptKind::Text,
        }
    }
    pub fn default_text(&self) -> String {
        match &self.default {
            Some(toml::Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => String::new(),
        }
    }
    /// Smallest and largest number the runner accepts. A default over 32 bit, such as a
    /// world seed, raises the limit.
    pub fn int_range(&self) -> (i64, i64) {
        let top = match self.default {
            Some(toml::Value::Integer(d)) if d > i32::MAX as i64 => MAX_INT,
            _ => i32::MAX as i64,
        };
        (self.min.unwrap_or(0), self.max.unwrap_or(top))
    }
    /// Longest text the runner accepts, in characters.
    pub fn text_max(&self) -> i64 {
        self.max.unwrap_or(200)
    }
}

/// The runner reads up to 18 digits, which always fit its 64 bit numbers.
pub const MAX_INT: i64 = 999_999_999_999_999_999;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    /// Program and arguments. A `.exe` runs under the runtime's Wine or Proton.
    pub run: Vec<String>,
    /// Further processes that start and stop with the first one.
    #[serde(default, rename = "with")]
    pub with: Vec<Vec<String>>,
    /// Working directory inside the image.
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub env: IndexMap<String, String>,
    /// Folders put in front of `LD_LIBRARY_PATH`.
    #[serde(default)]
    pub lib: Vec<String>,
    /// Give a Windows server a virtual display.
    #[serde(default)]
    pub display: bool,
    /// The server refuses to run without a terminal.
    #[serde(default)]
    pub tty: bool,
    /// Log file to copy to the console, for servers that print nothing.
    #[serde(default)]
    pub log: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRule {
    pub file: String,
    /// POSIX extended regular expression with one group.
    pub find: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ImageStep {
    Copy { from: String, to: String },
    Move { from: String, to: String },
    Chmod { path: String, mode: String },
    Mkdir { path: String },
    Remove { path: String },
    Write { path: String, content: String },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepare {
    pub run: Vec<String>,
    /// The step is done once this file exists, and is skipped from then on.
    pub creates: String,
    #[serde(default)]
    pub timeout: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileRule {
    pub path: String,
    /// Content for a missing file. An existing file is left alone.
    #[serde(default)]
    pub create: Option<String>,
    /// Content written on every start.
    #[serde(default)]
    pub write: Option<String>,
    /// Start from a file the game ships.
    #[serde(default)]
    pub copy: Option<String>,
    /// Make the path a symlink to this target.
    #[serde(default)]
    pub link: Option<String>,
    /// Keys enforced on every start; everything else in the file stays as it is.
    #[serde(default)]
    pub set: IndexMap<String, toml::Value>,
    /// `[section]` the keys live in.
    #[serde(default)]
    pub section: Option<String>,
    /// `key=value`, `key: value`, `key value`, `json` or `inline`; guessed from the file name.
    #[serde(default)]
    pub style: Option<String>,
}

impl FileRule {
    pub fn style(&self) -> &str {
        if let Some(s) = &self.style {
            return s;
        }
        match self.path.rsplit('.').next() {
            Some("json" | "eco") => "json",
            Some("yml" | "yaml" | "sii") => "key: value",
            _ => "key=value",
        }
    }
    pub fn is_json(&self) -> bool {
        self.style() == "json"
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ready {
    /// Ready when this port is open. The default is the first port.
    #[serde(default)]
    pub port: Option<String>,
    /// Ready when the game answers a Steam query on this port.
    #[serde(default)]
    pub query: Option<String>,
    /// Ready when a console line matches.
    #[serde(default)]
    pub log: Option<String>,
    /// Seconds a first start may take.
    #[serde(default)]
    pub timeout: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stop {
    /// Line typed into the server console.
    #[serde(default)]
    pub console: Option<String>,
    /// `INT` or `TERM`.
    #[serde(default)]
    pub signal: Option<String>,
    /// Command sent over Source RCON to the port named `rcon`.
    #[serde(default)]
    pub rcon: Option<String>,
    /// Lines sent to a local TCP port.
    #[serde(default)]
    pub tcp: Vec<String>,
    /// Port for `rcon` or `tcp`.
    #[serde(default)]
    pub port: Option<String>,
    /// Sent first, the same way.
    #[serde(default)]
    pub save: Option<String>,
    #[serde(default)]
    pub timeout: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Size {
    pub memory: u32,
    pub cpus: u32,
    /// Data disk in GB.
    pub disk: u32,
    /// Start new servers from a memory snapshot.
    pub snapshot: bool,
}

impl Default for Size {
    fn default() -> Self {
        Size { memory: 2048, cpus: 2, disk: 20, snapshot: false }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Terms {
    pub url: String,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Runtime {
    pub image: String,
    #[allow(dead_code)]
    pub about: String,
    #[serde(default)]
    pub windows: Option<String>,
}

/// The environment variable a port or option arrives in.
pub fn port_var(name: &str) -> String {
    if name == "game" {
        "SERVER_PORT".into()
    } else {
        format!("{}_PORT", name.to_uppercase().replace('-', "_"))
    }
}

pub fn opt_var(name: &str) -> String {
    name.to_uppercase().replace('-', "_")
}

pub struct Catalog {
    pub root: PathBuf,
    pub runtimes: IndexMap<String, Runtime>,
}

impl Game {
    /// Position of every port in a server's block. Ports with an offset sit exactly
    /// that far above the game port, the others fill what is left.
    pub fn slots(&self) -> Vec<(String, u16)> {
        let taken: Vec<u16> = self.ports.values().filter_map(|p| p.full().offset).collect();
        let mut next = 0;
        self.ports
            .iter()
            .map(|(n, p)| {
                let slot = p.full().offset.unwrap_or_else(|| {
                    while next > 0 && taken.contains(&next) {
                        next += 1;
                    }
                    next += 1;
                    next - 1
                });
                (n.clone(), slot)
            })
            .collect()
    }
}

impl Catalog {
    pub fn open(root: &Path) -> Result<Self> {
        let p = root.join("runtimes/runtimes.toml");
        let text = std::fs::read_to_string(&p).with_context(|| format!("{} is not a Pallet catalog ({} is missing)", root.display(), p.display()))?;
        Ok(Self { root: root.to_path_buf(), runtimes: toml::from_str(&text)? })
    }

    pub fn path(&self, key: &str) -> PathBuf {
        self.root.join("games").join(key).join("game.toml")
    }

    pub fn keys(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(self.root.join("games"))? {
            let e = e?;
            if e.path().join("game.toml").exists() {
                out.push(e.file_name().to_string_lossy().into_owned());
            }
        }
        out.sort();
        Ok(out)
    }

    pub fn text(&self, key: &str) -> Result<String> {
        if !valid_key(key) {
            bail!("{key:?} is not a game key (lowercase letters, digits and dashes)");
        }
        std::fs::read_to_string(self.path(key)).with_context(|| format!("no game {key} in the catalog"))
    }

    pub fn load(&self, key: &str) -> Result<Game> {
        let g: Game = toml::from_str(&self.text(key)?).with_context(|| format!("games/{key}/game.toml"))?;
        let problems = self.problems(&g);
        if !problems.is_empty() {
            bail!("games/{key}/game.toml:\n  - {}", problems.join("\n  - "));
        }
        Ok(g)
    }

    /// Everything wrong with a manifest that parsing alone does not catch.
    pub fn problems(&self, g: &Game) -> Vec<String> {
        let mut e: Vec<String> = Vec::new();
        if g.pallet != FORMAT {
            e.push(format!("format {} is not supported, this tool reads format {FORMAT}", g.pallet));
        }
        let Some(rt) = self.runtimes.get(&g.runtime) else {
            e.push(format!("unknown runtime {:?}", g.runtime));
            return e;
        };
        let s = &g.source;
        let kinds = [s.steam.is_some(), s.github.is_some(), s.minecraft.is_some(), s.url.is_some() && s.github.is_none()];
        if kinds.iter().filter(|k| **k).count() != 1 {
            e.push("source needs exactly one of steam, github, minecraft or url".into());
        }
        if s.url.is_some() {
            if !s.url.as_deref().is_some_and(|u| u.starts_with("https://")) {
                e.push("source.url must be https".into());
            }
            if !s.sha256.as_deref().is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())) {
                e.push("a download needs its sha256".into());
            }
            if s.url.as_deref().is_some_and(|u| u.contains("{version}")) != s.latest.is_some() {
                e.push("source.latest and {version} in source.url go together".into());
            }
            if s.version.is_none() {
                e.push("a download needs a version".into());
            }
        }
        if s.github.is_some() && s.url.is_none() {
            e.push("source.github is not pinned yet, run `pallet update`".into());
        }
        for x in &g.extra {
            if !x.url.starts_with("https://") {
                e.push("extra.url must be https".into());
            }
            if x.sha256.len() != 64 || !x.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                e.push("extra: a download needs its sha256".into());
            }
            if !matches!(x.archive.as_str(), "tar_gz" | "tar_xz" | "zip" | "file") {
                e.push(format!("extra.archive {:?} is not tar_gz, tar_xz, zip or file", x.archive));
            }
            if x.into.split('/').any(|c| matches!(c, "" | "." | "..")) {
                e.push(format!("extra.into {:?} has to be a folder inside the image", x.into));
            }
        }
        if s.minecraft.is_some() && !g.extra.is_empty() {
            e.push("extra does not work with a minecraft source".into());
        }
        let exe = g.launch.run.first().map(|r| r.to_ascii_lowercase().ends_with(".exe")).unwrap_or(false);
        if g.launch.run.is_empty() {
            e.push("launch.run is empty".into());
        }
        if exe && rt.windows.is_none() {
            e.push(format!("{} is a Windows program, but runtime {} has no Wine", g.launch.run[0], g.runtime));
        }
        if g.ports.is_empty() {
            e.push("no ports: a server needs at least one".into());
        } else if g.ports.keys().next().map(String::as_str) != Some("game") {
            e.push("the first port must be called game".into());
        }
        for (n, p) in &g.ports {
            let p = p.full();
            if !matches!(p.proto.as_str(), "udp" | "tcp" | "both") {
                e.push(format!("ports.{n}: proto is udp, tcp or both"));
            }
            if p.fixed.is_some_and(|f| f < 1024) {
                e.push(format!("ports.{n}: ports below 1024 are not allowed"));
            }
        }
        const TAKEN: &[&str] = &["PATH", "HOME", "USER", "SHELL", "IFS", "PWD", "UID", "LANG", "BASH", "ENV", "RANDOM", "SECONDS", "LD_PRELOAD", "LD_LIBRARY_PATH", "SERVER_MEMORY", "SERVER_IP"];
        for (n, o) in &g.options {
            let var = opt_var(n);
            if !n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') || n.is_empty() {
                e.push(format!("options.{n}: names are lowercase letters, digits and underscores"));
            }
            if TAKEN.contains(&var.as_str()) || g.ports.keys().any(|p| port_var(p) == var) {
                e.push(format!("options.{n}: the name is taken"));
            }
            if o.default.is_none() && !o.required && !o.secret {
                e.push(format!("options.{n}: give it a default or mark it required"));
            }
            if !o.choices.is_empty() && o.default.is_some() && !o.choices.contains(&o.default_text()) {
                e.push(format!("options.{n}: the default is not one of the choices"));
            }
            match o.default {
                Some(toml::Value::Integer(d)) => {
                    let (min, max) = o.int_range();
                    if min < -MAX_INT || max > MAX_INT {
                        e.push(format!("options.{n}: numbers go from -{MAX_INT} to {MAX_INT}"));
                    } else if d < min || d > max {
                        e.push(format!("options.{n}: the default is out of range"));
                    }
                }
                Some(toml::Value::String(ref d)) => {
                    if d.chars().count() as i64 > o.text_max() {
                        e.push(format!("options.{n}: the default is longer than {} characters", o.text_max()));
                    }
                    if d.chars().any(char::is_control) {
                        e.push(format!("options.{n}: the default contains control characters"));
                    }
                    if o.word && !d.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
                        e.push(format!("options.{n}: the default is not a single word"));
                    }
                }
                _ => {}
            }
        }
        for (what, p) in [("ready.port", &g.ready.port), ("ready.query", &g.ready.query), ("stop.port", &g.stop.port)] {
            if let Some(p) = p {
                if !g.ports.contains_key(p) {
                    e.push(format!("{what}: there is no port {p}"));
                }
            }
        }
        let st = &g.stop;
        if [st.console.is_some(), st.signal.is_some(), st.rcon.is_some(), !st.tcp.is_empty()].iter().filter(|b| **b).count() != 1 {
            e.push("stop needs exactly one of console, signal, rcon or tcp".into());
        }
        if st.signal.as_deref().is_some_and(|s| !matches!(s, "INT" | "TERM")) {
            e.push("stop.signal is INT or TERM".into());
        }
        if st.rcon.is_some() && !g.ports.contains_key(st.port.as_deref().unwrap_or("rcon")) {
            e.push("stop.rcon needs a port called rcon".into());
        }
        if !st.tcp.is_empty() && st.port.is_none() {
            e.push("stop.tcp needs stop.port".into());
        }
        for f in &g.file {
            let ways = [f.create.is_some(), f.write.is_some(), f.copy.is_some(), f.link.is_some()].iter().filter(|b| **b).count();
            if ways > 1 {
                e.push(format!("file {}: use one of create, write, copy or link", f.path));
            }
            if ways == 0 && f.set.is_empty() {
                e.push(format!("file {}: nothing to do", f.path));
            }
            // `create` runs once. A value the customer can change has to be in a `set` too.
            for name in f.create.iter().flat_map(|t| crate::compile::names(t)) {
                let live = name.starts_with("port.") || g.options.contains_key(&name);
                let kept = g.file.iter().filter(|o| o.path == f.path).flat_map(|o| o.set.values()).filter_map(|v| v.as_str()).any(|v| crate::compile::names(v).contains(&name));
                if live && !kept {
                    e.push(format!("file {}: ${{{name}}} is only in create, a later change of it would do nothing. Add it to set", f.path));
                }
            }
            if !matches!(f.style(), "key=value" | "key: value" | "key value" | "json" | "inline") {
                e.push(format!("file {}: unknown style {:?}", f.path, f.style()));
            }
        }
        let mut paths: Vec<&str> = g.file.iter().map(|f| f.path.as_str()).collect();
        paths.extend(g.prepare.iter().map(|p| p.creates.as_str()));
        paths.extend(g.read.values().map(|r| r.file.as_str()));
        paths.extend(g.launch.dir.as_deref());
        paths.extend(g.launch.log.as_deref());
        for p in paths {
            if p.starts_with('/') || p.split('/').any(|c| c == "..") {
                e.push(format!("{p}: paths stay inside the server folder"));
            }
        }
        for text in crate::compile::all_texts(g) {
            if let Err(err) = crate::compile::parse(g, rt, &text) {
                e.push(format!("{err:#}"));
            }
        }
        if g.needs.as_deref().is_some_and(|n| !matches!(n, "steam-account" | "token" | "client-files")) {
            e.push("needs is steam-account, token or client-files".into());
        }
        e
    }
}

pub fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 64 && !k.starts_with('-') && k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
