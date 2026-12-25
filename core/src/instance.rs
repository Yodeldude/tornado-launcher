//! Instances: one game folder each, with its own mods, saves and settings.

use std::{collections::BTreeMap, fs, path::PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tl_common::{slugify, Loader};

use crate::{loaders, mojang, now, Paths, Progress};

/// Ties an instance to the modpack it was installed from.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackLink {
    /// Pack server address, or empty for packs from a mod site.
    pub server: String,
    pub pack_id: String,
    pub version: u32,
    /// Files the pack put in place: path to SHA-1. Used to update cleanly.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    pub loader: Loader,
    #[serde(default)]
    pub loader_version: String,
    /// Version id to launch; empty until the loader has been installed.
    #[serde(default)]
    pub version_id: String,
    /// 0 means "use the default from Settings".
    #[serde(default)]
    pub memory_mb: u32,
    /// Java program for this instance; empty means the one from Settings,
    /// or the Java that Mojang ships for the game version.
    #[serde(default)]
    pub java_path: String,
    /// Extra Java options for this instance, added after those in Settings.
    #[serde(default)]
    pub jvm_args: String,
    #[serde(default)]
    pub pack: Option<PackLink>,
    #[serde(default)]
    pub created: u64,
    #[serde(default)]
    pub last_played: u64,
}

impl Instance {
    pub fn dir(&self, paths: &Paths) -> PathBuf {
        paths.instances().join(&self.id)
    }
    pub fn game_dir(&self, paths: &Paths) -> PathBuf {
        self.dir(paths).join("minecraft")
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        let dir = self.dir(paths);
        fs::create_dir_all(self.game_dir(paths))?;
        let tmp = dir.join("instance.json.new");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(tmp, dir.join("instance.json"))?;
        Ok(())
    }

    pub fn describe(&self) -> String {
        if self.loader == Loader::Vanilla {
            format!("Minecraft {}", self.mc_version)
        } else {
            format!("Minecraft {} · {} {}", self.mc_version, self.loader.label(), self.loader_version)
        }
    }
}

