//! SteamCMD source.
//!
//! Each `<key>/<branch>` keeps its own install dir under staging, so a new
//! build only downloads the changed depot chunks. Apps that need an account come
//! from the operator's own Steam library (`PALLET_STEAM_LIBRARY`), installed there by
//! their signed-in Steam client: credentials and Steam Guard stay out of Pallet Store.

use anyhow::{bail, Context, Result};
use std::path::Path;
use tokio::process::Command;

fn steamcmd() -> String {
    std::env::var("PALLET_STEAMCMD").unwrap_or_else(|_| "steamcmd".into())
}

/// Current upstream build id of `app_id` on `branch`.
pub async fn latest_build(app_id: u32, branch: &str) -> Result<String> {
    let out = Command::new(steamcmd())
        .args(["+login", "anonymous", "+app_info_update", "1", "+app_info_print"])
        .arg(app_id.to_string())
        .arg("+quit")
        .output()
        .await
        .context("running steamcmd")?;
    let text = String::from_utf8_lossy(&out.stdout);
    buildid_from_app_info(&text, branch)
        .with_context(|| format!("no buildid for app {app_id} branch {branch} in steamcmd output"))
}

/// Pull `"branches" { "<branch>" { "buildid" "123" } }` out of VDF text.
fn buildid_from_app_info(vdf: &str, branch: &str) -> Option<String> {
    let start = vdf.find("\"branches\"")?;
    let rest = &vdf[start..];
    let at = rest.find(&format!("\"{branch}\""))?;
    let rest = &rest[at..];
    let b = rest.find("\"buildid\"")?;
    let value = rest[b + "\"buildid\"".len()..].split('"').nth(1)?;
    value.chars().all(|c| c.is_ascii_digit()).then(|| value.to_string())
}

/// Install or update into `dir`; returns the installed build id.
pub async fn install(dir: &Path, app_id: u32, branch: &str, platform: Option<&str>, anonymous: bool) -> Result<String> {
    if !anonymous {
        let Ok(library) = std::env::var("PALLET_STEAM_LIBRARY") else {
            bail!("app {app_id} needs a Steam account that may use it. Install it with your own Steam client and set PALLET_STEAM_LIBRARY to that library folder");
        };
        return from_library(Path::new(&library), dir, app_id, branch).await;
    }
    std::fs::create_dir_all(dir)?;
    let mut cmd = Command::new(steamcmd());
    if let Some(p) = platform {
        cmd.arg("+@sSteamCmdForcePlatformType").arg(p);
    }
    cmd.arg("+force_install_dir").arg(dir);
    // +app_info_update 1 primes the app-info cache: a tool app such as SCP: Secret Laboratory
    // (996560) otherwise fails with "Missing configuration" or installs nothing.
    cmd.args(["+login", "anonymous", "+app_info_update", "1", "+app_update"]).arg(app_id.to_string());
    if branch != "public" {
        cmd.arg("-beta").arg(branch);
    }
    cmd.args(["validate", "+quit"]);
    let out = cmd.output().await.context("running steamcmd")?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !stdout.contains(&format!("Success! App '{app_id}'")) {
        let tail: Vec<_> = stdout.lines().rev().take(15).collect();
        bail!("steamcmd did not report success:\n{}", tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
    }
    let acf = std::fs::read_to_string(dir.join(format!("steamapps/appmanifest_{app_id}.acf")))
        .context("reading appmanifest")?;
    acf_buildid(&acf).context("no buildid in appmanifest")
}

/// Copy an app the operator's Steam client installed; returns its build id.
async fn from_library(library: &Path, dir: &Path, app_id: u32, branch: &str) -> Result<String> {
    let apps = library.join("steamapps");
    let acf = std::fs::read_to_string(apps.join(format!("appmanifest_{app_id}.acf")))
        .with_context(|| format!("app {app_id} is not installed in the Steam library {}", library.display()))?;
    let (build, folder) = installed(&acf, app_id, branch)?;
    // A fresh folder, so that nothing of an earlier build stays behind.
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    std::fs::create_dir_all(dir)?;
    let done = Command::new("cp").arg("-a").arg("--reflink=auto").arg(apps.join("common").join(&folder).join(".")).arg(dir).status().await.context("running cp")?;
    if !done.success() {
        bail!("copying app {app_id} from the Steam library failed");
    }
    // Steam may have started an update during the copy.
    let after = std::fs::read_to_string(apps.join(format!("appmanifest_{app_id}.acf")))?;
    if installed(&after, app_id, branch)? != (build.clone(), folder) {
        bail!("Steam updated app {app_id} during the copy, try again");
    }
    Ok(build)
}

/// Build id and folder of an app that is completely installed on the wanted branch.
fn installed(acf: &str, app_id: u32, branch: &str) -> Result<(String, String)> {
    // 4 is \"fully installed\"; any other bit means an update waits or runs.
    if acf_value(acf, "StateFlags").as_deref() != Some("4") {
        bail!("Steam has not finished installing or updating app {app_id}");
    }
    let has = acf_value(acf, "BetaKey").filter(|b| !b.is_empty()).unwrap_or_else(|| "public".into());
    if has != branch {
        bail!("Steam has branch {has} of app {app_id} installed, not {branch}");
    }
    let folder = acf_value(acf, "installdir").context("no installdir in appmanifest")?;
    if folder.is_empty() || folder.contains('/') || folder == ".." || folder == "." {
        bail!("bad installdir {folder:?} in appmanifest");
    }
    Ok((acf_value(acf, "buildid").context("no buildid in appmanifest")?, folder))
}

/// Copy SteamCMD's own client libraries to `.steam/sdk32` and `.steam/sdk64`,
/// as steamcmd-installer.sh does; many servers dlopen them from `$HOME/.steam`.
pub fn add_steamclient(dir: &Path) -> Result<()> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    for (arch, sdk) in [("linux32", "sdk32"), ("linux64", "sdk64")] {
        let candidates = [
            std::env::var("PALLET_STEAMCMD_DIR").map(|d| format!("{d}/{arch}/steamclient.so")).unwrap_or_default(),
            format!("{home}/.local/share/Steam/{arch}/steamclient.so"),
            format!("{home}/.local/share/Steam/steamcmd/{arch}/steamclient.so"),
            format!("{home}/.steam/steamcmd/{arch}/steamclient.so"),
        ];
        let src = candidates
            .iter()
            .find(|c| !c.is_empty() && Path::new(c.as_str()).is_file())
            .with_context(|| format!("Steam {arch} client library not found"))?;
        let to = dir.join(".steam").join(sdk);
        std::fs::create_dir_all(&to)?;
        std::fs::copy(src, to.join("steamclient.so"))?;
    }
    Ok(())
}

