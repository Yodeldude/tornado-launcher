//! Tornado Launcher: the desktop window. All real work lives in `tl-core`
//! and runs on background threads; this file wires results into the UI.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod tabs;

use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader},
    path::PathBuf,
    process::Child,
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use eframe::egui;
use tl_core::{
    auth::{self, Account, DeviceCode},
    common::{Loader, ModEntry, PackSummary},
    instance::{self, Instance},
    mojang::VersionEntry,
    packs::UploadChoice,
    settings::Settings,
    sites::{Hit, Kind, Site, SiteFile},
    Paths, Progress,
};

/// Pack server used when none is set in Settings.
pub const DEFAULT_SERVER: &str = "https://packs.yodelingtornado.com";
/// Azure application id used for Microsoft login when none is set in
/// Settings. It identifies the app and is not a secret.
pub const DEFAULT_MS_CLIENT_ID: &str = "2e3c1bd3-abb2-4ccf-b77b-256182d0c601";

/// CurseForge API key built in by `build.rs`, scrambled; empty when the
/// build had none.
const CF_KEY_SCRAMBLED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cf_key.bin"));
/// Must match `MASK` in `build.rs`.
const CF_MASK: &[u8] = b"tornado-launcher-curseforge";

/// The built-in CurseForge key, used when Settings has none.
fn built_in_cf_key() -> String {
    CF_KEY_SCRAMBLED.iter().enumerate().map(|(i, b)| (b ^ CF_MASK[i % CF_MASK.len()] ^ (i as u8).wrapping_mul(31)) as char).collect()
}

pub fn has_built_in_cf_key() -> bool {
    !CF_KEY_SCRAMBLED.is_empty()
}

pub const ACCENT: egui::Color32 = egui::Color32::from_rgb(88, 166, 255);
pub const GOOD: egui::Color32 = egui::Color32::from_rgb(96, 200, 120);
pub const BAD: egui::Color32 = egui::Color32::from_rgb(240, 100, 100);
pub const DIM: egui::Color32 = egui::Color32::from_rgb(150, 156, 166);

