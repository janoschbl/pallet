//! The bridge to `pallet-store`: hands it a manifest in the form it imports,
//! asks it for a build, and removes builds again.

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::manifest::{opt_var, port_var, Game, Runtime};

/// The catalog entry `pallet-store import` reads.
pub fn entry(key: &str, g: &Game, rt: &Runtime) -> Result<Value> {
    let mut ports = Vec::new();
    for (n, slot) in g.slots() {
        let p = g.ports[&n].full();
        for proto in if p.proto == "both" { vec!["udp", "tcp"] } else { vec![p.proto.as_str()] } {
            ports.push(json!({ "name": n, "environment": port_var(&n), "protocol": proto, "allocation_index": slot }));
        }
    }
    let env: Map<String, Value> = g.options.iter().map(|(n, o)| (opt_var(n), json!({ "value": o.default_text() }))).collect();
    let s = &g.source;
    let mut v = json!({
        "key": key,
        "name": g.name,
        "ports": ports,
        "runtime_environment": env,
        "runtime": { "image": rt.image, "executable": executable(g), "stop": "" },
    });
    if let Some(app) = s.steam {
        v["app_id"] = json!(app);
        v["anonymous_login"] = json!(g.needs.as_deref() != Some("steam-account"));
        if s.windows {
            v["steamcmd_platform"] = json!("windows");
        }
        v["branches"] = s.branches.iter().map(|b| json!({ "id": b, "name": b })).collect();
    } else if s.minecraft.is_some() {
        // pallet-store takes Minecraft from mcjars by branch name and never reads this download.
        v["installer"] = json!({ "kind": "standalone_java", "version": "-", "source_url": "https://mcjars.app/server.jar", "sha256": "", "install_subdirectory": key });
    } else {
        let url = s.resolved_url().context("this source has no pinned download yet, run `pallet update`")?;
        let kind = s.archive_kind();
        v["installer"] = json!({
            "kind": if kind == "file" { "standalone_java" } else { "publisher_archive" },
            "version": s.version, "source_url": url, "sha256": s.sha256,
            "archive_type": kind, "install_subdirectory": s.into,
        });
    }
    if let Some(t) = &g.terms {
        v["legal_acceptance"] = json!({ "environment": "TERMS_ACCEPTED", "accepted_value": "true", "terms_url": t.url, "label": t.label });
    }
    Ok(v)
}

fn executable(g: &Game) -> String {
    let first = g.launch.run[0].trim_start_matches("./");
    match &g.launch.dir {
        Some(d) => format!("{d}/{first}"),
        None => first.to_string(),
    }
}

/// Changes to the image, in the form of a `pallet-store` build profile.
pub fn profile(g: &Game) -> Result<Option<String>> {
    if g.image.is_empty() && g.extra.is_empty() {
        return Ok(None);
    }
    #[derive(serde::Serialize)]
    struct P<'a> {
        extra: &'a [crate::manifest::Extra],
        fixup: &'a [crate::manifest::ImageStep],
    }
    Ok(Some(toml::to_string(&P { extra: &g.extra, fixup: &g.image })?))
}

/// The build line a test uses: the first Steam branch (`public` if none is listed), or a Minecraft type and version.
pub fn branch(g: &Game) -> String {
    g.source.minecraft.clone().or_else(|| g.source.branches.first().cloned()).unwrap_or_else(|| "public".into())
}

pub struct Store {
    pub root: PathBuf,
    pub work: PathBuf,
}

/// Everything a VM needs to mount one sealed thing.
#[derive(Clone, Debug)]
pub struct Layer {
    pub meta: PathBuf,
    pub packs: Vec<PathBuf>,
    pub manifest: Value,
}

impl Store {
    fn latest(&self, reference: &str) -> Option<Layer> {
        let read = |p: PathBuf| -> Option<Value> { serde_json::from_slice(&std::fs::read(p).ok()?).ok() };
        let id = read(self.root.join("refs").join(format!("{reference}.json")))?["latest"].as_str()?.to_string();
        let m = read(self.root.join("manifests").join(format!("{id}.json")))?;
        let meta = self.root.join("metas").join(format!("{}.cfs", m["cfs"]["meta"].as_str()?));
        let packs: Vec<PathBuf> = m["cfs"]["packs"].as_array()?.iter().filter_map(|p| p.as_str()).map(|p| self.root.join("packs").join(format!("{p}.erofs"))).collect();
        // A reference alone proves nothing: the files may have been deleted to free space.
        (meta.exists() && packs.iter().all(|p| p.exists())).then_some(Layer { meta, packs, manifest: m })
    }

    pub fn game(&self, key: &str, branch: &str) -> Option<Layer> {
        self.latest(&format!("games/{key}/{branch}"))
    }

    pub fn runtime(&self, id: &str) -> Option<Layer> {
        self.latest(&format!("runtimes/{id}"))
    }

