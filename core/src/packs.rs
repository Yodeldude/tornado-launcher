//! Client for the pack server: custom modpacks and the mod library.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use tl_common::*;

use crate::{
    instance::{self, Instance, PackLink},
    net::{self, Download},
    sites, Paths, Progress,
};

/// Folders and files never offered for upload: worlds, logs, caches and
/// anything personal.
const NEVER_UPLOAD: [&str; 16] = [
    "saves", "logs", "crash-reports", "screenshots", "backups", "downloads", "versions", "libraries",
    "assets", "natives", "usercache.json", "usernamecache.json", "command_history.txt", "debug",
    "replay_recordings", "schematics",
];

/// Top-level entries ticked by default when uploading a pack.
const UPLOAD_BY_DEFAULT: [&str; 8] =
    ["mods", "config", "resourcepacks", "shaderpacks", "kubejs", "defaultconfigs", "scripts", "datapacks"];

/// Files players change themselves. An update only replaces these when the
/// player has not touched them since the pack put them there.
fn user_editable(path: &str) -> bool {
    path.starts_with("config/")
        || path.starts_with("defaultconfigs/")
        || matches!(path, "options.txt" | "optionsof.txt" | "optionsshaders.txt" | "servers.dat")
}

#[derive(Clone, Debug)]
pub struct Server {
    pub base: String,
    pub password: String,
    /// Player name sent along with uploads; empty for none.
    pub uploader: String,
}

impl Server {
    pub fn new(url: &str, password: &str) -> Result<Server> {
        let base = url.trim().trim_end_matches('/').to_string();
        if base.is_empty() {
            bail!("set the pack server address in Settings first");
        }
        if !(base.starts_with("https://") || base.starts_with("http://")) {
            bail!("the pack server address must start with https://");
        }
        Ok(Server { base, password: password.trim().to_string(), uploader: String::new() })
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        net::get_json(&format!("{}{path}", self.base))
    }

    fn need_password(&self) -> Result<&str> {
        if self.password.is_empty() {
            bail!("uploading needs the upload password; add it in Settings");
        }
        Ok(&self.password)
    }

    pub fn info(&self) -> Result<ServerInfo> {
        self.get("/api/info").context("could not reach the pack server")
    }

    /// Checks that the upload password is accepted.
    pub fn check_password(&self) -> Result<()> {
        let resp = net::client()
            .get(format!("{}/api/auth", self.base))
            .bearer_auth(self.need_password()?)
            .timeout(Duration::from_secs(30))
            .send()
            .context("could not reach the pack server")?;
        net::ok(resp).map(|_| ())
    }

    pub fn packs(&self) -> Result<Vec<PackSummary>> {
        self.get("/api/packs").context("could not load the modpack list")
    }

    pub fn manifest(&self, id: &str) -> Result<PackManifest> {
        if !valid_id(id) {
            bail!("bad modpack id");
        }
        self.get(&format!("/api/packs/{id}"))
    }

    pub fn mods(&self) -> Result<Vec<ModEntry>> {
        self.get("/api/mods").context("could not load the mod library")
    }

    pub fn blob_url(&self, sha1: &str) -> String {
        format!("{}/api/blobs/{sha1}", self.base)
    }

    fn missing_blobs(&self, sha1s: Vec<String>) -> Result<Vec<String>> {
        if sha1s.is_empty() {
            return Ok(vec![]);
        }
        let resp = net::client()
            .post(format!("{}/api/blobs/check", self.base))
            .bearer_auth(self.need_password()?)
            .json(&BlobCheck { sha1s })
            .timeout(Duration::from_secs(60))
            .send()?;
        Ok(net::ok(resp)?.json::<BlobMissing>()?.missing)
    }

    /// Uploads one file in chunks small enough for Cloudflare.
    fn upload_blob(&self, path: &Path, sha1: &str, size: u64, p: &Progress) -> Result<()> {
        let pw = self.need_password()?;
        let mut last = anyhow!("upload failed");
        'attempt: for _ in 0..2 {
            let mut f = fs::File::open(path)?;
            let mut offset = 0u64;
            loop {
                p.check()?;
                let mut buf = vec![0u8; UPLOAD_CHUNK.min((size - offset).max(1) as usize)];
                let mut filled = 0;
                while filled < buf.len() {
                    let n = f.read(&mut buf[filled..])?;
                    if n == 0 {
                        break;
                    }
                    filled += n;
                }
                buf.truncate(filled);
                let sent = filled as u64;
                let resp = net::client()
                    .put(format!("{}/api/blobs/{sha1}", self.base))
                    .query(&[("offset", offset.to_string()), ("total", size.to_string())])
                    .bearer_auth(pw)
                    .body(buf)
                    .timeout(Duration::from_secs(900))
                    .send()
                    .map_err(anyhow::Error::from)
                    .and_then(net::ok)
                    .and_then(|r| Ok(r.json::<ChunkResult>()?));
                match resp {
                    Ok(r) => {
                        p.add(sent);
                        offset += sent;
                        if r.complete {
                            return Ok(());
                        }
                        if sent == 0 {
                            last = anyhow!("the file changed while it was being uploaded");
                            continue 'attempt;
                        }
                    }
                    Err(e) => {
                        // Counted bytes of this file are given up; start over.
                        last = e;
                        continue 'attempt;
                    }
                }
            }
        }
        Err(last.context(format!("could not upload {}", path.display())))
    }
}