pub fn list(paths: &Paths) -> Vec<Instance> {
    let mut out: Vec<Instance> = vec![];
    if let Ok(rd) = fs::read_dir(paths.instances()) {
        for e in rd.flatten() {
            if let Ok(raw) = fs::read(e.path().join("instance.json")) {
                if let Ok(i) = serde_json::from_slice::<Instance>(&raw) {
                    out.push(i);
                }
            }
        }
    }
    out.sort_by(|a, b| b.last_played.cmp(&a.last_played).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

/// Creates and saves a new instance with a folder name not yet in use.
pub fn create(paths: &Paths, name: &str, mc_version: &str, loader: Loader, loader_version: &str) -> Result<Instance> {
    let name = name.trim();
    if name.is_empty() {
        bail!("give the instance a name");
    }
    let base = slugify(name);
    let mut id = base.clone();
    let mut n = 2;
    while paths.instances().join(&id).exists() {
        id = format!("{base}-{n}");
        n += 1;
    }
    let inst = Instance {
        id,
        name: name.to_string(),
        mc_version: mc_version.to_string(),
        loader,
        loader_version: loader_version.to_string(),
        version_id: String::new(),
        memory_mb: 0,
        java_path: String::new(),
        jvm_args: String::new(),
        pack: None,
        created: now(),
        last_played: 0,
    };
    inst.save(paths)?;
    Ok(inst)
}

/// Makes a copy of an instance under a new name: same game version,
/// loader and settings, with its mods, worlds and options. The copy is
/// not tied to the modpack the original came from, so it can be changed
/// freely and no pack update will undo the changes.
pub fn clone_instance(paths: &Paths, source: &Instance, name: &str, p: &Progress) -> Result<Instance> {
    let mut copy = create(paths, name, &source.mc_version, source.loader, &source.loader_version)?;
    copy.version_id = source.version_id.clone();
    copy.memory_mb = source.memory_mb;
    copy.java_path = source.java_path.clone();
    copy.jvm_args = source.jvm_args.clone();
    let result = (|| -> Result<()> {
        p.stage(format!("Copying {}", source.name));
        let from = source.game_dir(paths);
        p.set_total(crate::import::dir_size(&from));
        if from.is_dir() {
            crate::import::copy_tree(&from, &copy.game_dir(paths), true, p)?;
        }
        copy.save(paths)
    })();
    if let Err(e) = result {
        let _ = delete(paths, &copy);
        return Err(e);
    }
    Ok(copy)
}

pub fn delete(paths: &Paths, inst: &Instance) -> Result<()> {
    let dir = inst.dir(paths);
    if !dir.starts_with(paths.instances()) || !tl_common::valid_filename(&inst.id) {
        bail!("refusing to delete {}", dir.display());
    }
    fs::remove_dir_all(&dir).with_context(|| format!("could not delete {}", dir.display()))
}

/// Downloads the game and loader for an instance and records the version id
/// to launch. Picks the newest loader version when none is set.
pub fn install(paths: &Paths, inst: &mut Instance, p: &Progress) -> Result<()> {
    if inst.loader != Loader::Vanilla && inst.loader_version.is_empty() {
        let list = loaders::loader_versions(inst.loader, &inst.mc_version)?;
        inst.loader_version = list
            .first()
            .cloned()
            .with_context(|| format!("{} has no version for Minecraft {}", inst.loader.label(), inst.mc_version))?;
    }
    let id = loaders::install_loader(paths, inst.loader, &inst.mc_version, &inst.loader_version, p)?;
    mojang::install(paths, &id, p)?;
    inst.version_id = id;
    inst.save(paths)
}

#[derive(Clone, Debug)]
pub struct ModFile {
    pub file_name: String,
    pub enabled: bool,
    pub size: u64,
}

/// Jar files in the instance's `mods` folder. Disabled mods end in
/// `.disabled`.
pub fn list_mods(paths: &Paths, inst: &Instance) -> Vec<ModFile> {
    let mut out = vec![];
    if let Ok(rd) = fs::read_dir(inst.game_dir(paths).join("mods")) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let enabled = name.ends_with(".jar");
            if !enabled && !name.ends_with(".jar.disabled") {
                continue;
            }
            out.push(ModFile { file_name: name, enabled, size: e.metadata().map(|m| m.len()).unwrap_or(0) });
        }
    }
    out.sort_by(|a, b| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()));
    out
}

pub fn set_mod_enabled(paths: &Paths, inst: &Instance, file_name: &str, enabled: bool) -> Result<()> {
    if !tl_common::valid_filename(file_name) {
        bail!("bad mod file name");
    }
    let dir = inst.game_dir(paths).join("mods");
    let new_name = match (enabled, file_name.strip_suffix(".disabled")) {
        (true, Some(base)) => base.to_string(),
        (false, None) => format!("{file_name}.disabled"),
        _ => return Ok(()),
    };
    fs::rename(dir.join(file_name), dir.join(new_name))?;
    Ok(())
}

pub fn remove_mod(paths: &Paths, inst: &Instance, file_name: &str) -> Result<()> {
    if !tl_common::valid_filename(file_name) {
        bail!("bad mod file name");
    }
    fs::remove_file(inst.game_dir(paths).join("mods").join(file_name))?;
    Ok(())
}

/// A resource pack or shader pack: a zip file or a folder.
pub struct ContentFile {
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
}

/// Folders of an instance that hold add-on files the launcher manages.
const CONTENT_FOLDERS: [&str; 2] = ["resourcepacks", "shaderpacks"];

