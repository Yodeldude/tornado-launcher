//! Updating the launcher itself from its GitHub releases.

use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{net, Progress};

/// A release newer than the running launcher.
#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub size: u64,
    /// SHA-256 of the file, when GitHub reports one.
    pub sha256: Option<String>,
    pub notes: String,
}

/// Name of the release file for this system, or None when there is none.
fn asset_name() -> Option<&'static str> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some("tornado-launcher.exe")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("tornado-launcher-linux-x86_64")
    } else {
        None
    }
}

fn parse_version(v: &str) -> Vec<u64> {
    v.trim().trim_start_matches('v').split('.').map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)).collect()
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (mut a, mut b) = (parse_version(candidate), parse_version(current));
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    a > b
}

/// Asks GitHub for the latest release of `repo` ("owner/name"). Returns it
/// when it is newer than `current` and has a file for this system.
pub fn check(repo: &str, current: &str) -> Result<Option<Release>> {
    let Some(asset) = asset_name() else { return Ok(None) };
    let resp = net::client()
        .get(format!("https://api.github.com/repos/{repo}/releases/latest"))
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()?;
    let body: Value = net::ok(resp)?.json()?;
    let version = body["tag_name"].as_str().unwrap_or_default().trim_start_matches('v').to_string();
    if version.is_empty() || !is_newer(&version, current) {
        return Ok(None);
    }
    let Some(file) = body["assets"].as_array().and_then(|a| a.iter().find(|x| x["name"].as_str() == Some(asset))) else { return Ok(None) };
    let url = file["browser_download_url"].as_str().unwrap_or_default().to_string();
    if !url.starts_with(&format!("https://github.com/{repo}/releases/download/")) {
        bail!("the release has an unexpected download address");
    }
    Ok(Some(Release {
        version,
        url,
        size: file["size"].as_u64().unwrap_or(0),
        sha256: file["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(|s| s.to_lowercase()),
        notes: body["body"].as_str().unwrap_or_default().to_string(),
    }))
}

/// Removes what an earlier update left behind. Call once at start.
pub fn clean_up(exe: &Path) {
    let _ = fs::remove_file(with_suffix(exe, ".old"));
    let _ = fs::remove_file(with_suffix(exe, ".new"));
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Downloads the release and puts it in place of the program at `exe`.
/// The running program keeps working; the new one starts on next launch.
pub fn install(release: &Release, exe: &Path, p: &Progress) -> Result<()> {
    p.stage(format!("Downloading version {}", release.version));
    p.set_total(release.size);
    let new = with_suffix(exe, ".new");
    let result = (|| -> Result<()> {
        let mut resp = net::ok(net::client().get(&release.url).send()?)?;
        let mut out = fs::File::create(&new).with_context(|| format!("cannot write next to {} (is the folder read-only?)", exe.display()))?;
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 128 * 1024];
        let mut written = 0u64;
        loop {
            p.check()?;
            let n = resp.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            written += n as u64;
            p.add(n as u64);
        }
        out.flush()?;
        drop(out);
        if release.size > 0 && written != release.size {
            bail!("the download was cut short");
        }
        if let Some(want) = &release.sha256 {
            if hex::encode(hash.finalize()) != *want {
                bail!("the download does not match its checksum");
            }
        }
        if written < 1_000_000 {
            bail!("the download is too small to be the launcher");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&new, fs::Permissions::from_mode(0o755))?;
        }
        // A running program cannot be overwritten on Windows, but it can be
        // renamed, so the old one is moved aside first.
        let old = with_suffix(exe, ".old");
        let _ = fs::remove_file(&old);
        fs::rename(exe, &old).with_context(|| format!("cannot replace {}", exe.display()))?;
        if let Err(e) = fs::rename(&new, exe) {
            let _ = fs::rename(&old, exe);
            return Err(anyhow!(e).context("cannot put the new version in place"));
        }
        // On Unix the old file can go now; on Windows it is removed at the
        // next start.
        let _ = fs::remove_file(&old);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&new);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_order() {
        assert!(is_newer("0.2.1", "0.2.0"));
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.2", "0.2.0"));
        assert!(!is_newer("0.1.9", "0.2.0"));
        assert!(!is_newer("", "0.2.0"));
    }
}
