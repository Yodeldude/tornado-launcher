//! Minecraft versions: listing, installing (client, libraries, assets) and
//! Mojang's Java runtimes.

use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    net::{self, Download},
    os_name, Paths, Progress,
};

const VERSION_MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const JAVA_MANIFEST: &str = "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";
const RESOURCES: &str = "https://resources.download.minecraft.net";
const LIBRARIES: &str = "https://libraries.minecraft.net/";

#[derive(Clone, Debug, Deserialize)]
pub struct VersionEntry {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
    #[serde(rename = "releaseTime", default)]
    pub release_time: String,
}

#[derive(Deserialize)]
struct VersionManifest {
    versions: Vec<VersionEntry>,
}

/// All Minecraft versions, newest first.
pub fn version_list() -> Result<Vec<VersionEntry>> {
    let m: VersionManifest = net::get_json(VERSION_MANIFEST).context("could not load the Minecraft version list")?;
    Ok(m.versions)
}

pub fn version_json_path(paths: &Paths, id: &str) -> PathBuf {
    paths.versions().join(id).join(format!("{id}.json"))
}

pub fn version_jar_path(paths: &Paths, id: &str) -> PathBuf {
    paths.versions().join(id).join(format!("{id}.jar"))
}

pub fn natives_dir(paths: &Paths, id: &str) -> PathBuf {
    paths.versions().join(id).join("natives")
}

/// Reads one version file from disk, fetching it from Mojang if it is a
/// vanilla version that has not been downloaded yet.
fn read_single(paths: &Paths, id: &str) -> Result<Value> {
    let path = version_json_path(paths, id);
    if !path.exists() {
        let list = version_list()?;
        let entry = list
            .iter()
            .find(|v| v.id == id)
            .ok_or_else(|| anyhow!("Minecraft version {id} does not exist"))?;
        let text = net::get_text(&entry.url)?;
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, text)?;
    }
    let raw = fs::read(&path)?;
    serde_json::from_slice(&raw).with_context(|| format!("{} is not valid JSON", path.display()))
}

fn concat_arrays(parent: Option<&Value>, child: Option<&Value>) -> Option<Value> {
    let mut out = vec![];
    for v in [parent, child].into_iter().flatten() {
        if let Some(a) = v.as_array() {
            out.extend(a.iter().cloned());
        }
    }
    if out.is_empty() { None } else { Some(Value::Array(out)) }
}

/// Loads a version and folds in everything it inherits from. Child values
/// win; libraries list the child's first so they take priority.
pub fn load_version(paths: &Paths, id: &str) -> Result<Value> {
    let mut chain = vec![];
    let mut cur = id.to_string();
    loop {
        if chain.len() > 8 {
            bail!("version {id} has an inheritance loop");
        }
        let v = read_single(paths, &cur)?;
        let parent = v.get("inheritsFrom").and_then(|p| p.as_str()).map(String::from);
        chain.push(v);
        match parent {
            Some(p) => cur = p,
            None => break,
        }
    }
    // Start from the root (vanilla) and apply each child on top.
    let mut merged = chain.pop().unwrap();
    while let Some(child) = chain.pop() {
        let base = merged.as_object().cloned().unwrap_or_default();
        let mut out = base.clone();
        for (k, v) in child.as_object().cloned().unwrap_or_default() {
            match k.as_str() {
                "libraries" => {
                    let mut libs = v.as_array().cloned().unwrap_or_default();
                    libs.extend(base.get("libraries").and_then(|l| l.as_array()).cloned().unwrap_or_default());
                    out.insert(k, Value::Array(libs));
                }
                "arguments" => {
                    let mut args = serde_json::Map::new();
                    for key in ["game", "jvm"] {
                        let p = base.get("arguments").and_then(|a| a.get(key));
                        if let Some(a) = concat_arrays(p, v.get(key)) {
                            args.insert(key.into(), a);
                        }
                    }
                    out.insert(k, Value::Object(args));
                }
                "inheritsFrom" => {}
                _ => {
                    out.insert(k, v);
                }
            }
        }
        merged = Value::Object(out);
    }
    if let Some(o) = merged.as_object_mut() {
        o.insert("id".into(), Value::String(id.to_string()));
    }
    Ok(merged)
}

