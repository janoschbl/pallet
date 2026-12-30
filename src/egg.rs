//! Reads Pterodactyl and Pelican eggs, and writes manifests.
//!
//! An egg's start command is a line of shell, often with helpers around the
//! server (`xvfb-run`, `tail -F`, `rcon`). This finds the server in it, turns
//! `{{VARIABLES}}` into ports and options, and lists what it had to leave out.

use anyhow::{Context, Result};
use indexmap::IndexMap;
use serde_json::Value;
use std::fmt::Write;

use crate::web;

#[derive(Default, Debug, Clone)]
pub struct Draft {
    pub name: String,
    pub store_app: Option<u32>,
    pub site: Option<String>,
    pub runtime: String,
    pub needs: Option<String>,
    pub notes: Vec<String>,
    pub source: Vec<(String, String)>,
    pub ports: IndexMap<String, String>,
    pub options: IndexMap<String, String>,
    pub run: Vec<String>,
    pub dir: Option<String>,
    pub env: IndexMap<String, String>,
    pub lib: Vec<String>,
    pub log: Option<String>,
    pub files: Vec<DraftFile>,
    pub ready_query: bool,
    pub ready_game_query: bool,
    pub ready_log: Option<String>,
    pub stop: Option<String>,
    pub memory: u32,
}

#[derive(Default, Debug, Clone)]
pub struct DraftFile {
    pub path: String,
    pub section: Option<String>,
    pub style: Option<String>,
    pub create: Option<String>,
    pub set: Vec<(String, String)>,
}

pub fn ts(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// A TOML key, quoted only when it has to be.
fn tk(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        s.into()
    } else {
        ts(s)
    }
}

impl Draft {
    pub fn port(&mut self, name: &str, proto: &str) {
        self.ports.entry(name.into()).or_insert_with(|| ts(proto));
    }

    pub fn render(&self) -> String {
        let mut s = String::from("pallet = 1\n");
        let _ = writeln!(s, "name = {}", ts(&self.name));
        if let Some(a) = self.store_app {
            let _ = writeln!(s, "store_app = {a}");
        }
        let _ = writeln!(s, "runtime = {}", ts(&self.runtime));
        if let Some(v) = &self.site {
            let _ = writeln!(s, "site = {}", ts(v));
        }
        if let Some(v) = &self.needs {
            let _ = writeln!(s, "needs = {}", ts(v));
        }
        let _ = writeln!(s, "draft = true");
        if !self.notes.is_empty() {
            let _ = writeln!(s, "notes = {}", ts(&self.notes.join(" ")));
        }
        let _ = writeln!(s, "\n[source]");
        for (k, v) in &self.source {
            let _ = writeln!(s, "{k} = {v}");
        }
        let mut ports = self.ports.clone();
        if ports.is_empty() {
            ports.insert("game".into(), ts("both"));
        }
        let _ = writeln!(s, "\n[ports]");
        // The game port comes first whatever order the source had.
        for (k, v) in ports.iter().filter(|(k, _)| *k == "game").chain(ports.iter().filter(|(k, _)| *k != "game")) {
            let _ = writeln!(s, "{} = {v}", tk(k));
        }
        if !self.options.is_empty() {
            let _ = writeln!(s, "\n[options]");
            for (k, v) in &self.options {
                let _ = writeln!(s, "{} = {v}", tk(k));
            }
        }
        let list = |l: &[String]| format!("[{}]", l.iter().map(|x| ts(x)).collect::<Vec<_>>().join(", "));
        let _ = writeln!(s, "\n[launch]\nrun = {}", list(&self.run));
        if let Some(d) = &self.dir {
            let _ = writeln!(s, "dir = {}", ts(d));
        }
        if !self.lib.is_empty() {
            let _ = writeln!(s, "lib = {}", list(&self.lib));
        }
        if !self.env.is_empty() {
            let _ = writeln!(s, "env = {{ {} }}", self.env.iter().map(|(k, v)| format!("{k} = {}", ts(v))).collect::<Vec<_>>().join(", "));
        }
        if self.run.first().is_some_and(|r| r.to_lowercase().ends_with(".exe")) {
            let _ = writeln!(s, "display = true");
        }
        if let Some(l) = &self.log {
            let _ = writeln!(s, "log = {}", ts(l));
        }
        for f in &self.files {
            let _ = writeln!(s, "\n[[file]]\npath = {}", ts(&f.path));
            if let Some(v) = &f.section {
                let _ = writeln!(s, "section = {}", ts(v));
            }
            if let Some(v) = &f.style {
                let _ = writeln!(s, "style = {}", ts(v));
            }
            if let Some(c) = &f.create {
                if c.contains("'''") {
                    let _ = writeln!(s, "create = {}", ts(c));
                } else {
                    let _ = writeln!(s, "create = '''\n{}\n'''", c.trim_end());
                }
            }
            if !f.set.is_empty() {
                let _ = writeln!(s, "set = {{ {} }}", f.set.iter().map(|(k, v)| format!("{} = {}", tk(k), ts(v))).collect::<Vec<_>>().join(", "));
            }
        }
        let _ = writeln!(s, "\n[ready]");
        if self.ready_game_query {
            let _ = writeln!(s, "query = \"game\"");
        } else if self.ready_query {
            let _ = writeln!(s, "query = \"query\"");
        } else if let Some(l) = &self.ready_log {
            let _ = writeln!(s, "log = {}", ts(l));
        }
        let _ = writeln!(s, "timeout = 400");
        let _ = match &self.stop {
            Some(c) => writeln!(s, "\n[stop]\nconsole = {}", ts(c)),
            None => writeln!(s, "\n[stop]\nsignal = \"INT\""),
        };
        let _ = writeln!(s, "\n[size]\nmemory = {}", if self.memory == 0 { 4096 } else { self.memory });
        s
    }
}

