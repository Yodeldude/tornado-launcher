//! Launcher logic with no user interface: downloads, installs, launching,
//! accounts, mod sites and the pack server client.

pub mod auth;
pub mod curseforge;
pub mod hangar;
pub mod import;
pub mod instance;
pub mod launch;
pub mod loaders;
pub mod modinfo;
pub mod modrinth;
pub mod mojang;
pub mod net;
pub mod packs;
pub mod selfupdate;
pub mod serverpacks;
pub mod settings;
pub mod sites;
pub mod updates;
pub mod worlds;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

pub use tl_common as common;

pub const LAUNCHER_NAME: &str = "tornado-launcher";
pub const LAUNCHER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where everything lives on disk.
#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn new(root: PathBuf) -> Self {
        Paths { root }
    }
    /// Shared Minecraft files: `versions`, `libraries`, `assets`.
    pub fn mc(&self) -> PathBuf {
        self.root.join("minecraft")
    }
    pub fn versions(&self) -> PathBuf {
        self.mc().join("versions")
    }
    pub fn libraries(&self) -> PathBuf {
        self.mc().join("libraries")
    }
    pub fn assets(&self) -> PathBuf {
        self.mc().join("assets")
    }
    pub fn runtimes(&self) -> PathBuf {
        self.root.join("runtimes")
    }
    pub fn instances(&self) -> PathBuf {
        self.root.join("instances")
    }
    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }
}

#[derive(Clone, Debug, Default)]
pub struct ProgressState {
    pub stage: String,
    pub done: u64,
    pub total: u64,
    pub log: Vec<String>,
    pub cancelled: bool,
}

/// Shared progress for one background job. Cheap to clone.
#[derive(Clone, Default)]
pub struct Progress(Arc<Mutex<ProgressState>>);

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }
    /// Start a new stage and reset the counters.
    pub fn stage(&self, s: impl Into<String>) {
        let mut st = self.0.lock().unwrap();
        st.stage = s.into();
        st.done = 0;
        st.total = 0;
        let line = st.stage.clone();
        st.log.push(line);
    }
    pub fn set_total(&self, n: u64) {
        self.0.lock().unwrap().total = n;
    }
    pub fn add_total(&self, n: u64) {
        self.0.lock().unwrap().total += n;
    }
    pub fn add(&self, n: u64) {
        self.0.lock().unwrap().done += n;
    }
    pub fn log(&self, s: impl Into<String>) {
        self.0.lock().unwrap().log.push(s.into());
    }
    pub fn cancel(&self) {
        self.0.lock().unwrap().cancelled = true;
    }
    /// Returns an error once the job has been cancelled.
    pub fn check(&self) -> anyhow::Result<()> {
        if self.0.lock().unwrap().cancelled {
            anyhow::bail!("cancelled");
        }
        Ok(())
    }
    pub fn snapshot(&self) -> ProgressState {
        self.0.lock().unwrap().clone()
    }
}

pub fn os_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

pub fn classpath_separator() -> &'static str {
    if cfg!(target_os = "windows") { ";" } else { ":" }
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Writes a file that only the current user can read (on Unix).
pub fn write_private(path: &std::path::Path, data: &[u8]) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("new");
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(data)?;
    }
    #[cfg(not(unix))]
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
