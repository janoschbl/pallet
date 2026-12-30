//! `pallet update`: pin the newest version of downloads that Steam does not serve.
//!
//! Steam games are not touched: `pallet-store` asks Steam for the current build.

use anyhow::{bail, Context, Result};

use crate::manifest::{Catalog, Source};
use crate::web;

pub fn archive_of(path: &str) -> Option<&'static str> {
    let l = path.to_lowercase();
    match () {
        _ if l.ends_with(".tar.gz") || l.ends_with(".tgz") => Some("tar_gz"),
        _ if l.ends_with(".tar.xz") || l.ends_with(".txz") => Some("tar_xz"),
        _ if l.ends_with(".zip") => Some("zip"),
        _ if l.ends_with(".jar") => Some("file"),
        _ => None,
    }
}

/// The newest version and where to download it, or nothing if the source is fixed.
fn newest(s: &Source) -> Result<Option<(String, String, bool)>> {
    if let Some(repo) = &s.github {
        let re = regex::Regex::new(s.asset.as_deref().context("source.github needs asset, a pattern for the file name")?)?;
        let rel = web::json(&format!("https://api.github.com/repos/{repo}/releases/latest"))?;
        let tag = rel["tag_name"].as_str().context("the release has no tag")?.to_string();
        let a = rel["assets"].as_array().into_iter().flatten().find(|a| a["name"].as_str().is_some_and(|n| re.is_match(n)));
        let url = a.and_then(|a| a["browser_download_url"].as_str()).with_context(|| format!("no file of release {tag} matches {}", re.as_str()))?;
        return Ok(Some((tag, url.to_string(), true)));
    }
    let Some(l) = &s.latest else { return Ok(None) };
    let page = web::text(&l.url)?;
    let m = regex::Regex::new(&l.find)?.captures(&page).with_context(|| format!("{} no longer matches source.latest.find", l.url))?;
    let version = m.get(1).context("source.latest.find needs one group")?.as_str().to_string();
    let url = s.url.as_deref().context("source.latest needs url")?;
    if !url.contains("{version}") {
        bail!("source.url has no {{version}} in it");
    }
    let full = url.replace("{version}", &version);
    Ok(Some((version, full, false)))
}

pub fn run(c: &Catalog, keys: &[String], dry_run: bool) -> Result<()> {
    let (mut changed, mut bad) = (0, 0);
    for key in keys {
        let text = c.text(key)?;
        let g: crate::manifest::Game = toml::from_str(&text).with_context(|| key.clone())?;
        let (version, url, set_url) = match newest(&g.source) {
            Ok(Some(n)) => n,
            Ok(None) => continue,
            Err(e) => {
                eprintln!("{key}: {e:#}");
                bad += 1;
                continue;
            }
        };
        if g.source.version.as_deref() == Some(&version) {
            println!("{key}: {version} is the newest");
            continue;
        }
        println!("{key}: {} -> {version}", g.source.version.as_deref().unwrap_or("nothing"));
        changed += 1;
        if dry_run {
            continue;
        }
        let (sha, head) = web::sha256(&url)?;
        if head.starts_with(b"<!DOCTYPE") || head.starts_with(b"<html") {
            eprintln!("{key}: {url} is a web page, not a file");
            bad += 1;
            continue;
        }
        let mut doc: toml_edit::DocumentMut = text.parse()?;
        doc["source"]["version"] = toml_edit::value(version);
        doc["source"]["sha256"] = toml_edit::value(sha);
        if set_url {
            doc["source"]["url"] = toml_edit::value(url);
        }
        std::fs::write(c.path(key), doc.to_string())?;
    }
    println!("{changed} updated");
    if bad > 0 {
        bail!("{bad} could not be checked");
    }
    Ok(())
}