// ---- shell ----

/// Cut a command line at `;`, `&`, `|` and newlines, but not inside quotes or `$( )`.
fn statements(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quote, mut depth) = (Vec::new(), String::new(), None, 0u32);
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth = depth.saturating_sub(1),
            (None, ';' | '&' | '|' | '\n') if depth == 0 => {
                // `2>&1` is a redirection, not a separator.
                if c == '&' && cur.ends_with('>') {
                    cur.push(c);
                    continue;
                }
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        if c == '\\' && quote != Some('\'') {
            cur.push(c);
            if let Some(n) = it.next() {
                cur.push(n);
            }
            continue;
        }
        cur.push(c);
    }
    out.push(cur);
    out.into_iter().map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

/// Shell words with quotes removed. `$( )` parts are dropped and counted.
fn words(s: &str) -> (Vec<String>, usize) {
    let (mut out, mut cur, mut open, mut quote, mut dropped) = (Vec::new(), String::new(), false, None, 0);
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch == '$' && c.get(i + 1) == Some(&'(') && quote != Some('\'') {
            let (mut depth, mut q) = (0, None);
            i += 1;
            while i < c.len() {
                match (q, c[i]) {
                    (Some(a), b) if a == b => q = None,
                    (Some(_), _) => {}
                    (None, '"' | '\'') => q = Some(c[i]),
                    (None, '(') => depth += 1,
                    (None, ')') => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            i += 1;
            dropped += 1;
            continue;
        }
        match (quote, ch) {
            (Some(q), _) if q == ch => quote = None,
            (None, '\'' | '"') => {
                quote = Some(ch);
                open = true;
            }
            (q, '\\') if q != Some('\'') && i + 1 < c.len() => {
                i += 1;
                // Escaped quotes in eggs are panel artefacts around a value, not part of it.
                if c[i] != '"' {
                    cur.push(c[i]);
                }
                open = true;
            }
            (None, ' ' | '\t') => {
                if open {
                    out.push(std::mem::take(&mut cur));
                    open = false;
                }
            }
            _ => {
                cur.push(ch);
                open = true;
            }
        }
        i += 1;
    }
    if open {
        out.push(cur);
    }
    (out, dropped)
}

const HOME: &[&str] = &["/home/container/", "/mnt/server/", "$HOME/", "${HOME}/", "$(pwd)/"];

fn relative(p: &str) -> String {
    let mut p = p.trim().to_string();
    for h in HOME {
        p = p.replace(h, "");
    }
    let p = p.trim_start_matches("./").trim_start_matches('/').trim_end_matches('/').to_string();
    if p == "home/container" {
        String::new()
    } else {
        p
    }
}

fn is_server(w: &str) -> bool {
    let l = w.to_lowercase();
    let skip = ["tail", "rcon", "echo", "sed", "rm", "touch", "cd", "export", "trap", "sleep", "until", "wait", "printf", "stty", "mkdir", "cp", "cat", "nc", "xvfb", "while", "if", "telnet", "mcrcon"];
    !skip.contains(&l.as_str()) && (w.contains('/') || l.ends_with(".exe") || l.ends_with(".x86_64") || matches!(l.as_str(), "java" | "dotnet" | "mono"))
}

struct Server {
    words: Vec<String>,
    dir: Option<String>,
    env: IndexMap<String, String>,
    log: Option<String>,
    windows: bool,
}

fn find_server(startup: &str, notes: &mut Vec<String>) -> Option<Server> {
    let mut s = Server { words: vec![], dir: None, env: IndexMap::new(), log: None, windows: false };
    let mut dropped = 0;
    for st in statements(startup) {
        let (mut w, d) = words(&st);
        while let Some(first) = w.first().cloned() {
            let assign = first.split_once('=').filter(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')).map(|(k, v)| (k.to_string(), v.to_string()));
            if first == "export" || first == "env" || first == "exec" || first == "nice" {
                w.remove(0);
            } else if let Some((k, v)) = assign {
                if s.words.is_empty() && !k.starts_with("WINE") && !k.starts_with("PROTON") && !matches!(k.as_str(), "PATH" | "TERM" | "DISPLAY" | "LD_LIBRARY_PATH" | "LD_PRELOAD" | "JSIG") && !v.contains('$') {
                    s.env.insert(k, v);
                }
                w.remove(0);
            } else if first.starts_with("xvfb-run") {
                w.remove(0);
                while let Some(a) = w.first().cloned() {
                    if !a.starts_with('-') {
                        break;
                    }
                    w.remove(0);
                    if matches!(a.as_str(), "-s" | "-n" | "-e" | "-f") && !w.is_empty() {
                        w.remove(0);
                    }
                }
            } else if first == "proton" && w.get(1).map(String::as_str) == Some("run") {
                w.drain(..2);
                s.windows = true;
            } else if matches!(first.as_str(), "wine" | "wine64" | "proton") {
                w.remove(0);
                s.windows = true;
            } else {
                break;
            }
        }
        let Some(first) = w.first() else { continue };
        if first == "cd" && s.words.is_empty() {
            s.dir = w.get(1).map(|d| relative(d)).filter(|d| !d.is_empty());
        } else if first == "tail" {
            s.log = s.log.or_else(|| w[1..].iter().find(|a| !a.starts_with('-') && a.contains('/')).map(|a| relative(a)));
        } else if s.words.is_empty() && is_server(first) {
            dropped = d;
            s.words = w;
        }
    }
    if s.words.is_empty() {
        return None;
    }
    // Output redirections belong to the shell, not to the server.
    if let Some(at) = s.words.iter().position(|w| w.starts_with('>') || w.starts_with("2>")) {
        s.words.truncate(at);
    }
    if dropped > 0 {
        notes.push(format!("{dropped} conditional argument{} of the egg left out.", if dropped == 1 { "" } else { "s" }));
    }
    s.windows |= s.words[0].to_lowercase().ends_with(".exe");
    Some(s)
}

// ---- variables ----

struct Vars<'a> {
    defs: IndexMap<String, &'a Value>,
}

impl Vars<'_> {
    /// `{{X}}`, `${X}`, `$X` and `{{server.build.env.X}}` in one text.
    fn replace(&self, d: &mut Draft, text: &str) -> String {
        let re = regex::Regex::new(r"\{\{\s*([A-Za-z0-9_.]+)\s*\}\}|\$\{([A-Z][A-Z0-9_]*)\}|\$([A-Z][A-Z0-9_]*)").unwrap();
        let mut out = String::new();
        let mut at = 0;
        for m in re.captures_iter(text) {
            let whole = m.get(0).unwrap();
            out.push_str(&text[at..whole.start()]);
            at = whole.end();
            let raw = m.get(1).or(m.get(2)).or(m.get(3)).unwrap().as_str();
            let name = raw.rsplit('.').next().unwrap();
            let name = match raw {
                "server.build.default.port" | "server.allocations.default.port" => "SERVER_PORT",
                "server.build.default.ip" | "server.allocations.default.ip" => "SERVER_IP",
                "server.build.memory" | "server.build.memory_limit" => "SERVER_MEMORY",
                _ => name,
            };
            out.push_str(&self.value(d, name));
        }
        out.push_str(&text[at..]);
        out
    }

    fn value(&self, d: &mut Draft, name: &str) -> String {
        match name {
            "SERVER_PORT" => {
                d.port("game", "udp");
                return "${port.game}".into();
            }
            "SERVER_MEMORY" => return "${memory}".into(),
            "SERVER_IP" | "INTERNAL_IP" => return "0.0.0.0".into(),
            _ => {}
        }
        let def = self.defs.get(name);
        let default = def.map(|v| v["default_value"].as_str().map(str::to_string).unwrap_or_else(|| v["default_value"].to_string())).unwrap_or_default();
        let rules = def.map(|v| match &v["rules"] {
            Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("|"),
            x => x.as_str().unwrap_or("").to_string(),
        });
        let rules = rules.unwrap_or_default();
        let has = |r: &str| rules.split('|').any(|x| x == r);
        let rule = |r: &str| rules.split('|').find_map(|x| x.strip_prefix(r)).map(str::to_string);
        let l = name.to_lowercase();

        // Flags such as "enable the RCON port" are numbers too, so ask for a port-sized or empty default.
        let portlike = l.ends_with("port") || matches!(l.as_str(), "srcds_stv" | "query" | "steam" | "rcon" | "beacon");
        if portlike && default.parse::<u32>().map_or(default.is_empty() || default.contains("PORT"), |p| p >= 1024) {
            let mut short = l.trim_end_matches("_port").trim_end_matches("port").trim_end_matches('_').trim_start_matches("server_").trim_start_matches("srcds_").to_string();
            short = match short.as_str() {
                "" | "game" | "server" => "extra".into(),
                "c" => "client".into(),
                "stv" => "tv".into(),
                "rc" => "rcon".into(),
                s => s.trim_matches('_').to_string(),
            };
            let tcp = ["rcon", "telnet", "web", "http", "api", "admin", "echo"].iter().any(|t| short.contains(t));
            d.port(&short, if tcp { "tcp" } else { "udp" });
            return format!("${{port.{short}}}");
        }
        let words: Vec<&str> = l.split('_').collect();
        let any = |list: &[&str]| words.iter().any(|w| list.contains(w));
        // "Needs a password" and "use a token" are switches, not secrets.
        let switch = matches!(default.to_lowercase().as_str(), "0" | "1" | "true" | "false") || rules.contains("in:0,1") || has("boolean");
        if !switch && words.iter().any(|w| w.contains("pass") && !w.contains("passive") || w.contains("pwd") || *w == "pw") {
            if ["admin", "adm_", "rcon", "telnet", "web"].iter().any(|w| l.contains(w)) {
                return "${secret.admin}".into();
            }
            d.options.entry(l.clone()).or_insert_with(|| "{ secret = true }".into());
            return format!("${{{l}}}");
        }
        if !switch && (any(&["token", "gslt", "gsltt", "apikey", "key"]) || l.contains("api_key")) {
            let label = def.and_then(|v| v["name"].as_str()).unwrap_or(name);
            if has("required") {
                d.needs = Some("token".into());
                d.options.entry(l.clone()).or_insert_with(|| format!("{{ required = true, secret = true, label = {} }}", ts(label)));
            } else {
                d.options.entry(l.clone()).or_insert_with(|| "{ secret = true }".into());
            }
            return format!("${{{l}}}");
        }
        let choices: Vec<String> = rule("in:").map(|c| c.split(',').map(|x| x.trim().to_string()).collect()).unwrap_or_default();
        let number = default.parse::<i64>().ok().filter(|n| *n >= 0);
        let spec = if !choices.is_empty() && choices.contains(&default) && default.parse::<i64>().is_err() && !matches!(default.as_str(), "true" | "false") {
            format!("{{ default = {}, choices = [{}] }}", ts(&default), choices.iter().map(|c| ts(c)).collect::<Vec<_>>().join(", "))
        } else if let (Some(n), true) = (number, !has("string") || has("numeric") || has("integer") || has("boolean") || ["player", "slot", "rate"].iter().any(|w| l.contains(w))) {
            let (mut min, mut max) = (rule("min:").and_then(|v| v.parse::<i64>().ok()), rule("max:").and_then(|v| v.parse::<i64>().ok()));
            if let Some((a, b)) = rule("between:").and_then(|v| v.split_once(',').map(|(a, b)| (a.parse().ok(), b.parse().ok()))) {
                (min, max) = (a, b);
            }
            if has("boolean") {
                (min, max) = (Some(0), Some(1));
            }
            let mut s = format!("{{ default = {n}");
            if let Some(m) = min.filter(|m| *m <= n) {
                let _ = write!(s, ", min = {m}");
            }
            // `max:` counts digits in some eggs, so only believe one that fits the default.
            if let Some(m) = max.filter(|m| (*m >= n && *m > 9 && !has("string")) || has("boolean")) {
                let _ = write!(s, ", max = {m}");
            }
            s + " }"
        } else if default == "true" || default == "false" {
            format!("{{ default = {default} }}")
        } else {
            let mut text = default.clone();
            if (l.ends_with("name") && words.iter().any(|w| matches!(*w, "server" | "srv" | "host" | "session"))) || l == "hostname" {
                text = format!("Pallet {}", d.name);
            }
            let max = rule("max:").and_then(|v| v.parse::<usize>().ok()).unwrap_or(64).max(text.len());
            format!("{{ default = {}, max = {max} }}", ts(&text))
        };
        let key = if manifest_taken(&l) { format!("{l}_option") } else { l };
        d.options.entry(key.clone()).or_insert(spec);
        format!("${{{key}}}")
    }
}

