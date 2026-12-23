//! Launcher settings, stored as JSON in the data folder.

use std::fs;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{write_private, Paths};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Address of the pack server, for example `https://packs.example.com`.
    pub server_url: String,
    /// Only needed to upload. Stored in a file only you can read.
    pub upload_password: String,
    /// Azure application (client) id used for Microsoft login.
    pub ms_client_id: String,
    pub curseforge_key: String,
    pub memory_mb: u32,
    /// Empty means "download Mojang's Java".
    pub java_path: String,
    pub jvm_args: String,
    pub selected_account: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            server_url: String::new(),
            upload_password: String::new(),
            ms_client_id: String::new(),
            curseforge_key: String::new(),
            memory_mb: 4096,
            java_path: String::new(),
            jvm_args: String::new(),
            selected_account: None,
        }
    }
}

impl Settings {
    pub fn load(paths: &Paths) -> Settings {
        fs::read(paths.root.join("settings.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        write_private(&paths.root.join("settings.json"), &serde_json::to_vec_pretty(self)?)
    }
}