/// A value that is fetched in the background.
pub enum Loadable<T> {
    Idle,
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Loadable<T> {
    pub fn set(&mut self, r: Result<T>) {
        *self = match r {
            Ok(v) => Loadable::Ready(v),
            Err(e) => Loadable::Failed(format!("{e:#}")),
        };
    }
    pub fn ready(&self) -> Option<&T> {
        match self {
            Loadable::Ready(v) => Some(v),
            _ => None,
        }
    }
    pub fn is_idle(&self) -> bool {
        matches!(self, Loadable::Idle)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Instances,
    ServerPacks,
    Browse,
    Server,
    Accounts,
    Settings,
}

/// What a file dialog was opened for.
#[derive(Clone, Debug)]
pub enum PickFor {
    LocalMod(String),
    ServerMod,
    PackFile,
    ImportFolder,
    Java,
    InstanceJava(String),
    /// A plugin jar for a server pack.
    LocalPlugin(String),
    /// An existing server folder for a new server pack.
    ServerFolder,
    /// A resource pack or shader pack file for an instance.
    Content(String, Kind),
    /// A zip that holds a world, for an instance.
    WorldZip(String),
    /// Where to save the backup of (instance, world folder).
    WorldBackup(String, String),
}

pub enum Msg {
    Versions(Result<Vec<VersionEntry>>),
    LoaderVersions(Loader, String, Result<Vec<String>>),
    Search(u64, Result<Vec<Hit>>),
    Files(u64, Result<Vec<SiteFile>>),
    Packs(Result<Vec<PackSummary>>),
    ServerMods(Result<Vec<ModEntry>>),
    ServerName(Result<String>),
    Done { job: u64, result: Result<String>, log: Vec<String> },
    GameStarted { instance: String, child: Child },
    AccountRefreshed(Account),
    LoginCode(Result<DeviceCode>),
    LoginDone(Result<Account>),
    Update(String, Option<u32>),
    Picked(PickFor, Option<PathBuf>),
    Discovered(Vec<tl_core::import::Detected>),
    /// Mod updates found for an instance, and how many mods were recognised.
    ModUpdates(String, Result<(Vec<tl_core::updates::ModUpdate>, usize)>),
    /// A check for a newer launcher finished; true when the user asked.
    SelfUpdate(bool, Result<Option<tl_core::selfupdate::Release>>),
    SelfUpdated,
    /// Plugin updates found for a server pack.
    PluginUpdates(String, Result<(Vec<tl_core::updates::ModUpdate>, usize)>),
    /// An instance of another launcher was read; the folder is a temporary
    /// one to delete afterwards when it came out of an archive.
    ImportDetected(Result<(tl_core::import::Detected, Option<PathBuf>)>),
    /// Names, descriptions and icons for the mods of (instance, list signature).
    ModInfo(String, u64, Result<HashMap<String, tl_core::modinfo::ModInfo>>),
    /// The long description for the mod page of (instance, file).
    ModPage(String, String, Result<tl_core::modinfo::Page>),
}

pub struct Job {
    pub id: u64,
    pub label: String,
    pub progress: Progress,
}

pub struct Game {
    pub instance: String,
    pub child: Child,
    pub log: Arc<Mutex<VecDeque<String>>>,
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub at: Instant,
    /// Shows a "Restart now" button and stays until it is closed.
    pub restart: bool,
}

/// GitHub repository the launcher updates itself from.
pub const REPO: &str = "Yodeldude/tornado-launcher";

/// What the instance page shows below its buttons.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InstView {
    Mods,
    ResourcePacks,
    Shaders,
    Worlds,
    Configs,
    Options,
}

/// The "Configs" page of one instance.
pub struct ConfigState {
    pub instance: String,
    pub files: Vec<tl_core::instance::ConfigFile>,
    pub filter: String,
    pub open: Option<OpenConfig>,
}

/// A settings file open in the editor.
pub struct OpenConfig {
    pub rel: String,
    pub text: String,
    /// The text as it is on disk, to tell whether there are changes.
    pub saved: String,
    pub error: Option<String>,
}

/// What is known about the mods of one instance, by file name.
pub struct ModInfoState {
    pub instance: String,
    /// Changes when files are added, removed or replaced.
    pub sig: u64,
    pub map: HashMap<String, tl_core::modinfo::ModInfo>,
    pub loading: bool,
}

/// The page of one mod, shown in place of the mod list.
pub struct ModPageState {
    pub instance: String,
    /// File name without `.disabled`.
    pub file: String,
    pub info: tl_core::modinfo::ModInfo,
    pub page: Loadable<tl_core::modinfo::Page>,
}

/// Mod updates found for one instance; the flag says whether to apply each.
pub struct ModUpdateState {
    pub instance: String,
    pub state: Loadable<(Vec<(tl_core::updates::ModUpdate, bool)>, usize)>,
}

/// The "New server pack" window.
pub struct NewServerPack {
    pub open: bool,
    pub name: String,
    pub mc: String,
    pub platform: String,
    pub folder: String,
}

/// The "Import" window.
pub struct ImportState {
    pub open: bool,
    pub found: Loadable<Vec<tl_core::import::Detected>>,
    pub filter: String,
    /// An instance whose version or loader the user must confirm.
    pub confirm: Option<(tl_core::import::Detected, Option<PathBuf>)>,
}

pub struct NewInstance {
    pub open: bool,
    pub name: String,
    pub mc: String,
    pub filter: String,
    pub snapshots: bool,
    pub loader: Loader,
    pub loader_version: String,
    /// Loader versions for the (loader, Minecraft version) they belong to.
    pub loader_versions: Loadable<Vec<String>>,
    pub loaded_for: Option<(Loader, String)>,
}

pub struct Browse {
    pub site: Site,
    pub kind: Kind,
    pub query: String,
    pub target: Option<String>,
    /// Server pack that plugins are installed into.
    pub plugin_target: Option<String>,
    pub seq: u64,
    pub results: Loadable<Vec<Hit>>,
    pub selected: Option<Hit>,
    pub files: Loadable<Vec<SiteFile>>,
}

pub struct UploadForm {
    pub instance: Option<String>,
    pub pack_id: String,
    pub name: String,
    pub description: String,
    pub choices: Vec<UploadChoice>,
    pub choices_for: Option<String>,
}

pub struct ModUploadForm {
    pub path: Option<PathBuf>,
    pub name: String,
    pub mc_version: String,
    pub loader: Option<Loader>,
}

pub struct ServerTab {
    pub name: Loadable<String>,
    pub packs: Loadable<Vec<PackSummary>>,
    pub mods: Loadable<Vec<ModEntry>>,
    pub upload: UploadForm,
    pub mod_upload: ModUploadForm,
    pub mod_target: Option<String>,
    /// Show only modpacks of this uploader; None shows all, and an empty
    /// name stands for packs without a known uploader.
    pub uploader_filter: Option<String>,
}

pub struct Login {
    pub code: Loadable<DeviceCode>,
    pub progress: Progress,
}

pub struct App {
    pub ctx: egui::Context,
    pub paths: Paths,
    pub settings: Settings,
    pub accounts: Vec<Account>,
    pub instances: Vec<Instance>,
    pub tab: Tab,
    pub selected: Option<String>,
    /// Text typed into the search box above the instance list.
    pub inst_filter: String,
    pub tx: mpsc::Sender<Msg>,
    pub rx: mpsc::Receiver<Msg>,
    pub jobs: Vec<Job>,
    pub next_job: u64,
    pub toasts: Vec<Toast>,
    pub activity: Vec<String>,
    pub show_activity: bool,
    pub versions: Loadable<Vec<VersionEntry>>,
    pub new_inst: NewInstance,
    pub import: ImportState,
    pub server_packs: Vec<tl_core::serverpacks::ServerPack>,
    pub selected_pack: Option<String>,
    pub new_pack: NewServerPack,
    pub confirm_delete_server_pack: Option<String>,
    pub plugin_updates: Option<ModUpdateState>,
    pub inst_view: InstView,
    pub mod_updates: Option<ModUpdateState>,
    pub configs: Option<ConfigState>,
    pub mod_info: Option<ModInfoState>,
    pub mod_page: Option<ModPageState>,
    pub md_cache: egui_commonmark::CommonMarkCache,
    /// Worlds of (instance id), read at the given time.
    pub worlds_cache: Option<(String, Instant, Vec<tl_core::worlds::World>)>,
    /// Where this program is on disk, noted at start.
    pub exe: Option<PathBuf>,
    pub self_update: Option<tl_core::selfupdate::Release>,
    pub self_update_done: bool,
    pub browse: Browse,
    pub server: ServerTab,
    pub game: Option<Game>,
    pub game_log: Arc<Mutex<VecDeque<String>>>,
    pub login: Option<Login>,
    pub offline_name: String,
    pub updates: HashMap<String, u32>,
    pub confirm_delete: Option<String>,
    /// Instance being cloned and the name typed for the copy.
    pub clone: Option<(String, String)>,
    pub confirm_delete_pack: Option<String>,
    /// Development aid: save a picture of the window to this file and quit.
    shot: Option<PathBuf>,
    frames: u32,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, paths: Paths) -> Self {
        style(&cc.egui_ctx);
        // Lets the window show pictures from the web and from files.
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        let mut settings = Settings::load(&paths);
        if settings.server_url.is_empty() {
            settings.server_url = DEFAULT_SERVER.to_string();
        }
        if settings.ms_client_id.trim().is_empty() {
            settings.ms_client_id = DEFAULT_MS_CLIENT_ID.to_string();
        }
        let accounts = auth::load_accounts(&paths);
        let instances = instance::list(&paths);
        let mut app = App {
            ctx: cc.egui_ctx.clone(),
            selected: instances.first().map(|i| i.id.clone()),
            inst_filter: std::env::var("TORNADO_FILTER").unwrap_or_default(),
            paths,
            settings,
            accounts,
            instances,
            tab: Tab::Instances,
            tx,
            rx,
            jobs: vec![],
            next_job: 1,
            toasts: vec![],
            activity: vec![],
            show_activity: false,
            versions: Loadable::Idle,
            new_inst: NewInstance {
                open: false,
                name: String::new(),
                mc: String::new(),
                filter: String::new(),
                snapshots: false,
                loader: Loader::Vanilla,
                loader_version: String::new(),
                loader_versions: Loadable::Idle,
                loaded_for: None,
            },
            import: ImportState { open: false, found: Loadable::Idle, filter: String::new(), confirm: None },
            server_packs: vec![],
            selected_pack: None,
            new_pack: NewServerPack { open: false, name: String::new(), mc: String::new(), platform: "Paper".into(), folder: String::new() },
            confirm_delete_server_pack: None,
            plugin_updates: None,
            inst_view: InstView::Mods,
            mod_updates: None,
            configs: None,
            mod_info: None,
            mod_page: None,
            md_cache: egui_commonmark::CommonMarkCache::default(),
            worlds_cache: None,
            exe: std::env::current_exe().ok(),
            self_update: None,
            self_update_done: false,
            browse: Browse {
                site: Site::Modrinth,
                kind: Kind::Mod,
                query: String::new(),
                target: None,
                plugin_target: None,
                seq: 0,
                results: Loadable::Idle,
                selected: None,
                files: Loadable::Idle,
            },
            server: ServerTab {
                uploader_filter: None,
                name: Loadable::Idle,
                packs: Loadable::Idle,
                mods: Loadable::Idle,
                upload: UploadForm {
                    instance: None,
                    pack_id: String::new(),
                    name: String::new(),
                    description: String::new(),
                    choices: vec![],
                    choices_for: None,
                },
                mod_upload: ModUploadForm { path: None, name: String::new(), mc_version: String::new(), loader: None },
                mod_target: None,
            },
            game: None,
            game_log: Arc::new(Mutex::new(VecDeque::new())),
            login: None,
            offline_name: String::new(),
            updates: HashMap::new(),
            confirm_delete: None,
            clone: None,
            confirm_delete_pack: None,
            shot: std::env::var_os("TORNADO_SHOT").map(PathBuf::from),
            frames: 0,
        };
        if app.shot.is_some() {
            app.tab = match std::env::var("TORNADO_TAB").as_deref() {
                Ok("browse") => Tab::Browse,
                Ok("server") => Tab::Server,
                Ok("serverpacks") => Tab::ServerPacks,
                Ok("accounts") => Tab::Accounts,
                Ok("settings") => Tab::Settings,
                _ => Tab::Instances,
            };
            if std::env::var_os("TORNADO_NEW").is_some() {
                app.new_inst.open = true;
                app.new_inst.loader = Loader::Fabric;
                app.versions = Loadable::Loading;
                app.fetch(|| Msg::Versions(tl_core::mojang::version_list()));
            }
            if let Ok(id) = std::env::var("TORNADO_SELECT") {
                app.selected = Some(id);
            }
            app.inst_view = match std::env::var("TORNADO_VIEW").as_deref() {
                Ok("resourcepacks") => InstView::ResourcePacks,
                Ok("shaders") => InstView::Shaders,
                Ok("worlds") => InstView::Worlds,
                Ok("options") => InstView::Options,
                Ok("configs") => InstView::Configs,
                _ => InstView::Mods,
            };
            if let (Some(id), true) = (app.selected.clone(), std::env::var_os("TORNADO_CHECK_MODS").is_some()) {
                app.check_mod_updates(id);
            }
            app.browse.kind = match std::env::var("TORNADO_KIND").as_deref() {
                Ok("shaders") => Kind::Shader,
                Ok("resourcepacks") => Kind::ResourcePack,
                Ok("worlds") => Kind::World,
                Ok("plugins") => Kind::Plugin,
                Ok("servermods") => Kind::ServerMod,
                _ => app.browse.kind,
            };
            app.reload_server_packs();
            app.browse.plugin_target = app.selected_pack.clone();
            if app.browse.kind != Kind::Mod {
                app.browse.target = app.selected.clone();
            }
            // Lets a picture show the update notice: pretend to be older.
            if let Ok(version) = std::env::var("TORNADO_PRETEND_VERSION") {
                app.fetch(move || Msg::SelfUpdate(false, tl_core::selfupdate::check(REPO, &version)));
            }
            // Shows the notice that follows a finished launcher update.
            if std::env::var_os("TORNADO_UPDATED").is_some() {
                app.self_update = Some(tl_core::selfupdate::Release { version: "9.9.9".into(), url: String::new(), size: 0, sha256: None, notes: String::new() });
                app.handle(Msg::SelfUpdated);
            }
            if let (Some(id), true) = (app.selected.clone(), std::env::var_os("TORNADO_CLONE").is_some()) {
                app.clone = Some((id, "My copy".into()));
            }
            if std::env::var_os("TORNADO_IMPORT").is_some() {
                app.open_import();
            }
            if std::env::var("TORNADO_SITE").as_deref() == Ok("curseforge") {
                app.browse.site = Site::CurseForge;
            }
            if let Ok(q) = std::env::var("TORNADO_QUERY") {
                app.browse.query = q;
            }
        }
        app.reload_server_packs();
        app.check_updates();
        if let Some(exe) = &app.exe {
            tl_core::selfupdate::clean_up(exe);
        }
        if app.shot.is_none() && std::env::var_os("TORNADO_NO_UPDATE").is_none() {
            app.check_self_update(false);
        }
        app
    }

