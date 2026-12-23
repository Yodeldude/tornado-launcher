//! Importing instances made by other launchers.
//!
//! Each launcher keeps a small file that says which Minecraft version and
//! mod loader an instance uses. `detect_dir` reads whichever one it finds;
//! when there is none, it guesses from the mods so the user only has to
//! confirm.

use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use tl_common::Loader;

use crate::{
    instance::{self, Instance},
    loaders, Paths, Progress,
};

/// Folders that are not worth copying into the new instance.
const SKIP_ON_COPY: [&str; 6] = ["logs", "crash-reports", ".fabric", ".mixin.out", "natives", ".cache"];

/// An instance found on disk and what is known about it.
#[derive(Clone, Debug)]
pub struct Detected {
    /// Launcher it came from, for display.
    pub launcher: String,
    pub name: String,
    /// Empty when it could not be worked out.
    pub mc_version: String,
    pub loader: Loader,
    /// Empty means "use the newest".
    pub loader_version: String,
    /// The folder that holds `mods`, `saves` and so on.
    pub game_dir: PathBuf,
    /// True when version or loader were guessed from the mods.
    pub guessed: bool,
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for key in path {
        cur = cur.get(key)?;
    }
    cur.as_str()
}

fn folder_name(dir: &Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Imported".into())
}

fn loader_from_word(word: &str) -> Option<Loader> {
    match word.to_ascii_lowercase().as_str() {
        "fabric" | "legacyfabric" => Some(Loader::Fabric),
        "quilt" => Some(Loader::Quilt),
        "forge" => Some(Loader::Forge),
        "neoforge" | "neoforged" => Some(Loader::NeoForge),
        _ => None,
    }
}

/// True for text shaped like a Minecraft version: `1.20.1`, `1.21`, `26.1`.
fn looks_like_mc(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    (2..=3).contains(&parts.len())
        && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
        && parts[0].parse::<u32>().is_ok_and(|n| n == 1 || (25..=40).contains(&n))
}

/// Parses loader names such as `forge-47.2.0`, `fabric-0.15.0-1.20.1` or
/// `1.19.2-forge-43.2.0`.
fn parse_loader_name(name: &str) -> Option<(Loader, String)> {
    let lower = name.to_ascii_lowercase();
    for word in ["neoforge", "forge", "fabric", "quilt"] {
        let Some(at) = lower.find(word) else { continue };
        let rest = name[at + word.len()..].trim_start_matches(['-', ' ', ':']);
        let loader = loader_from_word(word)?;
        // Fabric and Quilt names end with the Minecraft version.
        let version = if matches!(loader, Loader::Fabric | Loader::Quilt) {
            rest.split('-').next().unwrap_or("").to_string()
        } else {
            rest.to_string()
        };
        return Some((loader, version));
    }
    None
}

/// Works out version and loader from a launcher-style version file, the
/// kind the official launcher and Technic keep.
fn from_version_json(v: &Value) -> Option<(String, Loader, String)> {
    let mut mc = v.get("inheritsFrom").and_then(|x| x.as_str()).map(String::from);
    let mut found = (Loader::Vanilla, String::new());
    for lib in v.get("libraries").and_then(|l| l.as_array()).into_iter().flatten() {
        let Some(name) = lib.get("name").and_then(|n| n.as_str()) else { continue };
        let parts: Vec<&str> = name.split(':').collect();
        if parts.len() < 3 {
            continue;
        }
        match (parts[0], parts[1]) {
            ("net.fabricmc", "fabric-loader") => found = (Loader::Fabric, parts[2].to_string()),
            ("org.quiltmc", "quilt-loader") => found = (Loader::Quilt, parts[2].to_string()),
            ("net.minecraftforge", "forge" | "fmlloader" | "minecraftforge") if found.0 == Loader::Vanilla => {
                found = (Loader::Forge, parts[2].to_string());
                if mc.is_none() {
                    mc = parts[2].split('-').next().filter(|m| looks_like_mc(m)).map(String::from);
                }
            }
            ("net.neoforged", "neoforge") => found = (Loader::NeoForge, parts[2].to_string()),
            _ => {}
        }
    }
    let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("");
    if found.0 == Loader::Vanilla {
        if let Some(rest) = id.strip_prefix("neoforge-") {
            found = (Loader::NeoForge, rest.to_string());
        }
    }
    let mc = mc.or_else(|| looks_like_mc(id).then(|| id.to_string()))?;
    Some((mc, found.0, found.1))
}

