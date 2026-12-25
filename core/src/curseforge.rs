//! CurseForge: search, project files, fingerprint lookup and modpack zips.
//! Every call needs an API key from https://console.curseforge.com/.

use std::{collections::{BTreeMap, HashMap}, fs, path::Path, time::Duration};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use tl_common::{valid_filename, Loader};

use crate::{
    instance::{self, Instance, PackLink},
    modrinth::extract_overrides,
    net::{self, Download},
    sites::{Hit, Kind, Site, SiteFile},
    Paths, Progress,
};

const API: &str = "https://api.curseforge.com/v1";
const MINECRAFT: &str = "432";
const CLASS_MODS: u64 = 6;
const CLASS_MODPACKS: u64 = 4471;
const CLASS_RESOURCE_PACKS: u64 = 12;
const CLASS_SHADERS: u64 = 6552;
const CLASS_WORLDS: u64 = 17;
const CLASS_PLUGINS: u64 = 5;

fn need_key(key: &str) -> Result<&str> {
    let key = key.trim();
    if key.is_empty() {
        bail!("CurseForge needs an API key; add one in Settings");
    }
    Ok(key)
}

fn loader_type(l: Loader) -> Option<&'static str> {
    match l {
        Loader::Forge => Some("1"),
        Loader::Fabric => Some("4"),
        Loader::Quilt => Some("5"),
        Loader::NeoForge => Some("6"),
        Loader::Vanilla => None,
    }
}

pub(crate) fn get(key: &str, path: &str, query: &[(&str, String)]) -> Result<Value> {
    let resp = net::client()
        .get(format!("{API}{path}"))
        .header("x-api-key", need_key(key)?)
        .header("Accept", "application/json")
        .query(query)
        .timeout(Duration::from_secs(30))
        .send()?;
    Ok(net::ok(resp)?.json()?)
}

pub(crate) fn post(key: &str, path: &str, body: Value) -> Result<Value> {
    let resp = net::client()
        .post(format!("{API}{path}"))
        .header("x-api-key", need_key(key)?)
        .header("Accept", "application/json")
        .json(&body)
        .timeout(Duration::from_secs(60))
        .send()?;
    Ok(net::ok(resp)?.json()?)
}

pub fn search(key: &str, query: &str, kind: Kind, mc: Option<&str>, loader: Option<Loader>) -> Result<Vec<Hit>> {
    let class = match kind {
        Kind::Mod | Kind::ServerMod => CLASS_MODS,
        Kind::Modpack => CLASS_MODPACKS,
        Kind::ResourcePack => CLASS_RESOURCE_PACKS,
        Kind::Shader => CLASS_SHADERS,
        Kind::World => CLASS_WORLDS,
        Kind::Plugin => CLASS_PLUGINS,
    };
    let mut q = vec![
        ("gameId", MINECRAFT.to_string()),
        ("classId", class.to_string()),
        ("searchFilter", query.to_string()),
        ("sortField", "2".to_string()),
        ("sortOrder", "desc".to_string()),
        ("pageSize", "40".to_string()),
    ];
    if let Some(mc) = mc.filter(|m| !m.is_empty()) {
        q.push(("gameVersion", mc.to_string()));
    }
    if let Some(t) = loader.and_then(loader_type).filter(|_| matches!(kind, Kind::Mod | Kind::ServerMod)) {
        q.push(("modLoaderType", t.to_string()));
    }
    let body = get(key, "/mods/search", &q)?;
    Ok(body["data"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|m| Hit {
                    site: Site::CurseForge,
                    id: m["id"].as_u64().unwrap_or(0).to_string(),
                    title: m["name"].as_str().unwrap_or_default().to_string(),
                    description: m["summary"].as_str().unwrap_or_default().to_string(),
                    author: m["authors"][0]["name"].as_str().unwrap_or_default().to_string(),
                    downloads: m["downloadCount"].as_f64().unwrap_or(0.0) as u64,
                })
                .collect()
        })
        .unwrap_or_default())
}