    /// Looks for a newer launcher on GitHub. `asked` is true when the user
    /// pressed the button, so the answer is always shown.
    pub fn check_self_update(&mut self, asked: bool) {
        self.fetch(move || Msg::SelfUpdate(asked, tl_core::selfupdate::check(REPO, tl_core::LAUNCHER_VERSION)));
    }

    fn install_self_update(&mut self) {
        let (Some(release), Some(exe)) = (self.self_update.clone(), self.exe.clone()) else { return };
        let tx = self.tx.clone();
        self.job("Updating the launcher", move |p| {
            tl_core::selfupdate::install(&release, &exe, p)?;
            let _ = tx.send(Msg::SelfUpdated);
            // The notice with the restart button is shown when that message arrives.
            Ok(String::new())
        });
    }

    fn restart(&mut self) {
        let Some(exe) = self.exe.clone() else { return };
        match std::process::Command::new(&exe).args(std::env::args_os().skip(1)).spawn() {
            Ok(_) => self.ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(e) => self.toast(format!("Could not restart: {e}. Close the launcher and open it again."), true),
        }
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        self.activity.push(if error { format!("Error: {text}") } else { text.clone() });
        self.toasts.push(Toast { text, error, at: Instant::now(), restart: false });
    }

    /// Runs `f` on a background thread and delivers its message.
    pub fn fetch<F>(&self, f: F)
    where
        F: FnOnce() -> Msg + Send + 'static,
    {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }

