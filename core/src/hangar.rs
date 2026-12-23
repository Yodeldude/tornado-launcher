//! Hangar, PaperMC's plugin site: search and plugin files.

use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use crate::{
    net,
    sites::{Hit, Site, SiteFile},
};

const API: &str = "https://hangar.papermc.io/api/v1";

fn get(path: &str, query: &[(&str, String)]) -> Result<Value> {
    let resp = net::client().get(format!("{API}{path}")).header("Accept", "application/json").query(query).timeout(Duration::from_secs(30)).send()?;
    Ok(net::ok(resp)?.json()?)
}

/// Searches Paper plugins, most downloaded first.
pub fn search(query: &str, mc: Option<&str>) -> Result<Vec<Hit>> {
    let mut q = vec![("limit", "25".to_string()), ("sort", "-downloads".to_string()), ("platform", "PAPER".to_string())];
    if !query.trim().is_empty() {
        q.push(("q", query.trim().to_string()));
    }
    if let Some(mc) = mc.filter(|m| !m.is_empty()) {
        q.push(("version", mc.to_string()));
    }
    let body = get("/projects", &q)?;
    Ok(body["result"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| Hit {
                    site: Site::Hangar,
                    // A project is addressed by its slug.
                    id: p["namespace"]["slug"].as_str().unwrap_or_default().to_string(),
                    title: p["name"].as_str().unwrap_or_default().to_string(),
                    description: p["description"].as_str().unwrap_or_default().to_string(),
                    author: p["namespace"]["owner"].as_str().unwrap_or_default().to_string(),
                    downloads: p["stats"]["downloads"].as_u64().unwrap_or(0),
                })
                .filter(|h| !h.id.is_empty())
                .collect()
        })
        .unwrap_or_default())
}

/// Paper builds of a plugin, newest first. Versions that only link to
/// another website have no `url`.
pub fn files(project: &str, mc: Option<&str>) -> Result<Vec<SiteFile>> {
    if !project.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
        anyhow::bail!("bad project name");
    }
    let mut q = vec![("limit", "25".to_string()), ("platform", "PAPER".to_string())];
    if let Some(mc) = mc.filter(|m| !m.is_empty()) {
        q.push(("platformVersion", mc.to_string()));
    }
    let body = get(&format!("/projects/{project}/versions"), &q)?;
    let mut out = vec![];
    for v in body["result"].as_array().cloned().unwrap_or_default() {
        let d = &v["downloads"]["PAPER"];
        if d.is_null() {
            continue;
        }
        let version = v["name"].as_str().unwrap_or_default();
        let url = d["downloadUrl"].as_str().filter(|u| tl_common::valid_url(u)).map(String::from);
        out.push(SiteFile {
            site: Site::Hangar,
            title: format!("{version} ({})", v["channel"]["name"].as_str().unwrap_or("Release")),
            file_name: d["fileInfo"]["name"].as_str().map(String::from).unwrap_or_else(|| format!("{project}-{version}.jar")),
            url,
            // Hangar publishes SHA-256 only; the size is still checked.
            sha1: None,
            size: d["fileInfo"]["sizeBytes"].as_u64().unwrap_or(0),
            game_versions: v["platformDependencies"]["PAPER"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
        });
    }
    Ok(out)
}