/// Lists the resource packs or shader packs of an instance.
pub fn list_content(paths: &Paths, inst: &Instance, folder: &str) -> Vec<ContentFile> {
    let mut out = vec![];
    if !CONTENT_FOLDERS.contains(&folder) {
        return out;
    }
    if let Ok(rd) = fs::read_dir(inst.game_dir(paths).join(folder)) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(meta) = e.metadata() else { continue };
            // Shader packs keep their settings in .txt files beside them.
            if name.starts_with('.') || (meta.is_file() && !name.to_lowercase().ends_with(".zip")) {
                continue;
            }
            out.push(ContentFile { name, size: if meta.is_file() { meta.len() } else { 0 }, is_dir: meta.is_dir() });
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

pub fn remove_content(paths: &Paths, inst: &Instance, folder: &str, name: &str) -> Result<()> {
    if !CONTENT_FOLDERS.contains(&folder) || !tl_common::valid_filename(name) {
        bail!("bad file name");
    }
    let path = inst.game_dir(paths).join(folder).join(name);
    if path.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Copies a resource pack or shader pack zip from anywhere on disk into
/// the instance.
pub fn add_content(paths: &Paths, inst: &Instance, folder: &str, source: &std::path::Path) -> Result<String> {
    if !CONTENT_FOLDERS.contains(&folder) {
        bail!("bad folder");
    }
    let name = source.file_name().and_then(|n| n.to_str()).filter(|n| tl_common::valid_filename(n)).context("that file name cannot be used")?.to_string();
    let dir = inst.game_dir(paths).join(folder);
    fs::create_dir_all(&dir)?;
    fs::copy(source, dir.join(&name))?;
    Ok(name)
}

/// Copies a mod jar from anywhere on disk into the instance.
pub fn add_local_mod(paths: &Paths, inst: &Instance, source: &std::path::Path) -> Result<String> {
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| tl_common::valid_filename(n))
        .context("that file name cannot be used")?
        .to_string();
    let dir = inst.game_dir(paths).join("mods");
    fs::create_dir_all(&dir)?;
    fs::copy(source, dir.join(&name))?;
    Ok(name)
}

/// A settings file of a mod, or the game's own `options.txt`.
#[derive(Clone, Debug)]
pub struct ConfigFile {
    /// Path inside the game folder, with `/` between parts.
    pub rel: String,
    pub size: u64,
}

/// Folders of an instance that hold settings files.
const CONFIG_FOLDERS: [&str; 2] = ["config", "defaultconfigs"];
/// Settings files that sit in the game folder itself.
const CONFIG_ROOT_FILES: [&str; 3] = ["options.txt", "optionsof.txt", "optionsshaders.txt"];
/// Largest settings file the launcher opens for editing.
pub const MAX_CONFIG_BYTES: u64 = 512 * 1024;
/// File types that are text and safe to edit.
const CONFIG_TYPES: [&str; 17] = ["toml", "json", "json5", "jsonc", "cfg", "conf", "config", "properties", "txt", "yml", "yaml", "ini", "snbt", "xml", "mcmeta", "js", "zs"];

fn is_config(rel: &str) -> bool {
    if !tl_common::valid_rel_path(rel) {
        return false;
    }
    if CONFIG_ROOT_FILES.contains(&rel) {
        return true;
    }
    let in_folder = CONFIG_FOLDERS.iter().any(|f| rel.strip_prefix(f).is_some_and(|rest| rest.starts_with('/')));
    let ext = rel.rsplit('/').next().and_then(|name| name.rsplit_once('.')).map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    in_folder && CONFIG_TYPES.contains(&ext.as_str())
}

fn walk_configs(dir: &std::path::Path, rel: &str, depth: u32, out: &mut Vec<ConfigFile>) {
    if depth > 8 || out.len() >= 5000 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let child = format!("{rel}/{name}");
        // `file_type` does not follow links, so a link cannot lead outside.
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            walk_configs(&e.path(), &child, depth + 1, out);
        } else if kind.is_file() && is_config(&child) {
            out.push(ConfigFile { rel: child, size: e.metadata().map(|m| m.len()).unwrap_or(0) });
        }
    }
}