    /// Runs a long task with a progress bar. The returned text is shown
    /// when it finishes.
    pub fn job<F>(&mut self, label: impl Into<String>, f: F)
    where
        F: FnOnce(&Progress) -> Result<String> + Send + 'static,
    {
        let id = self.next_job;
        self.next_job += 1;
        let progress = Progress::new();
        self.jobs.push(Job { id, label: label.into(), progress: progress.clone() });
        self.fetch(move || {
            let result = f(&progress);
            Msg::Done { job: id, result, log: progress.snapshot().log }
        });
    }

    /// The CurseForge key to use: the one in Settings, else the built-in one.
    pub fn cf_key(&self) -> String {
        let own = self.settings.curseforge_key.trim();
        if own.is_empty() { built_in_cf_key() } else { own.to_string() }
    }

    pub fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub fn reload_instances(&mut self) {
        self.instances = instance::list(&self.paths);
        if !self.instances.iter().any(|i| Some(&i.id) == self.selected.as_ref()) {
            self.selected = self.instances.first().map(|i| i.id.clone());
        }
    }

    pub fn reload_server_packs(&mut self) {
        self.server_packs = tl_core::serverpacks::list(&self.paths);
        if !self.server_packs.iter().any(|p| Some(&p.id) == self.selected_pack.as_ref()) {
            self.selected_pack = self.server_packs.first().map(|p| p.id.clone());
        }
    }