/// The vanilla version at the bottom of the inheritance chain.
pub fn root_version(paths: &Paths, id: &str) -> Result<String> {
    let mut cur = id.to_string();
    for _ in 0..8 {
        match read_single(paths, &cur)?.get("inheritsFrom").and_then(|p| p.as_str()) {
            Some(p) => cur = p.to_string(),
            None => return Ok(cur),
        }
    }
    bail!("version {id} has an inheritance loop")
}

/// Evaluates Mojang's allow/disallow rules. `features` lists the launcher
/// features that are switched on (none, at the moment).
pub fn rules_allow(rules: Option<&Value>, features: &[&str]) -> bool {
    let Some(rules) = rules.and_then(|r| r.as_array()) else { return true };
    let mut allowed = false;
    for rule in rules {
        let mut applies = true;
        if let Some(os) = rule.get("os") {
            if let Some(name) = os.get("name").and_then(|n| n.as_str()) {
                applies &= name == os_name();
            }
            if let Some(arch) = os.get("arch").and_then(|n| n.as_str()) {
                let ours = if cfg!(target_arch = "x86") { "x86" } else { std::env::consts::ARCH };
                applies &= arch == ours;
            }
        }
        if let Some(feats) = rule.get("features").and_then(|f| f.as_object()) {
            for (name, want) in feats {
                let on = features.contains(&name.as_str());
                applies &= want.as_bool().unwrap_or(true) == on;
            }
        }
        if applies {
            allowed = rule.get("action").and_then(|a| a.as_str()) == Some("allow");
        }
    }
    allowed
}

/// `group:artifact:version[:classifier][@ext]` to a repository path.
pub fn maven_path(name: &str) -> Option<String> {
    let (coords, ext) = match name.split_once('@') {
        Some((c, e)) => (c, e),
        None => (name, "jar"),
    };
    let parts: Vec<&str> = coords.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let (group, artifact, version) = (parts[0], parts[1], parts[2]);
    let classifier = parts.get(3).map(|c| format!("-{c}")).unwrap_or_default();
    Some(format!(
        "{}/{artifact}/{version}/{artifact}-{version}{classifier}.{ext}",
        group.replace('.', "/")
    ))
}

/// `group:artifact[:classifier]`, used to drop duplicate libraries.
fn library_key(name: &str) -> String {
    let coords = name.split('@').next().unwrap_or(name);
    let parts: Vec<&str> = coords.split(':').collect();
    match parts.len() {
        0..=2 => name.to_string(),
        3 => format!("{}:{}", parts[0], parts[1]),
        _ => format!("{}:{}:{}", parts[0], parts[1], parts[3]),
    }
}

#[derive(Clone, Debug)]
pub struct LibFile {
    /// Path under the libraries folder.
    pub rel: String,
    pub url: Option<String>,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    /// Old-style native bundle that must be unpacked before launch.
    pub extract: bool,
    pub exclude: Vec<String>,
}