fn manifest_taken(l: &str) -> bool {
    matches!(l, "path" | "home" | "user" | "env" | "random" | "lang" | "server_ip" | "server_memory")
}

// ---- eggs ----

fn runtime(image: &str, windows: bool) -> &'static str {
    let i = image.to_lowercase();
    match () {
        _ if windows => "wine",
        _ if i.contains("sniper") => "steamrt-sniper",
        _ if i.contains("source") => "srcds",
        _ if i.contains("games:rust") => "rust",
        _ if i.contains("java_8") || i.contains("java:8") => "java-8",
        _ if i.contains("java_17") || i.contains("java:17") => "java-17",
        _ if i.contains("java_21") || i.contains("java:21") => "java-21",
        _ if i.contains("java") => "java-25",
        _ if i.contains("dotnet_6") => "dotnet-6",
        _ if i.contains("steamcmd:dotnet") => "dotnet-steamcmd",
        _ if i.contains("dotnet") => "dotnet-runtime",
        _ if i.contains("ubuntu") => "steamrt-ubuntu",
        _ => "steamrt-debian",
    }
}

fn embedded(v: &Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        v => v.clone(),
    }
}

/// Map an egg. `base` is the URL it came from, for files its installer downloads.
pub fn map(egg: &Value, base: Option<&str>) -> Result<Draft> {
    let mut d = Draft { name: egg["name"].as_str().context("this JSON is not an egg: it has no name")?.trim().to_string(), ..Default::default() };
    let startup = egg["startup"]
        .as_str()
        .map(str::to_string)
        .or_else(|| egg["startup_commands"].as_object().and_then(|o| o.values().next()?.as_str().map(str::to_string)))
        .context("this JSON is not an egg: it has no start command")?;
    let vars = Vars { defs: egg["variables"].as_array().into_iter().flatten().filter_map(|v| Some((v["env_variable"].as_str()?.to_string(), v))).collect() };
    let image = egg["docker_images"].as_object().and_then(|o| o.values().next()?.as_str().map(str::to_string)).or_else(|| egg["image"].as_str().map(str::to_string)).unwrap_or_default();
    let install = egg["scripts"]["installation"]["script"].as_str().unwrap_or("");

    // `$1`-style leftovers and environment names in the program's own path are resolved with defaults.
    let mut notes = Vec::new();
    let mut s = find_server(&startup, &mut notes).context("found no server program in the egg's start command")?;
    if let Some(first) = s.words.first_mut() {
        for (k, v) in &vars.defs {
            if let Some(def) = v["default_value"].as_str() {
                *first = first.replace(&format!("{{{{{k}}}}}"), def).replace(&format!("${{{k}}}"), def);
            }
        }
        *first = relative(first);
        if !matches!(first.as_str(), "java" | "dotnet" | "mono") {
            *first = format!("./{first}");
        }
    }
    d.runtime = runtime(&image, s.windows).into();
    if s.words[0] == "mono" || image.contains("mono") {
        notes.push("Needs Mono, which no runtime of this catalog has.".into());
    }
    let program = s.words[0].clone();
    d.run = vec![program];
    for w in &s.words[1..] {
        let mut w = w.clone();
        for h in HOME {
            w = w.replace(h, "${root}/");
        }
        let r = vars.replace(&mut d, &w);
        if r == "$1" {
            d.run.push("-".into());
            continue;
        }
        // An egg variable that holds a list of extra arguments is empty by default: leave it out.
        if let Some(name) = r.strip_prefix("${").and_then(|x| x.strip_suffix('}')) {
            if d.options.get(name).is_some_and(|o| o.starts_with("{ default = \"\"")) {
                d.options.shift_remove(name);
                continue;
            }
        }
        d.run.push(r);
    }
    for (k, v) in s.env.clone() {
        let v = vars.replace(&mut d, &v);
        d.env.insert(k, v);
    }
    d.dir = s.dir;
    d.log = s.log;
    if d.dir.is_none() && image.contains("steamcmd") && !s.windows {
        d.lib = vec!["linux64".into()];
    }

    if let Some(app) = vars.defs.get("SRCDS_APPID").and_then(|v| v["default_value"].as_str()).and_then(|v| v.parse::<u32>().ok()) {
        d.source.push(("steam".into(), app.to_string()));
        if s.windows {
            d.source.push(("windows".into(), "true".into()));
        }
    }
    if install.contains("STEAM_USER") && !install.contains("anonymous") {
        d.needs = Some("steam-account".into());
    }

    for (path, f) in embedded(&egg["config"]["files"]).as_object().into_iter().flatten() {
        files(&mut d, &vars, path, f, install, base, &mut notes);
    }
    let stop = egg["config"]["stop"].as_str().unwrap_or("^C");
    if !stop.contains("^C") && !stop.is_empty() {
        d.stop = Some(stop.trim_start_matches('/').to_string()).map(|s| if stop.starts_with('/') { format!("/{s}") } else { s });
    }
    if startup.contains("telnet") || startup.contains("rcon ") {
        notes.push("The egg stops this server over telnet or RCON, check [stop].".into());
    }
    d.ready_query = d.ports.contains_key("query");
    if ["srcds_run", "hlds_run", "svends_run"].iter().any(|n| d.run[0].contains(n)) {
        // Source answers queries on its game port and RCON on the same number over TCP.
        d.runtime = "srcds".into();
        d.lib.clear();
        d.ready_game_query = true;
        if d.ports.contains_key("game") {
            d.ports.insert("game".into(), ts("both"));
        }
    }
    if !d.ports.contains_key("game") {
        d.port("game", "udp");
        notes.push("The egg does not pass the game port to the server, check [ports].".into());
    }
    d.notes = notes;
    Ok(d)
}

