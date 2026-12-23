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
    /// An instance of another launcher was read; the folder is a temporary
    /// one to delete afterwards when it came out of an archive.
    ImportDetected(Result<(tl_core::import::Detected, Option<PathBuf>)>),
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
    pub browse: Browse,
    pub server: ServerTab,
    pub game: Option<Game>,
    pub game_log: Arc<Mutex<VecDeque<String>>>,
    pub login: Option<Login>,
    pub offline_name: String,
    pub updates: HashMap<String, u32>,
    pub confirm_delete: Option<String>,
    pub confirm_delete_pack: Option<String>,
    /// Development aid: save a picture of the window to this file and quit.
    shot: Option<PathBuf>,
    frames: u32,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, paths: Paths) -> Self {
        style(&cc.egui_ctx);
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
            browse: Browse {
                site: Site::Modrinth,
                kind: Kind::Mod,
                query: String::new(),
                target: None,
                seq: 0,
                results: Loadable::Idle,
                selected: None,
                files: Loadable::Idle,
            },
            server: ServerTab {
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
            confirm_delete_pack: None,
            shot: std::env::var_os("TORNADO_SHOT").map(PathBuf::from),
            frames: 0,
        };
        if app.shot.is_some() {
            app.tab = match std::env::var("TORNADO_TAB").as_deref() {
                Ok("browse") => Tab::Browse,
                Ok("server") => Tab::Server,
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
        app.check_updates();
        app
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        self.activity.push(if error { format!("Error: {text}") } else { text.clone() });
        self.toasts.push(Toast { text, error, at: Instant::now() });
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
            Msg::ImportDetected(r) => match r {
                Ok((d, temp)) => self.import_detected(d, temp),
                Err(e) => self.toast(format!("{e:#}"), true),
            },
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
            (Tab::Browse, "Mods & modpacks"),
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
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(if t.error { 12 } else { 5 }));
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        let mut dismiss = None;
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
                    });
                    ui.add_space(4.0);
                }
            });
        if let Some(i) = dismiss {
            self.toasts.remove(i);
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
        } else if self.frames == 80 {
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
