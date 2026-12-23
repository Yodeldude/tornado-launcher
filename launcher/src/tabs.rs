//! The five screens and the pop-up windows.

use std::path::PathBuf;

use anyhow::Result;
use eframe::egui::{self, RichText};
use tl_core::{
    auth,
    common::{slugify, Loader},
    curseforge, instance, launch, loaders, modrinth, mojang,
    net::{self, Download},
    packs::{self, Server},
    sites::{self, Hit, Kind, Site, SiteFile},
};

use crate::{App, Loadable, Login, Msg, PickFor, Tab, ACCENT, BAD, DIM, GOOD};

pub fn fmt_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} kB", b / 1e3)
    } else {
        format!("{bytes} B")
    }
}

fn fmt_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.0}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

fn dim(text: impl Into<String>) -> RichText {
    RichText::new(text).color(DIM)
}

fn show_error(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).color(BAD));
}

enum InstAct {
    Play(String),
    Stop,
    Update(String),
    Delete(String),
    OpenFolder(String),
    ToggleMod(String, String, bool),
    RemoveMod(String, String),
    AddMod(String),
    Memory(String, u32),
    Upload(String),
    FindMods(String),
}

impl App {
    fn server(&self) -> Result<Server> {
        Server::new(&self.settings.server_url, &self.settings.upload_password)
    }

    // ----------------------------------------------------------------- Instances