/// Looks inside the mods to guess the loader and Minecraft version.
fn guess_from_mods(game_dir: &Path) -> (Option<String>, Loader) {
    let mut loaders: HashMap<Loader, u32> = HashMap::new();
    let mut versions: HashMap<String, u32> = HashMap::new();
    let Ok(rd) = fs::read_dir(game_dir.join("mods")) else { return (None, Loader::Vanilla) };
    let jars: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "jar")).take(60).collect();
    for jar in jars {
        let Ok(file) = fs::File::open(&jar) else { continue };
        let Ok(mut zip) = zip::ZipArchive::new(file) else { continue };
        let mut read = |name: &str| -> Option<String> {
            let mut f = zip.by_name(name).ok()?;
            if f.size() > 2_000_000 {
                return None;
            }
            let mut s = String::new();
            f.read_to_string(&mut s).ok()?;
            Some(s)
        };
        let (loader, text) = if let Some(t) = read("quilt.mod.json") {
            (Loader::Quilt, t)
        } else if let Some(t) = read("fabric.mod.json") {
            (Loader::Fabric, t)
        } else if let Some(t) = read("META-INF/neoforge.mods.toml") {
            (Loader::NeoForge, t)
        } else if let Some(t) = read("META-INF/mods.toml") {
            (Loader::Forge, t)
        } else if let Some(t) = read("mcmod.info") {
            (Loader::Forge, t)
        } else {
            continue;
        };
        *loaders.entry(loader).or_default() += 1;
        if let Some(v) = minecraft_version_in(&text) {
            *versions.entry(v).or_default() += 1;
        }
    }
    let loader = loaders.into_iter().max_by_key(|(_, n)| *n).map(|(l, _)| l).unwrap_or(Loader::Vanilla);
    let mc = versions.into_iter().max_by_key(|(v, n)| (*n, v.len())).map(|(v, _)| v);
    (mc, loader)
}

/// Finds the Minecraft version a mod's metadata asks for.
fn minecraft_version_in(text: &str) -> Option<String> {
    // The dependency on "minecraft" (or the "mcversion" field of old Forge
    // mods) is followed shortly by the version it wants.
    for marker in ["\"minecraft\"", "'minecraft'", "\"mcversion\""] {
        let mut from = 0;
        while let Some(i) = text[from..].find(marker) {
            let start = from + i + marker.len();
            let window: String = text[start..].chars().take(120).collect();
            let mut token = String::new();
            for c in window.chars().chain(std::iter::once(' ')) {
                if c.is_ascii_digit() || c == '.' {
                    token.push(c);
                } else {
                    let t = token.trim_matches('.');
                    if looks_like_mc(t) {
                        return Some(t.to_string());
                    }
                    token.clear();
                }
            }
            from = start;
        }
    }
    None
}

/// True when a zip is a CurseForge modpack (its manifest names the
/// Minecraft version), as opposed to an exported instance.
pub fn is_curseforge_pack(file: &Path) -> bool {
    crate::mojang::read_zip_entry(file, "manifest.json")
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .is_some_and(|v| v.get("minecraft").is_some())
}

fn has_game_files(dir: &Path) -> bool {
    ["mods", "saves", "config", "resourcepacks", "options.txt"].iter().any(|n| dir.join(n).exists())
}

