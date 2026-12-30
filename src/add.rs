//! `pallet add`: from anything that names a game to a manifest.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::io::{Cursor, Read};
use std::path::Path;

use crate::egg::{self, ts, Draft};
use crate::manifest::{valid_key, Catalog, Game};
use crate::{update, web};

const EGGS: &str = "pelican-eggs/games-steamcmd";

pub fn run(c: &Catalog, what: &str, key: Option<String>, dry_run: bool, force: bool) -> Result<()> {
    let mut d = from_anything(what)?;
    if d.runtime.is_empty() {
        d.runtime = "steamrt-debian".into();
    }
    let key = key.unwrap_or_else(|| slug(&d.name));
    if !valid_key(&key) {
        bail!("{key:?} is not a usable key, pass --key");
    }
    let text = d.render();
    let g: Game = toml::from_str(&text).with_context(|| format!("the mapped manifest is not valid, please report this:\n{text}"))?;
    if dry_run {
        print!("{text}");
    } else {
        let p = c.path(&key);
        if p.exists() && !force {
            bail!("{} exists already. Pass --force to replace it", p.display());
        }
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, &text)?;
        eprintln!("wrote {}", p.display());
    }
    for n in &d.notes {
        eprintln!("  note: {n}");
    }
    for p in c.problems(&g) {
        eprintln!("  fix: {p}");
    }
    if !dry_run {
        eprintln!("next: pallet test {key}");
    }
    Ok(())
}

pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for ch in name.to_lowercase().replace(['\'', '’', '™', '®'], "").chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch);
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    s.trim_end_matches('-').to_string()
}

fn from_anything(what: &str) -> Result<Draft> {
    let app_in_url = regex::Regex::new(r"(?:store\.steampowered\.com|steamdb\.info|steamcommunity\.com)/app/(\d+)").unwrap();
    if let Ok(app) = what.parse::<u32>() {
        return steam(app);
    }
    if let Some(m) = app_in_url.captures(what) {
        return steam(m[1].parse()?);
    }
    if what.starts_with("https://") || what.starts_with("http://") {
        let path = what.split(['?', '#']).next().unwrap().to_string();
        if path.ends_with(".json") {
            let url = raw_url(what);
            return finish_egg(&web::json(&url)?, Some(&url));
        }
        if let Some(m) = regex::Regex::new(r"^https?://github\.com/([^/]+/[^/#?]+)").unwrap().captures(what) {
            if !path.contains("/releases/download/") {
                return github(m[1].trim_end_matches(".git"));
            }
        }
        // Links like /get-download/2.0/headless only show a file name after their redirects.
        if update::archive_of(&path).is_some() || web::leads_to(what).is_ok_and(|u| update::archive_of(u.split(['?', '#']).next().unwrap()).is_some()) {
            return download(what);
        }
        return page(what);
    }
    if regex::Regex::new(r"^[A-Za-z0-9-]+/[A-Za-z0-9_.-]+$").unwrap().is_match(what) && !Path::new(what).exists() {
        return github(what);
    }
    let p = Path::new(what);
    if p.is_dir() {
        return folder(p);
    }
    if p.is_file() {
        return finish_egg(&serde_json::from_slice(&std::fs::read(p)?).context("this file is not an egg")?, None);
    }
    by_name(what)
}

fn raw_url(u: &str) -> String {
    match u.strip_prefix("https://github.com/") {
        Some(rest) => format!("https://raw.githubusercontent.com/{}", rest.replacen("/blob/", "/", 1)),
        None => u.to_string(),
    }
}

// ---- Steam ----

struct App {
    id: u32,
    data: Value,
}