/// Settings files of an instance: the game's options, then everything
/// editable under `config` and `defaultconfigs`.
pub fn list_configs(paths: &Paths, inst: &Instance) -> Vec<ConfigFile> {
    let game = inst.game_dir(paths);
    let mut out = vec![];
    for name in CONFIG_ROOT_FILES {
        if let Ok(meta) = fs::symlink_metadata(game.join(name)) {
            if meta.is_file() {
                out.push(ConfigFile { rel: name.to_string(), size: meta.len() });
            }
        }
    }
    let mut rest = vec![];
    for folder in CONFIG_FOLDERS {
        walk_configs(&game.join(folder), folder, 0, &mut rest);
    }
    rest.sort_by(|a, b| a.rel.to_lowercase().cmp(&b.rel.to_lowercase()));
    out.extend(rest);
    out
}

fn config_path(paths: &Paths, inst: &Instance, rel: &str) -> Result<std::path::PathBuf> {
    if !is_config(rel) {
        bail!("{rel} is not a settings file the launcher edits");
    }
    let path = inst.game_dir(paths).join(rel);
    let meta = fs::symlink_metadata(&path).with_context(|| format!("{rel} is no longer there"))?;
    if !meta.is_file() {
        bail!("{rel} is not a plain file");
    }
    if meta.len() > MAX_CONFIG_BYTES {
        bail!("{rel} is too big to edit here; open it in a text editor instead");
    }
    Ok(path)
}

/// Reads a settings file as text.
pub fn read_config(paths: &Paths, inst: &Instance, rel: &str) -> Result<String> {
    let path = config_path(paths, inst, rel)?;
    String::from_utf8(fs::read(path)?).map_err(|_| anyhow::anyhow!("{rel} is not plain text; open it in a text editor instead"))
}

/// Replaces the text of a settings file that already exists.
pub fn write_config(paths: &Paths, inst: &Instance, rel: &str, text: &str) -> Result<()> {
    let path = config_path(paths, inst, rel)?;
    let tmp = path.with_extension("tornado-tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    Ok(())
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn only_settings_files_can_be_edited() {
        for ok in ["options.txt", "config/sodium-options.json", "config/create/client.toml", "defaultconfigs/x-server.toml"] {
            assert!(is_config(ok), "{ok}");
        }
        for bad in ["mods/a.jar", "config/../options.txt", "/etc/passwd", "config/cache.bin", "configx/a.toml", "saves/w/level.dat", "config", "servers.dat"] {
            assert!(!is_config(bad), "{bad}");
        }
    }

    #[test]
    fn reads_and_writes_a_config() {
        let root = std::env::temp_dir().join(format!("tl-config-{}-{}", std::process::id(), crate::now()));
        let paths = Paths::new(root.clone());
        let inst = create(&paths, "c", "1.21.1", Loader::Vanilla, "").unwrap();
        let game = inst.game_dir(&paths);
        fs::create_dir_all(game.join("config/sub")).unwrap();
        fs::write(game.join("config/sub/a.toml"), "x = 1\n").unwrap();
        fs::write(game.join("config/blob.bin"), [0u8, 159, 146]).unwrap();
        fs::write(game.join("options.txt"), "fov:0.5\n").unwrap();
        let list: Vec<String> = list_configs(&paths, &inst).into_iter().map(|c| c.rel).collect();
        assert_eq!(list, ["options.txt", "config/sub/a.toml"]);
        write_config(&paths, &inst, "config/sub/a.toml", "x = 2\n").unwrap();
        assert_eq!(read_config(&paths, &inst, "config/sub/a.toml").unwrap(), "x = 2\n");
        assert!(write_config(&paths, &inst, "config/new.toml", "").is_err());
        assert!(write_config(&paths, &inst, "config/../instance.json", "").is_err());
        assert!(!game.join("config/sub/a.tornado-tmp").exists());
        let _ = fs::remove_dir_all(root);
    }
}