fn prism(dir: &Path) -> Option<Detected> {
    let pack = read_json(&dir.join("mmc-pack.json"))?;
    let game_dir = [".minecraft", "minecraft"].iter().map(|n| dir.join(n)).find(|p| p.is_dir())?;
    let mut d = Detected {
        launcher: "Prism / MultiMC".into(),
        name: folder_name(dir),
        mc_version: String::new(),
        loader: Loader::Vanilla,
        loader_version: String::new(),
        game_dir,
        guessed: false,
    };
    if let Ok(cfg) = fs::read_to_string(dir.join("instance.cfg")) {
        if let Some(name) = cfg.lines().find_map(|l| l.strip_prefix("name=")) {
            if !name.trim().is_empty() {
                d.name = name.trim().to_string();
            }
        }
    }
    for c in pack.get("components").and_then(|c| c.as_array()).into_iter().flatten() {
        let version = c.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
        match c.get("uid").and_then(|u| u.as_str()).unwrap_or("") {
            "net.minecraft" => d.mc_version = version,
            "net.fabricmc.fabric-loader" => (d.loader, d.loader_version) = (Loader::Fabric, version),
            "org.quiltmc.quilt-loader" => (d.loader, d.loader_version) = (Loader::Quilt, version),
            "net.minecraftforge" => (d.loader, d.loader_version) = (Loader::Forge, version),
            "net.neoforged" => (d.loader, d.loader_version) = (Loader::NeoForge, version),
            _ => {}
        }
    }
    Some(d)
}

fn curseforge_app(dir: &Path) -> Option<Detected> {
    let v = read_json(&dir.join("minecraftinstance.json"))?;
    let (loader, loader_version) = str_at(&v, &["baseModLoader", "name"]).and_then(parse_loader_name).unwrap_or((Loader::Vanilla, String::new()));
    Some(Detected {
        launcher: "CurseForge app".into(),
        name: str_at(&v, &["name"]).map(String::from).unwrap_or_else(|| folder_name(dir)),
        mc_version: str_at(&v, &["gameVersion"]).or(str_at(&v, &["baseModLoader", "minecraftVersion"])).unwrap_or("").to_string(),
        loader,
        loader_version,
        game_dir: dir.to_path_buf(),
        guessed: false,
    })
}

/// `instance.json` is used by ATLauncher, the FTB app and GDLauncher, each
/// with its own layout.
fn instance_json(dir: &Path) -> Option<Detected> {
    let v = read_json(&dir.join("instance.json"))?;
    let mut d = Detected {
        launcher: String::new(),
        name: folder_name(dir),
        mc_version: String::new(),
        loader: Loader::Vanilla,
        loader_version: String::new(),
        game_dir: dir.to_path_buf(),
        guessed: false,
    };
    if let Some(launcher) = v.get("launcher").filter(|l| l.is_object()) {
        d.launcher = "ATLauncher".into();
        d.mc_version = str_at(&v, &["id"]).unwrap_or("").to_string();
        if let Some(name) = str_at(launcher, &["name"]) {
            d.name = name.to_string();
        }
        if let Some(l) = launcher.get("loaderVersion").filter(|l| l.is_object()) {
            d.loader = str_at(l, &["type"]).and_then(loader_from_word).unwrap_or(Loader::Vanilla);
            d.loader_version = str_at(l, &["version"]).unwrap_or("").to_string();
        }
    } else if let Some(mc) = str_at(&v, &["mcVersion"]) {
        d.launcher = "FTB app".into();
        d.mc_version = mc.to_string();
        if let Some(name) = str_at(&v, &["name"]) {
            d.name = name.to_string();
        }
        if let Some((l, ver)) = str_at(&v, &["modLoader"]).and_then(parse_loader_name) {
            (d.loader, d.loader_version) = (l, ver);
        }
    } else if let Some(version) = v.get("game_configuration").and_then(|g| g.get("version")) {
        d.launcher = "GDLauncher".into();
        d.mc_version = str_at(version, &["release"]).unwrap_or("").to_string();
        if let Some(name) = str_at(&v, &["name"]) {
            d.name = name.to_string();
        }
        if let Some(m) = version.get("modloaders").and_then(|m| m.get(0)) {
            d.loader = str_at(m, &["type"]).and_then(loader_from_word).unwrap_or(Loader::Vanilla);
            d.loader_version = str_at(m, &["version"]).unwrap_or("").to_string();
        }
        let inner = dir.join("instance");
        if inner.is_dir() {
            d.game_dir = inner;
        }
    } else {
        return None;
    }
    Some(d)
}

