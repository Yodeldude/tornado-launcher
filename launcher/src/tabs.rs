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

use crate::{App, ConfigState, InstView, Loadable, Login, ModInfoState, OpenConfig, ModPageState, ModUpdateState, Msg, PickFor, Tab, ACCENT, BAD, DIM, GOOD};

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
    Clone(String),
    /// Open the browse tab to find things of this kind for the instance.
    Find(String, Kind),
    CheckModUpdates(String),
    ApplyModUpdates(String),
    AddContent(String, Kind),
    RemoveContent(String, Kind, String),
    AddWorld(String),
    BackupWorld(String, String),
    PickJava(String),
    SetJava(String, String),
    SetJvmArgs(String, String),
}

/// A mod's icon in a square of `size`, or its first letter when it has none.
fn mod_icon(ui: &mut egui::Ui, icon: &str, name: &str, size: f32) {
    if icon.is_empty() {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
        ui.painter().rect_filled(rect, 5.0, ui.visuals().faint_bg_color);
        let letter = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_default();
        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, letter, egui::FontId::proportional(size * 0.5), DIM);
    } else {
        ui.add(egui::Image::new(icon.to_string()).fit_to_exact_size(egui::vec2(size, size)).corner_radius(5.0).show_loading_spinner(false));
    }
}

/// Height for a list on the instance page, leaving room for the game log.
fn list_height(ui: &egui::Ui, log_open: bool) -> f32 {
    if log_open {
        (ui.available_height() - 230.0).max(90.0)
    } else {
        ui.available_height() - 8.0
    }
}

/// Shows the result of an update check: a spinner, an error, "all up to
/// date", or the list with tick boxes. Returns (apply pressed, close pressed).
fn updates_panel(
    ui: &mut egui::Ui,
    state: &mut Loadable<(Vec<(tl_core::updates::ModUpdate, bool)>, usize)>,
    enabled_files: usize,
    can_apply: bool,
    what: &str,
    sites: &str,
) -> (bool, bool) {
    let (mut apply, mut close) = (false, false);
    match state {
        Loadable::Idle => {}
        Loadable::Loading => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Checking {sites}…"));
            });
        }
        Loadable::Failed(e) => show_error(ui, e),
        Loadable::Ready((list, known)) if list.is_empty() => {
            ui.horizontal(|ui| {
                let unknown = enabled_files.saturating_sub(*known);
                let mut text = format!("All {known} {what} found on {sites} are up to date.");
                if unknown > 0 {
                    text.push_str(&format!(" {unknown} could not be checked."));
                }
                ui.label(RichText::new(text).color(GOOD));
                close = ui.small_button("OK").clicked();
            });
        }
        Loadable::Ready((list, _)) => {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let chosen = list.iter().filter(|(_, on)| *on).count();
                    ui.label(RichText::new(format!("{} found", count(list.len(), "update", "updates"))).strong().color(ACCENT));
                    if ui.add_enabled(chosen > 0 && can_apply, egui::Button::new(format!("Update {chosen} selected"))).clicked() {
                        apply = true;
                    }
                    if ui.small_button("Close").clicked() {
                        close = true;
                    }
                });
                egui::ScrollArea::vertical().id_salt("updates").max_height(150.0).auto_shrink([false, true]).show(ui, |ui| {
                    for (u, on) in list.iter_mut() {
                        ui.horizontal(|ui| {
                            ui.checkbox(on, "");
                            if u.channel != "release" {
                                ui.label(RichText::new(&u.channel).color(BAD).small());
                            }
                            ui.add(egui::Label::new(format!("{}   new: {}", u.old_file, u.version)).truncate());
                        });
                    }
                });
            });
        }
    }
    (apply, close)
}

enum PackAct {
    Open,
    Find,
    Delete,
    Add,
    Toggle(String, bool),
    Remove(String),
    Check,
    Apply,
}

/// "1 mod", "3 mods".
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn ago(then: u64) -> String {
    let secs = tl_core::now().saturating_sub(then);
    match secs {
        0..=3599 => "less than an hour ago".into(),
        3600..=86_399 => format!("{} hours ago", secs / 3600),
        86_400..=172_799 => "yesterday".into(),
        _ => format!("{} days ago", secs / 86_400),
    }
}