    pub fn server_pack(&self, id: &str) -> Option<&tl_core::serverpacks::ServerPack> {
        self.server_packs.iter().find(|p| p.id == id)
    }

    pub fn instance(&self, id: &str) -> Option<&Instance> {
        self.instances.iter().find(|i| i.id == id)
    }

    pub fn account(&self) -> Option<Account> {
        let key = self.settings.selected_account.as_ref()?;
        self.accounts.iter().find(|a| &a.key() == key).cloned()
    }

    pub fn save_settings(&mut self) {
        if let Err(e) = self.settings.save(&self.paths) {
            self.toast(format!("Could not save settings: {e:#}"), true);
        }
    }

    pub fn save_accounts(&mut self) {
        if let Err(e) = auth::save_accounts(&self.paths, &self.accounts) {
            self.toast(format!("Could not save accounts: {e:#}"), true);
        }
    }

    /// Asks the pack server whether linked instances have a newer version.
    pub fn check_updates(&mut self) {
        for inst in self.instances.clone() {
            if inst.pack.as_ref().is_some_and(|l| !l.server.is_empty()) {
                self.fetch(move || {
                    let newer = tl_core::packs::update_available(&inst).ok().flatten();
                    Msg::Update(inst.id.clone(), newer)
                });
            }
        }
    }

    pub fn pick_file(&self, purpose: PickFor, title: &str, filter: Option<(&str, &[&str])>) {
        let mut dialog = rfd::FileDialog::new().set_title(title);
        if let Some((name, exts)) = filter {
            dialog = dialog.add_filter(name, exts);
        }
        self.fetch(move || Msg::Picked(purpose, dialog.pick_file()));
    }

    /// Asks where to save a file.
    pub fn pick_save(&self, purpose: PickFor, title: &str, file_name: &str) {
        let dialog = rfd::FileDialog::new().set_title(title).set_file_name(file_name);
        self.fetch(move || Msg::Picked(purpose, dialog.save_file()));
    }