impl App {
    fn load(id: u32) -> Result<App> {
        let v = web::json(&format!("https://api.steamcmd.net/v1/info/{id}"))?;
        let data = v["data"][id.to_string()].clone();
        if !data["common"].is_object() {
            bail!("Steam has no public information about app {id}");
        }
        Ok(App { id, data })
    }
    fn name(&self) -> String {
        self.data["common"]["name"].as_str().unwrap_or("").to_string()
    }
    fn is_server(&self) -> bool {
        let n = self.name().to_lowercase();
        self.data["common"]["type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("tool")) || n.contains("dedicated server")
    }
    fn parent(&self) -> Option<u32> {
        self.data["common"]["parent"].as_str()?.parse().ok()
    }
    fn on(&self, os: &str) -> bool {
        self.data["common"]["oslist"].as_str().unwrap_or("").contains(os)
            || self.data["depots"].as_object().into_iter().flatten().any(|(_, d)| d["depotfromapp"].is_null() && d["config"]["oslist"].as_str().is_some_and(|o| o.contains(os)))
    }
}

fn plain_name(n: &str) -> String {
    let re = regex::Regex::new(r"(?i)\s*[-:(]?\s*(linux |windows )?(dedicated )?server\)?\s*$").unwrap();
    re.replace(n, "").trim().to_string()
}

fn normal(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// The community egg for a game, found by name.
fn find_egg(names: &[String]) -> Result<Option<(String, Value)>> {
    let tree = web::json(&format!("https://api.github.com/repos/{EGGS}/git/trees/main?recursive=1"))?;
    let wanted: Vec<String> = names.iter().map(|n| normal(n)).filter(|n| !n.is_empty()).collect();
    let mut best: Option<(u32, String)> = None;
    for p in tree["tree"].as_array().into_iter().flatten().filter_map(|x| x["path"].as_str()) {
        if !p.ends_with(".json") || !p.contains("egg") {
            continue;
        }
        let file = normal(p.rsplit('/').next().unwrap().trim_end_matches(".json").trim_start_matches("pterodactyl-").trim_start_matches("egg-").trim_start_matches("pterodactyl-"));
        let dirs: Vec<String> = p.rsplit('/').skip(1).map(normal).collect();
        let score = if wanted.contains(&file) {
            3
        } else if dirs.iter().any(|d| wanted.contains(d)) {
            2
        } else {
            continue;
        };
        // Prefer the plain server over modded or Wine variants.
        let score = score * 10 - ["bepinex", "wine", "proton", "legacy", "autowipe", "plus"].iter().filter(|w| p.contains(**w)).count() as u32;
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, p.to_string()));
        }
    }
    let Some((_, p)) = best else { return Ok(None) };
    let url = format!("https://raw.githubusercontent.com/{EGGS}/main/{}", p.split('/').map(web::encode).collect::<Vec<_>>().join("/"));
    Ok(Some((url.clone(), web::json(&url)?)))
}

fn finish_egg(e: &Value, url: Option<&str>) -> Result<Draft> {
    let mut d = egg::map(e, url)?;
    if let Some((_, app)) = d.source.iter().find(|(k, _)| k == "steam").cloned() {
        if let Ok(a) = App::load(app.parse()?) {
            enrich(&mut d, &a);
        }
    } else {
        d.notes.push("The egg installs this server in its own way. Fill in [source].".into());
        d.source.push(("url".into(), ts("https://")));
    }
    Ok(d)
}

/// What Steam knows better than an egg: the name, the platform and the store page.
fn enrich(d: &mut Draft, a: &App) {
    let game = a.parent().filter(|p| a.is_server() && *p != a.id).and_then(|p| App::load(p).ok());
    d.store_app = if a.is_server() { game.as_ref().map(|g| g.id) } else { Some(a.id) };
    // Eggs shorten or decorate names. Steam has the one players know.
    let named = game.as_ref().map(App::name).unwrap_or_else(|| plain_name(&a.name()));
    if !named.is_empty() {
        let old = format!("Pallet {}", d.name);
        d.name = named.replace(['™', '®'], "").trim().to_string();
        for o in d.options.values_mut() {
            *o = o.replace(&old, &format!("Pallet {}", d.name));
        }
    }
    let wine = d.runtime == "wine" || d.runtime.starts_with("proton");
    if !wine && !a.on("linux") && a.on("windows") {
        d.notes.push("Steam lists no Linux build of this server.".into());
    }
    if a.data["common"]["freetodownload"].as_str() != Some("1") && a.data["extended"]["isfreeapp"].as_str() != Some("1") && !a.is_server() {
        d.notes.push("This app may need a Steam account that owns the game.".into());
    }
}

