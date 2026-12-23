//! One interface over the mod sites (Modrinth and CurseForge).

use std::{collections::HashMap, path::Path};

use anyhow::Result;
use tl_common::Loader;

use crate::{curseforge, modrinth, Progress};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    Modrinth,
    CurseForge,
}

impl Site {
    pub fn label(self) -> &'static str {
        match self {
            Site::Modrinth => "Modrinth",
            Site::CurseForge => "CurseForge",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Mod,
    Modpack,
}

/// One search result.
#[derive(Clone, Debug)]
pub struct Hit {
    pub site: Site,
    pub id: String,
    pub title: String,
    pub description: String,
    pub author: String,
    pub downloads: u64,
}

/// One downloadable file of a project.
#[derive(Clone, Debug)]
pub struct SiteFile {
    pub site: Site,
    /// Release name shown to the user.
    pub title: String,
    pub file_name: String,
    /// None when the author does not allow downloads outside the site's app.
    pub url: Option<String>,
    pub sha1: Option<String>,
    pub size: u64,
    pub game_versions: Vec<String>,
}

pub fn search(site: Site, cf_key: &str, query: &str, kind: Kind, mc: Option<&str>, loader: Option<Loader>) -> Result<Vec<Hit>> {
    match site {
        Site::Modrinth => modrinth::search(query, kind, mc, loader),
        Site::CurseForge => curseforge::search(cf_key, query, kind, mc, loader),
    }
}

/// Files of a project that fit the Minecraft version and loader, newest first.
pub fn files(site: Site, cf_key: &str, id: &str, mc: Option<&str>, loader: Option<Loader>) -> Result<Vec<SiteFile>> {
    match site {
        Site::Modrinth => modrinth::files(id, mc, loader),
        Site::CurseForge => curseforge::files(cf_key, id, mc, loader),
    }
}

/// Finds public download links for local files. Takes `(sha1, path)` pairs
/// and returns SHA-1 to link for every file a mod site recognises.
pub fn find_links(files: &[(String, &Path)], cf_key: &str, p: &Progress) -> HashMap<String, String> {
    let hashes: Vec<String> = files.iter().map(|(h, _)| h.clone()).collect();
    let mut found = match modrinth::lookup_hashes(&hashes) {
        Ok(m) => m,
        Err(e) => {
            p.log(format!("Modrinth lookup failed: {e:#}"));
            HashMap::new()
        }
    };
    if !cf_key.trim().is_empty() {
        let rest: Vec<(String, &Path)> =
            files.iter().filter(|(h, _)| !found.contains_key(h)).map(|(h, f)| (h.clone(), *f)).collect();
        if !rest.is_empty() {
            match curseforge::lookup_files(cf_key, &rest) {
                Ok(m) => found.extend(m),
                Err(e) => p.log(format!("CurseForge lookup failed: {e:#}")),
            }
        }
    }
    found
}
