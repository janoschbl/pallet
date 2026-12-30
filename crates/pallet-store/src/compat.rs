//! Compat layers: a Wine or Proton prefix built once per runtime artifact.
//!
//! The runtime dispatcher creates a private prefix on the first start of every
//! Windows server (`wineboot --init`, ~1.4 GB and 15+ s for Wine 11). That
//! prefix only depends on the runtime and on `HOME`/`USER`, so it is built
//! here once, inside the sealed runtime image itself, with the dispatcher's
//! exact environment, and sealed as an erofs image the guest stacks under
//! `/home/container`. The dispatcher then finds `system.reg` plus a matching
//! marker and skips init and update without a single changed line.
//!
//! The ref is keyed by the runtime artifact id, so a new runtime build never
//! picks up a prefix made by another Wine.

use anyhow::{bail, Context, Result};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;

use crate::builder::Builder;
use crate::runtime::{Family, RuntimeId};
use crate::seal::{seal_with, Owner};
use crate::store::{Kind, Manifest};

/// Runs as root in a private mount + pid namespace: the runtime image becomes
/// a throwaway root (erofs + tmpfs overlay, as in the guest), the staging home
/// is bound onto /home/container, then the prefix is built as uid 1000.
/// Args: image work home timeout PATH [KEY=VALUE ...]. With PALLET_PACKS
/// (colon-separated pack paths) the image is a composefs metadata image.
const OUTER: &str = r#"
img=$1 work=$2 home=$3 limit=$4 rtpath=$5
shift 5
mkdir -p "$work/lower" "$work/t" "$work/root"
if [ -n "${PALLET_PACKS:-}" ]; then
  mkdir -p "$work/meta"
  mount -t erofs -o ro,loop "$img" "$work/meta"
  lower=$work/meta i=0
  IFS=: read -ra packs <<<"$PALLET_PACKS"
  for p in "${packs[@]}"; do
    mkdir -p "$work/pack$i"
    mount -t erofs -o ro,loop "$p" "$work/pack$i"
    lower="$lower::$work/pack$i" i=$((i + 1))
  done
  mount -t overlay overlay -o "ro,lowerdir=$lower,metacopy=on,redirect_dir=on" "$work/lower"
else
  mount -t erofs -o ro,loop "$img" "$work/lower"
fi
mount -t tmpfs tmpfs "$work/t"
mkdir "$work/t/u" "$work/t/w"
mount -t overlay overlay -o "lowerdir=$work/lower,upperdir=$work/t/u,workdir=$work/t/w" "$work/root"
r=$work/root
mkdir -p "$r/home/container" "$r/proc" "$r/dev" "$r/tmp" "$r/run"
mount --bind "$home" "$r/home/container"
mount -t proc proc "$r/proc"
mount --rbind /dev "$r/dev"
mount -t tmpfs -o mode=1777 tmpfs "$r/tmp"
install -m 0755 "$work/inner.sh" "$r/run/pallet-compat.sh"
timeout --kill-after=10 "$limit" chroot --userspec=1000:1000 --groups=1000 "$r" \
  /usr/bin/env -i PATH="$rtpath" HOME=/home/container USER=container "$@" /bin/bash /run/pallet-compat.sh
"#;

/// The dispatcher's `prepare_windows_runtime` / `prepare_proton_runtime`,
/// minus the checks that only matter for an untrusted environment.
const INNER: &str = r#"set -euo pipefail
cd /home/container
for v in WINELOADER WINESERVER WINEDLLPATH WINEDLLDIR WINEPATH PROTONPATH PROTON_USE_WINED3D \
    STEAM_COMPAT_DATA_PATH STEAM_COMPAT_CLIENT_INSTALL_PATH STEAM_COMPAT_TOOL_PATHS LD_PRELOAD DISPLAY XAUTHORITY; do
  unset "$v"
