//! Modrinth: search, project files, hash lookup and `.mrpack` modpacks.

use std::{collections::{BTreeMap, HashMap}, fs, io::Read, path::Path, time::Duration};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use tl_common::{valid_rel_path, valid_sha1, Loader};

use crate::{
    instance::{self, Instance, PackLink},
    net::{self, Download},
    sites::{Hit, Kind, Site, SiteFile},
    Paths, Progress,
};

const API: &str = "https://api.modrinth.com/v2";

/// Hosts a `.mrpack` may download from, as set by the format.
const PACK_HOSTS: [&str; 4] = ["cdn.modrinth.com", "github.com", "raw.githubusercontent.com", "gitlab.com"];

pub fn search(query: &str, kind: Kind, mc: Option<&str>, loader: Option<Loader>) -> Result<Vec<Hit>> {
    let project_type = match kind {
        Kind::Mod => "mod",
        Kind::Modpack => "modpack",
        Kind::ResourcePack => "resourcepack",
        Kind::Shader => "shader",
        Kind::Plugin => "plugin",
        Kind::ServerMod => "mod",
        Kind::World => bail!("Modrinth has no worlds. Choose CurseForge to find worlds."),
    };
    let mut facets = vec![json!([format!("project_type:{project_type}")])];
    if let Some(mc) = mc.filter(|m| !m.is_empty()) {
        facets.push(json!([format!("versions:{mc}")]));
    }
    if let Some(l) = loader.filter(|l| *l != Loader::Vanilla && matches!(kind, Kind::Mod | Kind::ServerMod)) {
        facets.push(json!([format!("categories:{}", l.slug())]));
    }
    if kind == Kind::ServerMod {
        // Leaves out mods that only do something in the game client.
        facets.push(json!(["server_side:required", "server_side:optional"]));
    }
    let resp = net::client()
        .get(format!("{API}/search"))
        .query(&[("query", query), ("limit", "40"), ("facets", &Value::Array(facets).to_string())])
        .timeout(Duration::from_secs(30))
        .send()?;
    let body: Value = net::ok(resp)?.json()?;
    Ok(body["hits"]
        .as_array()
        .map(|hits| {
            hits.iter()
                .map(|h| Hit {
                    site: Site::Modrinth,
                    id: h["project_id"].as_str().unwrap_or_default().to_string(),
                    title: h["title"].as_str().unwrap_or_default().to_string(),
                    description: h["description"].as_str().unwrap_or_default().to_string(),
                    author: h["author"].as_str().unwrap_or_default().to_string(),
                    downloads: h["downloads"].as_u64().unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default())
}

/// Server software whose plugins are interchangeable for our purposes.
pub fn plugin_loaders() -> Value {
    json!(["paper", "purpur", "folia", "spigot", "bukkit"])
}

pub fn files(project: &str, kind: Kind, mc: Option<&str>, loader: Option<Loader>) -> Result<Vec<SiteFile>> {
    let mut query: Vec<(&str, String)> = vec![];
    if kind == Kind::Plugin {
        // Some projects ship a mod and a plugin; only the plugin fits.
        query.push(("loaders", plugin_loaders().to_string()));
    }
    if let Some(mc) = mc.filter(|m| !m.is_empty()) {
        query.push(("game_versions", json!([mc]).to_string()));
    }
    if let Some(l) = loader.filter(|l| *l != Loader::Vanilla) {
        // Quilt can load Fabric mods.
        let list = if l == Loader::Quilt { json!(["quilt", "fabric"]) } else { json!([l.slug()]) };
        query.push(("loaders", list.to_string()));
    }
    let resp = net::client()
        .get(format!("{API}/project/{project}/version"))
        .query(&query)
        .timeout(Duration::from_secs(30))
        .send()?;
    let body: Value = net::ok(resp)?.json()?;
    let mut out = vec![];
    for v in body.as_array().cloned().unwrap_or_default() {
        let files = v["files"].as_array().cloned().unwrap_or_default();
        let Some(f) = files.iter().find(|f| f["primary"].as_bool() == Some(true)).or(files.first()) else { continue };
        out.push(SiteFile {
            site: Site::Modrinth,
            title: format!(
                "{} ({})",
                v["version_number"].as_str().unwrap_or_default(),
                v["loaders"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default()
            ),
            file_name: f["filename"].as_str().unwrap_or_default().to_string(),
            url: f["url"].as_str().map(String::from),
            sha1: f["hashes"]["sha1"].as_str().map(String::from),
            size: f["size"].as_u64().unwrap_or(0),
            game_versions: v["game_versions"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
        });
    }
    Ok(out)
}

/// For mod files given by SHA-1, finds the newest version that fits the
/// Minecraft version and loader. Returns the hashes Modrinth recognises,
/// and a newer file for those that have one.
pub fn newer_versions(sha1s: &[String], mc: &str, loader: Option<Loader>) -> Result<(std::collections::HashSet<String>, Vec<(String, crate::updates::Newer)>)> {
    // No loader means the files are server plugins.
    let loaders = match loader {
        None => plugin_loaders(),
        Some(Loader::Quilt) => json!(["quilt", "fabric"]),
        Some(Loader::Vanilla) => json!([]),
        Some(l) => json!([l.slug()]),
    };
    let mut known = std::collections::HashSet::new();
    let mut out = vec![];
    for chunk in sha1s.chunks(250) {
        let post = |path: &str, body: Value| -> Result<Value> {
            let resp = net::client().post(format!("{API}{path}")).json(&body).timeout(Duration::from_secs(60)).send()?;
            Ok(net::ok(resp)?.json()?)
        };
        let current = post("/version_files", json!({"hashes": chunk, "algorithm": "sha1"}))?;
        let latest = post("/version_files/update", json!({"hashes": chunk, "algorithm": "sha1", "loaders": loaders, "game_versions": [mc]}))?;
        for (hash, now) in current.as_object().cloned().unwrap_or_default() {
            known.insert(hash.clone());
            let new = &latest[&hash];
            let (Some(new_id), Some(new_date)) = (new["id"].as_str(), new["date_published"].as_str()) else { continue };
            // Only a different version that was published later counts.
            if Some(new_id) == now["id"].as_str() || new_date <= now["date_published"].as_str().unwrap_or("") {
                continue;
            }
            let files = new["files"].as_array().cloned().unwrap_or_default();
            let Some(f) = files.iter().find(|f| f["primary"].as_bool() == Some(true)).or(files.first()) else { continue };
            let (Some(url), Some(name)) = (f["url"].as_str(), f["filename"].as_str()) else { continue };
            if !host_allowed(url) {
                continue;
            }
            out.push((
                hash,
                crate::updates::Newer {
                    file_name: name.to_string(),
                    version: new["version_number"].as_str().unwrap_or_default().to_string(),
                    channel: new["version_type"].as_str().unwrap_or("release").to_string(),
                    old_channel: now["version_type"].as_str().unwrap_or("release").to_string(),
                    url: url.to_string(),
                    sha1: f["hashes"]["sha1"].as_str().map(String::from),
                    size: f["size"].as_u64().unwrap_or(0),
                    site: Site::Modrinth,
                },
            ));
        }
    }
    Ok((known, out))
}

/// Asks Modrinth which of these SHA-1 hashes it hosts. Returns hash to link.
pub fn lookup_hashes(sha1s: &[String]) -> Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    for chunk in sha1s.chunks(250) {
        let resp = net::client()
            .post(format!("{API}/version_files"))
            .json(&json!({"hashes": chunk, "algorithm": "sha1"}))
            .timeout(Duration::from_secs(60))
            .send()?;
        let body: Value = net::ok(resp)?.json()?;
        for (hash, version) in body.as_object().cloned().unwrap_or_default() {
            let Some(files) = version["files"].as_array() else { continue };
            if let Some(url) = files
                .iter()
                .find(|f| f["hashes"]["sha1"].as_str() == Some(hash.as_str()))
                .and_then(|f| f["url"].as_str())
            {
                out.insert(hash, url.to_string());
            }
        }
    }
    Ok(out)
}

fn host_allowed(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .map(|host| PACK_HOSTS.contains(&host))
        .unwrap_or(false)
}

/// Copies an `overrides` folder out of a pack zip into the game folder.
pub fn extract_overrides(zip_path: &Path, prefix: &str, game_dir: &Path, written: &mut BTreeMap<String, String>) -> Result<()> {
    let mut zip = zip::ZipArchive::new(fs::File::open(zip_path)?)?;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i)?;
        if f.is_dir() {
            continue;
        }
        let name = f.name().replace('\\', "/");
        let Some(rel) = name.strip_prefix(prefix) else { continue };
        if !valid_rel_path(rel) {
            continue;
        }
        let target = game_dir.join(rel);
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut data = vec![];
        f.read_to_end(&mut data)?;
        fs::write(&target, &data)?;
        use sha1::{Digest, Sha1};
        written.insert(rel.to_string(), hex::encode(Sha1::digest(&data)));
    }
    Ok(())
}

/// Installs a Modrinth modpack file as a new instance.
pub fn install_mrpack(paths: &Paths, mrpack: &Path, name: Option<&str>, p: &Progress) -> Result<Instance> {
    p.stage("Reading the modpack");
    let raw = crate::mojang::read_zip_entry(mrpack, "modrinth.index.json")
        .context("this is not a valid .mrpack file")?
        .ok_or_else(|| anyhow!("this is not a Modrinth modpack (no modrinth.index.json)"))?;
    let index: Value = serde_json::from_slice(&raw)?;
    if index["game"].as_str().unwrap_or("minecraft") != "minecraft" {
        bail!("this modpack is not for Minecraft");
    }
    let deps = &index["dependencies"];
    let mc = deps["minecraft"].as_str().ok_or_else(|| anyhow!("the modpack names no Minecraft version"))?;
    let (loader, loader_version) = if let Some(v) = deps["fabric-loader"].as_str() {
        (Loader::Fabric, v.to_string())
    } else if let Some(v) = deps["quilt-loader"].as_str() {
        (Loader::Quilt, v.to_string())
    } else if let Some(v) = deps["neoforge"].as_str() {
        (Loader::NeoForge, v.to_string())
    } else if let Some(v) = deps["forge"].as_str() {
        (Loader::Forge, crate::loaders::resolve_forge(mc, v))
    } else {
        (Loader::Vanilla, String::new())
    };
    let pack_name = name.map(String::from).unwrap_or_else(|| index["name"].as_str().unwrap_or("Modpack").to_string());

    let mut downloads = vec![];
    let mut planned = vec![];
    for f in index["files"].as_array().cloned().unwrap_or_default() {
        if f["env"]["client"].as_str() == Some("unsupported") {
            continue;
        }
        let path = f["path"].as_str().unwrap_or_default().replace('\\', "/");
        let sha1 = f["hashes"]["sha1"].as_str().unwrap_or_default().to_string();
        if !valid_rel_path(&path) || !valid_sha1(&sha1) {
            bail!("the modpack lists an unsafe file: {path}");
        }
        let url = f["downloads"]
            .as_array()
            .and_then(|a| a.iter().filter_map(|u| u.as_str()).find(|u| host_allowed(u)))
            .ok_or_else(|| anyhow!("no allowed download link for {path}"))?
            .to_string();
        planned.push((path, sha1, url, f["fileSize"].as_u64()));
    }

    let mut inst = instance::create(paths, &pack_name, mc, loader, &loader_version)?;
    let result = (|| -> Result<()> {
        instance::install(paths, &mut inst, p)?;
        let game_dir = inst.game_dir(paths);
        let mut files = BTreeMap::new();
        for (path, sha1, url, size) in planned {
            downloads.push(Download { url, path: game_dir.join(&path), sha1: Some(sha1.clone()), size });
            files.insert(path, sha1);
        }
        p.stage(format!("Downloading {} modpack files", downloads.len()));
        net::download_all(downloads, p)?;
        p.stage("Copying modpack settings");
        extract_overrides(mrpack, "overrides/", &game_dir, &mut files)?;
        extract_overrides(mrpack, "client-overrides/", &game_dir, &mut files)?;
        inst.pack = Some(PackLink {
            server: String::new(),
            pack_id: format!("modrinth:{}", index["name"].as_str().unwrap_or("pack")),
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
