//! `pallet index`: index.json and the pictures of the README, from the manifests and results.

use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::json;

use crate::manifest::{Catalog, OptKind};
use crate::vm::Outcome;
use crate::{compile, spec_hash};

#[derive(Serialize, Clone)]
pub struct Entry {
    pub key: String,
    pub name: String,
    /// `verified`, `failed`, `stale` (changed since its test), `untested` or `draft`.
    pub status: String,
    pub runtime: String,
    pub windows: bool,
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_app: Option<u32>,
    pub result: Option<Outcome>,
}

pub fn entries(c: &Catalog) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    for key in c.keys()? {
        let g = c.load(&key)?;
        let r: Option<Outcome> = std::fs::read(c.root.join(format!("results/{key}.json"))).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let status = match &r {
            Some(r) if r.spec == spec_hash(&c.text(&key)?) => r.status.clone(),
            Some(r) if r.status == "verified" => "stale".into(),
            _ if g.draft => "draft".into(),
            _ => "untested".into(),
        };
        let s = &g.source;
        out.push(Entry {
            name: g.name.clone(),
            status,
            windows: c.runtimes[&g.runtime].windows.is_some(),
            runtime: g.runtime.clone(),
            from: if s.steam.is_some() { "steam" } else if s.github.is_some() { "github" } else if s.minecraft.is_some() { "minecraft" } else { "download" }.into(),
            needs: g.needs.clone(),
            store_app: g.store_app,
            result: r,
            key,
        });
    }
    Ok(out)
}

/// What a panel or a shop needs to offer every game, without reading TOML.
pub fn index(c: &Catalog) -> Result<String> {
    let mut games = Vec::new();
    for e in entries(c)? {
        let g = c.load(&e.key)?;
        let options: Vec<_> = g
            .options
            .iter()
            .map(|(n, o)| {
                let kind = if !o.choices.is_empty() { "choice" } else { match o.kind() { OptKind::Int => "number", OptKind::Bool => "switch", OptKind::Text => "text" } };
                json!({ "name": n, "env": crate::manifest::opt_var(n), "type": kind, "default": o.default, "min": o.min, "max": o.max, "choices": o.choices, "required": o.required, "secret": o.secret, "label": o.label })
            })
            .collect();
        let ports: Vec<_> = g.ports.iter().map(|(n, p)| { let p = p.full(); json!({ "name": n, "env": crate::manifest::port_var(n), "proto": p.proto, "fixed": p.fixed, "offset": p.offset, "private": p.private }) }).collect();
        let script = compile::script(&e.key, &g, &c.runtimes[&g.runtime])?;
        games.push(json!({
            "key": e.key, "name": e.name, "status": e.status, "runtime": e.runtime, "source": e.from, "needs": e.needs, "notes": g.notes, "store_app": e.store_app,
            "size": { "memory": g.size.memory, "cpus": g.size.cpus, "disk": g.size.disk, "snapshot": g.size.snapshot, "download": e.result.as_ref().map(|r| r.bytes) },
            "ports": ports, "options": options, "terms": g.terms.as_ref().map(|t| json!({ "url": t.url, "label": t.label })),
            "script": spec_hash(&script), "result": e.result,
        }));
    }
    Ok(serde_json::to_string_pretty(&json!({ "pallet": 1, "games": games }))? + "\n")
}

pub fn run(c: &Catalog, check: bool) -> Result<()> {
    let p = c.root.join("index.json");
    let new = index(c)?;
    if check {
        if std::fs::read_to_string(&p).unwrap_or_default() != new {
            bail!("index.json is out of date, run `pallet index`");
        }
        println!("index.json is up to date");
        return Ok(());
    }
    std::fs::write(&p, new)?;
    println!("wrote index.json");
    Ok(())
}
