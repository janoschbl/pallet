//! SteamCMD source.
//!
//! Each `<key>/<branch>` keeps its own install dir under staging, so a new
//! build only downloads the changed depot chunks. Authenticated apps are
//! refused: credentials and Steam Guard stay out of Pallet Store.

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
        bail!("app {app_id} needs an authenticated Steam account; Pallet Store only builds anonymous apps");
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
    let at = acf.find("\"buildid\"")?;
    acf[at + "\"buildid\"".len()..].split('"').nth(1).map(str::to_string)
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
}