fn files(d: &mut Draft, vars: &Vars, path: &str, f: &Value, install: &str, base: Option<&str>, notes: &mut Vec<String>) {
    let path = relative(path);
    let parser = f["parser"].as_str().unwrap_or("file");
    let find = f["find"].as_object().cloned().unwrap_or_default();
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    if matches!(parser, "xml") {
        notes.push(format!("{path} is XML and has to be edited by hand."));
        return;
    }
    let mut by_section: IndexMap<Option<String>, Vec<(String, String)>> = IndexMap::new();
    let mut style: Option<String> = None;
    for (k, v) in &find {
        let v = match v {
            Value::String(s) => s.clone(),
            Value::Object(o) => match o.values().next() {
                Some(Value::String(s)) => s.clone(),
                _ => continue,
            },
            v => v.to_string(),
        };
        let v = vars.replace(d, &v).replace("\\\"", "\"");
        match parser {
            "json" => {
                let key = k.rsplit('.').next().unwrap_or(k).to_string();
                by_section.entry(None).or_default().push((key, v));
            }
            "ini" => {
                // `[/Script/Game.Session].Key` or `Section.Key`
                let (sec, key) = match k.rfind("].") {
                    Some(at) => (Some(k[..at].trim_start_matches('[').to_string()), k[at + 2..].to_string()),
                    None => match k.rsplit_once('.') {
                        Some((s, key)) => (Some(s.trim_matches(|c| c == '[' || c == ']').to_string()), key.to_string()),
                        None => (None, k.clone()),
                    },
                };
                by_section.entry(sec).or_default().push((key, v));
            }
            "yaml" | "yml" => {
                style = Some("key: value".into());
                by_section.entry(None).or_default().push((k.rsplit('.').next().unwrap_or(k).to_string(), v));
            }
            "properties" => by_section.entry(None).or_default().push((k.clone(), v)),
            _ => {
                // The `file` parser replaces a whole line that starts with the key.
                let start = k.trim().trim_end_matches(['=', ':', ' ']).to_string();
                let rest = v.trim().strip_prefix(start.as_str()).unwrap_or(v.trim());
                let (st, val) = if let Some(r) = rest.trim_start().strip_prefix('=') {
                    (None, r)
                } else if let Some(r) = rest.strip_prefix(':') {
                    (Some("key: value"), r)
                } else {
                    (Some("key value"), rest)
                };
                if ext == "json" {
                    style = Some("json".into());
                } else if let Some(s) = st {
                    style = Some(s.into());
                }
                let key = start.trim_matches('"').to_string();
                if key.is_empty() || key.contains('\n') || key.starts_with(['#', '/', ';']) || key.ends_with(';') {
                    continue;
                }
                let val = val.trim().trim_end_matches(if ext == "json" { ',' } else { '\0' }).to_string();
                by_section.entry(None).or_default().push((key, if ext == "json" { val.trim_matches('"').to_string() } else { val }));
            }
        }
    }
    let json = parser == "json" || style.as_deref() == Some("json");
    if json && !matches!(ext.as_str(), "json" | "eco") {
        style = Some("json".into());
    }
    if style.as_deref() == Some("key: value") && matches!(ext.as_str(), "yml" | "yaml") {
        style = None;
    }
    // A default file the egg's installer downloads becomes part of the manifest.
    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
    let re = regex::Regex::new(r#"https://raw\.githubusercontent\.com/[^\s"'$)]+"#).unwrap();
    let mut from: Vec<String> = re.find_iter(install).map(|m| m.as_str().to_string()).filter(|u| u.ends_with(&name)).collect();
    if let (true, Some(b)) = (json, base) {
        from.extend(b.rsplit_once('/').map(|(dir, _)| format!("{dir}/{}", web::encode(&name))));
    }
    let mut create = from.iter().find_map(|u| web::text(u).ok()).filter(|t| t.len() < 12_000).map(|t| t.replace('\r', "").replace("${", "$\u{200b}{").replace('\u{200b}', ""));
    if create.as_ref().is_some_and(|t| t.contains("${")) {
        create = None;
    }
    // Passwords in a shared example file are public knowledge.
    let known = regex::Regex::new(r#"(?i)("[a-z_]*password[a-z_]*"\s*:\s*)"[^"$]+""#).unwrap();
    if let Some(t) = create.as_mut().filter(|t| known.is_match(t)) {
        *t = known.replace_all(t, "$1\"$${secret.admin}\"").into_owned();
        notes.push(format!("The example passwords in {path} were replaced by the admin password."));
    }
    if json {
        for set in by_section.values_mut() {
            let mut seen = std::collections::HashSet::new();
            let before = set.len();
            set.retain(|(k, _)| seen.insert(k.clone()));
            if set.len() < before {
                notes.push(format!("{path} repeats some keys, only the first of each is set."));
            }
        }
    }
    let nested = find.keys().any(|k| k.contains('.') || k.contains('['));
    if json && create.is_none() && !nested {
        // Flat enough to write from scratch, the server adds what is missing.
        let lines: Vec<String> = by_section.values().flatten().map(|(k, v)| {
            let raw = v.parse::<f64>().is_ok() || v == "true" || v == "false" || v.starts_with("${port.") || option_is_raw(d, v);
            format!("  \"{k}\": {}", if raw { v.clone() } else { format!("\"{v}\"") })
        }).collect();
        create = Some(format!("{{\n{}\n}}", lines.join(",\n")));
    }
    if json && create.is_none() {
        notes.push(format!("{path} must exist before its values can be set."));
    }
    for (i, (section, set)) in by_section.into_iter().enumerate() {
        d.files.push(DraftFile { path: path.clone(), section, style: style.clone(), create: if i == 0 { create.take() } else { None }, set });
    }
}

/// True for a lone `${option}` that holds a number or a switch.
fn option_is_raw(d: &Draft, v: &str) -> bool {
    v.strip_prefix("${").and_then(|x| x.strip_suffix('}')).and_then(|n| d.options.get(n)).is_some_and(|o| {
        o.strip_prefix("{ default = ").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit() || c == '-') || r.starts_with("true") || r.starts_with("false"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn egg(startup: &str) -> Value {
        json!({ "name": "T", "startup": startup, "docker_images": { "a": "ghcr.io/x/steamcmd:proton" }, "config": { "files": "{}", "stop": "^C" },
            "variables": [
                { "env_variable": "SRCDS_APPID", "default_value": "42", "rules": "required" },
                { "env_variable": "QUERY_PORT", "default_value": "27015", "rules": "required|numeric" },
                { "env_variable": "SERVER_NAME", "default_value": "x", "rules": "required|string|max:40" },
                { "env_variable": "MAX_PLAYERS", "default_value": "24", "rules": "required|numeric" },
                { "env_variable": "ADMIN_PASS", "default_value": "", "rules": "string" },
                { "env_variable": "EXTRA", "default_value": "", "rules": "nullable|string" } ] })
    }

    #[test]
    fn finds_the_server_between_helpers() {
        let d = map(&egg(r#"rm /home/container/A.log; cd /home/container/Win64; xvfb-run -a proton run ./S.exe -Port={{SERVER_PORT}} -Q="${QUERY_PORT}" -Name=\"{{SERVER_NAME}}\" $( [ -z "$X" ] || echo "a;b" ) {{EXTRA}} & PID=$!; tail -c0 -F /home/container/Saved/S.log --pid=$PID"#), None).unwrap();
        assert_eq!(d.run, ["./S.exe", "-Port=${port.game}", "-Q=${port.query}", "-Name=${server_name}"]);
        assert_eq!(d.dir.as_deref(), Some("Win64"));
        assert_eq!(d.log.as_deref(), Some("Saved/S.log"));
        assert_eq!(d.runtime, "wine");
        assert!(d.ready_query);
        assert!(d.notes[0].starts_with("1 conditional"));
    }

    #[test]
    fn keeps_quoted_words_together() {
        assert_eq!(words(r#""./a b/C D" -n 'x y' z\ w"#).0, ["./a b/C D", "-n", "x y", "z w"]);
        assert_eq!(statements("a 2>&1 | b; c 'd;e' && f").len(), 4);
    }

    #[test]
    fn admin_passwords_come_from_the_node() {
        let d = map(&egg("./srv -a {{ADMIN_PASS}} -m {{MAX_PLAYERS}} -p {{SERVER_PORT}}"), None).unwrap();
        assert_eq!(d.run[2], "${secret.admin}");
        assert_eq!(d.options["max_players"], "{ default = 24 }");
    }

    #[test]
    fn flat_json_is_written_from_scratch() {
        let mut e = egg("./s");
        e["config"]["files"] = json!({ "c.json": { "parser": "json", "find": { "name": "{{server.build.env.SERVER_NAME}}", "max": "{{server.build.env.MAX_PLAYERS}}", "port": "{{server.build.default.port}}" } } });
        let d = map(&e, None).unwrap();
        assert!(d.files[0].create.as_ref().unwrap().contains("\"max\": ${max_players}"));
        assert!(d.files[0].create.as_ref().unwrap().contains("\"name\": \"${server_name}\""));
    }

    #[test]
    fn password_switches_are_not_secrets() {
        let mut e = egg("./s {{NEED_PASSWORD}} {{SERVERPWD}} {{USE_GSLT}} {{SLOTS}} -logfile $1");
        for (n, d, r) in [("NEED_PASSWORD", "0", "required|in:0,1"), ("SERVERPWD", "", "nullable|string"), ("USE_GSLT", "false", "required|string"), ("SLOTS", "32", "required|string|max:20")] {
            e["variables"].as_array_mut().unwrap().push(json!({ "env_variable": n, "default_value": d, "rules": r }));
        }
        let d = map(&e, None).unwrap();
        assert_eq!(d.options["need_password"], "{ default = 0 }");
        assert_eq!(d.options["serverpwd"], "{ secret = true }");
        assert_eq!(d.options["use_gslt"], "{ default = false }");
        assert_eq!(d.options["slots"], "{ default = 32 }");
        assert_eq!(d.run.last().unwrap(), "-");
        assert!(d.needs.is_none());
    }

    #[test]
    fn ini_sections_with_dots() {
        let mut e = egg("./s {{SERVER_PORT}}");
        e["config"]["files"] = json!({ "a/B.ini": { "parser": "ini", "find": { "[/Script/G.S].Max": "{{server.build.env.MAX_PLAYERS}}", "URL.Port": "{{server.build.default.port}}" } } });
        let d = map(&e, None).unwrap();
        assert_eq!(d.files[0].section.as_deref(), Some("/Script/G.S"));
        assert_eq!(d.files[0].set, [("Max".to_string(), "${max_players}".to_string())]);
        assert_eq!(d.files[1].set, [("Port".to_string(), "${port.game}".to_string())]);
    }
}
