//! Mod loaders: listing versions and installing Fabric, Quilt, Forge and
//! NeoForge into the shared Minecraft folder.

use std::{fs, path::Path, process::Command};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use tl_common::Loader;

use crate::{
    mojang,
    net::{self, Download},
    Paths, Progress,
};

const FABRIC_META: &str = "https://meta.fabricmc.net/v2";
const QUILT_META: &str = "https://meta.quiltmc.org/v3";
const FORGE_LIST: &str = "https://files.minecraftforge.net/net/minecraftforge/forge/maven-metadata.json";
const FORGE_MAVEN: &str = "https://maven.minecraftforge.net/net/minecraftforge/forge";
const NEOFORGE_LIST: &str = "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge";
const NEOFORGE_MAVEN: &str = "https://maven.neoforged.net/releases/net/neoforged/neoforge";

/// NeoForge versions start with the Minecraft version without its leading
/// `1.`: Minecraft 1.21.1 is NeoForge 21.1.x, and 1.21 is 21.0.x.
/// Year-style Minecraft versions (26.1) map to NeoForge 26.1.x.
fn neoforge_prefix(mc: &str) -> String {
    let parts: Vec<&str> = mc.split('.').collect();
    let rest: Vec<&str> = if parts.first() == Some(&"1") { parts[1..].to_vec() } else { parts };
    match rest.len() {
        0 => String::new(),
        1 => format!("{}.0.", rest[0]),
        _ => format!("{}.{}.", rest[0], rest[1]),
    }
}

/// Loader versions available for a Minecraft version, newest first.
pub fn loader_versions(loader: Loader, mc: &str) -> Result<Vec<String>> {
    match loader {
        Loader::Vanilla => Ok(vec![]),
        Loader::Fabric | Loader::Quilt => {
            let base = if loader == Loader::Fabric { FABRIC_META } else { QUILT_META };
            let list: Value = match net::get_json(&format!("{base}/versions/loader/{mc}")) {
                Ok(v) => v,
                Err(_) => return Ok(vec![]),
            };
            let mut versions: Vec<String> = list
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|e| e["loader"]["version"].as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            // Stable builds first, betas after.
            versions.sort_by_key(|v| v.contains('-'));
            Ok(versions)
        }
        Loader::Forge => {
            let all: Value = net::get_json(FORGE_LIST).context("could not load the Forge version list")?;
            let mut list: Vec<String> = all
                .get(mc)
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            list.reverse();
            Ok(list)
        }
        Loader::NeoForge => {
            let all: Value = net::get_json(NEOFORGE_LIST).context("could not load the NeoForge version list")?;
            let prefix = neoforge_prefix(mc);
            let mut list: Vec<String> = all["versions"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str())
                        .filter(|v| !prefix.is_empty() && v.starts_with(&prefix))
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            list.reverse();
            // Stable builds first, betas after.
            list.sort_by_key(|v| v.contains("beta") || v.contains("alpha"));
            Ok(list)
        }
    }
}

/// Other launchers store a Forge version as `47.2.0`; Forge's own name for
/// it is `1.20.1-47.2.0`, and some old ones carry a third part. Returns the
/// name Forge uses.
pub fn resolve_forge(mc: &str, version: &str) -> String {
    let list = loader_versions(Loader::Forge, mc).unwrap_or_default();
    for candidate in [version.to_string(), format!("{mc}-{version}")] {
        if let Some(hit) = list.iter().find(|x| **x == candidate || x.starts_with(&format!("{candidate}-"))) {
            return hit.clone();
        }
    }
    if version.starts_with(mc) { version.to_string() } else { format!("{mc}-{version}") }
}

/// Installs a loader and returns the version id to launch.
pub fn install_loader(paths: &Paths, loader: Loader, mc: &str, loader_version: &str, p: &Progress) -> Result<String> {
    match loader {
        Loader::Vanilla => Ok(mc.to_string()),
        Loader::Fabric | Loader::Quilt => {
            let base = if loader == Loader::Fabric { FABRIC_META } else { QUILT_META };
            p.stage(format!("Installing {} {loader_version}", loader.label()));
            let profile: Value =
                net::get_json(&format!("{base}/versions/loader/{mc}/{loader_version}/profile/json"))
                    .with_context(|| format!("{} {loader_version} is not available for Minecraft {mc}", loader.label()))?;
            let id = profile["id"].as_str().ok_or_else(|| anyhow!("loader profile has no id"))?.to_string();
            if !tl_common::valid_filename(&id) {
                bail!("loader profile has an unsafe id");
            }
            let path = mojang::version_json_path(paths, &id);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, serde_json::to_vec_pretty(&profile)?)?;
            Ok(id)
        }
        Loader::Forge | Loader::NeoForge => install_forge_like(paths, loader, mc, loader_version, p),
    }
}