fn steam(app: u32) -> Result<Draft> {
    let a = App::load(app)?;
    let mut names = vec![plain_name(&a.name())];
    let game = if a.is_server() { a.parent().filter(|p| *p != app).and_then(|p| App::load(p).ok()) } else { None };
    names.extend(game.as_ref().map(App::name));
    if let Some((url, e)) = find_egg(&names)? {
        let mut d = finish_egg(&e, Some(&url))?;
        let id = d.source.iter().find(|(k, _)| k == "steam").map(|(_, v)| v.clone());
        if !a.is_server() || id == Some(app.to_string()) {
            d.name = names.last().unwrap().clone();
            if !a.is_server() {
                d.store_app = Some(app);
            }
            return Ok(d);
        }
    }
    let launch: Vec<&Value> = a.data["config"]["launch"].as_object().into_iter().flatten().map(|(_, v)| v).collect();
    let hosts = launch.iter().any(|l| l["type"].as_str() == Some("server") || l["description"].as_str().is_some_and(|d| d.to_lowercase().contains("dedicated")));
    if !a.is_server() && !hosts {
        bail!("{} (app {app}) is the game itself. Steam does not say which app is its server and there is no community egg. Pass the app id of the dedicated server, it is on https://steamdb.info/search/?a=app&q={}", a.name(), web::encode(&format!("{} server", a.name())));
    }
    let os = |l: &Value| l["config"]["oslist"].as_str().unwrap_or("").to_string();
    let exe = |l: &Value| l["executable"].as_str().unwrap_or("").replace('\\', "/");
    let pick = launch
        .iter()
        .find(|l| os(l).contains("linux"))
        .or_else(|| launch.iter().find(|l| a.on("linux") && !exe(l).to_lowercase().ends_with(".exe") && !exe(l).is_empty()))
        .or_else(|| launch.iter().find(|l| exe(l).to_lowercase().ends_with(".exe")));
    let mut d = Draft { name: names.last().unwrap().clone(), store_app: game.map(|g| g.id), ..Default::default() };
    d.source.push(("steam".into(), app.to_string()));
    let program = pick.map(|l| exe(l)).filter(|e| !e.is_empty());
    let Some(program) = program else {
        d.source.extend((!a.on("linux")).then(|| ("windows".to_string(), "true".to_string())));
        d.run = vec!["./start-me".into()];
        d.notes.push("Steam names no program to start. Download the server and run `pallet add <folder>`.".into());
        d.port("game", "udp");
        return Ok(d);
    };
    if program.to_lowercase().ends_with(".exe") {
        d.runtime = "wine".into();
        d.source.push(("windows".into(), "true".into()));
    }
    start_with(&mut d, &program);
    let given = pick.and_then(|l| l["arguments"].as_str()).unwrap_or("");
    for w in given.split_whitespace() {
        if !d.run.iter().any(|r| r.eq_ignore_ascii_case(w)) {
            d.run.insert(1, w.to_string());
        }
    }
    Ok(d)
}

/// The usual arguments of the engine a program's name points to.
fn start_with(d: &mut Draft, program: &str) {
    let l = program.to_lowercase();
    d.run = vec![format!("./{program}")];
    let mut args: Vec<&str> = vec![];
    if l.ends_with("srcds_run") || l.ends_with("srcds_linux") {
        d.runtime = "srcds".into();
        args = vec!["-console", "-port", "${port.game}", "-strictportbind", "-norestart", "+ip", "0.0.0.0", "+map", "${map}"];
        d.options.insert("map".into(), "{ default = \"\", word = true }".into());
        d.stop = Some("quit".into());
        d.notes.push("Source engine: set the default map and add -game.".into());
    } else if l.ends_with(".jar") {
        d.run = ["java", "-Xms128M", "-Xmx${heap}M", "-jar", program, "nogui"].map(String::from).to_vec();
        d.runtime = "java-25".into();
        d.port("game", "tcp");
        d.stop = Some("stop".into());
    } else if l.ends_with(".dll") {
        d.run = vec!["dotnet".into(), program.into()];
        d.runtime = "dotnet-runtime".into();
    } else if l.ends_with(".x86_64") || l.ends_with(".x64") {
        args = vec!["-batchmode", "-nographics", "-logFile", "-", "-port", "${port.game}"];
        d.notes.push("Guessed the arguments of a Unity server.".into());
    } else if l.contains("-shipping") || l.contains("/binaries/") || l.ends_with("server.exe") || (l.ends_with("server.sh") && !l.contains('-')) {
        args = vec!["-log", "-Port=${port.game}", "-QueryPort=${port.query}"];
        d.port("game", "udp");
        d.port("query", "udp");
        d.ready_query = true;
        d.notes.push("Guessed the arguments of an Unreal server.".into());
    } else {
        d.notes.push("Could not tell the engine. Add the arguments for the port.".into());
    }
    d.port("game", "udp");
    d.run.extend(args.into_iter().map(String::from));
}