fn gdlauncher_legacy(dir: &Path) -> Option<Detected> {
    let v = read_json(&dir.join("config.json"))?;
    let l = v.get("loader")?;
    Some(Detected {
        launcher: "GDLauncher".into(),
        name: folder_name(dir),
        mc_version: str_at(l, &["mcVersion"])?.to_string(),
        loader: str_at(l, &["loaderType"]).and_then(loader_from_word).unwrap_or(Loader::Vanilla),
        loader_version: str_at(l, &["loaderVersion"]).unwrap_or("").to_string(),
        game_dir: dir.to_path_buf(),
        guessed: false,
    })
}

fn modrinth_app_old(dir: &Path) -> Option<Detected> {
    let v = read_json(&dir.join("profile.json"))?;
    let m = v.get("metadata")?;
    Some(Detected {
        launcher: "Modrinth app".into(),
        name: str_at(m, &["name"]).map(String::from).unwrap_or_else(|| folder_name(dir)),
        mc_version: str_at(m, &["game_version"])?.to_string(),
        loader: str_at(m, &["loader"]).and_then(loader_from_word).unwrap_or(Loader::Vanilla),
        loader_version: str_at(m, &["loader_version", "id"]).unwrap_or("").to_string(),
        game_dir: dir.to_path_buf(),
        guessed: false,
    })
}

fn technic(dir: &Path) -> Option<Detected> {
    let v = read_json(&dir.join("bin").join("version.json")).or_else(|| {
        let raw = crate::mojang::read_zip_entry(&dir.join("bin").join("modpack.jar"), "version.json").ok()??;
        serde_json::from_slice(&raw).ok()
    })?;
    let (mc, loader, loader_version) = from_version_json(&v)?;
    Some(Detected {
        launcher: "Technic".into(),
        name: folder_name(dir),
        mc_version: mc,
        loader,
        loader_version,
        game_dir: dir.to_path_buf(),
        guessed: false,
    })
}

/// The official launcher's `.minecraft`: uses the profile played last.
fn official(dir: &Path) -> Option<Detected> {
    let profiles = read_json(&dir.join("launcher_profiles.json"))?;
    let mut best: Option<(&str, &str)> = None;
    for (_, p) in profiles.get("profiles")?.as_object()? {
        let Some(id) = p.get("lastVersionId").and_then(|v| v.as_str()) else { continue };
        let used = p.get("lastUsed").and_then(|v| v.as_str()).unwrap_or("");
        if best.is_none_or(|(_, u)| used > u) {
            best = Some((id, used));
        }
    }
    let mut d = Detected {
        launcher: "Official launcher".into(),
        name: "Minecraft (official launcher)".into(),
        mc_version: String::new(),
        loader: Loader::Vanilla,
        loader_version: String::new(),
        game_dir: dir.to_path_buf(),
        guessed: false,
    };
    let id = best.map(|(id, _)| id).unwrap_or("");
    if let Some((mc, loader, version)) = read_json(&dir.join("versions").join(id).join(format!("{id}.json"))).as_ref().and_then(from_version_json) {
        (d.mc_version, d.loader, d.loader_version) = (mc, loader, version);
    }
    Some(d)
}

