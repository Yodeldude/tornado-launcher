//! Types shared by the launcher and the pack server.

use serde::{Deserialize, Serialize};

pub const API_VERSION: u32 = 1;

/// Upload chunk size used by the launcher. Kept well under Cloudflare's
/// 100 MB request limit, and small enough to buffer in memory on the server.
pub const UPLOAD_CHUNK: usize = 16 * 1024 * 1024;
/// Largest request body the server accepts for one chunk.
pub const MAX_CHUNK_BODY: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Loader {
    Vanilla,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

impl Loader {
    pub const ALL: [Loader; 5] =
        [Loader::Vanilla, Loader::Fabric, Loader::Quilt, Loader::Forge, Loader::NeoForge];

    pub fn label(self) -> &'static str {
        match self {
            Loader::Vanilla => "Vanilla",
            Loader::Fabric => "Fabric",
            Loader::Quilt => "Quilt",
            Loader::Forge => "Forge",
            Loader::NeoForge => "NeoForge",
        }
    }

    /// Name used by the Modrinth API.
    pub fn slug(self) -> &'static str {
        match self {
            Loader::Vanilla => "minecraft",
            Loader::Fabric => "fabric",
            Loader::Quilt => "quilt",
            Loader::Forge => "forge",
            Loader::NeoForge => "neoforge",
        }
    }
}

/// One file of a modpack, relative to the game directory.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackFile {
    pub path: String,
    pub sha1: String,
    pub size: u64,
    /// External download link (for example Modrinth). When absent the file
    /// is stored on the pack server as a blob named by its SHA-1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackManifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Assigned by the server; increases by one on every upload.
    #[serde(default)]
    pub version: u32,
    pub mc_version: String,
    pub loader: Loader,
    #[serde(default)]
    pub loader_version: String,
    pub files: Vec<PackFile>,
    /// Unix seconds, assigned by the server.
    #[serde(default)]
    pub updated: u64,
    /// Player name of whoever first uploaded the pack. The uploader states
    /// it, so it is a label for sorting, not proof of who it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: u32,
    pub mc_version: String,
    pub loader: Loader,
    pub loader_version: String,
    pub file_count: usize,
    pub total_size: u64,
    pub updated: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
}

impl PackManifest {
    pub fn summary(&self) -> PackSummary {
        PackSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            version: self.version,
            mc_version: self.mc_version.clone(),
            loader: self.loader,
            loader_version: self.loader_version.clone(),
            file_count: self.files.len(),
            total_size: self.files.iter().map(|f| f.size).sum(),
            updated: self.updated,
            uploader: self.uploader.clone(),
        }
    }
}

/// A single mod in the server's mod library.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModEntry {
    pub name: String,
    pub filename: String,
    pub sha1: String,
    pub size: u64,
    #[serde(default)]
    pub mc_version: String,
    #[serde(default)]
    pub loader: Option<Loader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub uploaded: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub api: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlobCheck {
    pub sha1s: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlobMissing {
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChunkResult {
    pub received: u64,
    pub complete: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
}

/// A player name used as an uploader label: short, printable, one line.
pub fn valid_uploader(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 40 && !s.chars().any(|c| c.is_control())
}

pub fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

pub fn valid_sha1(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// True for a safe path relative to a game directory: forward slashes only,
/// no empty, `.` or `..` parts, no drive letters, nothing absolute.
pub fn valid_rel_path(p: &str) -> bool {
    if p.is_empty() || p.len() > 400 || p.starts_with('/') {
        return false;
    }
    if p.chars().any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')) {
        return false;
    }
    p.split('/').all(|part| {
        !part.is_empty() && part != "." && part != ".." && !part.ends_with(' ') && !part.ends_with('.')
    })
}

pub fn valid_filename(p: &str) -> bool {
    valid_rel_path(p) && !p.contains('/')
}

pub fn valid_url(u: &str) -> bool {
    u.starts_with("https://") && u.len() <= 2000 && !u.chars().any(|c| c.is_control() || c == ' ')
}

/// Turn a display name into an id usable in URLs and folder names.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    let out: String = out.chars().take(64).collect();
    if out.is_empty() { "pack".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert!(valid_rel_path("mods/sodium.jar"));
        assert!(valid_rel_path("config/a/b.toml"));
        assert!(!valid_rel_path("../x"));
        assert!(!valid_rel_path("mods/../../x"));
        assert!(!valid_rel_path("/etc/passwd"));
        assert!(!valid_rel_path("C:/x"));
        assert!(!valid_rel_path("mods\\x.jar"));
        assert!(!valid_rel_path("mods//x.jar"));
        assert!(!valid_rel_path(""));
    }

    #[test]
    fn ids() {
        assert!(valid_id("my-pack_2"));
        assert!(!valid_id("My Pack"));
        assert!(!valid_id(""));
        assert_eq!(slugify("My Cool Pack!! v2"), "my-cool-pack-v2");
        assert!(valid_sha1("da39a3ee5e6b4b0d3255bfef95601890afd80709"));
        assert!(!valid_sha1("DA39"));
    }
}