pub(crate) fn file_sha1(f: &Value) -> Option<String> {
    f["hashes"]
        .as_array()?
        .iter()
        .find(|h| h["algo"].as_u64() == Some(1))
        .and_then(|h| h["value"].as_str())
        .map(|s| s.to_lowercase())
}

fn to_site_file(f: &Value) -> SiteFile {
    SiteFile {
        site: Site::CurseForge,
        title: f["displayName"].as_str().unwrap_or_default().to_string(),
        file_name: f["fileName"].as_str().unwrap_or_default().to_string(),
        url: f["downloadUrl"].as_str().map(String::from),
        sha1: file_sha1(f),
        size: f["fileLength"].as_u64().unwrap_or(0),
        game_versions: f["gameVersions"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
    }
}

pub fn files(key: &str, project: &str, mc: Option<&str>, loader: Option<Loader>) -> Result<Vec<SiteFile>> {
    let mut q = vec![("pageSize", "50".to_string())];
    if let Some(mc) = mc.filter(|m| !m.is_empty()) {
        q.push(("gameVersion", mc.to_string()));
    }
    if let Some(t) = loader.and_then(loader_type) {
        q.push(("modLoaderType", t.to_string()));
    }
    let body = get(key, &format!("/mods/{project}/files"), &q)?;
    Ok(body["data"].as_array().map(|a| a.iter().map(to_site_file).collect()).unwrap_or_default())
}

/// CurseForge's file fingerprint: MurmurHash2 (seed 1) of the file with
/// tab, newline, carriage return and space bytes removed.
pub fn fingerprint(data: &[u8]) -> u32 {
    let bytes: Vec<u8> = data.iter().copied().filter(|b| !matches!(b, 9 | 10 | 13 | 32)).collect();
    const M: u32 = 0x5bd1_e995;
    let mut h: u32 = 1 ^ (bytes.len() as u32);
    let mut chunks = bytes.chunks_exact(4);
    for c in &mut chunks {
        let mut k = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        k = k.wrapping_mul(M);
        k ^= k >> 24;
        k = k.wrapping_mul(M);
        h = h.wrapping_mul(M) ^ k;
    }
    let tail = chunks.remainder();
    if !tail.is_empty() {
        for (i, b) in tail.iter().enumerate() {
            h ^= (*b as u32) << (8 * i);
        }
        h = h.wrapping_mul(M);
    }
    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^ (h >> 15)
}

/// Finds download links for local files by fingerprint. Takes
/// `(sha1, path)` pairs and returns SHA-1 to link. Files whose authors block
/// outside downloads have no link and are left out.
pub fn lookup_files(key: &str, files: &[(String, &Path)]) -> Result<HashMap<String, String>> {
    let mut by_print: HashMap<u64, String> = HashMap::new();
    for (sha1, path) in files {
        let data = fs::read(path)?;
        by_print.insert(fingerprint(&data) as u64, sha1.clone());
    }
    let prints: Vec<u64> = by_print.keys().copied().collect();
    let mut out = HashMap::new();
    for chunk in prints.chunks(200) {
        let body = post(key, "/fingerprints", json!({"fingerprints": chunk}))?;
        for m in body["data"]["exactMatches"].as_array().cloned().unwrap_or_default() {
            let f = &m["file"];
            let (Some(print), Some(url)) = (f["fileFingerprint"].as_u64(), f["downloadUrl"].as_str()) else { continue };
            let Some(sha1) = by_print.get(&print) else { continue };
            // Only trust the match when CurseForge's SHA-1 agrees with ours.
            if file_sha1(f).as_deref() == Some(sha1.as_str()) && tl_common::valid_url(url) {
                out.insert(sha1.clone(), url.to_string());
            }
        }
    }
    Ok(out)
}

/// For local mod files, finds a newer file of the same mod that fits the
/// Minecraft version and loader. Takes `(sha1, path)` pairs; returns how
/// many files CurseForge recognised and a newer file for those that have
/// one. Mods whose authors block outside downloads are left out.
pub fn newer_files(key: &str, files: &[(String, &Path)], mc: &str, loader: Loader, p: &Progress) -> Result<(usize, Vec<(String, crate::updates::Newer)>)> {
    let mut by_print: HashMap<u64, String> = HashMap::new();
    for (sha1, path) in files {
        p.check()?;
        by_print.insert(fingerprint(&fs::read(path)?) as u64, sha1.clone());
    }
    let prints: Vec<u64> = by_print.keys().copied().collect();
    let channel_of = |f: &Value| match f["releaseType"].as_u64() {
        Some(2) => "beta",
        Some(3) => "alpha",
        _ => "release",
    };
    // (sha1, mod id, file id, file date, channel) of every recognised file.
    let mut matched: Vec<(String, u64, u64, String, &str)> = vec![];
    for chunk in prints.chunks(200) {
        let body = post(key, "/fingerprints", json!({"fingerprints": chunk}))?;
        for m in body["data"]["exactMatches"].as_array().cloned().unwrap_or_default() {
            let f = &m["file"];
            let (Some(print), Some(mod_id), Some(file_id)) = (f["fileFingerprint"].as_u64(), f["modId"].as_u64(), f["id"].as_u64()) else { continue };
            if let Some(sha1) = by_print.get(&print) {
                matched.push((sha1.clone(), mod_id, file_id, f["fileDate"].as_str().unwrap_or_default().to_string(), channel_of(f)));
            }
        }
    }
    let mut q = vec![("pageSize", "50".to_string()), ("gameVersion", mc.to_string())];
    if let Some(t) = loader_type(loader) {
        q.push(("modLoaderType", t.to_string()));
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let found = std::sync::Mutex::new(vec![]);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((sha1, mod_id, file_id, date, old_channel)) = matched.get(i) else { break };
                if p.check().is_err() {
                    break;
                }
                let Ok(body) = get(key, &format!("/mods/{mod_id}/files"), &q) else { continue };
                let newest = body["data"].as_array().and_then(|a| a.iter().max_by_key(|f| f["fileDate"].as_str().unwrap_or_default().to_string()).cloned());
                let Some(f) = newest else { continue };
                if f["id"].as_u64() == Some(*file_id) || f["fileDate"].as_str().unwrap_or_default() <= date.as_str() {
                    continue;
                }
                let (Some(url), Some(name)) = (f["downloadUrl"].as_str(), f["fileName"].as_str()) else { continue };
                if !tl_common::valid_url(url) {
                    continue;
                }
                let channel = channel_of(&f);
                found.lock().unwrap().push((
                    sha1.clone(),
                    crate::updates::Newer {
                        file_name: name.to_string(),
                        version: f["displayName"].as_str().unwrap_or(name).to_string(),
                        channel: channel.to_string(),
                        old_channel: old_channel.to_string(),
                        url: url.to_string(),
                        sha1: file_sha1(&f),
                        size: f["fileLength"].as_u64().unwrap_or(0),
                        site: Site::CurseForge,
                    },
                ));
            });
        }
    });
    p.check()?;
    Ok((matched.len(), found.into_inner().unwrap()))
}