impl App {
    fn server(&self) -> Result<Server> {
        let mut server = Server::new(&self.settings.server_url, &self.settings.upload_password)?;
        // Uploads are labelled with the selected account's player name.
        server.uploader = self.account().map(|a| a.name).unwrap_or_default();
        Ok(server)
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
            ui.horizontal(|ui| {
                let clear = !self.inst_filter.is_empty();
                let width = ui.available_width() - if clear { 28.0 } else { 0.0 };
                ui.add(egui::TextEdit::singleline(&mut self.inst_filter).hint_text("Search instances").desired_width(width));
                if clear && ui.small_button("x").on_hover_text("Clear the search").clicked() {
                    self.inst_filter.clear();
                }
            });
            ui.add_space(4.0);
            // Every word typed has to appear in the name or the version line.
            let filter = self.inst_filter.to_lowercase();
            let words: Vec<&str> = filter.split_whitespace().collect();
            let mut shown = 0;
            egui::ScrollArea::vertical().id_salt("instances").show(ui, |ui| {
                for inst in &self.instances {
                    let hay = format!("{} {}", inst.name, inst.describe()).to_lowercase();
                    if !words.iter().all(|w| hay.contains(w)) {
                        continue;
                    }
                    shown += 1;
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
                if shown == 0 {
                    ui.label(dim("No instance matches that search."));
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
                    acts.push(InstAct::Find(inst.id.clone(), Kind::Mod));
                }
                if ui.button("Upload as modpack").clicked() {
                    acts.push(InstAct::Upload(inst.id.clone()));
                }
                if ui.button("Clone").on_hover_text("Make a copy of this instance under a new name").clicked() {
                    acts.push(InstAct::Clone(inst.id.clone()));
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
            let log_open = running || !self.game_log.lock().unwrap().is_empty();
            ui.horizontal(|ui| {
                for (view, label) in [
                    (InstView::Mods, "Mods"),
                    (InstView::ResourcePacks, "Resource packs"),
                    (InstView::Shaders, "Shaders"),
                    (InstView::Worlds, "Worlds"),
                    (InstView::Configs, "Configs"),
                    (InstView::Options, "Options"),
                ] {
                    if ui.selectable_label(self.inst_view == view, label).clicked() {
                        self.inst_view = view;
                    }
                }
            });
            ui.separator();
            match self.inst_view {
                InstView::Mods => self.view_mods(ui, &inst, running, log_open, &mut acts),
                InstView::ResourcePacks => self.view_content(ui, &inst, Kind::ResourcePack, log_open, &mut acts),
                InstView::Shaders => self.view_content(ui, &inst, Kind::Shader, log_open, &mut acts),
                InstView::Worlds => self.view_worlds(ui, &inst, log_open, &mut acts),
                InstView::Configs => self.view_configs(ui, &inst, log_open),
                InstView::Options => self.view_options(ui, &inst, &mut acts),
            }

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
            InstAct::Clone(id) => {
                if let Some(inst) = self.instance(&id) {
                    self.clone = Some((id.clone(), format!("{} copy", inst.name)));
                }
            }
            InstAct::Upload(id) => {
                self.server.upload.instance = Some(id);
                self.tab = Tab::Server;
            }
            InstAct::Find(id, kind) => {
                self.browse.target = Some(id);
                self.browse.kind = kind;
                // Only CurseForge has worlds.
                if kind == Kind::World {
                    self.browse.site = Site::CurseForge;
                }
                self.browse.results = Loadable::Idle;
                self.tab = Tab::Browse;
            }
            InstAct::CheckModUpdates(id) => self.check_mod_updates(id),
            InstAct::ApplyModUpdates(id) => {
                let Some(inst) = self.instance(&id).cloned() else { return };
                let Some(ModUpdateState { state: Loadable::Ready((list, _)), .. }) = self.mod_updates.take() else { return };
                let chosen: Vec<_> = list.into_iter().filter(|(_, on)| *on).map(|(u, _)| u).collect();
                let paths = self.paths.clone();
                self.job(format!("Updating mods of {}", inst.name), move |p| {
                    let mut inst = inst;
                    let mods = inst.game_dir(&paths).join("mods");
                    let n = tl_core::updates::apply(&paths, &mods, &chosen, p)?;
                    // For an instance that follows a pack, note the new
                    // files as the pack's, so the pack's next version
                    // replaces them instead of adding a second copy.
                    if let Some(link) = inst.pack.as_mut().filter(|l| !l.server.is_empty()) {
                        tl_core::updates::record_in_pack(&mut link.files, &mods, &chosen);
                        inst.save(&paths)?;
                    }
                    Ok(format!("Updated {n} mods in {}", inst.name))
                });
            }
            InstAct::AddContent(id, kind) => {
                let title = if kind == Kind::Shader { "Choose a shader pack" } else { "Choose a resource pack" };
                self.pick_file(PickFor::Content(id, kind), title, Some(("Zip files", &["zip"])));
            }
            InstAct::RemoveContent(id, kind, name) => {
                if let (Some(inst), Some(folder)) = (self.instance(&id).cloned(), kind.folder()) {
                    if let Err(e) = instance::remove_content(&self.paths, &inst, folder, &name) {
                        self.toast(format!("{e:#}"), true);
                    }
                }
            }
            InstAct::AddWorld(id) => self.pick_file(PickFor::WorldZip(id), "Choose a zip that holds a world", Some(("Zip files", &["zip"]))),
            InstAct::BackupWorld(id, folder) => {
                let name = format!("{folder}.zip");
                self.pick_save(PickFor::WorldBackup(id, folder), "Save the world backup as", &name);
            }
            InstAct::PickJava(id) => self.pick_file(PickFor::InstanceJava(id), "Choose the Java program", None),
            InstAct::SetJava(id, value) => {
                if let Some(inst) = self.instances.iter_mut().find(|i| i.id == id) {
                    inst.java_path = value;
                    let _ = inst.save(&self.paths);
                }
            }
            InstAct::SetJvmArgs(id, value) => {
                if let Some(inst) = self.instances.iter_mut().find(|i| i.id == id) {
                    inst.jvm_args = value;
                    let _ = inst.save(&self.paths);
                }
            }
        }
    }

    pub fn check_mod_updates(&mut self, id: String) {
        let Some(inst) = self.instance(&id).cloned() else { return };
        self.mod_updates = Some(ModUpdateState { instance: id.clone(), state: Loadable::Loading });
        let mods = inst.game_dir(&self.paths).join("mods");
        let key = self.cf_key();
        self.fetch(move || Msg::ModUpdates(id, tl_core::updates::check(&mods, &inst.mc_version, inst.loader, &key, &tl_core::Progress::new())));
    }

    fn view_mods(&mut self, ui: &mut egui::Ui, inst: &instance::Instance, running: bool, log_open: bool, acts: &mut Vec<InstAct>) {
        if self.mod_page.as_ref().is_some_and(|p| p.instance != inst.id) {
            self.close_mod_page();
        }
        if self.mod_page.is_some() {
            return self.view_mod_page(ui, log_open);
        }
        let mods = instance::list_mods(&self.paths, inst);
        // Mods of a pack from the pack server change with the pack.
        let managed = inst.pack.as_ref().is_some_and(|l| !l.server.is_empty());
        let busy = self.busy();
        ui.horizontal(|ui| {
            ui.label(RichText::new(count(mods.len(), "mod", "mods")).strong());
            if ui.small_button("Add a mod file…").clicked() {
                acts.push(InstAct::AddMod(inst.id.clone()));
            }
            if !mods.is_empty() && ui.add_enabled(!busy && !running, egui::Button::new("Check for updates").small()).clicked() {
                acts.push(InstAct::CheckModUpdates(inst.id.clone()));
            }
        });
        if managed {
            ui.label(dim("This instance follows a modpack on your server. Mod updates you apply here change only your copy, and the next version of the pack replaces them. To give them to everyone, use \"Upload as modpack\".").small());
        }
        if inst.loader == Loader::Vanilla && mods.is_empty() {
            ui.label(dim("Vanilla instances do not load mods. Create an instance with a mod loader to use them."));
        }

        let (mut apply, mut close) = (false, false);
        if let Some(st) = self.mod_updates.as_mut().filter(|s| s.instance == inst.id) {
            let enabled = mods.iter().filter(|m| m.enabled).count();
            (apply, close) = updates_panel(ui, &mut st.state, enabled, !busy && !running, "mods", "Modrinth or CurseForge");
        }
        if apply {
            acts.push(InstAct::ApplyModUpdates(inst.id.clone()));
        }
        if close {
            self.mod_updates = None;
        }

        // Names, descriptions and icons arrive in the background; file
        // names show until then.
        let sig = mods.iter().fold(mods.len() as u64, |h, m| {
            tl_core::modinfo::key(&m.file_name).bytes().fold(h.rotate_left(7) ^ m.size, |h, b| h.wrapping_mul(1_099_511_628_211) ^ b as u64)
        });
        if !self.mod_info.as_ref().is_some_and(|st| st.instance == inst.id && st.sig == sig) {
            let map = self.mod_info.take().filter(|st| st.instance == inst.id).map(|st| st.map).unwrap_or_default();
            self.mod_info = Some(ModInfoState { instance: inst.id.clone(), sig, map, loading: !mods.is_empty() });
            if !mods.is_empty() {
                let (paths, dir, key, id) = (self.paths.clone(), inst.game_dir(&self.paths).join("mods"), self.cf_key(), inst.id.clone());
                self.fetch(move || Msg::ModInfo(id, sig, tl_core::modinfo::load(&paths, &dir, &key, &tl_core::Progress::new())));
            }
        }
        let empty = std::collections::HashMap::new();
        let (info, loading) = self.mod_info.as_ref().map(|st| (&st.map, st.loading)).unwrap_or((&empty, false));
        if loading && info.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(dim("Looking up mod names and icons…").small());
            });
        }

        const ROW: f32 = 44.0;
        const ICON: f32 = 36.0;
        let mut open_page: Option<String> = None;
        egui::ScrollArea::vertical().id_salt("mods").max_height(list_height(ui, log_open)).auto_shrink([false, true]).show_rows(ui, ROW, mods.len(), |ui, rows| {
            for m in &mods[rows] {
                let file = tl_core::modinfo::key(&m.file_name);
                let known = info.get(file);
                ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), ROW), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let mut on = m.enabled;
                    if ui.checkbox(&mut on, "").changed() {
                        acts.push(InstAct::ToggleMod(inst.id.clone(), m.file_name.clone(), on));
                    }
                    mod_icon(ui, known.map(|i| i.icon.as_str()).unwrap_or_default(), known.map(|i| i.name.as_str()).unwrap_or(file), ICON);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Remove").clicked() {
                            acts.push(InstAct::RemoveMod(inst.id.clone(), m.file_name.clone()));
                        }
                        ui.label(dim(fmt_size(m.size)).small());
                        ui.allocate_ui_with_layout(ui.available_size(), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.add_space(4.0);
                            let title = known.map(|i| i.name.as_str()).filter(|n| !n.is_empty()).unwrap_or(file);
                            let title = if m.enabled { RichText::new(title).strong() } else { dim(title) };
                            let second = match known {
                                Some(i) if !i.summary.is_empty() => i.summary.replace('\n', " "),
                                _ => file.to_string(),
                            };
                            let a = ui.add(egui::Label::new(title).truncate().selectable(false).sense(egui::Sense::click()));
                            let b = ui.add(egui::Label::new(dim(second).small()).truncate().selectable(false).sense(egui::Sense::click()));
                            if known.is_some() {
                                let both = a.union(b).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(file);
                                if both.clicked() {
                                    open_page = Some(file.to_string());
                                }
                            }
                        });
                    });
                });
            }
        });
        if let Some(file) = open_page {
            self.open_mod_page(&inst.id, &file);
        }
    }

    /// Opens the page of a mod of an instance and fetches its description.
    pub fn open_mod_page(&mut self, instance: &str, file: &str) {
        let Some(info) = self.mod_info.as_ref().filter(|st| st.instance == instance).and_then(|st| st.map.get(file)).cloned() else { return };
        self.close_mod_page();
        self.mod_page = Some(ModPageState { instance: instance.to_string(), file: file.to_string(), info: info.clone(), page: Loadable::Loading });
        let (key, instance, file) = (self.cf_key(), instance.to_string(), file.to_string());
        self.fetch(move || Msg::ModPage(instance, file, tl_core::modinfo::page(&info, &key)));
    }

    /// Closes the mod page and frees the pictures it loaded.
    fn close_mod_page(&mut self) {
        if let Some(st) = self.mod_page.take() {
            if let Loadable::Ready(page) = &st.page {
                for url in &page.images {
                    self.ctx.forget_image(url);
                }
            }
        }
    }

    /// The page of one mod: what it is, who made it, and its description.
    fn view_mod_page(&mut self, ui: &mut egui::Ui, log_open: bool) {
        let Some(st) = &self.mod_page else { return };
        let mut close = false;
        ui.horizontal(|ui| {
            if ui.button("Back to mods").clicked() {
                close = true;
            }
            if !st.info.page.is_empty() {
                let label = if st.info.site.is_empty() { "Open web page".to_string() } else { format!("Open on {}", st.info.site) };
                if ui.button(label).on_hover_text(&st.info.page).clicked() {
                    let _ = open::that(&st.info.page);
                }
            }
            if let Loadable::Ready(page) = &st.page {
                for (label, url) in &page.links {
                    if ui.button(label).on_hover_text(url).clicked() {
                        let _ = open::that(url);
                    }
                }
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            mod_icon(ui, &st.info.icon, &st.info.name, 64.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(&st.info.name).size(20.0).strong());
                if !st.info.summary.is_empty() {
                    ui.label(&st.info.summary);
                }
                let mut facts = vec![];
                let page = st.page.ready();
                let author = page.map(|p| p.author.as_str()).filter(|a| !a.is_empty()).unwrap_or(&st.info.author);
                if !author.is_empty() {
                    facts.push(format!("by {author}"));
                }
                let downloads = page.map(|p| p.downloads).unwrap_or(st.info.downloads);
                if downloads > 0 {
                    facts.push(format!("{} downloads", fmt_count(downloads)));
                }
                if !st.info.version.is_empty() {
                    facts.push(format!("installed: {}", st.info.version));
                }
                if let Some(p) = page {
                    if !p.updated.is_empty() {
                        facts.push(format!("updated {}", p.updated));
                    }
                    if !p.license.is_empty() {
                        facts.push(p.license.clone());
                    }
                    if !p.categories.is_empty() {
                        facts.push(p.categories.join(", "));
                    }
                }
                facts.push(st.file.clone());
                ui.label(dim(facts.join("  ·  ")).small());
            });
        });
        ui.separator();
        let md_cache = &mut self.md_cache;
        egui::ScrollArea::vertical().id_salt("modpage").max_height(list_height(ui, log_open)).auto_shrink([false, false]).show(ui, |ui| match &st.page {
            Loadable::Ready(page) if page.markdown.trim().is_empty() => {
                ui.label(dim("This mod has no longer description."));
            }
            Loadable::Ready(page) => {
                if st.info.site.is_empty() {
                    ui.label(dim("Not found on Modrinth or CurseForge. This is what the file says about itself.").small());
                }
                let width = (ui.available_width() - 40.0).clamp(200.0, 760.0) as usize;
                egui_commonmark::CommonMarkViewer::new().max_image_width(Some(width)).show(ui, md_cache, &page.markdown);
            }
            Loadable::Failed(e) => show_error(ui, e),
            _ => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading the description…");
                });
            }
        });
        if close {
            self.close_mod_page();
        }
    }

    /// Resource packs or shader packs of an instance.
    fn view_content(&mut self, ui: &mut egui::Ui, inst: &instance::Instance, kind: Kind, log_open: bool, acts: &mut Vec<InstAct>) {
        let Some(folder) = kind.folder() else { return };
        let files = instance::list_content(&self.paths, inst, folder);
        let (one, what) = if kind == Kind::Shader { ("shader pack", "shader packs") } else { ("resource pack", "resource packs") };
        ui.horizontal(|ui| {
            ui.label(RichText::new(count(files.len(), one, what)).strong());
            if ui.small_button("Add a file…").clicked() {
                acts.push(InstAct::AddContent(inst.id.clone(), kind));
            }
            if ui.small_button(format!("Find {what}")).clicked() {
                acts.push(InstAct::Find(inst.id.clone(), kind));
            }
        });
        if kind == Kind::Shader {
            ui.label(dim("Shaders need a shader mod in the instance: Iris, Oculus or OptiFine.").small());
        }
        ui.label(dim("Turn them on inside the game, in its options.").small());
        egui::ScrollArea::vertical().id_salt("content").max_height(list_height(ui, log_open)).auto_shrink([false, true]).show(ui, |ui| {
            for f in &files {
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(&f.name).truncate());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Remove").clicked() {
                            acts.push(InstAct::RemoveContent(inst.id.clone(), kind, f.name.clone()));
                        }
                        ui.label(dim(if f.is_dir { "folder".to_string() } else { fmt_size(f.size) }).small());
                    });
                });
            }
        });
    }

    fn view_worlds(&mut self, ui: &mut egui::Ui, inst: &instance::Instance, log_open: bool, acts: &mut Vec<InstAct>) {
        // Sizing a world reads its whole folder, so the list is kept for a
        // few seconds instead of being read on every frame.
        let fresh = self.worlds_cache.as_ref().is_some_and(|(id, at, _)| *id == inst.id && at.elapsed() < std::time::Duration::from_secs(5));
        if !fresh {
            self.worlds_cache = Some((inst.id.clone(), std::time::Instant::now(), tl_core::worlds::list(&inst.game_dir(&self.paths))));
        }
        let busy = self.busy();
        let Some((_, _, worlds)) = &self.worlds_cache else { return };
        ui.horizontal(|ui| {
            ui.label(RichText::new(count(worlds.len(), "world", "worlds")).strong());
            if ui.add_enabled(!busy, egui::Button::new("Add a world from a zip…").small()).clicked() {
                acts.push(InstAct::AddWorld(inst.id.clone()));
            }
            if ui.small_button("Find worlds").clicked() {
                acts.push(InstAct::Find(inst.id.clone(), Kind::World));
            }
        });
        ui.label(dim("A backup is one zip file. Keep it safe, or send it to a friend who adds it with \"Add a world from a zip\".").small());
        egui::ScrollArea::vertical().id_salt("worlds").max_height(list_height(ui, log_open)).auto_shrink([false, true]).show(ui, |ui| {
            for w in worlds {
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(&w.folder).truncate());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(!busy, egui::Button::new("Back up…").small()).clicked() {
                            acts.push(InstAct::BackupWorld(inst.id.clone(), w.folder.clone()));
                        }
                        ui.label(dim(format!("{} · played {}", fmt_size(w.size), ago(w.modified))).small());
                    });
                });
            }
        });
    }

    /// Settings that apply to one instance only.
    /// Settings files of the instance's mods and of the game, with an
    /// editor for them.
    fn view_configs(&mut self, ui: &mut egui::Ui, inst: &instance::Instance, log_open: bool) {
        if !self.configs.as_ref().is_some_and(|c| c.instance == inst.id) {
            let mut st = ConfigState { instance: inst.id.clone(), files: instance::list_configs(&self.paths, inst), filter: String::new(), open: None };
            // Development aid: open the first file whose path contains this.
            if let (Ok(want), true) = (std::env::var("TORNADO_CONFIG"), self.shot.is_some()) {
                if let Some(f) = st.files.iter().find(|f| f.rel.contains(&want)) {
                    let rel = f.rel.clone();
                    st.open = Some(match instance::read_config(&self.paths, inst, &rel) {
                        Ok(text) => OpenConfig { rel, saved: text.clone(), text, error: None },
                        Err(e) => OpenConfig { rel, text: String::new(), saved: String::new(), error: Some(format!("{e:#}")) },
                    });
                }
            }
            self.configs = Some(st);
        }
        let paths = self.paths.clone();
        let Some(st) = self.configs.as_mut() else { return };
        let game_dir = inst.game_dir(&paths);

        if let Some(open) = st.open.as_mut() {
            let changed = open.text != open.saved;
            let unreadable = open.error.is_some() && open.saved.is_empty() && open.text.is_empty();
            let (mut back, mut save, mut revert) = (false, false, false);
            ui.horizontal(|ui| {
                if ui.add_enabled(!changed, egui::Button::new("Back to configs")).on_disabled_hover_text("Save or discard your changes first").clicked() {
                    back = true;
                }
                if ui.add_enabled(changed, egui::Button::new(RichText::new("Save").strong())).on_hover_text("Ctrl+S").clicked() {
                    save = true;
                }
                if ui.add_enabled(changed, egui::Button::new("Discard changes")).clicked() {
                    revert = true;
                }
                if ui.button("Open in text editor").clicked() {
                    let _ = open::that(game_dir.join(&open.rel));
                }
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new(&open.rel).strong());
                if changed {
                    ui.label(RichText::new("not saved").color(ACCENT).small());
                }
            });
            if let Some(e) = &open.error {
                show_error(ui, e);
            }
            if changed && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) {
                save = true;
            }
            if !unreadable {
                egui::ScrollArea::both().id_salt("config_editor").max_height(list_height(ui, log_open)).auto_shrink([false, false]).show(ui, |ui| {
                    ui.add(egui::TextEdit::multiline(&mut open.text).code_editor().desired_width(f32::INFINITY).desired_rows(24));
                });
            }
            if save {
                match instance::write_config(&paths, inst, &open.rel, &open.text) {
                    Ok(()) => {
                        open.saved = open.text.clone();
                        open.error = None;
                    }
                    Err(e) => open.error = Some(format!("Could not save: {e:#}")),
                }
            }
            if revert {
                open.text = open.saved.clone();
                open.error = None;
            }
            if back {
                st.open = None;
                st.files = instance::list_configs(&paths, inst);
            }
            return;
        }

        ui.horizontal(|ui| {
            ui.label(RichText::new(count(st.files.len(), "settings file", "settings files")).strong());
            ui.add(egui::TextEdit::singleline(&mut st.filter).hint_text("Search").desired_width(200.0));
            if ui.small_button("Refresh").clicked() {
                st.files = instance::list_configs(&paths, inst);
            }
            if ui.small_button("Open config folder").clicked() {
                let dir = game_dir.join("config");
                let _ = std::fs::create_dir_all(&dir).map(|_| open::that(&dir));
            }
        });
        ui.label(dim("Settings of this instance only: the game's options and the settings files of its mods. Close the game before editing, or it may overwrite your changes.").small());
        if st.files.is_empty() {
            ui.label(dim("No settings files yet. Mods create them the first time the game starts."));
            return;
        }
        let filter = st.filter.to_lowercase();
        let words: Vec<&str> = filter.split_whitespace().collect();
        let shown: Vec<&instance::ConfigFile> = st.files.iter().filter(|f| {
            let hay = f.rel.to_lowercase();
            words.iter().all(|w| hay.contains(w))
        }).collect();
        if shown.is_empty() {
            ui.label(dim("No settings file matches that search."));
        }
        let mut chosen: Option<String> = None;
        let row = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
        egui::ScrollArea::vertical().id_salt("configs").max_height(list_height(ui, log_open)).auto_shrink([false, true]).show_rows(ui, row, shown.len(), |ui, rows| {
            for f in &shown[rows] {
                ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), row), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(dim(fmt_size(f.size)).small());
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            // Folder part dimmed, file name plain.
                            let (folder, name) = f.rel.rsplit_once('/').map(|(a, b)| (format!("{a}/"), b)).unwrap_or((String::new(), &f.rel));
                            let mut job = egui::text::LayoutJob::default();
                            let font = egui::TextStyle::Body.resolve(ui.style());
                            job.append(&folder, 0.0, egui::TextFormat { font_id: font.clone(), color: DIM, ..Default::default() });
                            job.append(name, 0.0, egui::TextFormat { font_id: font, color: ui.visuals().text_color(), ..Default::default() });
                            let too_big = f.size > instance::MAX_CONFIG_BYTES;
                            let resp = ui.add(egui::Label::new(job).truncate().selectable(false).sense(egui::Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
                            let resp = if too_big { resp.on_hover_text("Too big to edit here; opens in your text editor") } else { resp };
                            if resp.clicked() {
                                if too_big {
                                    let _ = open::that(game_dir.join(&f.rel));
                                } else {
                                    chosen = Some(f.rel.clone());
                                }
                            }
                        });
                    });
                });
            }
        });
        if let Some(rel) = chosen {
            st.open = Some(match instance::read_config(&paths, inst, &rel) {
                Ok(text) => OpenConfig { rel, saved: text.clone(), text, error: None },
                Err(e) => OpenConfig { rel, text: String::new(), saved: String::new(), error: Some(format!("{e:#}")) },
            });
        }
    }

    fn view_options(&mut self, ui: &mut egui::Ui, inst: &instance::Instance, acts: &mut Vec<InstAct>) {
        egui::Grid::new("inst_options").num_columns(2).spacing([12.0, 10.0]).show(ui, |ui| {
            ui.label("Memory");
            ui.horizontal(|ui| {
                let mut mem = if inst.memory_mb > 0 { inst.memory_mb } else { self.settings.memory_mb };
                let before = mem;
                ui.add(egui::Slider::new(&mut mem, 1024..=16384).step_by(256.0).suffix(" MB"));
                if mem != before {
                    acts.push(InstAct::Memory(inst.id.clone(), mem));
                }
                if inst.memory_mb == 0 {
                    ui.label(dim("(default)").small());
                } else if ui.small_button("Use default").clicked() {
                    acts.push(InstAct::Memory(inst.id.clone(), 0));
                }
            });
            ui.end_row();

            ui.label("Java program");
            ui.horizontal(|ui| {
                let mut java = inst.java_path.clone();
                if ui.add(egui::TextEdit::singleline(&mut java).hint_text("empty: as in Settings, else the right Java is downloaded").desired_width(380.0)).changed() {
                    acts.push(InstAct::SetJava(inst.id.clone(), java));
                }
                if ui.button("Browse…").clicked() {
                    acts.push(InstAct::PickJava(inst.id.clone()));
                }
            });
            ui.end_row();

            ui.label("Extra Java options");
            let mut args = inst.jvm_args.clone();
            if ui.add(egui::TextEdit::singleline(&mut args).hint_text("added after the ones in Settings").desired_width(380.0)).changed() {
                acts.push(InstAct::SetJvmArgs(inst.id.clone(), args));
            }
            ui.end_row();
        });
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
                // The instance's own Java wins over the one in Settings.
                java: [inst.java_path.trim(), settings.java_path.trim()].into_iter().find(|j| !j.is_empty()).map(PathBuf::from),
                extra_jvm_args: settings.jvm_args.split_whitespace().chain(inst.jvm_args.split_whitespace()).map(String::from).collect(),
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

    // -------------------------------------------------------------- Server packs

    pub fn tab_server_packs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Server packs");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(RichText::new("New server pack").strong()).clicked() {
                    self.open_new_server_pack();
                }
            });
        });
        ui.label(dim("What a server loads: plugins for Paper, Purpur or Spigot, or server-side mods for Fabric, Quilt, Forge or NeoForge.").small());
        ui.separator();
        if self.server_packs.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No server packs yet").size(18.0));
                ui.label(dim("Create one with \"New server pack\". It can keep its files in the launcher, or work directly in a server folder you already have."));
            });
            return;
        }

        egui::SidePanel::left("server_pack_list").resizable(true).default_width(240.0).width_range(180.0..=360.0).show_inside(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("server_packs").show(ui, |ui| {
                for pack in &self.server_packs {
                    let selected = self.selected_pack.as_deref() == Some(pack.id.as_str());
                    let mut title = RichText::new(&pack.name).size(15.0);
                    if selected {
                        title = title.strong();
                    }
                    if ui.add_sized([ui.available_width(), 44.0], egui::Button::new(title).selected(selected)).clicked() {
                        self.selected_pack = Some(pack.id.clone());
                    }
                    ui.label(dim(pack.describe()).small());
                    ui.add_space(4.0);
                }
            });
        });

        let mut acts = vec![];
        let selected = self.selected_pack.clone().and_then(|id| self.server_pack(&id).cloned());
        egui::CentralPanel::default().show_inside(ui, |ui| {
            let Some(pack) = &selected else { return };
            let busy = self.busy();
            ui.label(RichText::new(&pack.name).size(22.0).strong());
            ui.label(dim(pack.describe()));
            let place = pack.dir(&self.paths).display().to_string();
            ui.add(egui::Label::new(dim(if pack.is_external() { format!("Works in your server folder {place}") } else { format!("Kept in {place}") }).small()).truncate());
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Open folder").clicked() {
                    acts.push(PackAct::Open);
                }
                if ui.button(if pack.has_mods() { "Find server mods" } else { "Find plugins" }).clicked() {
                    acts.push(PackAct::Find);
                }
                if ui.button(RichText::new("Delete").color(BAD)).clicked() {
                    acts.push(PackAct::Delete);
                }
            });
            ui.add_space(6.0);
            let plugins = tl_core::serverpacks::list_plugins(&self.paths, pack);
            ui.horizontal(|ui| {
                let (one, many) = if pack.has_mods() { ("mod", "mods") } else { ("plugin", "plugins") };
                ui.label(RichText::new(count(plugins.len(), one, many)).strong());
                if ui.small_button(format!("Add a {one} file…")).clicked() {
                    acts.push(PackAct::Add);
                }
                if !plugins.is_empty() && ui.add_enabled(!busy, egui::Button::new("Check for updates").small()).clicked() {
                    acts.push(PackAct::Check);
                }
            });
            if let Some(st) = self.plugin_updates.as_mut().filter(|s| s.instance == pack.id) {
                let enabled = plugins.iter().filter(|f| f.enabled).count();
                let (what, sites) = if pack.has_mods() { ("mods", "Modrinth or CurseForge") } else { ("plugins", "Modrinth") };
                let (apply, close) = updates_panel(ui, &mut st.state, enabled, !busy, what, sites);
                if apply {
                    acts.push(PackAct::Apply);
                }
                if close {
                    self.plugin_updates = None;
                }
            }
            egui::ScrollArea::vertical().id_salt("plugins").auto_shrink([false, true]).show(ui, |ui| {
                for f in &plugins {
                    ui.horizontal(|ui| {
                        let mut on = f.enabled;
                        if ui.checkbox(&mut on, "").changed() {
                            acts.push(PackAct::Toggle(f.file_name.clone(), on));
                        }
                        let name = f.file_name.trim_end_matches(".disabled");
                        ui.add(egui::Label::new(if f.enabled { RichText::new(name) } else { dim(name) }).truncate());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Remove").clicked() {
                                acts.push(PackAct::Remove(f.file_name.clone()));
                            }
                            ui.label(dim(fmt_size(f.size)).small());
                        });
                    });
                }
            });
        });

        let Some(pack) = selected else { return };
        for act in acts {
            let result = match act {
                PackAct::Open => {
                    let dir = pack.dir(&self.paths);
                    std::fs::create_dir_all(pack.content_dir(&self.paths)).map_err(anyhow::Error::from).and_then(|_| Ok(open::that(&dir)?))
                }
                PackAct::Find => {
                    self.browse.plugin_target = Some(pack.id.clone());
                    self.browse.kind = if pack.has_mods() { Kind::ServerMod } else { Kind::Plugin };
                    self.browse.results = Loadable::Idle;
                    self.tab = Tab::Browse;
                    Ok(())
                }
                PackAct::Delete => {
                    self.confirm_delete_server_pack = Some(pack.id.clone());
                    Ok(())
                }
                PackAct::Add => {
                    self.pick_file(PickFor::LocalPlugin(pack.id.clone()), "Choose a jar file", Some(("Jar files", &["jar"])));
                    Ok(())
                }
                PackAct::Toggle(file, on) => tl_core::serverpacks::set_plugin_enabled(&self.paths, &pack, &file, on),
                PackAct::Remove(file) => tl_core::serverpacks::remove_plugin(&self.paths, &pack, &file),
                PackAct::Check => {
                    self.plugin_updates = Some(ModUpdateState { instance: pack.id.clone(), state: Loadable::Loading });
                    let (dir, mc, id) = (pack.content_dir(&self.paths), pack.mc_version.clone(), pack.id.clone());
                    let (loader, key) = (pack.loader(), self.cf_key());
                    self.fetch(move || {
                        let p = tl_core::Progress::new();
                        Msg::PluginUpdates(id, match loader {
                            Some(loader) => tl_core::updates::check(&dir, &mc, loader, &key, &p),
                            None => tl_core::updates::check_plugins(&dir, &mc, &p),
                        })
                    });
                    Ok(())
                }
                PackAct::Apply => {
                    if let Some(ModUpdateState { state: Loadable::Ready((list, _)), .. }) = self.plugin_updates.take() {
                        let chosen: Vec<_> = list.into_iter().filter(|(_, on)| *on).map(|(u, _)| u).collect();
                        let (paths, pack) = (self.paths.clone(), pack.clone());
                        self.job(format!("Updating {}", pack.name), move |p| {
                            let n = tl_core::updates::apply(&paths, &pack.content_dir(&paths), &chosen, p)?;
                            Ok(format!("Updated {} in {}", if pack.has_mods() { count(n, "mod", "mods") } else { count(n, "plugin", "plugins") }, pack.name))
                        });
                    }
                    Ok(())
                }
            };
            if let Err(e) = result {
                self.toast(format!("{e:#}"), true);
            }
        }
    }

    fn clone_window(&mut self, ctx: &egui::Context) {
        let Some((id, mut name)) = self.clone.take() else { return };
        let Some(source) = self.instance(&id).cloned() else { return };
        let (mut go, mut cancel) = (false, false);
        let busy = self.busy();
        egui::Window::new("Clone instance").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(format!("Name for the copy of \"{}\":", source.name));
            let field = ui.add(egui::TextEdit::singleline(&mut name).desired_width(400.0));
            if !field.has_focus() && !field.lost_focus() {
                field.request_focus();
            }
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.label(dim("Copies its mods, worlds and settings. The copy does not follow the original's modpack updates.").small());
            ui.horizontal(|ui| {
                let ready = !name.trim().is_empty() && !busy;
                go = (ui.add_enabled(ready, egui::Button::new(RichText::new("Clone").strong())).clicked() || enter) && ready;
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            let paths = self.paths.clone();
            self.job(format!("Cloning {}", source.name), move |p| {
                let copy = instance::clone_instance(&paths, &source, &name, p)?;
                Ok(format!("Created {} as a copy of {}", copy.name, source.name))
            });
        } else if !cancel {
            self.clone = Some((id, name));
        }
    }

    fn open_new_server_pack(&mut self) {
        self.new_pack.open = true;
        if self.new_pack.mc.is_empty() {
            // The newest release, when the version list is already loaded.
            self.new_pack.mc = self.versions.ready().and_then(|l| l.iter().find(|v| v.kind == "release")).map(|v| v.id.clone()).unwrap_or_default();
        }
        if self.versions.is_idle() {
            self.versions = Loadable::Loading;
            self.fetch(|| Msg::Versions(mojang::version_list()));
        }
    }

    fn server_pack_windows(&mut self, ctx: &egui::Context) {
        if self.new_pack.open {
            let mut open = true;
            let (mut create, mut browse) = (false, false);
            egui::Window::new("New server pack").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).open(&mut open).show(ctx, |ui| {
                ui.set_width(520.0);
                if self.new_pack.mc.is_empty() {
                    if let Some(v) = self.versions.ready().and_then(|l| l.iter().find(|v| v.kind == "release")) {
                        self.new_pack.mc = v.id.clone();
                    }
                }
                egui::Grid::new("new_server_pack").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Name");
                    ui.add(egui::TextEdit::singleline(&mut self.new_pack.name).hint_text("My server").desired_width(320.0));
                    ui.end_row();
                    ui.label("Minecraft");
                    ui.add(egui::TextEdit::singleline(&mut self.new_pack.mc).hint_text("for example 1.21.1").desired_width(320.0));
                    ui.end_row();
                    ui.label("Server type");
                    egui::ComboBox::from_id_salt("server_platform").selected_text(self.new_pack.platform.clone()).width(320.0).show_ui(ui, |ui| {
                        for p in tl_core::serverpacks::PLATFORMS {
                            ui.selectable_value(&mut self.new_pack.platform, p.to_string(), p);
                        }
                    });
                    ui.end_row();
                    ui.label("Server folder");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.new_pack.folder).hint_text("empty: keep the files in the launcher").desired_width(230.0));
                        if ui.button("Browse…").clicked() {
                            browse = true;
                        }
                    });
                    ui.end_row();
                });
                ui.label(dim("Paper, Purpur, Folia, Spigot and Bukkit packs hold plugins. Fabric, Quilt, Forge and NeoForge packs hold server-side mods.").small());
                ui.label(dim("Choose your server's folder to put the files straight into its \"plugins\" or \"mods\" folder.").small());
                ui.add_space(6.0);
                let ready = !self.new_pack.name.trim().is_empty() && !self.new_pack.mc.trim().is_empty();
                if ui.add_enabled(ready, egui::Button::new(RichText::new("Create").strong())).clicked() {
                    create = true;
                }
            });
            if browse {
                self.pick_folder(PickFor::ServerFolder, "Choose the server's folder");
            }
            if create {
                let n = &self.new_pack;
                match tl_core::serverpacks::create(&self.paths, &n.name, &n.mc, &n.platform, &n.folder) {
                    Ok(pack) => {
                        self.new_pack.open = false;
                        self.new_pack.name.clear();
                        self.new_pack.folder.clear();
                        self.reload_server_packs();
                        self.selected_pack = Some(pack.id);
                    }
                    Err(e) => self.toast(format!("{e:#}"), true),
                }
            } else if !open {
                self.new_pack.open = false;
            }
        }

        if let Some(id) = self.confirm_delete_server_pack.clone() {
            let Some(pack) = self.server_pack(&id).cloned() else {
                self.confirm_delete_server_pack = None;
                return;
            };
            let (mut delete, mut cancel) = (false, false);
            egui::Window::new("Delete server pack?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label(format!("Delete \"{}\"?", pack.name));
                if pack.is_external() {
                    ui.label(format!("Your server folder {} and its files are not touched.", pack.dir(&self.paths).display()));
                } else {
                    ui.label(RichText::new("Its files and their settings are deleted for good.").color(BAD));
                }
                ui.horizontal(|ui| {
                    delete = ui.button(RichText::new("Delete").color(BAD)).clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
            if delete {
                if let Err(e) = tl_core::serverpacks::delete(&self.paths, &pack) {
                    self.toast(format!("{e:#}"), true);
                }
                self.reload_server_packs();
            }
            if delete || cancel {
                self.confirm_delete_server_pack = None;
            }
        }
    }

    // -------------------------------------------------------------------- Browse

    pub fn tab_browse(&mut self, ui: &mut egui::Ui) {
        ui.heading("Mods & more");
        ui.separator();
        let mut do_search = false;
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("site").selected_text(self.browse.site.label()).width(120.0).show_ui(ui, |ui| {
                for s in [Site::Modrinth, Site::CurseForge, Site::Hangar] {
                    do_search |= ui.selectable_value(&mut self.browse.site, s, s.label()).changed();
                }
            });
            for kind in [Kind::Mod, Kind::Modpack, Kind::ResourcePack, Kind::Shader, Kind::World, Kind::Plugin, Kind::ServerMod] {
                do_search |= ui.selectable_value(&mut self.browse.kind, kind, kind.label()).changed();
            }
            let resp = ui.add(egui::TextEdit::singleline(&mut self.browse.query).hint_text("Search…").desired_width(200.0));
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                do_search = true;
            }
            if ui.button("Search").clicked() {
                do_search = true;
            }
        });
        if self.browse.kind.for_server() {
            // Plugins go into plugin servers, mods into mod-loader servers.
            let want_mods = self.browse.kind == Kind::ServerMod;
            if self.browse.plugin_target.as_ref().and_then(|id| self.server_pack(id)).is_some_and(|p| p.has_mods() != want_mods) {
                self.browse.plugin_target = None;
            }
            ui.horizontal(|ui| {
                ui.label("Install into");
                let current = self.browse.plugin_target.as_ref().and_then(|id| self.server_pack(id)).map(|p| p.name.clone());
                egui::ComboBox::from_id_salt("browse_plugin_target").selected_text(current.unwrap_or_else(|| "Choose a server pack".into())).width(240.0).show_ui(ui, |ui| {
                    for pack in self.server_packs.clone() {
                        if pack.has_mods() != want_mods {
                            continue;
                        }
                        let label = format!("{} ({})", pack.name, pack.describe());
                        if ui.selectable_label(self.browse.plugin_target.as_deref() == Some(pack.id.as_str()), label).clicked() {
                            self.browse.plugin_target = Some(pack.id.clone());
                            do_search = true;
                        }
                    }
                });
                if !self.server_packs.iter().any(|p| p.has_mods() == want_mods) {
                    let text = if want_mods { "Create a Fabric, Quilt, Forge or NeoForge server pack first" } else { "Create a Paper, Purpur or Spigot server pack first" };
                    if ui.link(text).clicked() {
                        self.tab = Tab::ServerPacks;
                    }
                } else if want_mods {
                    ui.label(dim("Only mods that do something on a server are shown (Modrinth).").small());
                } else {
                    ui.label(dim("Plugins run on a server, not in the game.").small());
                }
            });
        } else if self.browse.kind != Kind::Modpack {
            ui.horizontal(|ui| {
                ui.label("Install into");
                let current = self.browse.target.as_ref().and_then(|id| self.instance(id)).map(|i| i.name.clone());
                egui::ComboBox::from_id_salt("browse_target").selected_text(current.unwrap_or_else(|| "Choose an instance".into())).width(240.0).show_ui(ui, |ui| {
                    for inst in self.instances.clone() {
                        if inst.loader == Loader::Vanilla && self.browse.kind == Kind::Mod {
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
        if self.browse.site == Site::CurseForge && self.cf_key().is_empty() {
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
                    let need_target = match self.browse.kind {
                        Kind::Modpack => false,
                        Kind::Plugin | Kind::ServerMod => self.browse.plugin_target.is_none(),
                        _ => self.browse.target.is_none(),
                    };
                    if need_target {
                        show_error(ui, if self.browse.kind.for_server() { "Choose a server pack to install into first." } else { "Choose an instance to install into first." });
                    }
                    egui::ScrollArea::vertical().id_salt("filelist").auto_shrink([false, false]).show(ui, |ui| {
                        for f in files.iter().take(60) {
                            ui.horizontal(|ui| {
                                let can = f.url.is_some() && !need_target && !self.busy();
                                let label = match (&f.url, f.site) {
                                    (Some(_), _) => "Install",
                                    (None, Site::Hangar) => "On another website",
                                    (None, _) => "Blocked by author",
                                };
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
            let key = self.cf_key();
            let (site, id) = (hit.site, hit.id.clone());
            self.browse.selected = Some(hit);
            let kind = self.browse.kind;
            self.fetch(move || Msg::Files(seq, sites::files(site, &key, &id, kind, mc.as_deref(), loader)));
        }
        if let Some(file) = install {
            self.install_site_file(file);
        }
    }

    /// Minecraft version and loader to filter by: the target instance's,
    /// for mods; nothing for modpacks.
    fn browse_filter(&self) -> (Option<String>, Option<Loader>) {
        if self.browse.kind.for_server() {
            let pack = self.browse.plugin_target.as_ref().and_then(|id| self.server_pack(id));
            return (pack.map(|p| p.mc_version.clone()), pack.and_then(|p| p.loader()));
        }
        let target = self.browse.target.as_ref().and_then(|id| self.instance(id));
        match (self.browse.kind, target) {
            (Kind::Mod, Some(i)) => (Some(i.mc_version.clone()), Some(i.loader)),
            // Packs depend on the game version only. Worlds made for an
            // older version still open, so they are not filtered.
            (Kind::ResourcePack | Kind::Shader, Some(i)) => (Some(i.mc_version.clone()), None),
            _ => (None, None),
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
        let key = self.cf_key();
        self.fetch(move || Msg::Search(seq, sites::search(site, &key, &query, kind, mc.as_deref(), loader)));
    }

    fn install_site_file(&mut self, file: SiteFile) {
        let Some(url) = file.url.clone() else { return };
        let paths = self.paths.clone();
        if !tl_core::common::valid_filename(&file.file_name) {
            self.toast("That file has a name that cannot be used", true);
            return;
        }
        let kind = self.browse.kind;
        if kind.for_server() {
            let Some(pack) = self.browse.plugin_target.as_ref().and_then(|id| self.server_pack(id)).cloned() else { return };
            if !file.file_name.ends_with(".jar") {
                self.toast("That file is not a jar", true);
                return;
            }
            self.job(format!("Installing {}", file.file_name), move |p| {
                let target = pack.content_dir(&paths).join(&file.file_name);
                if target.exists() {
                    std::fs::remove_file(&target)?;
                }
                p.stage("Downloading");
                net::download_all(vec![Download { url, path: target, sha1: file.sha1.clone(), size: (file.size > 0).then_some(file.size) }], p)?;
                Ok(format!("Installed {} into {}", file.file_name, pack.name))
            });
        } else if let Some(folder) = kind.folder() {
            let Some(inst) = self.browse.target.as_ref().and_then(|id| self.instance(id)).cloned() else { return };
            self.job(format!("Installing {}", file.file_name), move |p| {
                // A world arrives as a zip that is unpacked into the saves.
                let target = if kind == Kind::World { paths.cache().join(&file.file_name) } else { inst.game_dir(&paths).join(folder).join(&file.file_name) };
                if target.exists() {
                    std::fs::remove_file(&target)?;
                }
                p.stage("Downloading");
                net::download_all(vec![Download { url, path: target.clone(), sha1: file.sha1.clone(), size: (file.size > 0).then_some(file.size) }], p)?;
                if kind == Kind::World {
                    let added = tl_core::worlds::add_from_zip(&inst.game_dir(&paths), &target, p);
                    let _ = std::fs::remove_file(&target);
                    return Ok(format!("Added world {} to {}", added?, inst.name));
                }
                Ok(format!("Installed {} into {}", file.file_name, inst.name))
            });
        } else {
            let key = self.cf_key();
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
                    Site::Hangar => anyhow::bail!("Hangar has no modpacks"),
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
        let mut filter = self.server.uploader_filter.clone();
        let my_name = self.account().map(|a| a.name);
        egui::ScrollArea::vertical().id_salt("server").auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Modpacks").size(17.0).strong());
                // Offer the filter once packs of more than one uploader exist.
                let mut names: Vec<String> = self.server.packs.ready().map(|l| l.iter().map(|p| p.uploader.clone().unwrap_or_default()).collect()).unwrap_or_default();
                names.sort_by_key(|n| n.to_lowercase());
                names.dedup();
                if names.len() > 1 || filter.is_some() {
                    let label = |n: &str| if n.is_empty() { "Unknown uploader".to_string() } else if Some(n) == my_name.as_deref() { format!("{n} (you)") } else { n.to_string() };
                    ui.label("Uploaded by");
                    egui::ComboBox::from_id_salt("uploader_filter").selected_text(filter.as_deref().map(label).unwrap_or_else(|| "Everyone".into())).width(180.0).show_ui(ui, |ui| {
                        ui.selectable_value(&mut filter, None, "Everyone");
                        for n in &names {
                            ui.selectable_value(&mut filter, Some(n.clone()), label(n));
                        }
                    });
                }
            });
            match &self.server.packs {
                Loadable::Idle | Loadable::Loading => {
                    ui.spinner();
                }
                Loadable::Failed(e) => show_error(ui, e),
                Loadable::Ready(list) if list.is_empty() => {
                    ui.label(dim("No modpacks on the server yet."));
                }
                Loadable::Ready(list) => {
                    let shown: Vec<_> = list.iter().filter(|p| filter.as_ref().is_none_or(|f| *f == p.uploader.clone().unwrap_or_default())).collect();
                    if shown.is_empty() {
                        ui.label(dim("No modpacks from this uploader."));
                    }
                    for pack in shown {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(&pack.name).size(15.5).strong());
                                    let loader = if pack.loader == Loader::Vanilla { String::new() } else { format!(" · {}", pack.loader.label()) };
                                    let by = pack.uploader.as_ref().map(|u| format!(" · by {u}")).unwrap_or_default();
                                    ui.label(dim(format!(
                                        "Minecraft {}{loader} · version {} · {} files · {}{by}",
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
        self.server.uploader_filter = filter;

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
        let key = self.cf_key();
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
        let key = self.cf_key();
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
                    .add(egui::TextEdit::singleline(&mut self.settings.curseforge_key).password(true).hint_text(if crate::has_built_in_cf_key() { "empty: use the built-in key" } else { "from console.curseforge.com" }).desired_width(380.0))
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
            ui.horizontal(|ui| {
                ui.label(dim(format!("Tornado Launcher {}", tl_core::LAUNCHER_VERSION)).small());
                if ui.small_button("Check for a newer version").clicked() {
                    self.check_self_update(true);
                }
            });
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
        self.server_pack_windows(ctx);
        self.clone_window(ctx);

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

    /// Imports every instance found, or only those of one launcher, one after another.
    /// Instances whose version or loader was only guessed are skipped, so a
    /// wrong guess cannot make a broken copy.
    fn import_all_from(&mut self, launcher: Option<&str>) {
        let Loadable::Ready(list) = &self.import.found else { return };
        let all: Vec<_> = list.iter().filter(|d| launcher.is_none_or(|l| d.launcher == l)).cloned().collect();
        let launcher = launcher.unwrap_or("other launchers").to_string();
        let (unsure, sure): (Vec<_>, Vec<_>) = all.into_iter().partition(|d| d.guessed || d.mc_version.trim().is_empty());
        if sure.is_empty() {
            self.toast(format!("Every {launcher} instance needs a check first. Import them one at a time."), true);
            return;
        }
        let paths = self.paths.clone();
        self.job(format!("Importing {} instances from {launcher}", sure.len()), move |p| {
            let (mut done, mut failed) = (0, vec![]);
            for d in &sure {
                p.check()?;
                match tl_core::import::import_dir(&paths, d, p) {
                    Ok(_) => done += 1,
                    Err(e) => {
                        p.check()?;
                        p.log(format!("Could not import {}: {e:#}", d.name));
                        failed.push(d.name.clone());
                    }
                }
            }
            for d in &unsure {
                p.log(format!("Skipped {}: its version or mod loader is not certain", d.name));
            }
            let mut text = format!("Imported {done} of {}", sure.len() + unsure.len());
            if !unsure.is_empty() {
                text += &format!(". {} left to import one at a time", unsure.len());
            }
            if failed.is_empty() {
                Ok(text)
            } else {
                anyhow::bail!("{text}. Failed: {}", failed.join(", "))
            }
        });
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
        // Some(None) = every launcher, Some(Some(name)) = one launcher.
        let mut chosen_all: Option<Option<String>> = None;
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
                if let Loadable::Ready(list) = &self.import.found {
                    if list.len() > 1 && ui.add_enabled(!busy, egui::Button::new(RichText::new(format!("Import all {}", list.len())).strong())).on_hover_text("Copies every instance found, from every launcher. Ones whose Minecraft version or mod loader is not certain are left for you to import one at a time.").clicked() {
                        chosen_all = Some(None);
                    }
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
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(&d.launcher).color(ACCENT).small());
                                    let count = list.iter().filter(|x| x.launcher == d.launcher).count();
                                    if count > 1 && ui.add_enabled(!busy, egui::Button::new(format!("Import all {count}")).small()).on_hover_text("Copies every instance of this launcher. Ones whose Minecraft version or mod loader is not certain are left for you to import one at a time.").clicked() {
                                        chosen_all = Some(Some(d.launcher.clone()));
                                    }
                                });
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
        if let Some(launcher) = chosen_all {
            self.import.open = false;
            self.import_all_from(launcher.as_deref());
        } else if let Some(d) = chosen {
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
            PickFor::LocalPlugin(id) => {
                if let Some(pack) = self.server_pack(&id).cloned() {
                    match tl_core::serverpacks::add_local_plugin(&self.paths, &pack, &path) {
                        Ok(name) => self.toast(format!("Added {name} to {}", pack.name), false),
                        Err(e) => self.toast(format!("{e:#}"), true),
                    }
                }
            }
            PickFor::ServerFolder => self.new_pack.folder = path.display().to_string(),
            PickFor::InstanceJava(id) => {
                if let Some(inst) = self.instances.iter_mut().find(|i| i.id == id) {
                    inst.java_path = path.display().to_string();
                    let _ = inst.save(&self.paths);
                }
            }
            PickFor::Content(id, kind) => {
                if let (Some(inst), Some(folder)) = (self.instance(&id).cloned(), kind.folder()) {
                    match instance::add_content(&self.paths, &inst, folder, &path) {
                        Ok(name) => self.toast(format!("Added {name} to {}", inst.name), false),
                        Err(e) => self.toast(format!("{e:#}"), true),
                    }
                }
            }
            PickFor::WorldZip(id) => {
                let Some(inst) = self.instance(&id).cloned() else { return };
                let paths = self.paths.clone();
                self.job("Adding a world", move |p| {
                    let name = tl_core::worlds::add_from_zip(&inst.game_dir(&paths), &path, p)?;
                    Ok(format!("Added world {name} to {}", inst.name))
                });
            }
            PickFor::WorldBackup(id, folder) => {
                let Some(inst) = self.instance(&id).cloned() else { return };
                let paths = self.paths.clone();
                let dest = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) { path } else { path.with_extension("zip") };
                self.job(format!("Backing up {folder}"), move |p| {
                    tl_core::worlds::backup(&inst.game_dir(&paths), &folder, &dest, p)?;
                    Ok(format!("Saved the backup of {folder} as {}", dest.display()))
                });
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
                    let key = self.cf_key();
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
