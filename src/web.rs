//! HTTP, with sizes and times bounded.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::time::Duration;

const PAGE_LIMIT: u64 = 24 << 20;

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(60)).user_agent("pallet-catalog").build()
}

fn get(url: &str) -> Result<ureq::Response> {
    let mut last = String::new();
    for wait in [0u64, 2, 6] {
        std::thread::sleep(Duration::from_secs(wait));
        let mut r = agent().get(url);
        if url.starts_with("https://api.github.com/") {
            if let Ok(t) = std::env::var("GITHUB_TOKEN") {
                r = r.set("Authorization", &format!("Bearer {t}"));
            }
        }
        match r.call() {
            Ok(r) => return Ok(r),
            Err(ureq::Error::Status(code, _)) if !(code == 429 || code >= 500) => bail!("{url} answered {code}"),
            Err(e) => last = e.to_string(),
        }
    }
    bail!("{url}: {last}")
}

pub fn text(url: &str) -> Result<String> {
    let mut b = Vec::new();
    get(url)?.into_reader().take(PAGE_LIMIT).read_to_end(&mut b).with_context(|| url.to_string())?;
    Ok(String::from_utf8_lossy(&b).into_owned())
}

pub fn json(url: &str) -> Result<Value> {
    serde_json::from_str(&text(url)?).with_context(|| format!("{url} did not answer with JSON"))
}

/// Download to nowhere, for the checksum. Returns the first bytes too.
pub fn sha256(url: &str) -> Result<(String, Vec<u8>)> {
    let mut r = get(url)?.into_reader();
    let (mut h, mut head, mut buf) = (Sha256::new(), Vec::new(), vec![0u8; 1 << 16]);
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        if head.len() < 512 {
            head.extend_from_slice(&buf[..n.min(512)]);
        }
    }
    Ok((h.finalize().iter().map(|b| format!("{b:02x}")).collect(), head))
}

/// Where a link ends up after its redirects.
pub fn leads_to(url: &str) -> Result<String> {
    Ok(agent().head(url).call().map_err(|e| anyhow::anyhow!("{url}: {e}"))?.get_url().to_string())
}

pub fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}
