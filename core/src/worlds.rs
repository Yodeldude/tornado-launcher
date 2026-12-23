//! Worlds of an instance: listing, backing up to a zip, and adding a world
//! from a zip.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{anyhow, bail, Context, Result};
use tl_common::valid_filename;

use crate::Progress;

pub struct World {
    /// Folder name inside `saves`.
    pub folder: String,
    pub size: u64,
    /// Seconds since 1970 when the world was last saved.
    pub modified: u64,
}

fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                total += dir_size(&e.path());
            } else if ft.is_file() {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

/// Worlds in the game folder, most recently played first.
pub fn list(game_dir: &Path) -> Vec<World> {
    let mut out = vec![];
    if let Ok(rd) = fs::read_dir(game_dir.join("saves")) {
        for e in rd.flatten() {
            let level = e.path().join("level.dat");
            if !level.is_file() {
                continue;
            }
            let modified = level
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            out.push(World { folder: e.file_name().to_string_lossy().to_string(), size: dir_size(&e.path()), modified });
        }
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    out
}

fn add_to_zip(zip: &mut zip::ZipWriter<fs::File>, dir: &Path, prefix: &str, p: &Progress) -> Result<()> {
    for e in fs::read_dir(dir)?.flatten() {
        p.check()?;
        let name = e.file_name().to_string_lossy().to_string();
        let ft = e.file_type()?;
        let path = format!("{prefix}/{name}");
        if ft.is_dir() {
            zip.add_directory(format!("{path}/"), zip::write::SimpleFileOptions::default())?;
            add_to_zip(zip, &e.path(), &path, p)?;
        } else if ft.is_file() && name != "session.lock" {
            let size = e.metadata()?.len();
            let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).large_file(size >= u32::MAX as u64);
            zip.start_file(path, options)?;
            let mut f = fs::File::open(e.path())?;
            p.add(io::copy(&mut f, zip)?);
        }
    }
    Ok(())
}

/// Writes one world into a zip file that can be shared or added again
/// later with `add_from_zip`.
pub fn backup(game_dir: &Path, folder: &str, dest: &Path, p: &Progress) -> Result<()> {
    if !valid_filename(folder) {
        bail!("bad world name");
    }
    let world = game_dir.join("saves").join(folder);
    if !world.join("level.dat").is_file() {
        bail!("that world no longer exists");
    }
    p.stage(format!("Backing up {folder}"));
    p.set_total(dir_size(&world));
    let part = dest.with_extension("zip.part");
    let result = (|| -> Result<()> {
        let mut zip = zip::ZipWriter::new(fs::File::create(&part).with_context(|| format!("cannot write {}", part.display()))?);
        add_to_zip(&mut zip, &world, folder, p)?;
        zip.finish()?.flush()?;
        Ok(())
    })();
    match result {
        Ok(()) => Ok(fs::rename(&part, dest)?),
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

/// Unpacks a world from a zip into `saves`. The zip may hold the world at
/// its top level or inside folders. Returns the new world's folder name.
pub fn add_from_zip(game_dir: &Path, file: &Path, p: &Progress) -> Result<String> {
    let mut zip = zip::ZipArchive::new(fs::File::open(file)?).context("that file is not a zip archive")?;
    // The world is the folder that holds the shallowest level.dat.
    let mut root: Option<PathBuf> = None;
    for i in 0..zip.len() {
        let f = zip.by_index(i)?;
        let Some(path) = f.enclosed_name() else { continue };
        if path.file_name().is_some_and(|n| n == "level.dat") {
            let dir = path.parent().unwrap_or(Path::new("")).to_path_buf();
            if root.as_ref().is_none_or(|r| dir.components().count() < r.components().count()) {
                root = Some(dir);
            }
        }
    }
    let root = root.ok_or_else(|| anyhow!("no Minecraft world found in that file (it has no level.dat)"))?;
    let stem = file.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "World".into());
    let wanted = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(stem);
    let base: String = wanted.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let base = if valid_filename(base.trim()) { base.trim().to_string() } else { "World".to_string() };
    let saves = game_dir.join("saves");
    let mut name = base.clone();
    let mut n = 2;
    while saves.join(&name).exists() {
        name = format!("{base} ({n})");
        n += 1;
    }
    let dest = saves.join(&name);
    p.stage(format!("Adding world {name}"));
    let total: u64 = (0..zip.len()).filter_map(|i| zip.by_index(i).ok().map(|f| f.size())).sum();
    if total > 60 * 1024 * 1024 * 1024 {
        bail!("that file unpacks to more than 60 GB");
    }
    p.set_total(total);
    let result = (|| -> Result<()> {
        for i in 0..zip.len() {
            p.check()?;
            let mut f = zip.by_index(i)?;
            let Some(path) = f.enclosed_name() else { continue };
            let Ok(rel) = path.strip_prefix(&root) else { continue };
            if rel.as_os_str().is_empty() {
                continue;
            }
            let target = dest.join(rel);
            if f.is_dir() {
                fs::create_dir_all(&target)?;
                continue;
            }
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir)?;
            }
            let mut out = fs::File::create(&target)?;
            p.add(io::copy(&mut f, &mut out)?);
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&dest);
        return Err(e);
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_and_add_round_trip() {
        let dir = std::env::temp_dir().join(format!("tl-worlds-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let world = dir.join("a/saves/My World");
        fs::create_dir_all(world.join("region")).unwrap();
        fs::write(world.join("level.dat"), b"level").unwrap();
        fs::write(world.join("region/r.0.0.mca"), vec![7u8; 5000]).unwrap();
        fs::write(world.join("session.lock"), b"x").unwrap();
        let p = Progress::new();

        let listed = list(&dir.join("a"));
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].folder, "My World");

        let zip = dir.join("backup.zip");
        backup(&dir.join("a"), "My World", &zip, &p).unwrap();
        assert!(backup(&dir.join("a"), "../x", &zip, &p).is_err());

        let name = add_from_zip(&dir.join("b"), &zip, &p).unwrap();
        assert_eq!(name, "My World");
        let copy = dir.join("b/saves/My World");
        assert_eq!(fs::read(copy.join("level.dat")).unwrap(), b"level");
        assert_eq!(fs::read(copy.join("region/r.0.0.mca")).unwrap().len(), 5000);
        assert!(!copy.join("session.lock").exists());
        // A second copy gets its own name instead of overwriting.
        assert_eq!(add_from_zip(&dir.join("b"), &zip, &p).unwrap(), "My World (2)");

        fs::write(dir.join("junk.zip"), b"not a zip").unwrap();
        assert!(add_from_zip(&dir.join("b"), &dir.join("junk.zip"), &p).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