#[derive(Clone, Debug)]
pub struct UploadChoice {
    pub name: String,
    pub is_dir: bool,
    pub selected: bool,
}

/// Top-level entries of a game folder that can go into a pack.
pub fn upload_choices(game_dir: &Path) -> Vec<UploadChoice> {
    let mut out = vec![];
    if let Ok(rd) = fs::read_dir(game_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || NEVER_UPLOAD.contains(&name.as_str()) || !valid_filename(&name) {
                continue;
            }
            let is_dir = e.path().is_dir();
            out.push(UploadChoice { selected: UPLOAD_BY_DEFAULT.contains(&name.as_str()), name, is_dir });
        }
    }
    out.sort_by(|a, b| b.selected.cmp(&a.selected).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for e in fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        // Hidden entries are caches; disabled mods are not part of the pack.
        if name.starts_with('.') || name.ends_with(".disabled") {
            continue;
        }
        let rel_path = format!("{rel}/{name}");
        if !valid_rel_path(&rel_path) {
            continue;
        }
        let path = e.path();
        if path.is_dir() {
            walk(&path, &rel_path, out)?;
        } else if path.is_file() {
            out.push((rel_path, path));
        }
    }
    Ok(())
}

pub struct UploadResult {
    pub summary: PackSummary,
    /// Files stored as links to a mod site.
    pub linked: usize,
    /// Files sent to the server in this upload.
    pub uploaded: usize,
    /// Files the server already had.
    pub already_there: usize,
}

/// Publishes an instance as a modpack. Files a mod site hosts are stored as
/// links; the rest go to the server one at a time.
#[allow(clippy::too_many_arguments)]
pub fn upload_pack(
    paths: &Paths,
    server: &Server,
    inst: &Instance,
    pack_id: &str,
    name: &str,
    description: &str,
    selected: &[String],
    cf_key: &str,
    p: &Progress,
) -> Result<UploadResult> {
    if !valid_id(pack_id) {
        bail!("the modpack id may only use a-z, 0-9, - and _");
    }
    server.check_password()?;
    let game_dir = inst.game_dir(paths);

    let mut local: Vec<(String, PathBuf)> = vec![];
    for top in selected {
        if !valid_filename(top) {
            continue;
        }
        let path = game_dir.join(top);
        if path.is_dir() {
            walk(&path, top, &mut local)?;
        } else if path.is_file() {
            local.push((top.clone(), path));
        }
    }
    if local.is_empty() {
        bail!("nothing to upload: the selected folders are empty");
    }

    p.stage(format!("Checking {} files", local.len()));
    p.set_total(local.len() as u64);
    let mut hashed: Vec<(PackFile, PathBuf)> = vec![];
    for (rel, path) in local {
        p.check()?;
        let sha1 = net::sha1_file(&path)?;
        let size = fs::metadata(&path)?.len();
        hashed.push((PackFile { path: rel, sha1, size, url: None }, path));
        p.add(1);
    }

    // Only mods, resource packs and shaders can be found on mod sites.
    p.stage("Looking for download links on mod sites");
    let candidates: Vec<(String, &Path)> = hashed
        .iter()
        .filter(|(f, _)| {
            (f.path.ends_with(".jar") || f.path.ends_with(".zip"))
                && ["mods/", "resourcepacks/", "shaderpacks/"].iter().any(|d| f.path.starts_with(d))
        })
        .map(|(f, path)| (f.sha1.clone(), path.as_path()))
        .collect();
    let links = sites::find_links(&candidates, cf_key, p);
    let mut linked = 0;
    for (f, _) in hashed.iter_mut() {
        if let Some(url) = links.get(&f.sha1) {
            f.url = Some(url.clone());
            linked += 1;
        }
    }

    let need: Vec<String> = hashed.iter().filter(|(f, _)| f.url.is_none()).map(|(f, _)| f.sha1.clone()).collect();
    let need_count = need.iter().collect::<HashSet<_>>().len();
    let missing: HashSet<String> = server.missing_blobs(need)?.into_iter().collect();
    let mut to_send: Vec<&(PackFile, PathBuf)> = vec![];
    let mut seen = HashSet::new();
    for item in &hashed {
        if item.0.url.is_none() && missing.contains(&item.0.sha1) && seen.insert(item.0.sha1.clone()) {
            to_send.push(item);
        }
    }
    p.stage(format!("Uploading {} files", to_send.len()));
    p.set_total(to_send.iter().map(|(f, _)| f.size).sum());
    for (f, path) in &to_send {
        p.log(format!("Uploading {}", f.path));
        server.upload_blob(path, &f.sha1, f.size, p)?;
    }
    let uploaded = to_send.len();
    drop(to_send);

    p.stage("Publishing the modpack");
    let manifest = PackManifest {
        id: pack_id.to_string(),
        name: name.trim().to_string(),
        description: description.trim().to_string(),
        version: 0,
        mc_version: inst.mc_version.clone(),
        loader: inst.loader,
        loader_version: inst.loader_version.clone(),
        files: hashed.into_iter().map(|(f, _)| f).collect(),
        updated: 0,
        uploader: Some(server.uploader.trim().to_string()).filter(|u| tl_common::valid_uploader(u)),
    };
    let resp = net::client()
        .put(format!("{}/api/packs/{pack_id}", server.base))
        .bearer_auth(server.need_password()?)
        .json(&manifest)
        .timeout(Duration::from_secs(120))
        .send()?;
    let summary: PackSummary = net::ok(resp)?.json()?;
    Ok(UploadResult { summary, linked, uploaded, already_there: need_count - uploaded })
}