/// Every library file this version needs on this system, in classpath order.
pub fn libraries(version: &Value) -> Vec<LibFile> {
    let mut out = vec![];
    let mut seen = HashSet::new();
    let Some(libs) = version.get("libraries").and_then(|l| l.as_array()) else { return out };
    for lib in libs {
        if !rules_allow(lib.get("rules"), &[]) {
            continue;
        }
        // Very old Forge profiles mark server-only libraries this way.
        if lib.get("clientreq").and_then(|c| c.as_bool()) == Some(false) {
            continue;
        }
        let name = lib.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let downloads = lib.get("downloads");

        let native_key = lib
            .get("natives")
            .and_then(|n| n.get(os_name()))
            .and_then(|k| k.as_str())
            .map(|k| k.replace("${arch}", if cfg!(target_pointer_width = "64") { "64" } else { "32" }));

        if let Some(classifier) = &native_key {
            let exclude = lib
                .get("extract")
                .and_then(|e| e.get("exclude"))
                .and_then(|e| e.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            if let Some(c) = downloads.and_then(|d| d.get("classifiers")).and_then(|c| c.get(classifier)) {
                if let Some(rel) = c.get("path").and_then(|p| p.as_str()) {
                    out.push(LibFile {
                        rel: rel.to_string(),
                        url: c.get("url").and_then(|u| u.as_str()).map(String::from),
                        sha1: c.get("sha1").and_then(|u| u.as_str()).map(String::from),
                        size: c.get("size").and_then(|u| u.as_u64()),
                        extract: true,
                        exclude,
                    });
                }
            } else if let Some(rel) = maven_path(&format!("{name}:{classifier}")) {
                let base = lib.get("url").and_then(|u| u.as_str()).unwrap_or(LIBRARIES);
                out.push(LibFile { url: Some(format!("{base}{rel}")), rel, sha1: None, size: None, extract: true, exclude });
            }
        }

        // The main jar. Libraries that only carry natives have no artifact.
        let artifact = downloads.and_then(|d| d.get("artifact"));
        let has_classifiers = downloads.and_then(|d| d.get("classifiers")).is_some();
        if artifact.is_none() && has_classifiers {
            continue;
        }
        if !seen.insert(library_key(name)) {
            continue;
        }
        if let Some(a) = artifact {
            let rel = a
                .get("path")
                .and_then(|p| p.as_str())
                .map(String::from)
                .or_else(|| maven_path(name));
            let Some(rel) = rel else { continue };
            let url = a.get("url").and_then(|u| u.as_str()).filter(|u| !u.is_empty()).map(String::from);
            out.push(LibFile {
                rel,
                url,
                sha1: a.get("sha1").and_then(|u| u.as_str()).map(String::from),
                size: a.get("size").and_then(|u| u.as_u64()),
                extract: false,
                exclude: vec![],
            });
        } else if native_key.is_none() || downloads.is_none() {
            let Some(rel) = maven_path(name) else { continue };
            let base = match lib.get("url").and_then(|u| u.as_str()) {
                Some("") => None,
                Some(u) => Some(fix_repo(u)),
                None => Some(LIBRARIES.to_string()),
            };
            // Legacy native-only entries (no downloads block) have no main jar.
            if native_key.is_some() {
                continue;
            }
            out.push(LibFile {
                url: base.map(|b| format!("{b}{rel}")),
                rel,
                sha1: lib.get("sha1").and_then(|u| u.as_str()).map(String::from),
                size: None,
                extract: false,
                exclude: vec![],
            });
        }
    }
    out
}

/// Old profiles point at repository addresses that have since moved.
fn fix_repo(url: &str) -> String {
    let mut u = url.replace("http://", "https://");
    if u.contains("files.minecraftforge.net/maven") {
        u = "https://maven.minecraftforge.net/".into();
    }
    if !u.ends_with('/') {
        u.push('/');
    }
    u
}

fn extract_natives(jar: &Path, dest: &Path, exclude: &[String]) -> Result<()> {
    fs::create_dir_all(dest)?;
    let mut zip = zip::ZipArchive::new(fs::File::open(jar)?)
        .with_context(|| format!("{} is not a valid jar", jar.display()))?;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i)?;
        let Some(name) = f.enclosed_name() else { continue };
        let name_str = name.to_string_lossy().replace('\\', "/");
        if f.is_dir() || name_str.starts_with("META-INF/") || exclude.iter().any(|e| name_str.starts_with(e.as_str())) {
            continue;
        }
        let target = dest.join(&name);
        if target.exists() {
            continue;
        }
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut out = fs::File::create(&target)?;
        std::io::copy(&mut f, &mut out)?;
    }
    Ok(())
}