/// Installs a CurseForge modpack zip as a new instance.
pub fn install_modpack(paths: &Paths, key: &str, zip_path: &Path, name: Option<&str>, p: &Progress) -> Result<Instance> {
    p.stage("Reading the modpack");
    let raw = crate::mojang::read_zip_entry(zip_path, "manifest.json")
        .context("this is not a valid modpack zip")?
        .ok_or_else(|| anyhow!("this is not a CurseForge modpack (no manifest.json)"))?;
    let manifest: Value = serde_json::from_slice(&raw)?;
    let mc = manifest["minecraft"]["version"].as_str().ok_or_else(|| anyhow!("the modpack names no Minecraft version"))?;
    let loaders = manifest["minecraft"]["modLoaders"].as_array().cloned().unwrap_or_default();
    let loader_id = loaders
        .iter()
        .find(|l| l["primary"].as_bool() == Some(true))
        .or(loaders.first())
        .and_then(|l| l["id"].as_str())
        .unwrap_or("");
    let (loader, loader_version) = match loader_id.split_once('-') {
        Some(("forge", v)) => (Loader::Forge, crate::loaders::resolve_forge(mc, v)),
        Some(("neoforge", v)) => (Loader::NeoForge, v.to_string()),
        Some(("fabric", v)) => (Loader::Fabric, v.to_string()),
        Some(("quilt", v)) => (Loader::Quilt, v.to_string()),
        _ => (Loader::Vanilla, String::new()),
    };
    let overrides = manifest["overrides"].as_str().unwrap_or("overrides").trim_matches('/').to_string();
    let pack_name = name.map(String::from).unwrap_or_else(|| manifest["name"].as_str().unwrap_or("Modpack").to_string());

    let wanted: Vec<(u64, u64)> = manifest["files"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|f| Some((f["projectID"].as_u64()?, f["fileID"].as_u64()?)))
        .collect();
    p.stage("Looking up modpack files");
    let mut infos = vec![];
    for chunk in wanted.chunks(200) {
        let ids: Vec<u64> = chunk.iter().map(|(_, f)| *f).collect();
        infos.extend(post(key, "/mods/files", json!({"fileIds": ids}))?["data"].as_array().cloned().unwrap_or_default());
    }
    // Resource packs and shaders live in other folders than mods.
    let mut classes: HashMap<u64, u64> = HashMap::new();
    for chunk in wanted.chunks(200) {
        let ids: Vec<u64> = chunk.iter().map(|(m, _)| *m).collect();
        for m in post(key, "/mods", json!({"modIds": ids}))?["data"].as_array().cloned().unwrap_or_default() {
            if let (Some(id), Some(class)) = (m["id"].as_u64(), m["classId"].as_u64()) {
                classes.insert(id, class);
            }
        }
    }

    let mut inst = instance::create(paths, &pack_name, mc, loader, &loader_version)?;
    let result = (|| -> Result<()> {
        instance::install(paths, &mut inst, p)?;
        let game_dir = inst.game_dir(paths);
        let mut files = BTreeMap::new();
        let mut downloads = vec![];
        let mut blocked = vec![];
        for f in &infos {
            let name = f["fileName"].as_str().unwrap_or_default();
            if !valid_filename(name) {
                continue;
            }
            let folder = match classes.get(&f["modId"].as_u64().unwrap_or(0)).copied() {
                Some(CLASS_RESOURCE_PACKS) => "resourcepacks",
                Some(CLASS_SHADERS) => "shaderpacks",
                _ => "mods",
            };
            let Some(url) = f["downloadUrl"].as_str().filter(|u| tl_common::valid_url(u)) else {
                blocked.push(name.to_string());
                continue;
            };
            let sha1 = file_sha1(f);
            downloads.push(Download {
                url: url.to_string(),
                path: game_dir.join(folder).join(name),
                sha1: sha1.clone(),
                size: f["fileLength"].as_u64(),
            });
            files.insert(format!("{folder}/{name}"), sha1.unwrap_or_default());
        }
        p.stage(format!("Downloading {} modpack files", downloads.len()));
        net::download_all(downloads, p)?;
        p.stage("Copying modpack settings");
        extract_overrides(zip_path, &format!("{overrides}/"), &game_dir, &mut files)?;
        for name in &blocked {
            p.log(format!("Not downloaded (author blocks outside downloads): {name}"));
        }
        if !blocked.is_empty() {
            p.log(format!("{} files must be downloaded from CurseForge by hand and put in the mods folder.", blocked.len()));
        }
        inst.pack = Some(PackLink {
            server: String::new(),
            pack_id: format!("curseforge:{}", manifest["name"].as_str().unwrap_or("pack")),
            version: 0,
            files,
        });
        inst.save(paths)
    })();
    if let Err(e) = result {
        let _ = instance::delete(paths, &inst);
        return Err(e);
    }
    Ok(inst)
}