/// Reads whatever a folder says about itself. Returns None when the folder
/// holds no Minecraft files at all.
pub fn detect_dir(dir: &Path) -> Option<Detected> {
    let known = prism(dir)
        .or_else(|| curseforge_app(dir))
        .or_else(|| instance_json(dir))
        .or_else(|| gdlauncher_legacy(dir))
        .or_else(|| modrinth_app_old(dir))
        .or_else(|| technic(dir))
        .or_else(|| official(dir));
    let mut d = match known {
        Some(d) => d,
        None => {
            // A bare game folder, or one whose launcher keeps its settings
            // somewhere else (the Modrinth app does).
            let game_dir = [".minecraft", "minecraft"].iter().map(|n| dir.join(n)).find(|p| has_game_files(p)).unwrap_or_else(|| dir.to_path_buf());
            if !has_game_files(&game_dir) {
                return None;
            }
            Detected {
                launcher: "Game folder".into(),
                name: folder_name(dir),
                mc_version: String::new(),
                loader: Loader::Vanilla,
                loader_version: String::new(),
                game_dir,
                guessed: false,
            }
        }
    };
    if d.launcher == "Game folder" {
        apply_modrinth_db(&mut d, dir);
    }
    if d.mc_version.is_empty() || (d.loader == Loader::Vanilla && d.launcher == "Game folder") {
        let (mc, loader) = guess_from_mods(&d.game_dir);
        if d.mc_version.is_empty() {
            d.mc_version = mc.unwrap_or_default();
        }
        if d.loader == Loader::Vanilla {
            d.loader = loader;
        }
        d.guessed = true;
    }
    Some(d)
}

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Folders where other launchers keep their instances on this system.
fn instance_roots() -> Vec<(&'static str, PathBuf)> {
    let mut out = vec![];
    let Some(home) = home() else { return out };
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        if let Some(roaming) = env("APPDATA") {
            out.push(("Prism", roaming.join("PrismLauncher").join("instances")));
            out.push(("ATLauncher", roaming.join("ATLauncher").join("instances")));
            out.push(("Modrinth app", roaming.join("ModrinthApp").join("profiles")));
            out.push(("Modrinth app", roaming.join("com.modrinth.theseus").join("profiles")));
            out.push(("GDLauncher", roaming.join("gdlauncher_next").join("instances")));
            out.push(("GDLauncher", roaming.join("gdlauncher_carbon").join("data").join("instances")));
            out.push(("Technic", roaming.join(".technic").join("modpacks")));
        }
        if let Some(local) = env("LOCALAPPDATA") {
            out.push(("FTB app", local.join(".ftba").join("instances")));
        }
        out.push(("CurseForge app", home.join("curseforge").join("minecraft").join("Instances")));
        out.push(("FTB app", home.join(".ftba").join("instances")));
    } else if cfg!(target_os = "macos") {
        let support = home.join("Library").join("Application Support");
        out.push(("Prism", support.join("PrismLauncher").join("instances")));
        out.push(("ATLauncher", support.join("ATLauncher").join("instances")));
        out.push(("Modrinth app", support.join("ModrinthApp").join("profiles")));
        out.push(("Modrinth app", support.join("com.modrinth.theseus").join("profiles")));
        out.push(("GDLauncher", support.join("gdlauncher_next").join("instances")));
        out.push(("Technic", support.join("technic").join("modpacks")));
        out.push(("CurseForge app", home.join("Documents").join("curseforge").join("minecraft").join("Instances")));
        out.push(("FTB app", home.join(".ftba").join("instances")));
    } else {
        let share = env("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share"));
        let flatpak = home.join(".var").join("app");
        out.push(("Prism", share.join("PrismLauncher").join("instances")));
        out.push(("Prism (Flatpak)", flatpak.join("org.prismlauncher.PrismLauncher/data/PrismLauncher/instances")));
        out.push(("MultiMC", share.join("multimc").join("instances")));
        out.push(("ATLauncher", share.join("atlauncher").join("instances")));
        out.push(("ATLauncher (Flatpak)", flatpak.join("com.atlauncher.ATLauncher/data/instances")));
        out.push(("Modrinth app", share.join("ModrinthApp").join("profiles")));
        out.push(("Modrinth app", share.join("com.modrinth.theseus").join("profiles")));
        out.push(("Modrinth app (Flatpak)", flatpak.join("com.modrinth.ModrinthApp/data/ModrinthApp/profiles")));
        out.push(("GDLauncher", share.join("gdlauncher_next").join("instances")));
        out.push(("GDLauncher", share.join("gdlauncher_carbon").join("data").join("instances")));
        out.push(("CurseForge app", home.join("curseforge").join("minecraft").join("Instances")));
        out.push(("CurseForge app", home.join("Documents").join("curseforge").join("minecraft").join("Instances")));
        out.push(("FTB app", home.join(".ftba").join("instances")));
        out.push(("Technic", home.join(".technic").join("modpacks")));
    }
    out
}