    pub fn pick_folder(&self, purpose: PickFor, title: &str) {
        let dialog = rfd::FileDialog::new().set_title(title);
        self.fetch(move || Msg::Picked(purpose, dialog.pick_folder()));
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Versions(r) => {
                self.versions.set(r);
                if self.new_inst.mc.is_empty() {
                    if let Some(v) = self.versions.ready().and_then(|l| l.iter().find(|v| v.kind == "release")) {
                        self.new_inst.mc = v.id.clone();
                    }
                }
            }
            Msg::LoaderVersions(loader, mc, r) => {
                if self.new_inst.loaded_for == Some((loader, mc)) {
                    self.new_inst.loader_version =
                        r.as_ref().ok().and_then(|l| l.first().cloned()).unwrap_or_default();
                    self.new_inst.loader_versions.set(r);
                }
            }
            Msg::Search(seq, r) => {
                if seq == self.browse.seq {
                    self.browse.results.set(r);
                }
            }
            Msg::Files(seq, r) => {
                if seq == self.browse.seq {
                    self.browse.files.set(r);
                }
            }
            Msg::Packs(r) => self.server.packs.set(r),
            Msg::ServerMods(r) => self.server.mods.set(r),
            Msg::ServerName(r) => self.server.name.set(r),
            Msg::Done { job, result, log } => {
                self.jobs.retain(|j| j.id != job);
                self.worlds_cache = None;
                self.reload_server_packs();
                self.activity.extend(log);
                self.reload_instances();
                match result {
                    Ok(text) if text.is_empty() => {}
                    Ok(text) => self.toast(text, false),
                    Err(e) if e.to_string() == "cancelled" => self.toast("Cancelled", false),
                    Err(e) => self.toast(format!("{e:#}"), true),
                }
            }
            Msg::GameStarted { instance, mut child } => {
                let log = self.game_log.clone();
                log.lock().unwrap().clear();
                let out = child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>);
                let err = child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>);
                for stream in [out, err].into_iter().flatten() {
                    let log = log.clone();
                    let ctx = self.ctx.clone();
                    std::thread::spawn(move || {
                        for line in BufReader::new(stream).lines().map_while(Result::ok) {
                            let mut l = log.lock().unwrap();
                            if l.len() >= 3000 {
                                l.pop_front();
                            }
                            l.push_back(line);
                            drop(l);
                            ctx.request_repaint_after(Duration::from_millis(200));
                        }
                    });
                }
                self.game = Some(Game { instance, child, log });
            }
            Msg::AccountRefreshed(account) => {
                if let Some(a) = self.accounts.iter_mut().find(|a| a.key() == account.key()) {
                    *a = account;
                    self.save_accounts();
                }
            }
            Msg::LoginCode(r) => {
                if let Some(login) = &mut self.login {
                    match r {
                        Ok(code) => {
                            let client = self.settings.ms_client_id.clone();
                            let progress = login.progress.clone();
                            let c = code.clone();
                            login.code = Loadable::Ready(code);
                            self.fetch(move || Msg::LoginDone(auth::finish_device_login(&client, &c, &progress)));
                        }
                        Err(e) => {
                            self.login = None;
                            self.toast(format!("{e:#}"), true);
                        }
                    }
                }
            }
            Msg::LoginDone(r) => {
                self.login = None;
                match r {
                    Ok(account) => {
                        self.accounts.retain(|a| a.key() != account.key());
                        self.settings.selected_account = Some(account.key());
                        self.toast(format!("Signed in as {}", account.name), false);
                        self.accounts.push(account);
                        self.save_accounts();
                        self.save_settings();
                    }
                    Err(e) if e.to_string() == "cancelled" => {}
                    Err(e) => self.toast(format!("{e:#}"), true),
                }
            }
            Msg::Update(id, newer) => match newer {
                Some(v) => {
                    self.updates.insert(id, v);
                }
                None => {
                    self.updates.remove(&id);
                }
            },
            Msg::Picked(purpose, path) => {
                if let Some(path) = path {
                    self.picked(purpose, path);
                }
            }
            Msg::Discovered(list) => self.import.found = Loadable::Ready(list),
            Msg::ModUpdates(instance, r) => {
                if let Some(st) = self.mod_updates.as_mut().filter(|s| s.instance == instance) {
                    st.state.set(r.map(|(list, known)| (list.into_iter().map(|u| { let on = u.same_or_more_stable(); (u, on) }).collect(), known)));
                }
            }
            Msg::SelfUpdate(asked, r) => match r {
                Ok(Some(release)) => {
                    if asked {
                        self.toast(format!("Version {} is available. Press \"Update launcher\" on the left.", release.version), false);
                    }
                    self.self_update = Some(release);
                }
                Ok(None) => {
                    if asked {
                        self.toast("You have the newest version", false);
                    }
                }
                Err(e) => {
                    if asked {
                        self.toast(format!("Could not check for a newer launcher: {e:#}"), true);
                    } else {
                        self.activity.push(format!("Could not check for a newer launcher: {e:#}"));
                    }
                }
            },
            Msg::SelfUpdated => {
                self.self_update_done = true;
                let version = self.self_update.as_ref().map(|r| r.version.clone()).unwrap_or_default();
                let text = format!("Version {version} is installed. Restart the launcher to use it.");
                self.activity.push(text.clone());
                self.toasts.push(Toast { text, error: false, at: Instant::now(), restart: true });
            }
            Msg::PluginUpdates(pack, r) => {
                if let Some(st) = self.plugin_updates.as_mut().filter(|s| s.instance == pack) {
                    st.state.set(r.map(|(list, known)| (list.into_iter().map(|u| { let on = u.same_or_more_stable(); (u, on) }).collect(), known)));
                }
            }
            Msg::ImportDetected(r) => match r {
                Ok((d, temp)) => self.import_detected(d, temp),
                Err(e) => self.toast(format!("{e:#}"), true),
            },
            Msg::ModInfo(instance, sig, r) => {
                if let Some(st) = self.mod_info.as_mut().filter(|st| st.instance == instance && st.sig == sig) {
                    st.loading = false;
                    match r {
                        Ok(map) => st.map = map,
                        Err(e) => self.activity.push(format!("Could not read mod details: {e:#}")),
                    }
                    // Development aid: open the page of the first mod whose file name contains this.
                    if let Ok(want) = std::env::var("TORNADO_MODPAGE") {
                        let found = self.mod_info.as_ref().and_then(|st| st.map.keys().find(|k| k.to_lowercase().contains(&want.to_lowercase())).cloned());
                        if let (Some(file), true) = (found, self.shot.is_some() && self.mod_page.is_none()) {
                            self.open_mod_page(&instance, &file);
                        }
                    }
                }
            }
            Msg::ModPage(instance, file, r) => {
                if let Some(st) = self.mod_page.as_mut().filter(|st| st.instance == instance && st.file == file) {
                    st.page.set(r);
                }
            }
        }
    }

    /// Notices when the game has closed.
    fn poll_game(&mut self) {
        let Some(game) = &mut self.game else { return };
        match game.child.try_wait() {
            Ok(Some(status)) => {
                let ok = status.success();
                let text = if ok { "Minecraft closed".to_string() } else { format!("Minecraft stopped with an error ({status})") };
                self.game = None;
                self.toast(text, !ok);
            }
            Ok(None) => self.ctx.request_repaint_after(Duration::from_millis(500)),
            Err(_) => self.game = None,
        }
    }

    fn nav(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        ui.label(egui::RichText::new("Tornado Launcher").size(19.0).strong().color(ACCENT));
        ui.add_space(12.0);
        for (tab, label) in [
            (Tab::Instances, "Instances"),
            (Tab::ServerPacks, "Server packs"),
            (Tab::Browse, "Mods & more"),
            (Tab::Server, "My server"),
            (Tab::Accounts, "Accounts"),
            (Tab::Settings, "Settings"),
        ] {
            let button = egui::Button::new(egui::RichText::new(label).size(15.0))
                .selected(self.tab == tab)
                .min_size(egui::vec2(ui.available_width(), 34.0));
            if ui.add(button).clicked() {
                self.tab = tab;
            }
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.add_space(8.0);
            match self.account() {
                Some(a) => {
                    ui.label(egui::RichText::new(if a.is_microsoft() { "Microsoft account" } else { "Offline account" }).color(DIM).small());
                    ui.label(egui::RichText::new(a.name).strong());
                }
                None => {
                    if ui.link("Add an account").clicked() {
                        self.tab = Tab::Accounts;
                    }
                }
            }
            ui.separator();
            if let Some(release) = self.self_update.clone() {
                if self.self_update_done {
                    if ui.add_enabled(self.game.is_none() && !self.busy(), egui::Button::new("Restart to finish")).clicked() {
                        self.restart();
                    }
                    ui.label(egui::RichText::new(format!("Version {} is installed", release.version)).color(GOOD).small());
                } else {
                    if ui.add_enabled(!self.busy(), egui::Button::new(egui::RichText::new("Update launcher").strong())).clicked() {
                        self.install_self_update();
                    }
                    ui.label(egui::RichText::new(format!("Version {} is available", release.version)).color(ACCENT).small());
                }
                ui.separator();
            }
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let mut cancel = None;
        for job in &self.jobs {
            let s = job.progress.snapshot();
            ui.horizontal(|ui| {
                ui.spinner();
                let stage = if s.stage.is_empty() { job.label.clone() } else { format!("{}: {}", job.label, s.stage) };
                ui.label(stage);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Cancel").clicked() {
                        cancel = Some(job.progress.clone());
                    }
                    if s.total > 0 {
                        let frac = (s.done as f32 / s.total as f32).clamp(0.0, 1.0);
                        ui.add(egui::ProgressBar::new(frac).desired_width(220.0).show_percentage());
                    }
                });
            });
        }
        if let Some(p) = cancel {
            p.cancel();
        }
        ui.horizontal(|ui| {
            let label = if self.show_activity { "Hide activity log" } else { "Activity log" };
            if ui.small_button(label).clicked() {
                self.show_activity = !self.show_activity;
            }
            if self.game.is_some() {
                ui.label(egui::RichText::new("Minecraft is running").color(GOOD));
            }
        });
        if self.show_activity {
            egui::ScrollArea::vertical().id_salt("activity").max_height(150.0).stick_to_bottom(true).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                for line in self.activity.iter().rev().take(300).rev() {
                    ui.label(egui::RichText::new(line).monospace().small());
                }
            });
        }
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        self.toasts.retain(|t| t.restart || t.at.elapsed() < Duration::from_secs(if t.error { 12 } else { 5 }));
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        let mut dismiss = None;
        let mut restart = false;
        // Restarting would close a running game's log and stop a job.
        let can_restart = self.game.is_none() && self.jobs.is_empty();
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(egui::Align2::RIGHT_TOP, [-14.0, 14.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for (i, t) in self.toasts.iter().enumerate() {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_max_width(380.0);
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(if t.error { "Error" } else { "Done" }).strong().color(if t.error { BAD } else { GOOD }));
                            if ui.small_button("x").clicked() {
                                dismiss = Some(i);
                            }
                        });
                        ui.label(&t.text);
                        if t.restart {
                            let button = egui::Button::new(egui::RichText::new("Restart now").strong());
                            if ui.add_enabled(can_restart, button).on_disabled_hover_text("Close Minecraft first").clicked() {
                                restart = true;
                            }
                        }
                    });
                    ui.add_space(4.0);
                }
            });
        if let Some(i) = dismiss {
            self.toasts.remove(i);
        }
        if restart {
            self.restart();
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(msg) = self.rx.try_recv() {
            self.handle(msg);
        }
        self.poll_game();
        if self.busy() || self.login.is_some() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }

        egui::SidePanel::left("nav").exact_width(190.0).resizable(false).show(ctx, |ui| self.nav(ui));
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(4.0);
            self.status_bar(ui);
            ui.add_space(4.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Instances => self.tab_instances(ui),
            Tab::ServerPacks => self.tab_server_packs(ui),
            Tab::Browse => self.tab_browse(ui),
            Tab::Server => self.tab_server(ui),
            Tab::Accounts => self.tab_accounts(ui),
            Tab::Settings => self.tab_settings(ui),
        });
        self.windows(ctx);
        self.toasts(ctx);
        self.screenshot(ctx);
    }
}