/// Makes the game folder match a pack's file list. `old` is what the last
/// install put in place. Returns the new record of installed files.
pub fn sync_files(
    game_dir: &Path,
    files: &[PackFile],
    old: &BTreeMap<String, String>,
    server: &Server,
    p: &Progress,
) -> Result<BTreeMap<String, String>> {
    p.stage("Checking modpack files");
    let mut record = BTreeMap::new();
    let mut downloads = vec![];
    let mut kept = 0;
    for f in files {
        p.check()?;
        if !valid_rel_path(&f.path) || !valid_sha1(&f.sha1) {
            bail!("the modpack lists an unsafe file: {}", f.path);
        }
        let target = game_dir.join(&f.path);
        record.insert(f.path.clone(), f.sha1.clone());
        if target.is_file() {
            let local = net::sha1_file(&target)?;
            if local == f.sha1 {
                continue;
            }
            // A setting the player changed after the pack installed it.
            if user_editable(&f.path) && old.get(&f.path).is_some_and(|prev| *prev != local) {
                kept += 1;
                continue;
            }
            fs::remove_file(&target)?;
        }
        let url = match &f.url {
            Some(u) if valid_url(u) => u.clone(),
            Some(_) => bail!("the modpack has a bad download link for {}", f.path),
            None => server.blob_url(&f.sha1),
        };
        downloads.push(Download { url, path: target, sha1: Some(f.sha1.clone()), size: Some(f.size) });
    }
    if kept > 0 {
        p.log(format!("Kept {kept} settings files you changed"));
    }
    p.stage(format!("Downloading {} modpack files", downloads.len()));
    net::download_all(downloads, p)?;

    // Remove what the pack no longer ships.
    let mut removed = 0;
    for (path, sha1) in old {
        if record.contains_key(path) || !valid_rel_path(path) {
            continue;
        }
        let target = game_dir.join(path);
        if !target.is_file() {
            continue;
        }
        if user_editable(path) && net::sha1_file(&target).map(|l| l != *sha1).unwrap_or(true) {
            continue;
        }
        fs::remove_file(&target)?;
        removed += 1;
    }
    if removed > 0 {
        p.log(format!("Removed {removed} files the modpack no longer uses"));
    }
    Ok(record)
}

/// Installs a pack from the server as a new instance.
pub fn install_pack(paths: &Paths, server: &Server, pack_id: &str, p: &Progress) -> Result<Instance> {
    p.stage("Loading the modpack");
    let m = server.manifest(pack_id)?;
    let mut inst = instance::create(paths, &m.name, &m.mc_version, m.loader, &m.loader_version)?;
    let result = (|| -> Result<()> {
        instance::install(paths, &mut inst, p)?;
        let files = sync_files(&inst.game_dir(paths), &m.files, &BTreeMap::new(), server, p)?;
        inst.pack = Some(PackLink { server: server.base.clone(), pack_id: m.id.clone(), version: m.version, files });
        inst.save(paths)
    })();
    if let Err(e) = result {
        let _ = instance::delete(paths, &inst);
        return Err(e);
    }
    Ok(inst)
}