/// The Modrinth app keeps profile settings in a database beside the
/// `profiles` folder. Returns folder name to (name, Minecraft version,
/// loader, loader version).
fn modrinth_app_db(profiles_dir: &Path) -> HashMap<String, (String, String, Loader, String)> {
    let mut out = HashMap::new();
    let Some(db) = profiles_dir.parent().map(|p| p.join("app.db")).filter(|p| p.is_file()) else { return out };
    let Ok(conn) = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return out };
    let Ok(mut stmt) = conn.prepare("SELECT path, name, game_version, mod_loader, mod_loader_version FROM profiles") else { return out };
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?.unwrap_or_default(),
        ))
    });
    if let Ok(rows) = rows {
        for (path, name, mc, loader, loader_version) in rows.flatten() {
            let loader = loader_from_word(&loader).unwrap_or(Loader::Vanilla);
            out.insert(path, (name, mc, loader, loader_version));
        }
    }
    out
}

/// Fills in what the Modrinth app's database knows about a profile folder.
fn apply_modrinth_db(d: &mut Detected, dir: &Path) {
    let Some(parent) = dir.parent() else { return };
    let key = folder_name(dir);
    if let Some((name, mc, loader, loader_version)) = modrinth_app_db(parent).remove(&key) {
        d.launcher = "Modrinth app".into();
        (d.name, d.mc_version, d.loader, d.loader_version, d.guessed) = (name, mc, loader, loader_version, false);
    }
}

/// Every instance of another launcher found in the usual places.
pub fn discover() -> Vec<Detected> {
    let mut out = vec![];
    for (label, root) in instance_roots() {
        let Ok(rd) = fs::read_dir(&root) else { continue };
        let modrinth = if label.starts_with("Modrinth") { modrinth_app_db(&root) } else { HashMap::new() };
        for e in rd.flatten() {
            let path = e.path();
            if !path.is_dir() || e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if let Some(mut d) = detect_dir(&path) {
                d.launcher = label.to_string();
                if let Some((name, mc, loader, version)) = modrinth.get(&folder_name(&path)).cloned() {
                    (d.name, d.mc_version, d.loader, d.loader_version, d.guessed) = (name, mc, loader, version, false);
                }
                out.push(d);
            }
        }
    }
    // The official launcher has one shared game folder.
    if let Some(home) = home() {
        let dir = if cfg!(windows) {
            std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join(".minecraft"))
        } else if cfg!(target_os = "macos") {
            Some(home.join("Library/Application Support/minecraft"))
        } else {
            Some(home.join(".minecraft"))
        };
        if let Some(d) = dir.as_deref().and_then(official) {
            out.push(d);
        }
    }
    out.sort_by(|a, b| a.launcher.cmp(&b.launcher).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

pub(crate) fn dir_size(dir: &Path) -> u64 {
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

pub(crate) fn copy_tree(from: &Path, to: &Path, top: bool, p: &Progress) -> Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from).with_context(|| format!("cannot read {}", from.display()))?.flatten() {
        p.check()?;
        let name = e.file_name();
        let ft = e.file_type()?;
        // Links could point anywhere; leave them out.
        if ft.is_symlink() || (top && SKIP_ON_COPY.contains(&name.to_string_lossy().as_ref())) {
            continue;
        }
        let (src, dst) = (e.path(), to.join(&name));
        if ft.is_dir() {
            copy_tree(&src, &dst, false, p)?;
        } else if ft.is_file() {
            let n = fs::copy(&src, &dst).with_context(|| format!("cannot copy {}", src.display()))?;
            p.add(n);
        }
    }
    Ok(())
}

/// Copies a detected instance into the launcher and installs its game
/// version and loader. The original is left untouched.
pub fn import_dir(paths: &Paths, d: &Detected, p: &Progress) -> Result<Instance> {
    let mc = d.mc_version.trim();
    if mc.is_empty() {
        bail!("choose the Minecraft version for this instance");
    }
    let loader_version = match d.loader {
        Loader::Vanilla => String::new(),
        Loader::Forge if !d.loader_version.trim().is_empty() => loaders::resolve_forge(mc, d.loader_version.trim()),
        _ => d.loader_version.trim().to_string(),
    };
    let mut inst = instance::create(paths, &d.name, mc, d.loader, &loader_version)?;
    let result = (|| -> Result<()> {
        p.stage(format!("Copying {}", d.name));
        p.set_total(dir_size(&d.game_dir));
        copy_tree(&d.game_dir, &inst.game_dir(paths), true, p)?;
        instance::install(paths, &mut inst, p)
    })();
    if let Err(e) = result {
        let _ = instance::delete(paths, &inst);
        return Err(e);
    }
    Ok(inst)
}

