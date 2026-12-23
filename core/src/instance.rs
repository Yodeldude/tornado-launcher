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
        pack: None,
        created: now(),
        last_played: 0,
    };
    inst.save(paths)?;
    Ok(inst)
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