/// Downloads everything needed to run `id`: version files, client jar,
/// libraries, natives and assets. Safe to call again; present files are kept.
pub fn install(paths: &Paths, id: &str, p: &Progress) -> Result<Value> {
    p.stage(format!("Preparing Minecraft {id}"));
    let version = load_version(paths, id)?;
    let root = root_version(paths, id)?;

    // Client jar. It belongs to the vanilla version; loader versions get a
    // copy under their own name, which is what the official launcher does.
    let root_json = read_single(paths, &root)?;
    let client = root_json
        .get("downloads")
        .and_then(|d| d.get("client"))
        .ok_or_else(|| anyhow!("version {root} has no client download"))?;
    let root_jar = version_jar_path(paths, &root);
    p.stage("Downloading the game");
    let client_dl = Download {
        url: client["url"].as_str().unwrap_or_default().to_string(),
        path: root_jar.clone(),
        sha1: client.get("sha1").and_then(|s| s.as_str()).map(String::from),
        size: client.get("size").and_then(|s| s.as_u64()),
    };
    net::download_all(vec![client_dl], p)?;
    if root != id {
        let own = version_jar_path(paths, id);
        let same = fs::metadata(&own).map(|m| m.len()).ok() == fs::metadata(&root_jar).map(|m| m.len()).ok();
        if !same {
            fs::copy(&root_jar, &own)?;
        }
    }

    // Libraries.
    p.stage("Downloading libraries");
    let libs = libraries(&version);
    let lib_root = paths.libraries();
    let mut downloads = vec![];
    for l in &libs {
        if let Some(url) = &l.url {
            downloads.push(Download {
                url: url.clone(),
                path: lib_root.join(&l.rel),
                sha1: l.sha1.clone(),
                size: l.size,
            });
        }
    }
    net::download_all(downloads, p)?;
    for l in libs.iter().filter(|l| l.url.is_none()) {
        if !lib_root.join(&l.rel).exists() {
            bail!("library {} is missing and has no download link; reinstall the mod loader", l.rel);
        }
    }

    // Old versions ship natives inside jars that must be unpacked.
    let natives = natives_dir(paths, id);
    fs::create_dir_all(&natives)?;
    for l in libs.iter().filter(|l| l.extract) {
        extract_natives(&lib_root.join(&l.rel), &natives, &l.exclude)?;
    }

    install_assets(paths, &version, p)?;
    Ok(version)
}

fn install_assets(paths: &Paths, version: &Value, p: &Progress) -> Result<()> {
    let Some(index) = version.get("assetIndex") else { return Ok(()) };
    let index_id = index["id"].as_str().unwrap_or("legacy");
    let index_path = paths.assets().join("indexes").join(format!("{index_id}.json"));
    p.stage("Downloading assets");
    net::download(
        &Download {
            url: index["url"].as_str().unwrap_or_default().to_string(),
            path: index_path.clone(),
            sha1: index.get("sha1").and_then(|s| s.as_str()).map(String::from),
            size: index.get("size").and_then(|s| s.as_u64()),
        },
        p,
    )?;
    let idx: Value = serde_json::from_slice(&fs::read(&index_path)?)?;
    let objects = idx.get("objects").and_then(|o| o.as_object()).cloned().unwrap_or_default();
    let obj_dir = paths.assets().join("objects");
    let mut seen = HashSet::new();
    let mut downloads = vec![];
    for (_, o) in &objects {
        let Some(hash) = o.get("hash").and_then(|h| h.as_str()) else { continue };
        if hash.len() < 2 || !seen.insert(hash.to_string()) {
            continue;
        }
        downloads.push(Download {
            url: format!("{RESOURCES}/{}/{hash}", &hash[..2]),
            path: obj_dir.join(&hash[..2]).join(hash),
            sha1: Some(hash.to_string()),
            size: o.get("size").and_then(|s| s.as_u64()),
        });
    }
    net::download_all(downloads, p)?;

    // Versions before 1.7.3 read assets by name from a plain folder.
    let is_virtual = idx.get("virtual").and_then(|v| v.as_bool()).unwrap_or(false);
    let to_resources = idx.get("map_to_resources").and_then(|v| v.as_bool()).unwrap_or(false);
    if is_virtual || to_resources {
        copy_named_assets(paths, index_id, &legacy_assets_dir(paths, index_id))?;
    }
    Ok(())
}