fn install_forge_like(paths: &Paths, loader: Loader, mc: &str, loader_version: &str, p: &Progress) -> Result<String> {
    if !tl_common::valid_filename(loader_version) {
        bail!("bad loader version");
    }
    let (url, file) = if loader == Loader::Forge {
        (
            format!("{FORGE_MAVEN}/{loader_version}/forge-{loader_version}-installer.jar"),
            format!("forge-{loader_version}-installer.jar"),
        )
    } else {
        (
            format!("{NEOFORGE_MAVEN}/{loader_version}/neoforge-{loader_version}-installer.jar"),
            format!("neoforge-{loader_version}-installer.jar"),
        )
    };
    p.stage(format!("Downloading {} {loader_version}", loader.label()));
    let installer = paths.cache().join(&file);
    net::download(&Download { url, path: installer.clone(), sha1: None, size: None }, p)
        .with_context(|| format!("{} {loader_version} has no installer", loader.label()))?;

    let profile_raw = mojang::read_zip_entry(&installer, "install_profile.json")?
        .ok_or_else(|| anyhow!("the installer has no install profile"))?;
    let profile: Value = serde_json::from_slice(&profile_raw)?;

    // Old installers (before Minecraft 1.13) carry the finished version file
    // and need no Java to install.
    if let Some(install) = profile.get("install") {
        return install_legacy_forge(paths, &installer, &profile, install);
    }

    let id = profile["version"].as_str().ok_or_else(|| anyhow!("the installer names no version"))?.to_string();
    let json_path = mojang::version_json_path(paths, &id);
    let done_marker = paths.versions().join(&id).join(".installed");
    if json_path.exists() && done_marker.exists() {
        return Ok(id);
    }

    // The installer patches the vanilla client, so that has to exist first.
    let vanilla = mojang::install(paths, mc, p)?;
    let java = mojang::ensure_java(paths, &mojang::java_component(&vanilla), p)?;
    let mc_root = paths.mc();
    let profiles = mc_root.join("launcher_profiles.json");
    if !profiles.exists() {
        fs::write(&profiles, r#"{"profiles":{},"version":3}"#)?;
    }
    p.stage(format!("Installing {} {loader_version} (this can take a few minutes)", loader.label()));
    let mut cmd = Command::new(java_for_tools(&java));
    cmd.arg("-jar").arg(&installer).arg("--installClient").arg(&mc_root).current_dir(paths.cache());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().context("could not run the loader installer")?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if !out.status.success() || !json_path.exists() {
        let tail: Vec<&str> = text.lines().rev().take(12).collect();
        for line in tail.iter().rev() {
            p.log(line.to_string());
        }
        bail!("the {} installer failed; see the log for its last lines", loader.label());
    }
    fs::write(done_marker, loader_version)?;
    Ok(id)
}

/// On Windows the runtime path points at `javaw.exe`, which hides output.
/// Command-line tools need `java.exe`.
fn java_for_tools(java: &Path) -> std::path::PathBuf {
    if java.file_name().and_then(|n| n.to_str()) == Some("javaw.exe") {
        let plain = java.with_file_name("java.exe");
        if plain.exists() {
            return plain;
        }
    }
    java.to_path_buf()
}

fn install_legacy_forge(paths: &Paths, installer: &Path, profile: &Value, install: &Value) -> Result<String> {
    let id = install["target"].as_str().ok_or_else(|| anyhow!("old Forge installer names no version"))?.to_string();
    if !tl_common::valid_filename(&id) {
        bail!("old Forge installer has an unsafe version name");
    }
    let info = profile.get("versionInfo").ok_or_else(|| anyhow!("old Forge installer has no version info"))?;
    let coords = install["path"].as_str().ok_or_else(|| anyhow!("old Forge installer names no library"))?;
    let file_in_jar = install["filePath"].as_str().ok_or_else(|| anyhow!("old Forge installer names no file"))?;
    let rel = mojang::maven_path(coords).ok_or_else(|| anyhow!("bad Forge library name"))?;
    if !tl_common::valid_rel_path(&rel) {
        bail!("old Forge installer has an unsafe library path");
    }
    let data = mojang::read_zip_entry(installer, file_in_jar)?
        .ok_or_else(|| anyhow!("old Forge installer is missing {file_in_jar}"))?;
    let lib = paths.libraries().join(rel);
    fs::create_dir_all(lib.parent().unwrap())?;
    fs::write(&lib, data)?;

    // The Forge jar was just unpacked locally, so it must not be downloaded.
    let mut info = info.clone();
    if let Some(libs) = info.get_mut("libraries").and_then(|l| l.as_array_mut()) {
        for l in libs.iter_mut() {
            if l.get("name").and_then(|n| n.as_str()) == Some(coords) {
                l.as_object_mut().unwrap().insert("url".into(), Value::String(String::new()));
            }
        }
    }
    let path = mojang::version_json_path(paths, &id);
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&path, serde_json::to_vec_pretty(&info)?)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neoforge_mapping() {
        assert_eq!(neoforge_prefix("1.21.1"), "21.1.");
        assert_eq!(neoforge_prefix("1.21"), "21.0.");
        assert_eq!(neoforge_prefix("1.20.4"), "20.4.");
        assert_eq!(neoforge_prefix("26.1"), "26.1.");
        assert_eq!(neoforge_prefix("26.1.2"), "26.1.");
    }
}