    fn tool(&self, args: &[&str], log: &Path) -> Result<()> {
        let out = std::fs::File::create(log)?;
        let ok = Command::new("nice")
            .arg("pallet-store")
            .args(args)
            .env("PALLET_STORE_ROOT", &self.root)
            .env("PALLET_STORE_PROFILES", self.work.join("profiles"))
            .stdout(out.try_clone()?)
            .stderr(out)
            .status()
            .context("pallet-store is not installed")?
            .success();
        if !ok {
            let text = std::fs::read_to_string(log).unwrap_or_default();
            let tail: Vec<&str> = text.lines().rev().take(6).collect();
            bail!("pallet-store {} failed, full log in {}\n{}", args.join(" "), log.display(), tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
        }
        Ok(())
    }

    /// Builds reuse packs that are already there, so nothing may be deleted while one runs.
    fn lock(&self) -> Result<std::fs::File> {
        std::fs::create_dir_all(&self.root)?;
        Ok(std::fs::File::options().create(true).append(true).open(self.root.join(".lock"))?)
    }

    pub fn ensure_runtime(&self, id: &str) -> Result<Layer> {
        if self.runtime(id).is_none() {
            let lock = self.lock()?;
            lock.lock()?;
            // Another process may have built it while this one waited.
            if let Some(l) = self.runtime(id) {
                return Ok(l);
            }
            eprintln!("  fetching runtime {id}");
            self.tool(&["build-runtime", id], &self.work.join(format!("logs/runtime-{id}.log")))?;
        }
        self.runtime(id).with_context(|| format!("runtime {id} is still missing after its build"))
    }

    pub fn build(&self, key: &str, g: &Game, rt: &Runtime, terms: Option<&str>) -> Result<Layer> {
        let lock = self.lock()?;
        lock.lock()?;
        self.sweep()?;
        let profiles = self.work.join("profiles");
        std::fs::create_dir_all(&profiles)?;
        let p = profiles.join(format!("{key}.toml"));
        match profile(g)? {
            Some(t) => std::fs::write(&p, t)?,
            None => drop(std::fs::remove_file(&p)),
        }
        let file = self.work.join(format!("{key}.game.json"));
        std::fs::write(&file, serde_json::to_vec_pretty(&entry(key, g, rt)?)?)?;
        let log = self.work.join(format!("logs/{key}.build.log"));
        self.tool(&["import", &file.to_string_lossy()], &log)?;
        let _ = std::fs::remove_file(&file);
        let branch = branch(g);
        let mut args = vec!["build", key, "--drop-staging", "--branch", &branch];
        if let Some(who) = terms {
            args.extend(["--accept-terms", who]);
        }
        self.tool(&args, &log)?;
        self.game(key, &branch).context("the build finished but its files are not in the store")
    }

    /// Delete a game's build and every pack nothing else needs.
    /// Give the files of a game back. If a build is running, the next build does it.
    pub fn evict(&self, key: &str, branch: &str) -> Result<()> {
        let marks = self.root.join("evict");
        std::fs::create_dir_all(&marks)?;
        std::fs::write(marks.join(key), branch)?;
        let lock = self.lock()?;
        if lock.try_lock().is_ok() {
            self.sweep()?;
        }
        Ok(())
    }

    /// The game is needed after all.
    pub fn keep(&self, key: &str) {
        let _ = std::fs::remove_file(self.root.join("evict").join(key));
    }

    /// Only with the lock held.
    fn sweep(&self) -> Result<()> {
        for e in std::fs::read_dir(self.root.join("evict")).into_iter().flatten() {
            let p = e?.path();
            let key = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            self.delete(&key, &std::fs::read_to_string(&p)?)?;
            std::fs::remove_file(p)?;
        }
        Ok(())
    }

    fn delete(&self, key: &str, branch: &str) -> Result<()> {
        let Some(layer) = self.game(key, branch) else { return Ok(()) };
        let mine = layer.manifest["id"].as_str().unwrap_or_default().to_string();
        let mut used = BTreeSet::new();
        for e in std::fs::read_dir(self.root.join("manifests"))? {
            let p = e?.path();
            let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if !name.ends_with(".json") || name.ends_with(".files.json") || name.starts_with(&mine) {
                continue;
            }
            let m: Value = serde_json::from_slice(&std::fs::read(&p)?)?;
            for id in m["cfs"]["packs"].as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
                used.insert(self.root.join("packs").join(format!("{id}.erofs")));
            }
        }
        for p in layer.packs.iter().filter(|p| !used.contains(*p)) {
            std::fs::remove_file(p)?;
            let _ = std::fs::remove_file(p.with_extension("objects"));
        }
        let _ = std::fs::remove_file(&layer.meta);
        let _ = std::fs::remove_file(self.root.join("refs/games").join(key).join(format!("{branch}.json")));
        for ext in ["json", "files.json"] {
            let _ = std::fs::remove_file(self.root.join("manifests").join(format!("{mine}.{ext}")));
        }
        Ok(())
    }
}