/// Unpacks an exported instance (a zip from Prism, MultiMC, Technic and
/// others) into a temporary folder and detects it. The caller deletes the
/// returned folder after importing.
pub fn open_archive(paths: &Paths, file: &Path, p: &Progress) -> Result<(Detected, PathBuf)> {
    p.stage("Unpacking the archive");
    let mut zip = zip::ZipArchive::new(fs::File::open(file)?).context("that file is not a zip archive")?;
    let stem = file.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "import".into());
    let temp = paths.cache().join(format!("import-{}", crate::now()));
    let dest = temp.join(tl_common::slugify(&stem));
    let total: u64 = (0..zip.len()).filter_map(|i| zip.by_index(i).ok().map(|f| f.size())).sum();
    if total > 60 * 1024 * 1024 * 1024 {
        bail!("that archive unpacks to more than 60 GB");
    }
    p.set_total(total);
    let result = (|| -> Result<Detected> {
        for i in 0..zip.len() {
            p.check()?;
            let mut f = zip.by_index(i)?;
            let Some(rel) = f.enclosed_name() else { continue };
            let target = dest.join(rel);
            if f.is_dir() {
                fs::create_dir_all(&target)?;
                continue;
            }
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir)?;
            }
            let mut out = fs::File::create(&target)?;
            p.add(std::io::copy(&mut f, &mut out)?);
        }
        // Some exports wrap everything in one top folder.
        let mut root = dest.clone();
        for _ in 0..2 {
            if detect_dir(&root).is_some() {
                break;
            }
            let subs: Vec<PathBuf> = fs::read_dir(&root)?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            match subs.as_slice() {
                [only] => root = only.clone(),
                _ => break,
            }
        }
        let mut d = detect_dir(&root).ok_or_else(|| anyhow!("no Minecraft instance found in that archive"))?;
        if d.name == tl_common::slugify(&stem) {
            d.name = stem.clone();
        }
        Ok(d)
    })();
    match result {
        Ok(d) => Ok((d, temp)),
        Err(e) => {
            let _ = fs::remove_dir_all(&temp);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tl-import-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loader_names() {
        assert_eq!(parse_loader_name("forge-47.2.0"), Some((Loader::Forge, "47.2.0".into())));
        assert_eq!(parse_loader_name("neoforge-21.1.80"), Some((Loader::NeoForge, "21.1.80".into())));
        assert_eq!(parse_loader_name("fabric-0.15.0-1.20.1"), Some((Loader::Fabric, "0.15.0".into())));
        assert_eq!(parse_loader_name("1.19.2-forge-43.2.0"), Some((Loader::Forge, "43.2.0".into())));
        assert_eq!(parse_loader_name("vanilla"), None);
    }

    #[test]
    fn mod_metadata_versions() {
        assert_eq!(minecraft_version_in(r#"{"depends":{"fabricloader":">=0.15","minecraft":"~1.21.1"}}"#).as_deref(), Some("1.21.1"));
        assert_eq!(minecraft_version_in("[[dependencies.x]]\nmodId=\"minecraft\"\nversionRange=\"[1.20.1,1.21)\"").as_deref(), Some("1.20.1"));
        assert_eq!(minecraft_version_in(r#"[{"modid":"x","mcversion":"1.7.10"}]"#).as_deref(), Some("1.7.10"));
        assert_eq!(minecraft_version_in(r#"{"depends":{"minecraft":"*"}}"#), None);
        assert!(looks_like_mc("26.1") && looks_like_mc("1.21") && !looks_like_mc("0.15.0") && !looks_like_mc("47.2.0") && !looks_like_mc("1"));
    }

    #[test]
    fn prism_instance() {
        let d = temp("prism");
        fs::create_dir_all(d.join(".minecraft/mods")).unwrap();
        fs::write(d.join("instance.cfg"), "[General]\nInstanceType=OneSix\nname=My Pack\n").unwrap();
        fs::write(d.join("mmc-pack.json"), r#"{"components":[{"uid":"org.lwjgl3","version":"3.3.1"},{"uid":"net.minecraft","version":"1.20.1"},{"uid":"net.minecraftforge","version":"47.2.0"}]}"#).unwrap();
        let got = detect_dir(&d).unwrap();
        assert_eq!((got.name.as_str(), got.mc_version.as_str(), got.loader, got.loader_version.as_str()), ("My Pack", "1.20.1", Loader::Forge, "47.2.0"));
        assert!(got.game_dir.ends_with(".minecraft") && !got.guessed);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn other_launchers() {
        let d = temp("cf");
        fs::write(d.join("minecraftinstance.json"), r#"{"name":"CF Pack","gameVersion":"1.20.1","baseModLoader":{"name":"forge-47.2.0"}}"#).unwrap();
        let got = detect_dir(&d).unwrap();
        assert_eq!((got.launcher.as_str(), got.mc_version.as_str(), got.loader, got.loader_version.as_str()), ("CurseForge app", "1.20.1", Loader::Forge, "47.2.0"));
        fs::remove_dir_all(d).unwrap();

        let d = temp("atl");
        fs::write(d.join("instance.json"), r#"{"id":"1.21.1","launcher":{"name":"ATL Pack","loaderVersion":{"type":"NeoForge","version":"21.1.80"}}}"#).unwrap();
        let got = detect_dir(&d).unwrap();
        assert_eq!((got.launcher.as_str(), got.name.as_str(), got.mc_version.as_str(), got.loader), ("ATLauncher", "ATL Pack", "1.21.1", Loader::NeoForge));
        fs::remove_dir_all(d).unwrap();

        let d = temp("ftb");
        fs::write(d.join("instance.json"), r#"{"name":"FTB Pack","mcVersion":"1.19.2","modLoader":"1.19.2-forge-43.2.0"}"#).unwrap();
        let got = detect_dir(&d).unwrap();
        assert_eq!((got.launcher.as_str(), got.mc_version.as_str(), got.loader, got.loader_version.as_str()), ("FTB app", "1.19.2", Loader::Forge, "43.2.0"));
        fs::remove_dir_all(d).unwrap();

        let d = temp("gdl");
        fs::create_dir_all(d.join("instance")).unwrap();
        fs::write(d.join("instance.json"), r#"{"name":"GD Pack","game_configuration":{"version":{"release":"1.20.4","modloaders":[{"type":"fabric","version":"0.15.7"}]}}}"#).unwrap();
        let got = detect_dir(&d).unwrap();
        assert_eq!((got.launcher.as_str(), got.mc_version.as_str(), got.loader), ("GDLauncher", "1.20.4", Loader::Fabric));
        assert!(got.game_dir.ends_with("instance"));
        fs::remove_dir_all(d).unwrap();

        let d = temp("empty");
        assert!(detect_dir(&d).is_none());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn official_launcher_version_file() {
        let v: Value = serde_json::from_str(r#"{"id":"fabric-loader-0.16.0-1.21.1","inheritsFrom":"1.21.1","libraries":[{"name":"net.fabricmc:fabric-loader:0.16.0"}]}"#).unwrap();
        assert_eq!(from_version_json(&v), Some(("1.21.1".into(), Loader::Fabric, "0.16.0".into())));
        let v: Value = serde_json::from_str(r#"{"id":"1.12.2-forge-14.23.5.2860","inheritsFrom":"1.12.2","libraries":[{"name":"net.minecraftforge:forge:1.12.2-14.23.5.2860"}]}"#).unwrap();
        assert_eq!(from_version_json(&v), Some(("1.12.2".into(), Loader::Forge, "1.12.2-14.23.5.2860".into())));
        let v: Value = serde_json::from_str(r#"{"id":"1.20.4","libraries":[]}"#).unwrap();
        assert_eq!(from_version_json(&v), Some(("1.20.4".into(), Loader::Vanilla, String::new())));
    }
}
