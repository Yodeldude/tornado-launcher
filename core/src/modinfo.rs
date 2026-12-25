//! What a mod file is: its name, description, icon and web page.
//!
//! Each jar is looked up on Modrinth by SHA-1, then on CurseForge by
//! fingerprint, and what the jar says about itself fills in the rest.
//! Results are kept on disk so a mod list opens without asking again.

use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{curseforge, net, Paths, Progress};

const MODRINTH: &str = "https://api.modrinth.com/v2";
/// A mod no site knew is asked about again after this long.
const RETRY_UNKNOWN_SECS: u64 = 24 * 60 * 60;
/// Largest icon taken out of a jar.
const MAX_JAR_ICON: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ModInfo {
    pub name: String,
    /// One or two sentences.
    pub summary: String,
    /// Web address or `file://` path of the icon; empty when there is none.
    pub icon: String,
    /// The mod's web page; empty when unknown.
    pub page: String,
    /// "Modrinth", "CurseForge", or empty when only the jar was read.
    pub site: String,
    /// Project id on that site.
    pub project: String,
    pub author: String,
    pub downloads: u64,
    pub version: String,
}

/// The long description of a mod and the facts shown above it.
#[derive(Clone, Debug, Default)]
pub struct Page {
    pub markdown: String,
    /// Addresses of the pictures in `markdown`.
    pub images: Vec<String>,
    /// (label, address) of source code, issue tracker and so on.
    pub links: Vec<(String, String)>,
    pub author: String,
    pub downloads: u64,
    pub license: String,
    pub categories: Vec<String>,
    /// Date of the last change, as YYYY-MM-DD.
    pub updated: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Entry {
    info: ModInfo,
    /// When the sites were last asked; 0 when asking failed.
    checked: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    /// "file name|size|modified" to SHA-1, so files are hashed once.
    files: HashMap<String, String>,
    /// SHA-1 to what is known.
    info: HashMap<String, Entry>,
}

fn cache_file(paths: &Paths) -> PathBuf {
    paths.cache().join("modinfo.json")
}

fn load_cache(paths: &Paths) -> Cache {
    fs::read(cache_file(paths)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_cache(paths: &Paths, cache: &Cache) {
    let _ = fs::create_dir_all(paths.cache());
    if let Ok(data) = serde_json::to_vec(cache) {
        let tmp = cache_file(paths).with_extension("json.tmp");
        if fs::write(&tmp, data).is_ok() {
            let _ = fs::rename(tmp, cache_file(paths));
        }
    }
}

/// The name a mod file is listed under: its file name without `.disabled`.
pub fn key(file_name: &str) -> &str {
    file_name.trim_end_matches(".disabled")
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().trim().to_string()
}

/// Describes every mod jar in a folder. Returns [`key`] of the file name to
/// its description. Never fails because a site is unreachable: the jar's
/// own description is used then.
pub fn load(paths: &Paths, mods_dir: &Path, cf_key: &str, p: &Progress) -> Result<HashMap<String, ModInfo>> {
    let mut cache = load_cache(paths);
    let mut jars: Vec<(String, PathBuf, String)> = vec![];
    if let Ok(rd) = fs::read_dir(mods_dir) {
        for e in rd.flatten() {
            p.check()?;
            let name = e.file_name().to_string_lossy().to_string();
            let path = e.path();
            if !(name.ends_with(".jar") || name.ends_with(".jar.disabled")) || !path.is_file() {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            let stamp = format!("{}|{}|{modified}", key(&name), meta.len());
            let sha1 = match cache.files.get(&stamp) {
                Some(h) => h.clone(),
                None => {
                    let Ok(h) = net::sha1_file(&path) else { continue };
                    cache.files.insert(stamp, h.clone());
                    h
                }
            };
            jars.push((key(&name).to_string(), path, sha1));
        }
    }

    let now = crate::now();
    let wanted: Vec<&(String, PathBuf, String)> = jars
        .iter()
        .filter(|(_, _, h)| match cache.info.get(h) {
            None => true,
            Some(e) => e.info.site.is_empty() && now.saturating_sub(e.checked) > RETRY_UNKNOWN_SECS,
        })
        .collect();

    if !wanted.is_empty() {
        let mut found: HashMap<String, ModInfo> = HashMap::new();
        let mut asked_ok = true;
        let hashes: Vec<String> = wanted.iter().map(|(_, _, h)| h.clone()).collect();
        match modrinth_lookup(&hashes) {
            Ok(m) => found.extend(m),
            Err(e) => {
                asked_ok = false;
                p.log(format!("Modrinth lookup failed: {e:#}"));
            }
        }
        if !cf_key.trim().is_empty() {
            let rest: Vec<(String, &Path)> = wanted.iter().filter(|(_, _, h)| !found.contains_key(h)).map(|(_, f, h)| (h.clone(), f.as_path())).collect();
            if !rest.is_empty() {
                match curseforge_lookup(cf_key, &rest) {
                    Ok(m) => found.extend(m),
                    Err(e) => {
                        asked_ok = false;
                        p.log(format!("CurseForge lookup failed: {e:#}"));
                    }
                }
            }
        }
        for (name, path, hash) in wanted {
            let info = match found.remove(hash) {
                Some(info) => info,
                None => from_jar(paths, path, hash, name),
            };
            let checked = if asked_ok || !info.site.is_empty() { now } else { 0 };
            cache.info.insert(hash.clone(), Entry { info, checked });
        }
        save_cache(paths, &cache);
    }

    Ok(jars.into_iter().filter_map(|(name, _, hash)| cache.info.get(&hash).map(|e| (name, e.info.clone()))).collect())
}

fn modrinth_lookup(sha1s: &[String]) -> Result<HashMap<String, ModInfo>> {
    // SHA-1 to (project id, version number).
    let mut versions: HashMap<String, (String, String)> = HashMap::new();
    for chunk in sha1s.chunks(250) {
        let resp = net::client()
            .post(format!("{MODRINTH}/version_files"))
            .json(&json!({"hashes": chunk, "algorithm": "sha1"}))
            .timeout(Duration::from_secs(60))
            .send()?;
        let body: Value = net::ok(resp)?.json()?;
        for (hash, v) in body.as_object().cloned().unwrap_or_default() {
            if let Some(project) = v["project_id"].as_str() {
                versions.insert(hash, (project.to_string(), text(&v["version_number"])));
            }
        }
    }
    let mut ids: Vec<&str> = versions.values().map(|(p, _)| p.as_str()).collect();
    ids.sort();
    ids.dedup();
    let mut projects: HashMap<String, Value> = HashMap::new();
    for chunk in ids.chunks(100) {
        let resp = net::client()
            .get(format!("{MODRINTH}/projects"))
            .query(&[("ids", serde_json::to_string(chunk)?)])
            .timeout(Duration::from_secs(60))
            .send()?;
        let body: Value = net::ok(resp)?.json()?;
        for pr in body.as_array().cloned().unwrap_or_default() {
            if let Some(id) = pr["id"].as_str() {
                projects.insert(id.to_string(), pr.clone());
            }
        }
    }
    let mut out = HashMap::new();
    for (hash, (project, version)) in versions {
        let Some(pr) = projects.get(&project) else { continue };
        let kind = pr["project_type"].as_str().unwrap_or("mod");
        let slug = pr["slug"].as_str().unwrap_or(&project);
        out.insert(
            hash,
            ModInfo {
                name: text(&pr["title"]),
                summary: text(&pr["description"]),
                icon: text(&pr["icon_url"]),
                page: format!("https://modrinth.com/{kind}/{slug}"),
                site: "Modrinth".into(),
                project,
                author: String::new(),
                downloads: pr["downloads"].as_u64().unwrap_or(0),
                version,
            },
        );
    }
    Ok(out)
}

fn curseforge_lookup(cf_key: &str, files: &[(String, &Path)]) -> Result<HashMap<String, ModInfo>> {
    let mut by_print: HashMap<u64, String> = HashMap::new();
    for (sha1, path) in files {
        by_print.insert(curseforge::fingerprint(&fs::read(path)?) as u64, sha1.clone());
    }
    let prints: Vec<u64> = by_print.keys().copied().collect();
    // SHA-1 to (mod id, file display name).
    let mut matched: HashMap<String, (u64, String)> = HashMap::new();
    for chunk in prints.chunks(200) {
        let body = curseforge::post(cf_key, "/fingerprints", json!({"fingerprints": chunk}))?;
        for m in body["data"]["exactMatches"].as_array().cloned().unwrap_or_default() {
            let f = &m["file"];
            let (Some(print), Some(id)) = (f["fileFingerprint"].as_u64(), m["id"].as_u64()) else { continue };
            let Some(sha1) = by_print.get(&print) else { continue };
            // A fingerprint is only 32 bits, so the SHA-1 has to agree too.
            if curseforge::file_sha1(f).as_deref() == Some(sha1.as_str()) {
                matched.insert(sha1.clone(), (id, text(&f["displayName"])));
            }
        }
    }
    let mut ids: Vec<u64> = matched.values().map(|(id, _)| *id).collect();
    ids.sort();
    ids.dedup();
    let mut mods: HashMap<u64, Value> = HashMap::new();
    for chunk in ids.chunks(200) {
        let body = curseforge::post(cf_key, "/mods", json!({"modIds": chunk}))?;
        for m in body["data"].as_array().cloned().unwrap_or_default() {
            if let Some(id) = m["id"].as_u64() {
                mods.insert(id, m.clone());
            }
        }
    }
    let mut out = HashMap::new();
    for (hash, (id, version)) in matched {
        let Some(m) = mods.get(&id) else { continue };
        let icon = if m["logo"]["thumbnailUrl"].is_string() { text(&m["logo"]["thumbnailUrl"]) } else { text(&m["logo"]["url"]) };
        out.insert(
            hash,
            ModInfo {
                name: text(&m["name"]),
                summary: text(&m["summary"]),
                icon,
                page: text(&m["links"]["websiteUrl"]),
                site: "CurseForge".into(),
                project: id.to_string(),
                author: text(&m["authors"][0]["name"]),
                downloads: m["downloadCount"].as_f64().unwrap_or(0.0) as u64,
                version,
            },
        );
    }
    Ok(out)
}

/// Value of `key = "..."` in a TOML file, good enough for mod metadata:
/// handles one-line and triple-quoted strings.
fn toml_str(toml: &str, key: &str) -> Option<String> {
    let mut at = 0;
    for line in toml.split_inclusive('\n') {
        let start = at;
        at += line.len();
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix(key) else { continue };
        let Some(rest) = rest.trim_start().strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        let value_at = start + (line.len() - rest.len());
        for quote in ["'''", "\"\"\""] {
            if rest.starts_with(quote) {
                let body = &toml[value_at + 3..];
                return body.find(quote).map(|end| body[..end].trim().to_string());
            }
        }
        let q = rest.chars().next()?;
        if q == '"' || q == '\'' {
            let body = &rest[1..];
            return body.find(q).map(|end| body[..end].replace("\\n", "\n").trim().to_string());
        }
    }
    None
}

fn zip_text(zip: &mut zip::ZipArchive<fs::File>, name: &str) -> Option<String> {
    let mut f = zip.by_name(name).ok()?;
    if f.size() > 1024 * 1024 {
        return None;
    }
    let mut s = String::new();
    f.read_to_string(&mut s).ok()?;
    Some(s)
}

/// First sentence or two of a long description.
fn shorten(s: &str) -> String {
    let one_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    one_line.chars().take(300).collect()
}

/// What the jar says about itself. Falls back to the file name.
fn from_jar(paths: &Paths, jar: &Path, sha1: &str, file_name: &str) -> ModInfo {
    let mut info = ModInfo { name: file_name.trim_end_matches(".jar").to_string(), ..Default::default() };
    let Some(mut zip) = fs::File::open(jar).ok().and_then(|f| zip::ZipArchive::new(f).ok()) else { return info };
    let mut icon_path = String::new();

    let fabric = zip_text(&mut zip, "fabric.mod.json").and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let quilt = zip_text(&mut zip, "quilt.mod.json").and_then(|t| serde_json::from_str::<Value>(&t).ok()).map(|v| v["quilt_loader"]["metadata"].clone());
    if let Some(v) = fabric.or(quilt).filter(|v| v.is_object()) {
        if v["name"].is_string() {
            info.name = text(&v["name"]);
        }
        info.summary = shorten(&text(&v["description"]));
        info.version = text(&v["version"]);
        info.page = text(&v["contact"]["homepage"]);
        info.author = match &v["authors"][0] {
            Value::String(s) => s.clone(),
            other => text(&other["name"]),
        };
        icon_path = match &v["icon"] {
            Value::String(s) => s.clone(),
            Value::Object(sizes) => sizes.values().filter_map(|x| x.as_str()).last().unwrap_or_default().to_string(),
            _ => String::new(),
        };
    } else if let Some(t) = zip_text(&mut zip, "META-INF/neoforge.mods.toml").or_else(|| zip_text(&mut zip, "META-INF/mods.toml")) {
        if let Some(n) = toml_str(&t, "displayName") {
            info.name = n;
        }
        info.summary = shorten(&toml_str(&t, "description").unwrap_or_default());
        info.version = toml_str(&t, "version").filter(|v| !v.contains("${")).unwrap_or_default();
        info.author = toml_str(&t, "authors").unwrap_or_default();
        info.page = toml_str(&t, "displayURL").unwrap_or_default();
        icon_path = toml_str(&t, "logoFile").unwrap_or_default();
    } else if let Some(v) = zip_text(&mut zip, "mcmod.info").and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        let m = if v.is_array() { v[0].clone() } else { v["modList"][0].clone() };
        if m["name"].is_string() {
            info.name = text(&m["name"]);
        }
        info.summary = shorten(&text(&m["description"]));
        info.version = text(&m["version"]);
        info.author = text(&m["authorList"][0]);
        info.page = text(&m["url"]);
        icon_path = text(&m["logoFile"]);
    }
    if !info.page.starts_with("https://") && !info.page.starts_with("http://") {
        info.page.clear();
    }

    let icon_path = icon_path.trim_start_matches('/').to_string();
    let ext = icon_path.rsplit('.').next().unwrap_or_default().to_lowercase();
    if !icon_path.is_empty() && ["png", "jpg", "jpeg", "webp", "gif"].contains(&ext.as_str()) {
        if let Ok(mut f) = zip.by_name(&icon_path) {
            if f.size() <= MAX_JAR_ICON {
                let mut data = vec![];
                let dir = paths.cache().join("mod-icons");
                let target = dir.join(format!("{sha1}.{ext}"));
                if f.read_to_end(&mut data).is_ok() && fs::create_dir_all(&dir).is_ok() && fs::write(&target, data).is_ok() {
                    info.icon = format!("file://{}", target.display());
                }
            }
        }
    }
    info
}

/// Turns HTML into Markdown and lists its pictures. Pictures that cannot
/// be shown (vector badges) are replaced by their caption.
fn tidy(html: &str) -> (String, Vec<String>) {
    let converter = htmd::HtmlToMarkdown::builder().skip_tags(vec!["script", "style", "iframe", "video", "audio", "svg"]).build();
    let md = converter.convert(html).unwrap_or_default();
    let mut out = String::with_capacity(md.len());
    let mut images = vec![];
    let mut rest = md.as_str();
    while let Some(start) = rest.find("![") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let parsed = after.find("](").and_then(|alt_end| {
            let target = &after[alt_end + 2..];
            target.find(')').map(|url_end| (&after[..alt_end], &target[..url_end], alt_end + 2 + url_end + 1))
        });
        let Some((alt, target, used)) = parsed.filter(|(alt, _, _)| !alt.contains('\n')) else {
            out.push_str("![");
            rest = after;
            continue;
        };
        let url = target.split_whitespace().next().unwrap_or_default().trim_matches(|c| c == '<' || c == '>');
        let lower = url.to_lowercase();
        let path = lower.split(['?', '#']).next().unwrap_or_default();
        let shown = lower.starts_with("https://") && !path.ends_with(".svg") && !["shields.io", "badge", "bstats.org", "cf.way2muchnoise"].iter().any(|b| lower.contains(b));
        if shown {
            images.push(url.to_string());
            out.push_str(&format!("![{alt}]({url})"));
        } else {
            out.push_str(alt);
        }
        rest = &after[used..];
    }
    out.push_str(rest);
    (out, images)
}

fn date(v: &Value) -> String {
    v.as_str().unwrap_or_default().chars().take(10).collect()
}

fn add_link(links: &mut Vec<(String, String)>, label: &str, v: &Value) {
    if let Some(url) = v.as_str().filter(|u| u.starts_with("https://")) {
        links.push((label.to_string(), url.to_string()));
    }
}

/// Fetches the long description of a mod from the site that knows it.
pub fn page(info: &ModInfo, cf_key: &str) -> Result<Page> {
    let mut page = Page { author: info.author.clone(), downloads: info.downloads, ..Default::default() };
    match info.site.as_str() {
        "Modrinth" => {
            let pr: Value = net::get_json(&format!("{MODRINTH}/project/{}", info.project))?;
            let mut html = String::new();
            let body = pr["body"].as_str().unwrap_or_default();
            pulldown_cmark::html::push_html(&mut html, pulldown_cmark::Parser::new_ext(body, pulldown_cmark::Options::all()));
            (page.markdown, page.images) = tidy(&html);
            page.downloads = pr["downloads"].as_u64().unwrap_or(info.downloads);
            page.license = if pr["license"]["name"].is_string() { text(&pr["license"]["name"]) } else { text(&pr["license"]["id"]) };
            page.categories = pr["categories"].as_array().map(|a| a.iter().filter_map(|c| c.as_str().map(String::from)).collect()).unwrap_or_default();
            page.updated = date(&pr["updated"]);
            add_link(&mut page.links, "Source code", &pr["source_url"]);
            add_link(&mut page.links, "Issues", &pr["issues_url"]);
            add_link(&mut page.links, "Wiki", &pr["wiki_url"]);
            add_link(&mut page.links, "Discord", &pr["discord_url"]);
            if let Ok(members) = net::get_json::<Value>(&format!("{MODRINTH}/project/{}/members", info.project)) {
                let names: Vec<String> = members.as_array().map(|a| a.iter().filter_map(|m| m["user"]["username"].as_str().map(String::from)).take(3).collect()).unwrap_or_default();
                page.author = names.join(", ");
            }
        }
        "CurseForge" => {
            let m = curseforge::get(cf_key, &format!("/mods/{}", info.project), &[])?["data"].clone();
            let html = curseforge::get(cf_key, &format!("/mods/{}/description", info.project), &[])?["data"].as_str().unwrap_or_default().to_string();
            (page.markdown, page.images) = tidy(&html);
            page.downloads = m["downloadCount"].as_f64().map(|d| d as u64).unwrap_or(info.downloads);
            page.categories = m["categories"].as_array().map(|a| a.iter().filter_map(|c| c["name"].as_str().map(String::from)).collect()).unwrap_or_default();
            page.updated = date(&m["dateModified"]);
            let names: Vec<String> = m["authors"].as_array().map(|a| a.iter().filter_map(|x| x["name"].as_str().map(String::from)).take(3).collect()).unwrap_or_default();
            if !names.is_empty() {
                page.author = names.join(", ");
            }
            add_link(&mut page.links, "Source code", &m["links"]["sourceUrl"]);
            add_link(&mut page.links, "Issues", &m["links"]["issuesUrl"]);
            add_link(&mut page.links, "Wiki", &m["links"]["wikiUrl"]);
        }
        _ => {
            page.markdown = info.summary.clone();
        }
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_toml_strings() {
        let t = "modLoader=\"javafml\"\n[[mods]]\n  displayName = \"Create\"\ndescription='''\nBuild things.\nMore.\n'''\nlogoFile=\"logo.png\"\n";
        assert_eq!(toml_str(t, "displayName").as_deref(), Some("Create"));
        assert_eq!(toml_str(t, "description").as_deref(), Some("Build things.\nMore."));
        assert_eq!(toml_str(t, "logoFile").as_deref(), Some("logo.png"));
        assert_eq!(toml_str(t, "missing"), None);
    }

    #[test]
    fn tidies_pictures() {
        let (md, images) = tidy("<p>Hi <img src=\"https://x.test/a.png\" alt=\"shot\"> <img src=\"https://img.shields.io/x\" alt=\"badge\"> <img src=\"https://x.test/b.svg\"></p><script>bad()</script>");
        assert_eq!(images, vec!["https://x.test/a.png".to_string()]);
        assert!(md.contains("![shot](https://x.test/a.png)"), "{md}");
        assert!(!md.contains("shields") && !md.contains("b.svg") && !md.contains("bad()"), "{md}");
    }
}
