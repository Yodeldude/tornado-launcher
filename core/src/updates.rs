//! Finds newer versions of the mods in an instance and installs them.
//!
//! A mod is recognised by its file hash on Modrinth, then by fingerprint on
//! CurseForge. Mods neither site knows are left alone.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, Result};
use tl_common::{valid_filename, Loader};

use crate::{
    curseforge, modrinth,
    net::{self, Download},
    sites::Site,
    Paths, Progress,
};

/// A newer file for a mod that is installed.
#[derive(Clone, Debug)]
pub struct ModUpdate {
    pub old_file: String,
    pub new_file: String,
    /// Version name shown to the user.
    pub version: String,
    /// "release", "beta" or "alpha".
    pub channel: String,
    /// Channel of the file that is installed now.
    pub old_channel: String,
    pub url: String,
    pub sha1: Option<String>,
    pub size: u64,
    pub site: Site,
}

impl ModUpdate {
    /// False when the update would move the mod to a less stable channel,
    /// for example from a release to a beta.
    pub fn same_or_more_stable(&self) -> bool {
        let rank = |c: &str| match c {
            "release" => 0,
            "beta" => 1,
            _ => 2,
        };
        rank(&self.channel) <= rank(&self.old_channel)
    }
}

/// Checks every enabled mod jar in `mods_dir`. Returns the available
/// updates and how many mods a site recognised.
pub fn check(mods_dir: &Path, mc: &str, loader: Loader, cf_key: &str, p: &Progress) -> Result<(Vec<ModUpdate>, usize)> {
    check_dir(mods_dir, mc, Some(loader), cf_key, p)
}

/// The same for the plugin jars of a server. Only Modrinth can recognise a
/// plugin by its file, so plugins from other sites are not checked.
pub fn check_plugins(plugins_dir: &Path, mc: &str, p: &Progress) -> Result<(Vec<ModUpdate>, usize)> {
    check_dir(plugins_dir, mc, None, "", p)
}

fn check_dir(mods_dir: &Path, mc: &str, loader: Option<Loader>, cf_key: &str, p: &Progress) -> Result<(Vec<ModUpdate>, usize)> {
    p.stage("Reading files");
    let mut jars: Vec<(String, PathBuf, String)> = vec![];
    if let Ok(rd) = fs::read_dir(mods_dir) {
        for e in rd.flatten() {
            p.check()?;
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".jar") && e.path().is_file() {
                jars.push((net::sha1_file(&e.path())?, e.path(), name));
            }
        }
    }
    let names: HashMap<String, String> = jars.iter().map(|(h, _, n)| (h.clone(), n.clone())).collect();
    let mut out = vec![];

    p.stage("Asking Modrinth");
    let hashes: Vec<String> = jars.iter().map(|(h, _, _)| h.clone()).collect();
    let (known, found) = modrinth::newer_versions(&hashes, mc, loader)?;
    let mut recognised = known.len();
    for (hash, f) in found {
        out.push(to_update(&names[&hash], f));
    }

    if let (Some(loader), false) = (loader, cf_key.trim().is_empty()) {
        let rest: Vec<(String, &Path)> = jars.iter().filter(|(h, _, _)| !known.contains(h)).map(|(h, f, _)| (h.clone(), f.as_path())).collect();
        if !rest.is_empty() {
            p.stage("Asking CurseForge");
            match curseforge::newer_files(cf_key, &rest, mc, loader, p) {
                Ok((known, found)) => {
                    recognised += known;
                    for (hash, f) in found {
                        out.push(to_update(&names[&hash], f));
                    }
                }
                Err(e) if e.to_string() == "cancelled" => return Err(e),
                Err(e) => p.log(format!("CurseForge update check failed: {e:#}")),
            }
        }
    }
    out.retain(|u| valid_filename(&u.new_file));
    out.sort_by(|a, b| a.old_file.to_lowercase().cmp(&b.old_file.to_lowercase()));
    Ok((out, recognised))
}

/// A newer file as a mod site describes it.
pub struct Newer {
    pub file_name: String,
    pub version: String,
    pub channel: String,
    pub old_channel: String,
    pub url: String,
    pub sha1: Option<String>,
    pub size: u64,
    pub site: Site,
}

fn to_update(old_file: &str, f: Newer) -> ModUpdate {
    ModUpdate { old_file: old_file.to_string(), new_file: f.file_name, version: f.version, channel: f.channel, old_channel: f.old_channel, url: f.url, sha1: f.sha1, size: f.size, site: f.site }
}