done
mkdir -p .steamcmd/xdg-runtime
chmod 0700 .steamcmd/xdg-runtime
export XDG_RUNTIME_DIR=/home/container/.steamcmd/xdg-runtime WINEDEBUG=-all
t0=$(date +%s.%N)
case "$PALLET_COMPAT_KIND" in
  wine)
    export WINEPREFIX=/home/container/.windows-prefix WINEARCH=win64 WINEDLLOVERRIDES='mscoree=d;mshtml=d'
    mkdir -p "$WINEPREFIX"
    release=$(wine --version 2>/dev/null | head -n 1)
    wine wineboot --init >/dev/null 2>&1
    t1=$(date +%s.%N)
    wineserver -w
    test -s "$WINEPREFIX/system.reg"
    printf '%s\n' "$release" > "$WINEPREFIX/.steamcmd-windows-runtime"
    chmod 0600 "$WINEPREFIX/.steamcmd-windows-runtime"
    ;;
  proton)
    app=$PALLET_COMPAT_APP
    mkdir -p .steam/steam ".proton-prefix/$app"
    export STEAM_COMPAT_CLIENT_INSTALL_PATH=/home/container/.steam/steam
    export STEAM_COMPAT_DATA_PATH="/home/container/.proton-prefix/$app" SteamAppId="$app" SteamGameId="$app"
    pdir=$(dirname "$(command -v proton)")
    release=$(head -n 1 "$pdir/version")
    # Proton copies default_pfx into compatdata/pfx before running anything.
    proton run wineboot >/dev/null 2>&1 || true
    t1=$(date +%s.%N)
    WINEPREFIX="$STEAM_COMPAT_DATA_PATH/pfx" "$pdir/files/bin/wineserver" -w || true
    test -s "$STEAM_COMPAT_DATA_PATH/pfx/system.reg"
    printf '%s\n' "$release" > "$STEAM_COMPAT_DATA_PATH/.steamcmd-proton-runtime"
    chmod 0600 "$STEAM_COMPAT_DATA_PATH/.steamcmd-proton-runtime"
    ;;
  *) echo "unknown compat kind $PALLET_COMPAT_KIND" >&2; exit 2 ;;
esac
t2=$(date +%s.%N)
printf 'PALLET_COMPAT\t%s\t%s\t%s\t%s\n' "$release" "$t0" "$t1" "$t2"
"#;

/// Ref version of a compat layer: the runtime artifact, plus the Steam app id
/// for Proton (its prefix lives under `.proton-prefix/<appid>`).
pub fn compat_version(runtime_artifact: &str, app_id: Option<u32>) -> String {
    match app_id {
        Some(app) => format!("{runtime_artifact}:{app}"),
        None => runtime_artifact.to_string(),
    }
}

impl Builder {
    pub async fn build_compat(&self, id: &RuntimeId, app_id: Option<u32>, force: bool) -> Result<Manifest> {
        let def = id.def().with_context(|| format!("unknown runtime {id}"))?;
        let kind = match def.family {
            Family::Wine => "wine",
            Family::Proton => "proton",
            _ => bail!("runtime {id} is not a Wine or Proton runtime"),
        };
        if kind == "proton" && app_id.is_none() {
            bail!("a Proton prefix lives under .proton-prefix/<appid>; pass --app-id");
        }
        if !is_root() {
            bail!("building a compat layer mounts the runtime image; run as root");
        }
        let store = &self.store;
        let runtime_artifact = store
            .refs(&Kind::Runtime, def.id, None)?
            .latest
            .with_context(|| format!("runtime {id} has no sealed build; run pallet-store build-runtime {id}"))?;
        let rmanifest = store.manifest(&runtime_artifact)?.context("runtime manifest missing")?;
        let version = compat_version(&runtime_artifact, app_id);
        if !force {
            if let Some(existing) = store.refs(&Kind::Compat, def.id, None)?.builds.get(&version) {
                if let Some(m) = store.manifest(existing)?.filter(|_| store.present(existing)) {
                    tracing::info!(runtime = def.id, artifact = %existing, "compat layer already built");
                    return Ok(m);
                }
            }
        }

        let mut rtpath = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string();
        // Same environment pallet-node gives the dispatcher: the image's Env without PATH/HOME/USER.
        let mut env = vec![format!("PALLET_COMPAT_KIND={kind}"), format!("PALLET_COMPAT_APP={}", app_id.unwrap_or(0))];
        for kv in rmanifest.oci_config.as_ref().and_then(|c| c["Env"].as_array().cloned()).unwrap_or_default() {
            if let Some((k, v)) = kv.as_str().and_then(|s| s.split_once('=')) {
                match k {
                    "PATH" => rtpath = v.to_string(),
                    "HOME" | "USER" | "HOSTNAME" => {}
                    _ => env.push(format!("{k}={v}")),
                }
            }
        }

        let dir = store.compat_staging(&match app_id {
            Some(app) => format!("{}-{app}", def.id),
            None => def.id.to_string(),
        });
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        let (home, work) = (dir.join("home"), dir.join("work"));
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&work)?;
        std::os::unix::fs::chown(&home, Some(1000), Some(1000))?;
        std::fs::write(work.join("inner.sh"), INNER)?;