/// The newest version on the server when it is newer than the installed one.
pub fn update_available(inst: &Instance) -> Result<Option<u32>> {
    let Some(link) = inst.pack.as_ref().filter(|l| !l.server.is_empty()) else { return Ok(None) };
    let m = Server::new(&link.server, "")?.manifest(&link.pack_id)?;
    Ok((m.version != link.version).then_some(m.version))
}

/// Brings an instance up to the pack's newest version. Returns false when
/// it was already current.
pub fn update_instance(paths: &Paths, inst: &mut Instance, p: &Progress) -> Result<bool> {
    let link = inst
        .pack
        .clone()
        .filter(|l| !l.server.is_empty())
        .ok_or_else(|| anyhow!("this instance is not linked to a modpack on a pack server"))?;
    let server = Server::new(&link.server, "")?;
    p.stage("Checking for modpack updates");
    let m = server.manifest(&link.pack_id)?;
    if m.version == link.version {
        return Ok(false);
    }
    if m.mc_version != inst.mc_version || m.loader != inst.loader || m.loader_version != inst.loader_version {
        inst.mc_version = m.mc_version.clone();
        inst.loader = m.loader;
        inst.loader_version = m.loader_version.clone();
        instance::install(paths, inst, p)?;
    }
    let files = sync_files(&inst.game_dir(paths), &m.files, &link.files, &server, p)?;
    inst.pack = Some(PackLink { server: link.server, pack_id: link.pack_id, version: m.version, files });
    inst.save(paths)?;
    Ok(true)
}

/// Adds one mod to the server's library. A mod found on a mod site is
/// stored as a link; otherwise the file itself is uploaded.
pub fn upload_mod(
    server: &Server,
    path: &Path,
    name: &str,
    mc_version: &str,
    loader: Option<Loader>,
    cf_key: &str,
    p: &Progress,
) -> Result<ModEntry> {
    server.check_password()?;
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| valid_filename(n))
        .context("that file name cannot be used")?
        .to_string();
    p.stage(format!("Checking {filename}"));
    let sha1 = net::sha1_file(path)?;
    let size = fs::metadata(path)?.len();
    let url = sites::find_links(&[(sha1.clone(), path)], cf_key, p).remove(&sha1);
    if url.is_none() && !server.missing_blobs(vec![sha1.clone()])?.is_empty() {
        p.stage(format!("Uploading {filename}"));
        p.set_total(size);
        server.upload_blob(path, &sha1, size, p)?;
    }
    let entry = ModEntry {
        name: if name.trim().is_empty() { filename.trim_end_matches(".jar").to_string() } else { name.trim().to_string() },
        filename,
        sha1,
        size,
        mc_version: mc_version.trim().to_string(),
        loader,
        url,
        uploaded: 0,
    };
    let resp = net::client()
        .put(format!("{}/api/mods", server.base))
        .bearer_auth(server.need_password()?)
        .json(&entry)
        .timeout(Duration::from_secs(60))
        .send()?;
    Ok(net::ok(resp)?.json()?)
}

pub fn delete_mod(server: &Server, sha1: &str) -> Result<()> {
    let resp = net::client()
        .delete(format!("{}/api/mods/{sha1}", server.base))
        .bearer_auth(server.need_password()?)
        .timeout(Duration::from_secs(30))
        .send()?;
    net::ok(resp).map(|_| ())
}

pub fn delete_pack(server: &Server, id: &str) -> Result<()> {
    let resp = net::client()
        .delete(format!("{}/api/packs/{id}", server.base))
        .bearer_auth(server.need_password()?)
        .timeout(Duration::from_secs(30))
        .send()?;
    net::ok(resp).map(|_| ())
}

/// Downloads a mod from the server's library into an instance.
pub fn install_server_mod(paths: &Paths, server: &Server, entry: &ModEntry, inst: &Instance, p: &Progress) -> Result<()> {
    if !valid_filename(&entry.filename) || !valid_sha1(&entry.sha1) {
        bail!("the server sent an unsafe mod entry");
    }
    let url = match &entry.url {
        Some(u) if valid_url(u) => u.clone(),
        Some(_) => bail!("the server sent a bad download link"),
        None => server.blob_url(&entry.sha1),
    };
    let target = inst.game_dir(paths).join("mods").join(&entry.filename);
    if target.exists() {
        fs::remove_file(&target)?;
    }
    p.stage(format!("Downloading {}", entry.filename));
    net::download_all(vec![Download { url, path: target, sha1: Some(entry.sha1.clone()), size: Some(entry.size) }], p)
}