/// Copies every asset of an index to `dest` under its real name.
fn copy_named_assets(paths: &Paths, index_id: &str, dest: &Path) -> Result<()> {
    let index_path = paths.assets().join("indexes").join(format!("{index_id}.json"));
    let idx: Value = serde_json::from_slice(&fs::read(index_path)?)?;
    let obj_dir = paths.assets().join("objects");
    for (name, o) in idx.get("objects").and_then(|o| o.as_object()).cloned().unwrap_or_default() {
        let Some(hash) = o.get("hash").and_then(|h| h.as_str()) else { continue };
        if hash.len() < 2 || !tl_common::valid_rel_path(&name) {
            continue;
        }
        let target = dest.join(&name);
        if target.exists() {
            continue;
        }
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::copy(obj_dir.join(&hash[..2]).join(hash), &target)?;
    }
    Ok(())
}

/// Versions before 1.6 load sounds from a `resources` folder in the game
/// directory. Fills it in when the asset index asks for that.
pub fn prepare_game_resources(paths: &Paths, index_id: &str, game_dir: &Path) -> Result<()> {
    let index_path = paths.assets().join("indexes").join(format!("{index_id}.json"));
    let wants = fs::read(index_path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| v.get("map_to_resources").and_then(|b| b.as_bool()))
        .unwrap_or(false);
    if wants {
        copy_named_assets(paths, index_id, &game_dir.join("resources"))?;
    }
    Ok(())
}

pub fn legacy_assets_dir(paths: &Paths, index_id: &str) -> PathBuf {
    paths.assets().join("virtual").join(index_id)
}

/// True when the asset index says the game expects a plain assets folder.
pub fn uses_legacy_assets(paths: &Paths, index_id: &str) -> bool {
    let path = paths.assets().join("indexes").join(format!("{index_id}.json"));
    fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .map(|v| {
            v.get("virtual").and_then(|b| b.as_bool()).unwrap_or(false)
                || v.get("map_to_resources").and_then(|b| b.as_bool()).unwrap_or(false)
        })
        .unwrap_or(false)
}

fn java_os_key() -> Result<&'static str> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux",
        ("linux", "x86") => "linux-i386",
        ("windows", "x86_64") => "windows-x64",
        ("windows", "x86") => "windows-x86",
        ("windows", "aarch64") => "windows-arm64",
        ("macos", "x86_64") => "mac-os",
        ("macos", "aarch64") => "mac-os-arm64",
        (os, arch) => bail!("Mojang has no Java download for {os} {arch}; set a Java path in Settings"),
    })
}

fn java_binary(dir: &Path) -> PathBuf {
    if cfg!(target_os = "windows") {
        dir.join("bin").join("javaw.exe")
    } else if cfg!(target_os = "macos") {
        dir.join("jre.bundle/Contents/Home/bin/java")
    } else {
        dir.join("bin").join("java")
    }
}

/// The Java runtime a version asks for, such as `java-runtime-delta`.
pub fn java_component(version: &Value) -> String {
    version
        .get("javaVersion")
        .and_then(|j| j.get("component"))
        .and_then(|c| c.as_str())
        .unwrap_or("jre-legacy")
        .to_string()
}