        tracing::info!(runtime = def.id, %runtime_artifact, kind, "building prefix");
        // The runtime as the guest sees it: its image, or its composefs form.
        let (image, packs) = match &rmanifest.cfs {
            Some(c) => (
                store.meta_path(&c.meta),
                c.packs.iter().map(|p| store.pack_path(p).to_string_lossy().into_owned()).collect::<Vec<_>>().join(":"),
            ),
            None => (store.image_path(&runtime_artifact), String::new()),
        };
        let out = tokio::task::spawn_blocking({
            let (home, work) = (home.clone(), work.clone());
            move || {
                Command::new("unshare")
                    .args(["--mount", "--pid", "--fork", "--propagation", "private", "/bin/bash", "-euc", OUTER, "pallet-compat"])
                    .arg(&image)
                    .arg(&work)
                    .arg(&home)
                    .arg("900")
                    .env("PALLET_PACKS", &packs)
                    .arg(&rtpath)
                    .args(&env)
                    .output()
            }
        })
        .await?
        .context("running unshare (util-linux)")?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() {
            bail!("prefix build failed ({}): {}{}", out.status, stdout.trim(), String::from_utf8_lossy(&out.stderr).trim());
        }
        let line = stdout.lines().find_map(|l| l.strip_prefix("PALLET_COMPAT\t")).context("prefix build printed no result")?;
        let f: Vec<&str> = line.split('\t').collect();
        let ts = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        let (release, init_s, drain_s) = (f[0].to_string(), ts(2) - ts(1), ts(3) - ts(2));
        tracing::info!(%release, init_s, drain_s, "prefix ready, sealing");

        // Only the prefix belongs in the layer; the dispatcher creates
        // .steamcmd (xdg-runtime, its own copy) on every start anyway.
        let sealed = {
            let (store, home) = (store.clone(), home.clone());
            tokio::task::spawn_blocking(move || seal_with(&store, &home, Owner::Force(1000, 1000), &[".steamcmd"], &["-Ededupe"])).await??
        };
        remove_staging(&dir, &work)?;

        let manifest = Manifest {
            schema: 1,
            id: sealed.image.sha256.clone(),
            kind: Kind::Compat,
            key: def.id.to_string(),
            branch: None,
            version,
            source: serde_json::json!({
                "kind": kind,
                "runtime_artifact": runtime_artifact,
                "app_id": app_id,
                "release": release,
                "init_seconds": (init_s * 100.0).round() / 100.0,
                "drain_seconds": (drain_s * 100.0).round() / 100.0,
            }),
            runtime: Some(id.clone()),
            executable: None,
            writable: vec![],
            oci_config: None,
            legal_accepted: None,
            files: sealed.files,
            bytes: sealed.bytes,
            image: sealed.image,
            cfs: sealed.cfs,
            created_at: chrono::Utc::now(),
            store_version: env!("CARGO_PKG_VERSION").into(),
        };
        store.commit(&manifest)?;
        Ok(manifest)
    }
}

/// The mounts lived in the build's private namespace, which is gone once
/// unshare returned; refuse to recurse if anything is still mounted below.
fn remove_staging(dir: &Path, work: &Path) -> Result<()> {
    let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
    if mounts.lines().any(|l| l.split(' ').nth(4).is_some_and(|m| Path::new(m).starts_with(work))) {
        bail!("{} is still mounted; not removing staging", work.display());
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

fn is_root() -> bool {
    std::fs::metadata("/proc/self").map(|m| m.uid() == 0).unwrap_or(false)
}