fn by_name(name: &str) -> Result<Draft> {
    if let Some((url, e)) = find_egg(&[name.to_string()])? {
        let mut d = finish_egg(&e, Some(&url))?;
        if let Some(n) = d.store_app.and_then(|a| App::load(a).ok()).map(|a| a.name()) {
            d.name = n;
        }
        return Ok(d);
    }
    let v = web::json(&format!("https://store.steampowered.com/api/storesearch/?term={}&cc=us&l=en", web::encode(name)))?;
    let hit = v["items"].as_array().into_iter().flatten().find(|i| i["type"].as_str() == Some("app")).with_context(|| format!("found nothing called {name:?}. Pass a Steam app id or a link"))?;
    eprintln!("Steam's best match is {} (app {})", hit["name"].as_str().unwrap_or("?"), hit["id"]);
    steam(hit["id"].as_u64().context("no app id")? as u32)
}

// ---- downloads ----

fn github(repo: &str) -> Result<Draft> {
    let info = web::json(&format!("https://api.github.com/repos/{repo}"))?;
    let rel = web::json(&format!("https://api.github.com/repos/{repo}/releases/latest")).with_context(|| format!("{repo} has no releases"))?;
    let assets: Vec<&str> = rel["assets"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect();
    let score = |n: &str| {
        let l = n.to_lowercase();
        if update::archive_of(&l).is_none() || ["darwin", "macos", "osx", "arm", "aarch64", "i386", "x86.", "source", "sha256", "debug", "symbols"].iter().any(|b| l.contains(b)) {
            return -100;
        }
        let mut s = 0;
        s += if l.contains("server") || l.contains("dedicated") { 4 } else { 0 };
        s += if l.contains("linux") { 5 } else { 0 };
        s += if l.contains("64") { 2 } else { 0 };
        s -= if l.contains("win") { 3 } else { 0 };
        s -= if l.contains("client") { 6 } else { 0 };
        s
    };
    let asset = assets.iter().filter(|a| score(a) > -50).max_by_key(|a| score(a)).with_context(|| format!("the latest release of {repo} has no archive for Linux. It has: {}", assets.join(", ")))?;
    let tag = rel["tag_name"].as_str().unwrap_or("");
    // Version numbers in the file name change with every release, so they become a pattern.
    let bare = tag.trim_start_matches(|c: char| !c.is_ascii_digit());
    let mut pattern = regex::escape(asset);
    if !bare.is_empty() {
        pattern = pattern.replace(&regex::escape(bare), "[0-9][0-9A-Za-z.+-]*");
    }
    // Nightly builds carry their date instead.
    pattern = regex::Regex::new(r"20\d\d(\\?[-._]\d\d){2}[0-9T_]*").unwrap().replace_all(&pattern, "[0-9T_-]+").into_owned();
    let url = rel["assets"].as_array().unwrap().iter().find(|a| a["name"].as_str() == Some(asset)).and_then(|a| a["browser_download_url"].as_str()).context("no download link")?.to_string();
    let mut d = archive(&url, info["name"].as_str().unwrap_or(repo))?;
    d.site = Some(format!("https://github.com/{repo}"));
    d.source.retain(|(k, _)| k != "version");
    d.source.insert(0, ("github".into(), ts(repo)));
    d.source.insert(1, ("asset".into(), ts(&format!("^{pattern}$"))));
    d.source.insert(2, ("version".into(), ts(tag)));
    Ok(d)
}

fn download(url: &str) -> Result<Draft> {
    let end = web::leads_to(url).unwrap_or_else(|_| url.to_string());
    let file = end.split(['?', '#']).next().unwrap().rsplit('/').next().unwrap_or("server");
    let re = regex::Regex::new(r"(?i)[-_.]?(v?\d+(\.\d+)+|linux|x64|x86_64|amd64|headless|server|dedicated|\.tar|\.gz|\.xz|\.zip|\.jar)+").unwrap();
    let name = re.replace_all(file, "").replace(['-', '_'], " ").trim().to_string();
    let name = if name.is_empty() { web_host(url) } else { name };
    archive(url, &name)
}

fn web_host(url: &str) -> String {
    url.split('/').nth(2).unwrap_or("server").trim_start_matches("www.").split('.').next().unwrap_or("server").to_string()
}

fn archive(url: &str, name: &str) -> Result<Draft> {
    let kind = match update::archive_of(url.split(['?', '#']).next().unwrap()) {
        Some(k) => k,
        None => update::archive_of(web::leads_to(url)?.split(['?', '#']).next().unwrap()).context("this link is not an archive")?,
    };
    eprintln!("downloading {url}");
    let bytes = fetch(url)?;
    let files = if kind == "file" { vec![(url.rsplit('/').next().unwrap_or("server.jar").to_string(), vec![])] } else { listing(&bytes, kind)? };
    let into = slug(name);
    let mut d = Draft { name: title(name), dir: Some(into.clone()), memory: 2048, ..Default::default() };
    detect(&mut d, &files);
    let version = regex::Regex::new(r"\d+(\.\d+)+").unwrap().find(url).map(|m| m.as_str().to_string()).unwrap_or_else(|| crate::today());
    use sha2::Digest;
    let sum: String = sha2::Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    d.source = vec![("url".into(), ts(url)), ("version".into(), ts(&version)), ("sha256".into(), ts(&sum)), ("archive".into(), ts(kind)), ("into".into(), ts(&into))];
    Ok(d)
}

fn title(n: &str) -> String {
    n.split([' ', '-', '_']).filter(|w| !w.is_empty()).map(|w| w[..1].to_uppercase() + &w[1..]).collect::<Vec<_>>().join(" ")
}

fn fetch(url: &str) -> Result<Vec<u8>> {
    let mut b = Vec::new();
    ureq::get(url).set("User-Agent", "pallet-catalog").call()?.into_reader().take(2 << 30).read_to_end(&mut b)?;
    Ok(b)
}

/// Names and first bytes of everything in an archive.
fn listing(bytes: &[u8], kind: &str) -> Result<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    if kind == "zip" {
        let mut z = zip::ZipArchive::new(Cursor::new(bytes))?;
        for i in 0..z.len() {
            let mut f = z.by_index(i)?;
            if f.is_file() {
                let mut head = Vec::new();
                f.by_ref().take(16).read_to_end(&mut head)?;
                out.push((f.name().to_string(), head));
            }
        }
        return Ok(out);
    }
    let r: Box<dyn Read> = match kind {
        "tar_xz" => Box::new(xz2::read::XzDecoder::new(bytes)),
        _ => Box::new(flate2::read::GzDecoder::new(bytes)),
    };
    let mut t = tar::Archive::new(r);
    for e in t.entries()? {
        let mut e = e?;
        if e.header().entry_type().is_file() {
            let name = e.path()?.to_string_lossy().trim_start_matches("./").to_string();
            let mut head = Vec::new();
            e.by_ref().take(16).read_to_end(&mut head)?;
            out.push((name, head));
        }
    }
    Ok(out)
}

