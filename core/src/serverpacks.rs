//! Server packs: what a Minecraft server loads besides the game. A pack
//! for a plugin server (Paper, Purpur, Spigot…) holds plugins; a pack for
//! a mod-loader server (Fabric, Quilt, Forge, NeoForge) holds server-side
//! mods.
//!
//! A pack keeps its files in a folder of the launcher, or works directly
//! in an existing server folder the user points it at.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tl_common::{slugify, valid_filename, Loader};

use crate::{now, Paths};

/// Server types. The first five load plugins, the rest load mods.
pub const PLATFORMS: [&str; 9] = ["Paper", "Purpur", "Folia", "Spigot", "Bukkit", "Fabric", "Quilt", "Forge", "NeoForge"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerPack {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    /// One of `PLATFORMS`.
    pub platform: String,
    /// An existing server folder to work in; empty means the pack's own
    /// folder inside the launcher's data.
    #[serde(default)]
    pub folder: String,
    #[serde(default)]
    pub created: u64,
}

fn root(paths: &Paths) -> PathBuf {
    paths.root.join("server-packs")
}

impl ServerPack {
    fn record_dir(&self, paths: &Paths) -> PathBuf {
        root(paths).join(&self.id)
    }

    /// The server folder: the one that holds `plugins`.
    pub fn dir(&self, paths: &Paths) -> PathBuf {
        if self.folder.trim().is_empty() {
            self.record_dir(paths).join("server")
        } else {
            PathBuf::from(self.folder.trim())
        }
    }

    /// The mod loader of a mod server; None for a plugin server.
    pub fn loader(&self) -> Option<Loader> {
        match self.platform.as_str() {
            "Fabric" => Some(Loader::Fabric),
            "Quilt" => Some(Loader::Quilt),
            "Forge" => Some(Loader::Forge),
            "NeoForge" => Some(Loader::NeoForge),
            _ => None,
        }
    }

    /// True when the pack holds mods, false when it holds plugins.
    pub fn has_mods(&self) -> bool {
        self.loader().is_some()
    }

    /// Where the pack's jars go: `mods` or `plugins` in the server folder.
    pub fn content_dir(&self, paths: &Paths) -> PathBuf {
        self.dir(paths).join(if self.has_mods() { "mods" } else { "plugins" })
    }

    pub fn is_external(&self) -> bool {
        !self.folder.trim().is_empty()
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        let dir = self.record_dir(paths);
        fs::create_dir_all(&dir)?;
        let tmp = dir.join("pack.json.new");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(tmp, dir.join("pack.json"))?;
        Ok(())
    }

    pub fn describe(&self) -> String {
        format!("Minecraft {} · {}", self.mc_version, self.platform)
    }
}

pub fn list(paths: &Paths) -> Vec<ServerPack> {
    let mut out: Vec<ServerPack> = vec![];
    if let Ok(rd) = fs::read_dir(root(paths)) {
        for e in rd.flatten() {
            if let Ok(raw) = fs::read(e.path().join("pack.json")) {
                if let Ok(p) = serde_json::from_slice::<ServerPack>(&raw) {
                    // The folder name is the id, whatever the file says.
                    out.push(ServerPack { id: e.file_name().to_string_lossy().to_string(), ..p });
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// Creates a server pack. `folder` is an existing server folder to use, or
/// empty to keep the plugins inside the launcher's data.
pub fn create(paths: &Paths, name: &str, mc_version: &str, platform: &str, folder: &str) -> Result<ServerPack> {
    let name = name.trim();
    if name.is_empty() {
        bail!("give the server pack a name");
    }
    if mc_version.trim().is_empty() {
        bail!("choose a Minecraft version");
    }
    if !PLATFORMS.contains(&platform) {
        bail!("unknown server type");
    }
    let folder = folder.trim();
    if !folder.is_empty() && !Path::new(folder).is_dir() {
        bail!("{folder} is not a folder");
    }
    let base = slugify(name);
    let mut id = base.clone();
    let mut n = 2;
    while root(paths).join(&id).exists() {
        id = format!("{base}-{n}");
        n += 1;
    }
    let pack = ServerPack { id, name: name.to_string(), mc_version: mc_version.trim().to_string(), platform: platform.to_string(), folder: folder.to_string(), created: now() };
    pack.save(paths)?;
    fs::create_dir_all(pack.content_dir(paths))?;
    Ok(pack)
}

/// Removes a server pack. An existing server folder it pointed at is left
/// untouched; only a pack's own folder is deleted with it.
pub fn delete(paths: &Paths, pack: &ServerPack) -> Result<()> {
    if !tl_common::valid_id(&pack.id) {
        bail!("bad server pack id");
    }
    fs::remove_dir_all(pack.record_dir(paths)).with_context(|| format!("cannot delete {}", pack.name))
}

pub struct PluginFile {
    pub file_name: String,
    pub enabled: bool,
    pub size: u64,
}

/// Plugin or mod jars of a pack. Disabled ones end in `.disabled`.
pub fn list_plugins(paths: &Paths, pack: &ServerPack) -> Vec<PluginFile> {
    let mut out = vec![];
    if let Ok(rd) = fs::read_dir(pack.content_dir(paths)) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let enabled = name.ends_with(".jar");
            if (!enabled && !name.ends_with(".jar.disabled")) || !e.path().is_file() {
                continue;
            }
            out.push(PluginFile { file_name: name, enabled, size: e.metadata().map(|m| m.len()).unwrap_or(0) });
        }
    }
    out.sort_by(|a, b| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()));
    out
}

pub fn set_plugin_enabled(paths: &Paths, pack: &ServerPack, file_name: &str, enabled: bool) -> Result<()> {
    if !valid_filename(file_name) {
        bail!("bad plugin file name");
    }
    let dir = pack.content_dir(paths);
    let new_name = match (enabled, file_name.strip_suffix(".disabled")) {
        (true, Some(base)) => base.to_string(),
        (false, None) => format!("{file_name}.disabled"),
        _ => return Ok(()),
    };
    fs::rename(dir.join(file_name), dir.join(new_name))?;
    Ok(())
}

pub fn remove_plugin(paths: &Paths, pack: &ServerPack, file_name: &str) -> Result<()> {
    if !valid_filename(file_name) || !(file_name.ends_with(".jar") || file_name.ends_with(".jar.disabled")) {
        bail!("bad plugin file name");
    }
    fs::remove_file(pack.content_dir(paths).join(file_name))?;
    Ok(())
}

/// Copies a plugin jar from anywhere on disk into the pack.
pub fn add_local_plugin(paths: &Paths, pack: &ServerPack, source: &Path) -> Result<String> {
    let name = source.file_name().and_then(|n| n.to_str()).filter(|n| valid_filename(n) && n.ends_with(".jar")).context("that file is not a jar")?.to_string();
    let dir = pack.content_dir(paths);
    fs::create_dir_all(&dir)?;
    fs::copy(source, dir.join(&name))?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_list_delete() {
        let dir = std::env::temp_dir().join(format!("tl-serverpack-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let paths = Paths::new(dir.join("data"));
        let external = dir.join("my-server");
        fs::create_dir_all(external.join("plugins")).unwrap();
        fs::write(external.join("plugins/Old.jar"), b"x").unwrap();
        fs::write(external.join("server.properties"), b"keep").unwrap();

        let own = create(&paths, "Survival", "1.21.1", "Paper", "").unwrap();
        let ext = create(&paths, "Survival", "1.21.1", "Purpur", external.to_str().unwrap()).unwrap();
        assert_eq!((own.id.as_str(), ext.id.as_str()), ("survival", "survival-2"));
        assert!(create(&paths, "x", "1.21.1", "Paper", "/no/such/folder").is_err());
        assert!(create(&paths, "x", "1.21.1", "Sponge", "").is_err());
        assert_eq!(list(&paths).len(), 2);

        assert_eq!(list_plugins(&paths, &ext).len(), 1);
        set_plugin_enabled(&paths, &ext, "Old.jar", false).unwrap();
        assert!(!list_plugins(&paths, &ext)[0].enabled);
        assert!(remove_plugin(&paths, &ext, "../server.properties").is_err());
        remove_plugin(&paths, &ext, "Old.jar.disabled").unwrap();
        assert!(list_plugins(&paths, &ext).is_empty());

        // Deleting a pack that points at a server leaves the server alone.
        delete(&paths, &ext).unwrap();
        assert!(external.join("server.properties").is_file());
        delete(&paths, &own).unwrap();
        assert!(list(&paths).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mod_servers_use_the_mods_folder() {
        let dir = std::env::temp_dir().join(format!("tl-serverpack-mods-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let paths = Paths::new(dir.clone());
        let fabric = create(&paths, "Modded", "1.21.1", "Fabric", "").unwrap();
        let paper = create(&paths, "Plain", "1.21.1", "Paper", "").unwrap();
        assert_eq!(fabric.loader(), Some(Loader::Fabric));
        assert!(fabric.content_dir(&paths).ends_with("mods") && fabric.content_dir(&paths).is_dir());
        assert_eq!(paper.loader(), None);
        assert!(paper.content_dir(&paths).ends_with("plugins"));
        fs::remove_dir_all(dir).unwrap();
    }
}