/// Downloads the new files and removes the ones they replace. Returns how
/// many mods were updated.
pub fn apply(paths: &Paths, mods_dir: &Path, updates: &[ModUpdate], p: &Progress) -> Result<usize> {
    let temp = paths.cache().join("mod-updates");
    fs::create_dir_all(&temp)?;
    p.stage("Downloading mod updates");
    p.set_total(updates.iter().map(|u| u.size).sum());
    let mut done = 0;
    for u in updates {
        p.check()?;
        if !valid_filename(&u.new_file) || !valid_filename(&u.old_file) || !tl_common::valid_url(&u.url) {
            bail!("the update for {} has a name or link that cannot be used", u.old_file);
        }
        let old = mods_dir.join(&u.old_file);
        if !old.is_file() {
            continue;
        }
        let part = temp.join(&u.new_file);
        let _ = fs::remove_file(&part);
        net::download(&Download { url: u.url.clone(), path: part.clone(), sha1: u.sha1.clone(), size: (u.size > 0).then_some(u.size) }, p)?;
        // The new file is in place before the old one goes.
        fs::copy(&part, mods_dir.join(&u.new_file))?;
        let _ = fs::remove_file(&part);
        if u.new_file != u.old_file {
            fs::remove_file(&old)?;
        }
        done += 1;
    }
    Ok(done)
}

/// After [`apply`] on an instance that follows a modpack: swaps the
/// replaced mod files for the new ones in the record of files the pack
/// put in place. The pack's next version then removes the updated files
/// like any other file it no longer ships, instead of leaving two
/// versions of a mod side by side.
pub fn record_in_pack(record: &mut std::collections::BTreeMap<String, String>, mods_dir: &Path, updates: &[ModUpdate]) {
    for u in updates {
        let new = mods_dir.join(&u.new_file);
        // Only updates that were really applied: new file there, old one gone.
        if !new.is_file() || (u.new_file != u.old_file && mods_dir.join(&u.old_file).exists()) {
            continue;
        }
        let Ok(sha1) = net::sha1_file(&new) else { continue };
        record.remove(&format!("mods/{}", u.old_file));
        record.insert(format!("mods/{}", u.new_file), sha1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn update(old: &str, new: &str) -> ModUpdate {
        ModUpdate { old_file: old.into(), new_file: new.into(), version: String::new(), channel: "release".into(), old_channel: "release".into(), url: String::new(), sha1: None, size: 0, site: Site::Modrinth }
    }

    #[test]
    fn updated_mod_is_replaced_by_the_next_pack_version() {
        let dir = std::env::temp_dir().join(format!("tl-record-{}-{}", std::process::id(), crate::now()));
        let mods = dir.join("mods");
        fs::create_dir_all(&mods).unwrap();
        // The pack installed a-1.jar and b-1.jar; the player updated a to a-2.jar.
        fs::write(mods.join("a-2.jar"), b"new a").unwrap();
        fs::write(mods.join("b-1.jar"), b"b").unwrap();
        fs::write(mods.join("own.jar"), b"added by the player").unwrap();
        let mut record: BTreeMap<String, String> = [("mods/a-1.jar".to_string(), "0".repeat(40)), ("mods/b-1.jar".to_string(), net::sha1_file(&mods.join("b-1.jar")).unwrap())].into();
        // The second update was not applied (its new file is missing), so it changes nothing.
        record_in_pack(&mut record, &mods, &[update("a-1.jar", "a-2.jar"), update("b-1.jar", "b-2.jar")]);
        assert_eq!(record.keys().collect::<Vec<_>>(), ["mods/a-2.jar", "mods/b-1.jar"]);
        assert_eq!(record["mods/a-2.jar"], net::sha1_file(&mods.join("a-2.jar")).unwrap());

        // The pack's next version ships only b-1.jar: the updated a-2.jar
        // goes, the player's own mod stays.
        let server = crate::packs::Server::new("http://127.0.0.1:9", "").unwrap();
        let files = vec![tl_common::PackFile { path: "mods/b-1.jar".into(), sha1: record["mods/b-1.jar"].clone(), size: 1, url: None }];
        let after = crate::packs::sync_files(&dir, &files, &record, &server, &Progress::new()).unwrap();
        assert!(!mods.join("a-2.jar").exists());
        assert!(mods.join("b-1.jar").exists() && mods.join("own.jar").exists());
        assert_eq!(after.keys().collect::<Vec<_>>(), ["mods/b-1.jar"]);
        let _ = fs::remove_dir_all(dir);
    }
}