/// Find the server among a set of files and start it the way its engine wants.
fn detect(d: &mut Draft, files: &[(String, Vec<u8>)]) {
    let rank = |(n, head): &(String, Vec<u8>)| -> i32 {
        let l = n.to_lowercase();
        let base = l.rsplit('/').next().unwrap_or("");
        let elf = head.starts_with(b"\x7fELF");
        let mut s = match () {
            _ if base == "srcds_run" || base == "hlds_run" => 90,
            _ if elf && (l.contains(".so") || base.starts_with("lib")) => return -1,
            _ if elf => 50,
            _ if base.ends_with(".jar") && !l.contains("lib") => 40,
            _ if base.ends_with(".sh") => 30,
            _ if head.starts_with(b"MZ") && base.ends_with(".exe") => 25,
            _ if base.ends_with(".runtimeconfig.json") => 20,
            _ => return -1,
        };
        s += if base.contains("server") { 20 } else { 0 };
        s += if base.contains("dedicated") || base.contains("headless") { 8 } else { 0 };
        s += if base.ends_with(".x86_64") || base.ends_with("-shipping") { 10 } else { 0 };
        s -= if ["crash", "uninstall", "install", "steamcmd", "update", "tool", "test", "client", "redist"].iter().any(|b| l.contains(b)) { 40 } else { 0 };
        s - l.matches('/').count() as i32
    };
    let Some(best) = files.iter().max_by_key(|f| rank(f)).filter(|f| rank(f) > 0) else {
        d.run = vec!["./start-me".into()];
        d.port("game", "udp");
        d.notes.push("Found no server program in these files.".into());
        return;
    };
    let program = best.0.replace(".runtimeconfig.json", ".dll");
    let dir = d.dir.clone();
    start_with(d, &program);
    d.dir = dir;
    if program.to_lowercase().ends_with(".exe") {
        d.runtime = "wine".into();
    }
}