    pub fn tab_instances(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Instances");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Import…").on_hover_text("Bring in a modpack file or an instance from another launcher").clicked() {
                    self.open_import();
                }
                if ui.button(RichText::new("New instance").strong()).clicked() {
                    self.open_new_instance();
                }
            });
        });
        ui.separator();
        if self.instances.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No instances yet").size(18.0));
                ui.label(dim("Create one with \"New instance\", or install a modpack from \"My server\" or \"Mods & modpacks\"."));
            });
            return;
        }

        let mut acts = vec![];
        egui::SidePanel::left("instance_list").resizable(true).default_width(240.0).width_range(180.0..=360.0).show_inside(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("instances").show(ui, |ui| {
                for inst in &self.instances {
                    let selected = self.selected.as_deref() == Some(inst.id.as_str());
                    let mut title = RichText::new(&inst.name).size(15.0);
                    if selected {
                        title = title.strong();
                    }
                    let resp = ui.add_sized([ui.available_width(), 44.0], egui::Button::new(title).selected(selected));
                    if resp.clicked() {
                        self.selected = Some(inst.id.clone());
                    }
                    let mut tag = inst.describe();
                    if self.updates.contains_key(&inst.id) {
                        tag.push_str("  ·  update available");
                    }
                    ui.label(dim(tag).small());
                    ui.add_space(4.0);
                }
            });
        });

        let selected = self.selected.clone().and_then(|id| self.instance(&id).cloned());
        egui::CentralPanel::default().show_inside(ui, |ui| {
            let Some(inst) = selected else { return };
            let running = self.game.as_ref().is_some_and(|g| g.instance == inst.id);
            ui.horizontal(|ui| {
                ui.label(RichText::new(&inst.name).size(22.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if running {
                        if ui.add(egui::Button::new(RichText::new("Stop").size(17.0)).min_size(egui::vec2(110.0, 38.0))).clicked() {
                            acts.push(InstAct::Stop);
                        }
                    } else {
                        let can = self.game.is_none() && !self.busy();
                        let button = egui::Button::new(RichText::new("Play").size(17.0).strong().color(egui::Color32::WHITE))
                            .fill(egui::Color32::from_rgb(46, 140, 80))
                            .min_size(egui::vec2(110.0, 38.0));
                        if ui.add_enabled(can, button).clicked() {
                            acts.push(InstAct::Play(inst.id.clone()));
                        }
                    }
                });
            });
            ui.label(dim(inst.describe()));
            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                if ui.button("Open folder").clicked() {
                    acts.push(InstAct::OpenFolder(inst.id.clone()));
                }
                if ui.button("Find mods").clicked() {
                    acts.push(InstAct::FindMods(inst.id.clone()));
                }
                if ui.button("Upload as modpack").clicked() {
                    acts.push(InstAct::Upload(inst.id.clone()));
                }
                if ui.add_enabled(!running, egui::Button::new(RichText::new("Delete").color(BAD))).clicked() {
                    acts.push(InstAct::Delete(inst.id.clone()));
                }
            });

            if let Some(link) = &inst.pack {
                ui.add_space(4.0);
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    if link.server.is_empty() {
                        ui.label(format!("Installed from {}", link.pack_id.replace(':', ": ")));
                    } else {
                        ui.horizontal(|ui| {
                            ui.label(format!("Modpack \"{}\", version {}", link.pack_id, link.version));
                            match self.updates.get(&inst.id) {
                                Some(v) => {
                                    ui.label(RichText::new(format!("Version {v} is available")).color(ACCENT));
                                    if ui.add_enabled(!self.busy() && !running, egui::Button::new("Update now")).clicked() {
                                        acts.push(InstAct::Update(inst.id.clone()));
                                    }
                                }
                                None => {
                                    ui.label(RichText::new("Up to date").color(GOOD));
                                }
                            }
                        });
                        ui.label(dim(format!("From {}. Updates are also applied when you press Play.", link.server)).small());
                    }
                });
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Memory");
                let mut mem = if inst.memory_mb > 0 { inst.memory_mb } else { self.settings.memory_mb };
                let before = mem;
                ui.add(egui::Slider::new(&mut mem, 1024..=16384).step_by(256.0).suffix(" MB"));
                if mem != before {
                    acts.push(InstAct::Memory(inst.id.clone(), mem));
                }
                if inst.memory_mb == 0 {
                    ui.label(dim("(default)").small());
                }
            });

            ui.add_space(6.0);
            let mods = instance::list_mods(&self.paths, &inst);
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Mods ({})", mods.len())).strong());
                if ui.small_button("Add a mod file…").clicked() {
                    acts.push(InstAct::AddMod(inst.id.clone()));
                }
            });
            if inst.loader == Loader::Vanilla && mods.is_empty() {
                ui.label(dim("Vanilla instances do not load mods. Create an instance with a mod loader to use them."));
            }
            let log_open = running || !self.game_log.lock().unwrap().is_empty();
            let mods_height = if log_open { (ui.available_height() - 230.0).max(90.0) } else { ui.available_height() - 8.0 };
            egui::ScrollArea::vertical().id_salt("mods").max_height(mods_height).auto_shrink([false, true]).show(ui, |ui| {
                for m in &mods {
                    ui.horizontal(|ui| {
                        let mut on = m.enabled;
                        if ui.checkbox(&mut on, "").changed() {
                            acts.push(InstAct::ToggleMod(inst.id.clone(), m.file_name.clone(), on));
                        }
                        let name = m.file_name.trim_end_matches(".disabled");
                        ui.add(egui::Label::new(if m.enabled { RichText::new(name) } else { dim(name) }).truncate());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Remove").clicked() {
                                acts.push(InstAct::RemoveMod(inst.id.clone(), m.file_name.clone()));
                            }
                            ui.label(dim(fmt_size(m.size)).small());
                        });
                    });
                }
            });

            if log_open {
                ui.separator();
                ui.label(RichText::new("Game log").strong());
                egui::ScrollArea::vertical().id_salt("gamelog").stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                    let log = self.game_log.lock().unwrap();
                    for line in log.iter().rev().take(400).rev() {
                        ui.label(RichText::new(line).monospace().small());
                    }
                });
            }
        });

        for act in acts {
            self.instance_action(act);
        }
    }

    fn instance_action(&mut self, act: InstAct) {
        match act {
            InstAct::Play(id) => self.play(&id),
            InstAct::Stop => {
                if let Some(g) = &mut self.game {
                    let _ = g.child.kill();
                }
            }
            InstAct::Update(id) => {
                let Some(mut inst) = self.instance(&id).cloned() else { return };
                let paths = self.paths.clone();
                let tx = self.tx.clone();
                self.job(format!("Updating {}", inst.name), move |p| {
                    let changed = packs::update_instance(&paths, &mut inst, p)?;
                    let _ = tx.send(Msg::Update(inst.id.clone(), None));
                    Ok(if changed {
                        format!("{} updated to version {}", inst.name, inst.pack.map(|l| l.version).unwrap_or(0))
                    } else {
                        format!("{} is already up to date", inst.name)
                    })
                });
            }
            InstAct::Delete(id) => self.confirm_delete = Some(id),
            InstAct::OpenFolder(id) => {
                if let Some(inst) = self.instance(&id) {
                    let dir = inst.game_dir(&self.paths);
                    let _ = std::fs::create_dir_all(&dir);
                    if let Err(e) = open::that(&dir) {
                        self.toast(format!("Could not open the folder: {e}"), true);
                    }
                }
            }
            InstAct::ToggleMod(id, file, on) => {
                if let Some(inst) = self.instance(&id).cloned() {
                    if let Err(e) = instance::set_mod_enabled(&self.paths, &inst, &file, on) {
                        self.toast(format!("{e:#}"), true);
                    }
                }
            }
            InstAct::RemoveMod(id, file) => {
                if let Some(inst) = self.instance(&id).cloned() {
                    if let Err(e) = instance::remove_mod(&self.paths, &inst, &file) {
                        self.toast(format!("{e:#}"), true);
                    }
                }
            }
            InstAct::AddMod(id) => self.pick_file(PickFor::LocalMod(id), "Choose a mod file", Some(("Mods", &["jar"]))),
            InstAct::Memory(id, mem) => {
                if let Some(inst) = self.instances.iter_mut().find(|i| i.id == id) {
                    inst.memory_mb = mem;
                    let _ = inst.save(&self.paths);
                }
            }
            InstAct::Upload(id) => {
                self.server.upload.instance = Some(id);
                self.tab = Tab::Server;
            }
            InstAct::FindMods(id) => {
                self.browse.target = Some(id);
                self.browse.kind = Kind::Mod;
                self.tab = Tab::Browse;
            }
        }
    }

    fn play(&mut self, id: &str) {
        let Some(mut inst) = self.instance(id).cloned() else { return };
        let Some(account) = self.account() else {
            self.toast("Add an account first", true);
            self.tab = Tab::Accounts;
            return;
        };
        if self.game.is_some() {
            self.toast("Minecraft is already running", true);
            return;
        }
        let paths = self.paths.clone();
        let settings = self.settings.clone();
        let tx = self.tx.clone();
        self.job(format!("Starting {}", inst.name), move |p| {
            if inst.pack.as_ref().is_some_and(|l| !l.server.is_empty()) {
                match packs::update_instance(&paths, &mut inst, p) {
                    Ok(true) => {
                        p.log("Modpack updated");
                        let _ = tx.send(Msg::Update(inst.id.clone(), None));
                    }
                    Ok(false) => {}
                    Err(e) if e.to_string() == "cancelled" => return Err(e),
                    Err(e) => p.log(format!("Could not check for modpack updates, starting anyway: {e:#}")),
                }
            }
            if inst.version_id.is_empty() {
                instance::install(&paths, &mut inst, p)?;
            }
            let account = if account.is_microsoft() {
                p.stage("Signing in");
                let fresh = auth::refresh(&settings.ms_client_id, &account)?;
                let _ = tx.send(Msg::AccountRefreshed(fresh.clone()));
                fresh
            } else {
                account
            };
            let spec = launch::LaunchSpec {
                version_id: inst.version_id.clone(),
                game_dir: inst.game_dir(&paths),
                account,
                memory_mb: if inst.memory_mb > 0 { inst.memory_mb } else { settings.memory_mb },
                java: (!settings.java_path.trim().is_empty()).then(|| PathBuf::from(settings.java_path.trim())),
                extra_jvm_args: settings.jvm_args.split_whitespace().map(String::from).collect(),
            };
            let cmd = launch::prepare(&paths, &spec, p)?;
            let child = launch::spawn(&cmd)?;
            inst.last_played = tl_core::now();
            inst.save(&paths)?;
            let _ = tx.send(Msg::GameStarted { instance: inst.id.clone(), child });
            Ok(String::new())
        });
    }

    fn open_new_instance(&mut self) {
        self.new_inst.open = true;
        if self.versions.is_idle() {
            self.versions = Loadable::Loading;
            self.fetch(|| Msg::Versions(mojang::version_list()));
        }
    }

    // -------------------------------------------------------------------- Browse

    pub fn tab_browse(&mut self, ui: &mut egui::Ui) {
        ui.heading("Mods & modpacks");
        ui.separator();
        let mut do_search = false;
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("site").selected_text(self.browse.site.label()).width(120.0).show_ui(ui, |ui| {
                for s in [Site::Modrinth, Site::CurseForge] {
                    do_search |= ui.selectable_value(&mut self.browse.site, s, s.label()).changed();
                }
            });
            do_search |= ui.selectable_value(&mut self.browse.kind, Kind::Mod, "Mods").changed();
            do_search |= ui.selectable_value(&mut self.browse.kind, Kind::Modpack, "Modpacks").changed();
            let resp = ui.add(egui::TextEdit::singleline(&mut self.browse.query).hint_text("Search…").desired_width(260.0));
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                do_search = true;
            }
            if ui.button("Search").clicked() {
                do_search = true;
            }
        });
        if self.browse.kind == Kind::Mod {
            ui.horizontal(|ui| {
                ui.label("Install into");
                let current = self.browse.target.as_ref().and_then(|id| self.instance(id)).map(|i| i.name.clone());
                egui::ComboBox::from_id_salt("browse_target").selected_text(current.unwrap_or_else(|| "Choose an instance".into())).width(240.0).show_ui(ui, |ui| {
                    for inst in self.instances.clone() {
                        if inst.loader == Loader::Vanilla {
                            continue;
                        }
                        let label = format!("{} ({})", inst.name, inst.describe());
                        if ui.selectable_label(self.browse.target.as_deref() == Some(inst.id.as_str()), label).clicked() {
                            self.browse.target = Some(inst.id.clone());
                            do_search = true;
                        }
                    }
                });
                ui.label(dim("Results are filtered to fit this instance.").small());
            });
        }
        if self.browse.site == Site::CurseForge && self.settings.curseforge_key.trim().is_empty() {
            show_error(ui, "CurseForge needs an API key. Add one in Settings.");
        }
        if do_search || self.browse.results.is_idle() {
            self.search();
        }
        ui.separator();

        let mut pick: Option<Hit> = None;
        let mut install: Option<SiteFile> = None;
        egui::SidePanel::left("hits").resizable(true).default_width(430.0).width_range(260.0..=640.0).show_inside(ui, |ui| match &self.browse.results {
            Loadable::Idle | Loadable::Loading => {
                ui.spinner();
            }
            Loadable::Failed(e) => show_error(ui, e),
            Loadable::Ready(hits) if hits.is_empty() => {
                ui.label(dim("Nothing found."));
            }
            Loadable::Ready(hits) => {
                egui::ScrollArea::vertical().id_salt("hitlist").auto_shrink([false, false]).show(ui, |ui| {
                    for h in hits {
                        let selected = self.browse.selected.as_ref().is_some_and(|s| s.id == h.id && s.site == h.site);
                        let resp = ui.add_sized([ui.available_width(), 30.0], egui::Button::new(RichText::new(&h.title).strong()).selected(selected));
                        if resp.clicked() {
                            pick = Some(h.clone());
                        }
                        ui.add(egui::Label::new(dim(format!("{} · {} downloads", h.author, fmt_count(h.downloads))).small()).truncate());
                        ui.add(egui::Label::new(RichText::new(&h.description).small()).truncate());
                        ui.add_space(5.0);
                    }
                });
            }
        });
        egui::CentralPanel::default().show_inside(ui, |ui| {
            let Some(hit) = &self.browse.selected else {
                ui.label(dim("Pick a result to see its files."));
                return;
            };
            ui.label(RichText::new(&hit.title).size(19.0).strong());
            ui.label(&hit.description);
            ui.add_space(6.0);
            match &self.browse.files {
                Loadable::Idle | Loadable::Loading => {
                    ui.spinner();
                }
                Loadable::Failed(e) => show_error(ui, e),
                Loadable::Ready(files) if files.is_empty() => {
                    ui.label(dim("No files fit this Minecraft version and mod loader."));
                }
                Loadable::Ready(files) => {
                    let need_target = self.browse.kind == Kind::Mod && self.browse.target.is_none();
                    if need_target {
                        show_error(ui, "Choose an instance to install into first.");
                    }
                    egui::ScrollArea::vertical().id_salt("filelist").auto_shrink([false, false]).show(ui, |ui| {
                        for f in files.iter().take(60) {
                            ui.horizontal(|ui| {
                                let can = f.url.is_some() && !need_target && !self.busy();
                                let label = if f.url.is_some() { "Install" } else { "Blocked by author" };
                                if ui.add_enabled(can, egui::Button::new(label)).clicked() {
                                    install = Some(f.clone());
                                }
                                ui.vertical(|ui| {
                                    ui.add(egui::Label::new(&f.title).truncate());
                                    let versions = if f.game_versions.len() > 4 {
                                        format!("{} … {}", f.game_versions[0], f.game_versions[f.game_versions.len() - 1])
                                    } else {
                                        f.game_versions.join(", ")
                                    };
                                    ui.add(egui::Label::new(dim(format!("{} · {} · {}", f.file_name, fmt_size(f.size), versions)).small()).truncate());
                                });
                            });
                            ui.add_space(2.0);
                        }
                    });
                }
            }
        });

        if let Some(hit) = pick {
            self.browse.seq += 1;
            let seq = self.browse.seq;
            self.browse.files = Loadable::Loading;
            let (mc, loader) = self.browse_filter();
            let key = self.settings.curseforge_key.clone();
            let (site, id) = (hit.site, hit.id.clone());
            self.browse.selected = Some(hit);
            self.fetch(move || Msg::Files(seq, sites::files(site, &key, &id, mc.as_deref(), loader)));
        }
        if let Some(file) = install {
            self.install_site_file(file);
        }
    }

    /// Minecraft version and loader to filter by: the target instance's,
    /// for mods; nothing for modpacks.
    fn browse_filter(&self) -> (Option<String>, Option<Loader>) {
        if self.browse.kind != Kind::Mod {
            return (None, None);
        }
        match self.browse.target.as_ref().and_then(|id| self.instance(id)) {
            Some(i) => (Some(i.mc_version.clone()), Some(i.loader)),
            None => (None, None),
        }
    }

    fn search(&mut self) {
        self.browse.seq += 1;
        let seq = self.browse.seq;
        self.browse.results = Loadable::Loading;
        self.browse.selected = None;
        self.browse.files = Loadable::Idle;
        let (site, kind, query) = (self.browse.site, self.browse.kind, self.browse.query.clone());
        let (mc, loader) = self.browse_filter();
        let key = self.settings.curseforge_key.clone();
        self.fetch(move || Msg::Search(seq, sites::search(site, &key, &query, kind, mc.as_deref(), loader)));
    }

    fn install_site_file(&mut self, file: SiteFile) {
        let Some(url) = file.url.clone() else { return };
        let paths = self.paths.clone();
        if !tl_core::common::valid_filename(&file.file_name) {
            self.toast("That file has a name that cannot be used", true);
            return;
        }
        if self.browse.kind == Kind::Mod {
            let Some(inst) = self.browse.target.as_ref().and_then(|id| self.instance(id)).cloned() else { return };
            self.job(format!("Installing {}", file.file_name), move |p| {
                let target = inst.game_dir(&paths).join("mods").join(&file.file_name);
                if target.exists() {
                    std::fs::remove_file(&target)?;
                }
                p.stage("Downloading");
                net::download_all(vec![Download { url, path: target, sha1: file.sha1.clone(), size: (file.size > 0).then_some(file.size) }], p)?;
                Ok(format!("Installed {} into {}", file.file_name, inst.name))
            });
        } else {
            let key = self.settings.curseforge_key.clone();
            let title = self.browse.selected.as_ref().map(|h| h.title.clone());
            self.job(format!("Installing {}", title.clone().unwrap_or_default()), move |p| {
                let target = paths.cache().join(&file.file_name);
                if target.exists() {
                    std::fs::remove_file(&target)?;
                }
                p.stage("Downloading the modpack");
                net::download_all(vec![Download { url, path: target.clone(), sha1: file.sha1.clone(), size: (file.size > 0).then_some(file.size) }], p)?;
                let inst = match file.site {
                    Site::Modrinth => modrinth::install_mrpack(&paths, &target, title.as_deref(), p)?,
                    Site::CurseForge => curseforge::install_modpack(&paths, &key, &target, title.as_deref(), p)?,
                };
                let _ = std::fs::remove_file(&target);
                Ok(format!("Installed modpack {}", inst.name))
            });
        }
    }

    // -------------------------------------------------------------------- Server

    fn refresh_server(&mut self) {
        let server = match self.server() {
            Ok(s) => s,
            Err(e) => {
                self.server.name = Loadable::Failed(format!("{e:#}"));
                return;
            }
        };
        self.server.name = Loadable::Loading;
        self.server.packs = Loadable::Loading;
        self.server.mods = Loadable::Loading;
        let s = server.clone();
        self.fetch(move || Msg::ServerName(s.info().map(|i| i.name)));
        let s = server.clone();
        self.fetch(move || Msg::Packs(s.packs()));
        self.fetch(move || Msg::ServerMods(server.mods()));
    }

    pub fn tab_server(&mut self, ui: &mut egui::Ui) {
        if self.server.name.is_idle() {
            self.refresh_server();
        }
        ui.horizontal(|ui| {
            ui.heading("My server");
            match &self.server.name {
                Loadable::Ready(name) => {
                    ui.label(RichText::new(format!("Connected to {name}")).color(GOOD));
                }
                Loadable::Failed(_) => {
                    ui.label(RichText::new("Not connected").color(BAD));
                }
                _ => {
                    ui.spinner();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Refresh").clicked() {
                    self.refresh_server();
                    self.check_updates();
                }
                ui.label(dim(&self.settings.server_url).small());
            });
        });
        if let Loadable::Failed(e) = &self.server.name {
            show_error(ui, e);
        }
        ui.separator();
        let can_upload = !self.settings.upload_password.trim().is_empty();

        let mut install_pack = None;
        let mut ask_delete_pack = None;
        let mut install_mod = None;
        let mut delete_mod = None;
        let mut do_upload = false;
        let mut do_mod_upload = false;
        egui::ScrollArea::vertical().id_salt("server").auto_shrink([false, false]).show(ui, |ui| {
            ui.label(RichText::new("Modpacks").size(17.0).strong());
            match &self.server.packs {
                Loadable::Idle | Loadable::Loading => {
                    ui.spinner();
                }
                Loadable::Failed(e) => show_error(ui, e),
                Loadable::Ready(list) if list.is_empty() => {
                    ui.label(dim("No modpacks on the server yet."));
                }
                Loadable::Ready(list) => {
                    for pack in list {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(&pack.name).size(15.5).strong());
                                    let loader = if pack.loader == Loader::Vanilla { String::new() } else { format!(" · {}", pack.loader.label()) };
                                    ui.label(dim(format!(
                                        "Minecraft {}{loader} · version {} · {} files · {}",
                                        pack.mc_version, pack.version, pack.file_count, fmt_size(pack.total_size)
                                    )).small());
                                    if !pack.description.is_empty() {
                                        ui.label(&pack.description);
                                    }
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    let have = self.instances.iter().any(|i| i.pack.as_ref().is_some_and(|l| l.pack_id == pack.id && !l.server.is_empty()));
                                    if ui.add_enabled(!self.busy(), egui::Button::new(if have { "Install again" } else { "Install" })).clicked() {
                                        install_pack = Some(pack.id.clone());
                                    }
                                    if can_upload && ui.button(RichText::new("Delete").color(BAD)).clicked() {
                                        ask_delete_pack = Some(pack.id.clone());
                                    }
                                });
                            });
                        });
                    }
                }
            }

            ui.add_space(10.0);
            egui::CollapsingHeader::new(RichText::new("Upload a modpack").size(16.0).strong())
                .default_open(self.server.upload.instance.is_some())
                .show(ui, |ui| {
                    if !can_upload {
                        ui.label(dim("Uploading needs the upload password. Add it in Settings."));
                    }
                    self.upload_form(ui, can_upload, &mut do_upload);
                });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Mod library").size(17.0).strong());
                ui.label("Install into");
                let current = self.server.mod_target.as_ref().and_then(|id| self.instance(id)).map(|i| i.name.clone());
                egui::ComboBox::from_id_salt("mod_target").selected_text(current.unwrap_or_else(|| "Choose an instance".into())).width(220.0).show_ui(ui, |ui| {
                    for inst in self.instances.clone() {
                        if inst.loader != Loader::Vanilla {
                            ui.selectable_value(&mut self.server.mod_target, Some(inst.id.clone()), format!("{} ({})", inst.name, inst.describe()));
                        }
                    }
                });
            });
            match &self.server.mods {
                Loadable::Idle | Loadable::Loading => {
                    ui.spinner();
                }
                Loadable::Failed(e) => show_error(ui, e),
                Loadable::Ready(list) if list.is_empty() => {
                    ui.label(dim("No mods in the library yet."));
                }
                Loadable::Ready(list) => {
                    for m in list {
                        ui.horizontal(|ui| {
                            if ui.add_enabled(self.server.mod_target.is_some() && !self.busy(), egui::Button::new("Install")).clicked() {
                                install_mod = Some(m.clone());
                            }
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&m.name).strong());
                                let mut info = vec![m.filename.clone(), fmt_size(m.size)];
                                if !m.mc_version.is_empty() {
                                    info.push(format!("Minecraft {}", m.mc_version));
                                }
                                if let Some(l) = m.loader {
                                    info.push(l.label().to_string());
                                }
                                info.push(if m.url.is_some() { "link to mod site".into() } else { "stored on the server".into() });
                                ui.add(egui::Label::new(dim(info.join(" · ")).small()).truncate());
                            });
                            if can_upload {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.small_button("Delete").clicked() {
                                        delete_mod = Some(m.sha1.clone());
                                    }
                                });
                            }
                        });
                    }
                }
            }

            ui.add_space(10.0);
            egui::CollapsingHeader::new(RichText::new("Upload a mod").size(16.0).strong()).show(ui, |ui| {
                if !can_upload {
                    ui.label(dim("Uploading needs the upload password. Add it in Settings."));
                }
                ui.label(dim("The mod goes to the pack server only. If Modrinth or CurseForge hosts the same file, only a link is stored."));
                ui.horizontal(|ui| {
                    if ui.button("Choose a file…").clicked() {
                        self.pick_file(PickFor::ServerMod, "Choose a mod file", Some(("Mods", &["jar"])));
                    }
                    match &self.server.mod_upload.path {
                        Some(p) => ui.label(p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
                        None => ui.label(dim("No file chosen")),
                    };
                });
                egui::Grid::new("mod_upload").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("Name");
                    ui.add(egui::TextEdit::singleline(&mut self.server.mod_upload.name).desired_width(300.0));
                    ui.end_row();
                    ui.label("Minecraft version");
                    ui.add(egui::TextEdit::singleline(&mut self.server.mod_upload.mc_version).hint_text("optional, for example 1.21.1").desired_width(300.0));
                    ui.end_row();
                    ui.label("Mod loader");
                    egui::ComboBox::from_id_salt("mod_loader")
                        .selected_text(self.server.mod_upload.loader.map(|l| l.label()).unwrap_or("Any"))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.server.mod_upload.loader, None, "Any");
                            for l in Loader::ALL.into_iter().filter(|l| *l != Loader::Vanilla) {
                                ui.selectable_value(&mut self.server.mod_upload.loader, Some(l), l.label());
                            }
                        });
                    ui.end_row();
                });
                let ready = can_upload && self.server.mod_upload.path.is_some() && !self.busy();
                if ui.add_enabled(ready, egui::Button::new("Upload mod")).clicked() {
                    do_mod_upload = true;
                }
            });
            ui.add_space(12.0);
        });

        if ask_delete_pack.is_some() {
            self.confirm_delete_pack = ask_delete_pack;
        }
        if let Some(id) = install_pack {
            if let Ok(server) = self.server() {
                let paths = self.paths.clone();
                self.job(format!("Installing modpack {id}"), move |p| {
                    let inst = packs::install_pack(&paths, &server, &id, p)?;
                    Ok(format!("Installed modpack {}", inst.name))
                });
            }
        }
        if let Some(entry) = install_mod {
            let inst = self.server.mod_target.as_ref().and_then(|id| self.instance(id)).cloned();
            if let (Some(inst), Ok(server)) = (inst, self.server()) {
                let paths = self.paths.clone();
                self.job(format!("Installing {}", entry.name), move |p| {
                    packs::install_server_mod(&paths, &server, &entry, &inst, p)?;
                    Ok(format!("Installed {} into {}", entry.name, inst.name))
                });
            }
        }
        if let Some(sha1) = delete_mod {
            if let Ok(server) = self.server() {
                let tx = self.tx.clone();
                self.job("Deleting mod", move |_| {
                    packs::delete_mod(&server, &sha1)?;
                    let _ = tx.send(Msg::ServerMods(server.mods()));
                    Ok("Mod removed from the library".into())
                });
            }
        }
        if do_upload {
            self.start_pack_upload();
        }
        if do_mod_upload {
            self.start_mod_upload();
        }
    }

    fn upload_form(&mut self, ui: &mut egui::Ui, can_upload: bool, do_upload: &mut bool) {
        let form_inst = self.server.upload.instance.clone();
        ui.horizontal(|ui| {
            ui.label("Instance");
            let current = form_inst.as_ref().and_then(|id| self.instance(id)).map(|i| i.name.clone());
            egui::ComboBox::from_id_salt("upload_inst").selected_text(current.unwrap_or_else(|| "Choose an instance".into())).width(260.0).show_ui(ui, |ui| {
                for inst in self.instances.clone() {
                    ui.selectable_value(&mut self.server.upload.instance, Some(inst.id.clone()), format!("{} ({})", inst.name, inst.describe()));
                }
            });
        });
        // Fill the form in when another instance is picked.
        if self.server.upload.instance != self.server.upload.choices_for {
            self.server.upload.choices_for = self.server.upload.instance.clone();
            if let Some(inst) = self.server.upload.instance.as_ref().and_then(|id| self.instance(id)).cloned() {
                self.server.upload.choices = packs::upload_choices(&inst.game_dir(&self.paths));
                let linked = inst.pack.as_ref().filter(|l| !l.server.is_empty()).map(|l| l.pack_id.clone());
                self.server.upload.pack_id = linked.unwrap_or_else(|| slugify(&inst.name));
                self.server.upload.name = inst.name.clone();
                self.server.upload.description.clear();
            }
        }
        let Some(inst) = self.server.upload.instance.as_ref().and_then(|id| self.instance(id)).cloned() else { return };

        egui::Grid::new("upload_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Modpack name");
            ui.add(egui::TextEdit::singleline(&mut self.server.upload.name).desired_width(320.0));
            ui.end_row();
            ui.label("Modpack id");
            ui.add(egui::TextEdit::singleline(&mut self.server.upload.pack_id).desired_width(320.0));
            ui.end_row();
            ui.label("Description");
            ui.add(egui::TextEdit::singleline(&mut self.server.upload.description).desired_width(320.0));
            ui.end_row();
        });
        let exists = self.server.packs.ready().and_then(|l| l.iter().find(|p| p.id == self.server.upload.pack_id)).map(|p| p.version);
        match exists {
            Some(v) => ui.label(RichText::new(format!("This id exists on the server (version {v}). Uploading publishes version {} as an update.", v + 1)).color(ACCENT)),
            None => ui.label(dim("This id is new. Uploading creates a new modpack.")),
        };
        ui.label("Include:");
        ui.horizontal_wrapped(|ui| {
            for c in &mut self.server.upload.choices {
                ui.checkbox(&mut c.selected, if c.is_dir { format!("{}/", c.name) } else { c.name.clone() });
            }
        });
        if self.server.upload.choices.is_empty() {
            ui.label(dim("This instance has no files yet. Start it once or add mods first."));
        }
        ui.label(dim("Worlds, screenshots and logs are never uploaded. Files found on Modrinth or CurseForge are stored as links; the rest are uploaded one at a time.").small());
        let ready = can_upload
            && !self.busy()
            && tl_core::common::valid_id(&self.server.upload.pack_id)
            && !self.server.upload.name.trim().is_empty()
            && self.server.upload.choices.iter().any(|c| c.selected);
        if !tl_core::common::valid_id(&self.server.upload.pack_id) {
            show_error(ui, "The id may only use a-z, 0-9, - and _.");
        }
        if ui.add_enabled(ready, egui::Button::new(RichText::new(format!("Upload \"{}\"", inst.name)).strong())).clicked() {
            *do_upload = true;
        }
    }

    fn start_pack_upload(&mut self) {
        let Some(inst) = self.server.upload.instance.as_ref().and_then(|id| self.instance(id)).cloned() else { return };
        let server = match self.server() {
            Ok(s) => s,
            Err(e) => return self.toast(format!("{e:#}"), true),
        };
        let form = &self.server.upload;
        let (id, name, description) = (form.pack_id.clone(), form.name.clone(), form.description.clone());
        let selected: Vec<String> = form.choices.iter().filter(|c| c.selected).map(|c| c.name.clone()).collect();
        let paths = self.paths.clone();
        let key = self.settings.curseforge_key.clone();
        let tx = self.tx.clone();
        self.job(format!("Uploading {name}"), move |p| {
            let mut inst = inst;
            let r = packs::upload_pack(&paths, &server, &inst, &id, &name, &description, &selected, &key, p)?;
            // Link this instance to the pack it was just published as, so
            // it does not re-download its own files as an "update".
            let m = server.manifest(&id)?;
            inst.pack = Some(instance::PackLink {
                server: server.base.clone(),
                pack_id: id.clone(),
                version: m.version,
                files: m.files.iter().map(|f| (f.path.clone(), f.sha1.clone())).collect(),
            });
            inst.save(&paths)?;
            let _ = tx.send(Msg::Packs(server.packs()));
            Ok(format!(
                "Published {} version {}: {} files as links, {} uploaded, {} already on the server",
                r.summary.name, r.summary.version, r.linked, r.uploaded, r.already_there
            ))
        });
    }

    fn start_mod_upload(&mut self) {
        let Some(path) = self.server.mod_upload.path.clone() else { return };
        let server = match self.server() {
            Ok(s) => s,
            Err(e) => return self.toast(format!("{e:#}"), true),
        };
        let form = &self.server.mod_upload;
        let (name, mc, loader) = (form.name.clone(), form.mc_version.clone(), form.loader);
        let key = self.settings.curseforge_key.clone();
        let tx = self.tx.clone();
        self.server.mod_upload.path = None;
        self.server.mod_upload.name.clear();
        self.job("Uploading mod", move |p| {
            let entry = packs::upload_mod(&server, &path, &name, &mc, loader, &key, p)?;
            let _ = tx.send(Msg::ServerMods(server.mods()));
            Ok(if entry.url.is_some() {
                format!("Added {} to the library as a link to its mod site", entry.name)
            } else {
                format!("Uploaded {} to the library", entry.name)
            })
        });
    }

    // ------------------------------------------------------------------ Accounts

    pub fn tab_accounts(&mut self, ui: &mut egui::Ui) {
        ui.heading("Accounts");
        ui.separator();
        let mut remove = None;
        let mut select = None;
        for a in &self.accounts {
            ui.horizontal(|ui| {
                let selected = self.settings.selected_account.as_ref() == Some(&a.key());
                if ui.radio(selected, "").clicked() {
                    select = Some(a.key());
                }
                ui.label(RichText::new(&a.name).strong());
                ui.label(dim(if a.is_microsoft() { "Microsoft account" } else { "Offline" }));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Remove").clicked() {
                        remove = Some(a.key());
                    }
                });
            });
        }
        if self.accounts.is_empty() {
            ui.label(dim("No accounts yet."));
        }
        if let Some(key) = select {
            self.settings.selected_account = Some(key);
            self.save_settings();
        }
        if let Some(key) = remove {
            self.accounts.retain(|a| a.key() != key);
            if self.settings.selected_account.as_ref() == Some(&key) {
                self.settings.selected_account = self.accounts.first().map(|a| a.key());
                self.save_settings();
            }
            self.save_accounts();
        }

        ui.add_space(14.0);
        ui.label(RichText::new("Microsoft account").size(16.0).strong());
        let has_id = !self.settings.ms_client_id.trim().is_empty();
        if !has_id {
            ui.label(dim("Microsoft login needs an Azure application id. Add it in Settings."));
        }
        if ui.add_enabled(has_id && self.login.is_none(), egui::Button::new("Sign in with Microsoft")).clicked() {
            let progress = tl_core::Progress::new();
            self.login = Some(Login { code: Loadable::Loading, progress });
            let client = self.settings.ms_client_id.clone();
            self.fetch(move || Msg::LoginCode(auth::start_device_login(&client)));
        }

        ui.add_space(14.0);
        ui.label(RichText::new("Offline account").size(16.0).strong());
        ui.label(dim("Works in singleplayer and on servers that have online-mode turned off."));
        ui.horizontal(|ui| {
            let resp = ui.add(egui::TextEdit::singleline(&mut self.offline_name).hint_text("Username").desired_width(200.0));
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Add").clicked() || enter {
                match auth::offline(self.offline_name.trim()) {
                    Ok(account) => {
                        self.accounts.retain(|a| a.key() != account.key());
                        self.settings.selected_account = Some(account.key());
                        self.accounts.push(account);
                        self.offline_name.clear();
                        self.save_accounts();
                        self.save_settings();
                    }
                    Err(e) => self.toast(format!("{e:#}"), true),
                }
            }
        });
    }

    // ------------------------------------------------------------------ Settings

    pub fn tab_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Settings");
        ui.separator();
        let mut changed = false;
        let mut pick_java = false;
        egui::ScrollArea::vertical().id_salt("settings").auto_shrink([false, false]).show(ui, |ui| {
            ui.label(RichText::new("Pack server").size(16.0).strong());
            egui::Grid::new("set_server").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Address");
                changed |= ui.add(egui::TextEdit::singleline(&mut self.settings.server_url).desired_width(380.0)).lost_focus();
                ui.end_row();
                ui.label("Upload password");
                changed |= ui
                    .add(egui::TextEdit::singleline(&mut self.settings.upload_password).password(true).hint_text("only needed to upload").desired_width(380.0))
                    .lost_focus();
                ui.end_row();
            });

            ui.add_space(12.0);
            ui.label(RichText::new("Game").size(16.0).strong());
            egui::Grid::new("set_game").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Default memory");
                changed |= ui.add(egui::Slider::new(&mut self.settings.memory_mb, 1024..=16384).step_by(256.0).suffix(" MB")).drag_stopped();
                ui.end_row();
                ui.label("Java program");
                ui.horizontal(|ui| {
                    changed |= ui
                        .add(egui::TextEdit::singleline(&mut self.settings.java_path).hint_text("empty: download the right Java automatically").desired_width(380.0))
                        .lost_focus();
                    if ui.button("Browse…").clicked() {
                        pick_java = true;
                    }
                });
                ui.end_row();
                ui.label("Extra Java options");
                changed |= ui.add(egui::TextEdit::singleline(&mut self.settings.jvm_args).desired_width(380.0)).lost_focus();
                ui.end_row();
            });

            ui.add_space(12.0);
            ui.label(RichText::new("Accounts and mod sites").size(16.0).strong());
            egui::Grid::new("set_keys").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Azure application id");
                changed |= ui
                    .add(egui::TextEdit::singleline(&mut self.settings.ms_client_id).hint_text("for Microsoft login").desired_width(380.0))
                    .lost_focus();
                ui.end_row();
                ui.label("CurseForge API key");
                changed |= ui
                    .add(egui::TextEdit::singleline(&mut self.settings.curseforge_key).password(true).hint_text("from console.curseforge.com").desired_width(380.0))
                    .lost_focus();
                ui.end_row();
            });

            ui.add_space(12.0);
            ui.label(RichText::new("Files").size(16.0).strong());
            ui.horizontal(|ui| {
                ui.label(dim(self.paths.root.display().to_string()));
                if ui.button("Open data folder").clicked() {
                    let _ = open::that(&self.paths.root);
                }
            });
            ui.label(dim(format!("Tornado Launcher {}", tl_core::LAUNCHER_VERSION)).small());
        });
        if pick_java {
            self.pick_file(PickFor::Java, "Choose the java program", None);
        }
        if changed {
            self.save_settings();
            // The server screen reloads with the new address next time.
            self.server.name = Loadable::Idle;
        }
    }

    // ------------------------------------------------------------------- Windows

    pub fn windows(&mut self, ctx: &egui::Context) {
        self.new_instance_window(ctx);
        self.import_window(ctx);

        if let Some(id) = self.confirm_delete.clone() {
            let name = self.instance(&id).map(|i| i.name.clone()).unwrap_or_default();
            let mut close = false;
            egui::Window::new("Delete instance?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label(format!("Delete \"{name}\"?"));
                ui.label(RichText::new("Its worlds, mods and settings are deleted for good.").color(BAD));
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Delete").color(BAD)).clicked() {
                        if let Some(inst) = self.instance(&id).cloned() {
                            match instance::delete(&self.paths, &inst) {
                                Ok(()) => self.toast(format!("Deleted {name}"), false),
                                Err(e) => self.toast(format!("{e:#}"), true),
                            }
                            self.updates.remove(&id);
                            self.reload_instances();
                        }
                        close = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
            if close {
                self.confirm_delete = None;
            }
        }

        if let Some(id) = self.confirm_delete_pack.clone() {
            let mut close = false;
            egui::Window::new("Delete modpack from the server?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label(format!("Delete \"{id}\" and all its versions from the pack server?"));
                ui.label(dim("Copies people already installed keep working but stop getting updates."));
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Delete").color(BAD)).clicked() {
                        if let Ok(server) = self.server() {
                            let tx = self.tx.clone();
                            let id = id.clone();
                            self.job("Deleting modpack", move |_| {
                                packs::delete_pack(&server, &id)?;
                                let _ = tx.send(Msg::Packs(server.packs()));
                                Ok(format!("Deleted modpack {id} from the server"))
                            });
                        }
                        close = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
            if close {
                self.confirm_delete_pack = None;
            }
        }

        let mut cancel_login = false;
        if let Some(login) = &self.login {
            egui::Window::new("Sign in with Microsoft").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                match &login.code {
                    Loadable::Ready(code) => {
                        ui.label("1. Open the Microsoft login page.");
                        ui.horizontal(|ui| {
                            if ui.button("Open login page").clicked() {
                                let _ = open::that(&code.verification_uri);
                            }
                            ui.label(dim(&code.verification_uri));
                        });
                        ui.label("2. Enter this code there:");
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&code.user_code).size(26.0).strong().monospace().color(ACCENT));
                            if ui.button("Copy").clicked() {
                                ctx.copy_text(code.user_code.clone());
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.spinner();
                            let stage = login.progress.snapshot().stage;
                            ui.label(if stage.is_empty() { "Waiting for you to finish signing in…".to_string() } else { stage });
                        });
                    }
                    _ => {
                        ui.spinner();
                    }
                }
                if ui.button("Cancel").clicked() {
                    cancel_login = true;
                }
            });
        }
        if cancel_login {
            if let Some(login) = self.login.take() {
                login.progress.cancel();
            }
        }
    }

    pub fn open_import(&mut self) {
        self.import.open = true;
        self.import.found = Loadable::Loading;
        self.fetch(|| Msg::Discovered(tl_core::import::discover()));
    }

    /// Called once an instance of another launcher has been read. Imports
    /// it straight away when everything about it is known, otherwise asks.
    pub fn import_detected(&mut self, d: tl_core::import::Detected, temp: Option<PathBuf>) {
        if d.guessed || d.mc_version.trim().is_empty() {
            if let Some((_, Some(old))) = self.import.confirm.take() {
                let _ = std::fs::remove_dir_all(old);
            }
            self.import.confirm = Some((d, temp));
        } else {
            self.start_import(d, temp);
        }
    }

    fn start_import(&mut self, d: tl_core::import::Detected, temp: Option<PathBuf>) {
        let paths = self.paths.clone();
        self.job(format!("Importing {}", d.name), move |p| {
            let result = tl_core::import::import_dir(&paths, &d, p);
            if let Some(temp) = temp {
                let _ = std::fs::remove_dir_all(temp);
            }
            Ok(format!("Imported {}", result?.name))
        });
    }

    fn import_window(&mut self, ctx: &egui::Context) {
        if let Some((mut d, temp)) = self.import.confirm.take() {
            let (mut go, mut cancel) = (false, false);
            egui::Window::new("Check before importing").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.set_width(460.0);
                ui.label("This instance does not say which Minecraft version and mod loader it uses. These are guessed from its mods; correct them if needed.");
                ui.add_space(6.0);
                egui::Grid::new("import_confirm").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Name");
                    ui.add(egui::TextEdit::singleline(&mut d.name).desired_width(300.0));
                    ui.end_row();
                    ui.label("Minecraft");
                    ui.add(egui::TextEdit::singleline(&mut d.mc_version).hint_text("for example 1.21.1").desired_width(300.0));
                    ui.end_row();
                    ui.label("Mod loader");
                    egui::ComboBox::from_id_salt("import_loader").selected_text(d.loader.label()).width(300.0).show_ui(ui, |ui| {
                        for l in [Loader::Vanilla, Loader::Fabric, Loader::Quilt, Loader::Forge, Loader::NeoForge] {
                            if ui.selectable_value(&mut d.loader, l, l.label()).changed() {
                                d.loader_version.clear();
                            }
                        }
                    });
                    ui.end_row();
                    if d.loader != Loader::Vanilla {
                        ui.label("Loader version");
                        ui.add(egui::TextEdit::singleline(&mut d.loader_version).hint_text("empty: use the newest").desired_width(300.0));
                        ui.end_row();
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let ready = !d.mc_version.trim().is_empty() && !d.name.trim().is_empty();
                    if ui.add_enabled(ready && !self.busy(), egui::Button::new(RichText::new("Import").strong())).clicked() {
                        go = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
            if go {
                self.import.open = false;
                self.start_import(d, temp);
            } else if cancel {
                if let Some(temp) = temp {
                    let _ = std::fs::remove_dir_all(temp);
                }
            } else {
                self.import.confirm = Some((d, temp));
            }
            return;
        }
        if !self.import.open {
            return;
        }
        let mut open = true;
        let mut chosen: Option<tl_core::import::Detected> = None;
        let (mut pick_folder, mut pick_file, mut rescan) = (false, false, false);
        let busy = self.busy();
        egui::Window::new("Import").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).open(&mut open).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.horizontal(|ui| {
                if ui.button("Choose a file…").on_hover_text("A Modrinth .mrpack, a CurseForge zip, or an exported instance zip").clicked() {
                    pick_file = true;
                }
                if ui.button("Choose a folder…").on_hover_text("An instance folder of any launcher, or a .minecraft folder").clicked() {
                    pick_folder = true;
                }
            });
            ui.label(RichText::new("Works with Prism, MultiMC, the CurseForge app, the Modrinth app, ATLauncher, FTB, GDLauncher, Technic and the official launcher. The original is copied, not changed.").color(DIM).small());
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Found on this computer").strong());
                ui.add(egui::TextEdit::singleline(&mut self.import.filter).hint_text("Filter").desired_width(160.0));
                if ui.small_button("Scan again").clicked() {
                    rescan = true;
                }
            });
            match &self.import.found {
                Loadable::Ready(list) if list.is_empty() => {
                    ui.label(RichText::new("No instances of other launchers found. Use the buttons above.").color(DIM));
                }
                Loadable::Ready(list) => {
                    let filter = self.import.filter.trim().to_lowercase();
                    egui::ScrollArea::vertical().max_height(380.0).auto_shrink([false, true]).show(ui, |ui| {
                        let mut last = "";
                        for d in list {
                            if !filter.is_empty() && !d.name.to_lowercase().contains(&filter) && !d.launcher.to_lowercase().contains(&filter) {
                                continue;
                            }
                            if d.launcher != last {
                                ui.add_space(4.0);
                                ui.label(RichText::new(&d.launcher).color(ACCENT).small());
                                last = &d.launcher;
                            }
                            ui.horizontal(|ui| {
                                if ui.add_enabled(!busy, egui::Button::new("Import")).clicked() {
                                    chosen = Some(d.clone());
                                }
                                ui.label(&d.name);
                                let about = if d.mc_version.is_empty() {
                                    "version unknown".to_string()
                                } else if d.loader == Loader::Vanilla {
                                    format!("Minecraft {}", d.mc_version)
                                } else {
                                    format!("Minecraft {} · {} {}", d.mc_version, d.loader.label(), d.loader_version)
                                };
                                ui.label(RichText::new(about).color(DIM).small());
                            });
                        }
                    });
                }
                Loadable::Failed(e) => show_error(ui, e),
                _ => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Looking for other launchers…");
                    });
                }
            }
        });
        if pick_file {
            self.pick_file(PickFor::PackFile, "Choose a modpack or exported instance", Some(("Modpacks and instances", &["mrpack", "zip"])));
        }
        if pick_folder {
            self.pick_folder(PickFor::ImportFolder, "Choose an instance folder");
        }
        if rescan {
            self.open_import();
        }
        if let Some(d) = chosen {
            self.import.open = false;
            self.import_detected(d, None);
        } else if !open {
            self.import.open = false;
        }
    }

    fn new_instance_window(&mut self, ctx: &egui::Context) {
        if !self.new_inst.open {
            return;
        }
        let mut open = true;
        let mut create = false;
        egui::Window::new("New instance").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).open(&mut open).show(ctx, |ui| {
            ui.set_width(500.0);
            egui::Grid::new("new_inst").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("Name");
                ui.add(egui::TextEdit::singleline(&mut self.new_inst.name).hint_text("My instance").desired_width(300.0));
                ui.end_row();

                ui.label("Minecraft");
                ui.vertical(|ui| {
                    match &self.versions {
                        Loadable::Ready(list) => {
                            egui::ComboBox::from_id_salt("mc_version").selected_text(self.new_inst.mc.clone()).width(300.0).height(320.0).show_ui(ui, |ui| {
                                ui.add(egui::TextEdit::singleline(&mut self.new_inst.filter).hint_text("Filter, for example 1.20"));
                                for v in list {
                                    let wanted = v.kind == "release" || self.new_inst.snapshots;
                                    if !wanted || !v.id.contains(self.new_inst.filter.trim()) {
                                        continue;
                                    }
                                    ui.selectable_value(&mut self.new_inst.mc, v.id.clone(), &v.id);
                                }
                            });
                        }
                        Loadable::Failed(e) => show_error(ui, e),
                        _ => {
                            ui.spinner();
                        }
                    }
                    ui.checkbox(&mut self.new_inst.snapshots, "Show snapshots and old alpha/beta versions");
                });
                ui.end_row();

                ui.label("Mod loader");
                ui.horizontal_wrapped(|ui| {
                    for l in Loader::ALL {
                        ui.radio_value(&mut self.new_inst.loader, l, l.label());
                    }
                });
                ui.end_row();

                if self.new_inst.loader != Loader::Vanilla {
                    ui.label("Loader version");
                    match &self.new_inst.loader_versions {
                        Loadable::Ready(list) if list.is_empty() => {
                            show_error(ui, &format!("{} has no version for Minecraft {}.", self.new_inst.loader.label(), self.new_inst.mc));
                        }
                        Loadable::Ready(list) => {
                            egui::ComboBox::from_id_salt("loader_version").selected_text(self.new_inst.loader_version.clone()).width(300.0).show_ui(ui, |ui| {
                                for v in list.iter().take(80) {
                                    ui.selectable_value(&mut self.new_inst.loader_version, v.clone(), v);
                                }
                            });
                        }
                        Loadable::Failed(e) => show_error(ui, e),
                        _ => {
                            ui.spinner();
                        }
                    }
                    ui.end_row();
                }
            });
            ui.add_space(6.0);
            let loader_ok = self.new_inst.loader == Loader::Vanilla || !self.new_inst.loader_version.is_empty();
            let ready = !self.new_inst.mc.is_empty() && loader_ok && !self.busy();
            if ui.add_enabled(ready, egui::Button::new(RichText::new("Create and download").strong())).clicked() {
                create = true;
            }
        });

        // Load loader versions whenever the loader or Minecraft version changes.
        let want = (self.new_inst.loader, self.new_inst.mc.clone());
        if self.new_inst.loader != Loader::Vanilla && !want.1.is_empty() && self.new_inst.loaded_for.as_ref() != Some(&want) {
            self.new_inst.loaded_for = Some(want.clone());
            self.new_inst.loader_versions = Loadable::Loading;
            self.new_inst.loader_version.clear();
            self.fetch(move || {
                let r = loaders::loader_versions(want.0, &want.1);
                Msg::LoaderVersions(want.0, want.1, r)
            });
        }

        if create {
            let n = &self.new_inst;
            let name = if n.name.trim().is_empty() {
                if n.loader == Loader::Vanilla { format!("Minecraft {}", n.mc) } else { format!("{} {}", n.loader.label(), n.mc) }
            } else {
                n.name.trim().to_string()
            };
            let (mc, loader) = (n.mc.clone(), n.loader);
            let loader_version = if loader == Loader::Vanilla { String::new() } else { n.loader_version.clone() };
            let paths = self.paths.clone();
            self.job(format!("Creating {name}"), move |p| {
                let mut inst = instance::create(&paths, &name, &mc, loader, &loader_version)?;
                if let Err(e) = instance::install(&paths, &mut inst, p) {
                    let _ = instance::delete(&paths, &inst);
                    return Err(e);
                }
                Ok(format!("{} is ready to play", inst.name))
            });
            self.new_inst.open = false;
            self.new_inst.name.clear();
        } else {
            self.new_inst.open = open;
        }
    }

    /// A file dialog returned a path.
    pub fn picked(&mut self, purpose: PickFor, path: PathBuf) {
        match purpose {
            PickFor::LocalMod(id) => {
                if let Some(inst) = self.instance(&id).cloned() {
                    match instance::add_local_mod(&self.paths, &inst, &path) {
                        Ok(name) => self.toast(format!("Added {name} to {}", inst.name), false),
                        Err(e) => self.toast(format!("{e:#}"), true),
                    }
                }
            }
            PickFor::ServerMod => {
                if self.server.mod_upload.name.is_empty() {
                    self.server.mod_upload.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                }
                self.server.mod_upload.path = Some(path);
            }
            PickFor::Java => {
                self.settings.java_path = path.display().to_string();
                self.save_settings();
            }
            PickFor::ImportFolder => {
                self.fetch(move || {
                    Msg::ImportDetected(tl_core::import::detect_dir(&path).map(|d| (d, None)).ok_or_else(|| anyhow::anyhow!("no Minecraft instance found in {}", path.display())))
                });
            }
            PickFor::PackFile => {
                self.import.open = false;
                let is_modrinth = matches!(mojang::read_zip_entry(&path, "modrinth.index.json"), Ok(Some(_)));
                let is_curseforge = tl_core::import::is_curseforge_pack(&path);
                let paths = self.paths.clone();
                if is_modrinth || is_curseforge {
                    let key = self.settings.curseforge_key.clone();
                    self.job("Importing modpack", move |p| {
                        let inst = if is_modrinth { modrinth::install_mrpack(&paths, &path, None, p)? } else { curseforge::install_modpack(&paths, &key, &path, None, p)? };
                        Ok(format!("Installed modpack {}", inst.name))
                    });
                } else {
                    // An instance exported by another launcher.
                    let ctx = self.ctx.clone();
                    let tx = self.tx.clone();
                    self.job("Reading the archive", move |p| {
                        let (found, temp) = tl_core::import::open_archive(&paths, &path, p)?;
                        let _ = tx.send(Msg::ImportDetected(Ok((found, Some(temp)))));
                        ctx.request_repaint();
                        Ok(String::new())
                    });
                }
            }
        }
    }
}