fn acf_buildid(acf: &str) -> Option<String> {
    acf_value(acf, "buildid")
}

fn acf_value(acf: &str, key: &str) -> Option<String> {
    let key = format!("\"{key}\"");
    let at = acf.find(&key)?;
    acf[at + key.len()..].split('"').nth(1).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_branch_buildid() {
        let vdf = r#""2394010" { "depots" { "branches" { "public" { "buildid" "25247047" "timeupdated" "1" } "beta" { "buildid" "9" } } } }"#;
        assert_eq!(buildid_from_app_info(vdf, "public").as_deref(), Some("25247047"));
        assert_eq!(buildid_from_app_info(vdf, "beta").as_deref(), Some("9"));
        assert_eq!(acf_buildid(r#""AppState" { "buildid" "42" }"#).as_deref(), Some("42"));
    }

    #[test]
    fn takes_only_complete_installs_of_the_right_branch() {
        let acf = |state: &str, dir: &str, beta: &str| format!("\"AppState\"\n{{\n\t\"appid\"\t\t\"7\"\n\t\"StateFlags\"\t\t\"{state}\"\n\t\"installdir\"\t\t\"{dir}\"\n\t\"buildid\"\t\t\"42\"\n\t\"UserConfig\"\n\t{{\n{beta}\t}}\n}}");
        let beta = "\t\t\"BetaKey\"\t\t\"test\"\n";
        assert_eq!(installed(&acf("4", "A Game", ""), 7, "public").unwrap(), ("42".into(), "A Game".into()));
        assert!(installed(&acf("4", "A Game", beta), 7, "test").is_ok());
        assert!(installed(&acf("4", "A Game", beta), 7, "public").is_err());
        for state in ["6", "1026", "0", ""] {
            assert!(installed(&acf(state, "A Game", ""), 7, "public").is_err(), "{state}");
        }
        for dir in ["", ".", "..", "../x", "/etc"] {
            assert!(installed(&acf("4", dir, ""), 7, "public").is_err(), "{dir}");
        }
    }

    #[tokio::test]
    async fn copies_an_app_from_the_library() {
        let root = std::env::temp_dir().join(format!("pallet-library-{}", std::process::id()));
        let game = root.join("steamapps/common/A Game");
        std::fs::create_dir_all(game.join("sub/.hidden")).unwrap();
        std::fs::write(game.join("sub/.hidden/x"), "1").unwrap();
        std::fs::write(root.join("steamapps/appmanifest_7.acf"), "\"StateFlags\" \"4\" \"installdir\" \"A Game\" \"buildid\" \"42\"").unwrap();
        let to = root.join("staging");
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("old"), "").unwrap();
        assert_eq!(from_library(&root, &to, 7, "public").await.unwrap(), "42");
        assert!(to.join("sub/.hidden/x").is_file() && !to.join("old").exists());
        assert!(from_library(&root, &to, 8, "public").await.is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