fn folder(p: &Path) -> Result<Draft> {
    let mut files = Vec::new();
    let mut app = None;
    for e in walkdir::WalkDir::new(p).max_depth(6).into_iter().filter_map(|e| e.ok()).filter(|e| e.file_type().is_file()) {
        let rel = e.path().strip_prefix(p)?.to_string_lossy().into_owned();
        if let Some(m) = regex::Regex::new(r"appmanifest_(\d+)\.acf$").unwrap().captures(&rel) {
            app = m[1].parse::<u32>().ok();
        }
        let mut head = Vec::new();
        if let Ok(f) = std::fs::File::open(e.path()) {
            let _ = f.take(16).read_to_end(&mut head);
        }
        files.push((rel, head));
    }
    let name = p.canonicalize()?.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut d = Draft { name: title(&name), ..Default::default() };
    detect(&mut d, &files);
    match app {
        Some(a) => {
            if let Ok(info) = App::load(a) {
                d.name = plain_name(&info.name());
                enrich(&mut d, &info);
            }
            d.source.push(("steam".into(), a.to_string()));
            if d.runtime == "wine" {
                d.source.push(("windows".into(), "true".into()));
            }
        }
        None => {
            d.source.push(("url".into(), ts("https://")));
            d.notes.push("These files do not say where they came from. Fill in [source].".into());
        }
    }
    Ok(d)
}

// ---- pages ----

/// A web page about a server: look for the things that identify one.
fn page(url: &str) -> Result<Draft> {
    let html = web::text(url)?;
    let first = |re: &str| regex::Regex::new(re).unwrap().captures(&html).map(|m| m[1].to_string());
    let mut d = if let Some(app) = first(r"app_update\s+(\d{3,8})") {
        steam(app.parse()?)?
    } else if let Some(link) = links(&html, url).into_iter().find(|l| {
        let low = l.to_lowercase();
        update::archive_of(low.split(['?', '#']).next().unwrap()).is_some() && (low.contains("server") || low.contains("headless") || low.contains("dedicated")) && !low.contains("win")
    }) {
        download(&link)?
    } else if let Some(app) = first(r"(?:store\.steampowered\.com|steamdb\.info)/app/(\d+)") {
        steam(app.parse()?)?
    } else if let Some(repo) = first(r"https://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/releases") {
        github(&repo)?
    } else {
        bail!("this page names no Steam app, no server download and no GitHub releases. Pass one of those directly");
    };
    d.site = Some(url.to_string());
    let text = regex::Regex::new(r"<[^>]+>").unwrap().replace_all(&html, " ").replace("&nbsp;", " ");
    let mut ports: Vec<String> = regex::Regex::new(r"(?i)\bports?\b[^0-9<]{0,24}(\d{4,5})\b").unwrap().captures_iter(&text).map(|m| m[1].to_string()).filter(|p| p.parse::<u32>().is_ok_and(|p| (1024..65536).contains(&p))).collect();
    ports.sort();
    ports.dedup();
    if !ports.is_empty() && ports.len() < 8 {
        d.notes.push(format!("The page mentions the ports {}.", ports.join(", ")));
    }
    Ok(d)
}

fn links(html: &str, base: &str) -> Vec<String> {
    let root = base.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
    regex::Regex::new(r#"href=["']([^"']+)["']"#)
        .unwrap()
        .captures_iter(html)
        .map(|m| m[1].replace("&amp;", "&"))
        .map(|l| match () {
            _ if l.starts_with("//") => format!("https:{l}"),
            _ if l.starts_with('/') => format!("{root}{l}"),
            _ => l,
        })
        .filter(|l| l.starts_with("https://"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_names() {
        assert_eq!(slug("Garry's Mod"), "garrys-mod");
        assert_eq!(slug("S.T.A.L.K.E.R.: Two™ "), "s-t-a-l-k-e-r-two");
        assert_eq!(plain_name("V Rising Dedicated Server"), "V Rising");
        assert_eq!(plain_name("Foo - Linux Dedicated Server"), "Foo");
    }

    #[test]
    fn picks_the_server_in_a_folder() {
        let elf = b"\x7fELF".to_vec();
        let mut d = Draft::default();
        detect(&mut d, &[("lib/libserver.so".into(), elf.clone()), ("Game/Binaries/Linux/GameServer-Linux-Shipping".into(), elf.clone()), ("tools/CrashServer".into(), elf)]);
        assert_eq!(d.run[0], "./Game/Binaries/Linux/GameServer-Linux-Shipping");
        assert!(d.ports.contains_key("query"));
    }

    #[test]
    fn links_are_absolute() {
        assert_eq!(links(r#"<a href="/a?x=1&amp;y=2"><a href='//c.d/e'>"#, "https://h.i/j/k"), ["https://h.i/a?x=1&y=2", "https://c.d/e"]);
    }
}