impl App {
    /// Saves the window as a PPM picture a few seconds after start, then
    /// quits. Only active when TORNADO_SHOT is set.
    fn screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.shot.clone() else { return };
        self.frames += 1;
        ctx.request_repaint_after(Duration::from_millis(50));
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let mut data = format!("P6\n{} {}\n255\n", image.size[0], image.size[1]).into_bytes();
            for px in &image.pixels {
                data.extend_from_slice(&[px.r(), px.g(), px.b()]);
            }
            let _ = std::fs::write(&path, data);
            self.shot = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.frames == std::env::var("TORNADO_SHOT_FRAMES").ok().and_then(|f| f.parse().ok()).unwrap_or(80) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
    }
}

fn style(ctx: &egui::Context) {
    ctx.set_visuals(egui::Visuals::dark());
    ctx.style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 7.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
        s.visuals.selection.bg_fill = egui::Color32::from_rgb(40, 90, 150);
        s.visuals.hyperlink_color = ACCENT;
        for (style, size) in [
            (egui::TextStyle::Body, 14.5),
            (egui::TextStyle::Button, 14.5),
            (egui::TextStyle::Heading, 21.0),
            (egui::TextStyle::Small, 12.0),
            (egui::TextStyle::Monospace, 13.0),
        ] {
            let family = if style == egui::TextStyle::Monospace { egui::FontFamily::Monospace } else { egui::FontFamily::Proportional };
            s.text_styles.insert(style, egui::FontId::new(size, family));
        }
    });
}

fn data_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("TORNADO_LAUNCHER_DATA") {
        return PathBuf::from(custom);
    }
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("tornado-launcher")
}

fn main() -> eframe::Result<()> {
    let paths = Paths::new(data_dir());
    let _ = std::fs::create_dir_all(&paths.root);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Tornado Launcher")
            .with_app_id("tornado-launcher")
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([860.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native("Tornado Launcher", options, Box::new(move |cc| Ok(Box::new(App::new(cc, paths)))))
}