/// Downloads Mojang's Java runtime `component` if needed and returns the
/// path of its `java` program.
pub fn ensure_java(paths: &Paths, component: &str, p: &Progress) -> Result<PathBuf> {
    let dir = paths.runtimes().join(component);
    let marker = dir.join(".complete");
    let bin = java_binary(&dir);
    if marker.exists() && bin.exists() {
        return Ok(bin);
    }
    p.stage(format!("Downloading Java ({component})"));
    let all: Value = net::get_json(JAVA_MANIFEST).context("could not load the Java runtime list")?;
    let os = java_os_key()?;
    let manifest_url = all
        .get(os)
        .and_then(|o| o.get(component))
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("manifest"))
        .and_then(|m| m.get("url"))
        .and_then(|u| u.as_str())
        .ok_or_else(|| anyhow!("Mojang has no {component} Java for this system; set a Java path in Settings"))?;
    let manifest: Value = net::get_json(manifest_url)?;
    let files = manifest.get("files").and_then(|f| f.as_object()).cloned().unwrap_or_default();
    let mut downloads = vec![];
    let mut executables = vec![];
    let mut links = vec![];
    for (name, f) in &files {
        if !tl_common::valid_rel_path(name) {
            continue;
        }
        let target = dir.join(name);
        match f.get("type").and_then(|t| t.as_str()) {
            Some("directory") => fs::create_dir_all(&target)?,
            Some("file") => {
                let Some(raw) = f.get("downloads").and_then(|d| d.get("raw")) else { continue };
                downloads.push(Download {
                    url: raw["url"].as_str().unwrap_or_default().to_string(),
                    path: target.clone(),
                    sha1: raw.get("sha1").and_then(|s| s.as_str()).map(String::from),
                    size: raw.get("size").and_then(|s| s.as_u64()),
                });
                if f.get("executable").and_then(|e| e.as_bool()).unwrap_or(false) {
                    executables.push(target);
                }
            }
            Some("link") => {
                if let Some(t) = f.get("target").and_then(|t| t.as_str()) {
                    links.push((target, t.to_string()));
                }
            }
            _ => {}
        }
    }
    net::download_all(downloads, p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for e in &executables {
            fs::set_permissions(e, fs::Permissions::from_mode(0o755))?;
        }
        for (link, target) in &links {
            if let Some(d) = link.parent() {
                fs::create_dir_all(d)?;
            }
            let _ = fs::remove_file(link);
            std::os::unix::fs::symlink(target, link)?;
        }
    }
    #[cfg(not(unix))]
    let _ = (&executables, &links);
    if !bin.exists() {
        bail!("the Java download finished but {} is missing", bin.display());
    }
    fs::write(&marker, component)?;
    Ok(bin)
}

/// Reads one small text file out of a zip or jar.
pub fn read_zip_entry(zip_path: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    let mut zip = zip::ZipArchive::new(fs::File::open(zip_path)?)?;
    let result = match zip.by_name(name) {
        Ok(mut f) => {
            let mut buf = vec![];
            f.read_to_end(&mut buf)?;
            Some(buf)
        }
        Err(zip::result::ZipError::FileNotFound) => None,
        Err(e) => return Err(e.into()),
    };
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maven() {
        assert_eq!(maven_path("org.ow2.asm:asm:9.6").unwrap(), "org/ow2/asm/asm/9.6/asm-9.6.jar");
        assert_eq!(
            maven_path("org.lwjgl:lwjgl:3.3.1:natives-linux").unwrap(),
            "org/lwjgl/lwjgl/3.3.1/lwjgl-3.3.1-natives-linux.jar"
        );
        assert_eq!(maven_path("a.b:c:1@zip").unwrap(), "a/b/c/1/c-1.zip");
    }

    #[test]
    fn rules() {
        let other = if os_name() == "linux" { "osx" } else { "linux" };
        assert!(rules_allow(None, &[]));
        assert!(rules_allow(Some(&json!([{"action":"allow","os":{"name":os_name()}}])), &[]));
        assert!(!rules_allow(Some(&json!([{"action":"allow","os":{"name":other}}])), &[]));
        assert!(!rules_allow(Some(&json!([{"action":"allow"},{"action":"disallow","os":{"name":os_name()}}])), &[]));
        assert!(!rules_allow(Some(&json!([{"action":"allow","features":{"is_demo_user":true}}])), &[]));
    }

    #[test]
    fn child_library_wins() {
        let v = json!({"libraries":[
            {"name":"org.ow2.asm:asm:9.9","url":"https://maven.fabricmc.net/"},
            {"name":"org.ow2.asm:asm:9.6","downloads":{"artifact":{"path":"org/ow2/asm/asm/9.6/asm-9.6.jar","url":"https://x/y.jar","sha1":"a","size":1}}}
        ]});
        let libs = libraries(&v);
        assert_eq!(libs.len(), 1);
        assert_eq!(libs[0].rel, "org/ow2/asm/asm/9.9/asm-9.9.jar");
        assert_eq!(libs[0].url.as_deref(), Some("https://maven.fabricmc.net/org/ow2/asm/asm/9.9/asm-9.9.jar"));
    }
}
