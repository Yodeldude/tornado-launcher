//! Command-line checks for the launcher core. Not shipped.
//!   smoke <data dir> versions
//!   smoke <data dir> loaders <loader> <mc>
//!   smoke <data dir> install <name> <mc> <loader> [loader version]
//!   smoke <data dir> launch <instance id> <seconds> [text to wait for]

use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use tl_core::{auth, common::Loader, instance, launch, loaders, mojang, Paths, Progress};

fn loader(s: &str) -> Result<Loader> {
    Loader::ALL.into_iter().find(|l| l.slug() == s || l.label().eq_ignore_ascii_case(s)).ok_or_else(|| anyhow!("unknown loader {s}"))
}

fn watch(p: &Progress) -> std::thread::JoinHandle<()> {
    let p = p.clone();
    std::thread::spawn(move || {
        let mut last = String::new();
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let s = p.snapshot();
            if s.cancelled {
                return;
            }
            if s.stage != last {
                println!("  .. {}", s.stage);
                last = s.stage;
            }
        }
    })
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let paths = Paths::new(PathBuf::from(args.first().ok_or_else(|| anyhow!("need a data dir"))?));
    let p = Progress::new();
    match args.get(1).map(String::as_str) {
        Some("versions") => {
            let list = mojang::version_list()?;
            println!("{} versions; newest release: {:?}", list.len(), list.iter().find(|v| v.kind == "release").map(|v| &v.id));
            println!("oldest: {:?}", list.last().map(|v| &v.id));
        }
        Some("loaders") => {
            let list = loaders::loader_versions(loader(&args[2])?, &args[3])?;
            println!("{} versions, first: {:?}", list.len(), &list[..list.len().min(4)]);
        }
        Some("install") => {
            let w = watch(&p);
            let mut inst = instance::create(&paths, &args[2], &args[3], loader(&args[4])?, args.get(5).map(String::as_str).unwrap_or(""))?;
            let t = Instant::now();
            let r = instance::install(&paths, &mut inst, &p);
            for line in p.snapshot().log.iter().rev().take(14).rev() {
                println!("  log: {line}");
            }
            p.cancel();
            let _ = w.join();
            r?;
            println!("installed {} as version {} in {:.0}s", inst.id, inst.version_id, t.elapsed().as_secs_f32());
        }
        Some("launch") => {
            let inst = instance::list(&paths).into_iter().find(|i| i.id == args[2]).ok_or_else(|| anyhow!("no such instance"))?;
            let secs: u64 = args[3].parse()?;
            let wait_for = args.get(4).cloned();
            let spec = launch::LaunchSpec {
                version_id: inst.version_id.clone(),
                game_dir: inst.game_dir(&paths),
                account: auth::offline("SmokeTest")?,
                memory_mb: 1536,
                java: None,
                extra_jvm_args: vec![],
            };
            let cmd = launch::prepare(&paths, &spec, &p)?;
            println!("java: {}", cmd.java.display());
            println!("{} args, main class near: {:?}", cmd.args.len(), cmd.args.iter().find(|a| a.contains("Main") || a.contains("Knot") || a.contains("launcher") || a.contains("Bootstrap")));
            let mut child = launch::spawn(&cmd)?;
            let (tx, rx) = mpsc::channel::<String>();
            for stream in [child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>)].into_iter().flatten() {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    for line in BufReader::new(stream).lines().map_while(Result::ok) {
                        let _ = tx.send(line);
                    }
                });
            }
            drop(tx);
            let start = Instant::now();
            let mut lines = vec![];
            let mut hit = false;
            while start.elapsed() < Duration::from_secs(secs) {
                match rx.recv_timeout(Duration::from_millis(300)) {
                    Ok(l) => {
                        if wait_for.as_ref().is_some_and(|w| l.contains(w.as_str())) {
                            hit = true;
                        }
                        lines.push(l);
                        if hit {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => break,
                }
            }
            let exited = child.try_wait()?;
            let _ = child.kill();
            let _ = child.wait();
            println!("--- {} output lines in {:.0}s; exited early: {:?}; found wait text: {hit}", lines.len(), start.elapsed().as_secs_f32(), exited);
            let n = lines.len();
            for l in lines.iter().take(6).chain(lines.iter().skip(n.saturating_sub(10).max(6))) {
                println!("  {}", l.chars().take(190).collect::<String>());
            }
            if wait_for.is_some() && !hit {
                bail!("did not see the expected text");
            }
        }
        Some("packtest") => {
            use tl_core::{modrinth, net, packs, sites};
            let server = packs::Server::new(&args[2], &args[3])?;
            println!("server: {:?}", server.info()?);
            let src = instance::list(&paths).into_iter().find(|i| i.id == "fabric-test").ok_or_else(|| anyhow!("run install first"))?;
            let game = src.game_dir(&paths);
            std::fs::create_dir_all(game.join("mods"))?;
            std::fs::create_dir_all(game.join("config/sub"))?;
            std::fs::create_dir_all(game.join("saves/world"))?;
            // One real mod from Modrinth, two files that exist nowhere else.
            let hits = modrinth::search("sodium", sites::Kind::Mod, Some("1.21.1"), Some(Loader::Fabric))?;
            let hit = hits.iter().find(|h| h.title == "Sodium").ok_or_else(|| anyhow!("sodium not found"))?;
            let files = modrinth::files(&hit.id, Some("1.21.1"), Some(Loader::Fabric))?;
            let f = &files[0];
            println!("modrinth file: {} {} bytes", f.file_name, f.size);
            net::download(&net::Download { url: f.url.clone().unwrap(), path: game.join("mods").join(&f.file_name), sha1: f.sha1.clone(), size: Some(f.size) }, &p)?;
            std::fs::write(game.join("mods/custom-a.jar"), vec![7u8; 40_000_000])?;
            std::fs::write(game.join("mods/off.jar.disabled"), b"disabled")?;
            std::fs::write(game.join("config/sub/a.toml"), b"value = 1\n")?;
            std::fs::write(game.join("config/b.toml"), b"keep = 1\n")?;
            std::fs::write(game.join("saves/world/level.dat"), b"secret world")?;
            std::fs::write(game.join("options.txt"), b"fov:0\n")?;
            let choices = packs::upload_choices(&game);
            println!("choices: {:?}", choices.iter().map(|c| format!("{}{}", c.name, if c.selected { "*" } else { "" })).collect::<Vec<_>>());
            let selected: Vec<String> = choices.iter().filter(|c| c.selected).map(|c| c.name.clone()).collect();
            let r = packs::upload_pack(&paths, &server, &src, "test-pack", "Test Pack", "desc", &selected, "", &p)?;
            println!("v{}: linked {} uploaded {} already {} files {}", r.summary.version, r.linked, r.uploaded, r.already_there, r.summary.file_count);
            let m = server.manifest("test-pack")?;
            for f in &m.files {
                println!("   {} {}", f.path, if f.url.is_some() { "LINK" } else { "blob" });
            }
            // Second upload with nothing changed must not send any file.
            let r = packs::upload_pack(&paths, &server, &src, "test-pack", "Test Pack", "desc", &selected, "", &p)?;
            println!("v{}: linked {} uploaded {} already {}", r.summary.version, r.linked, r.uploaded, r.already_there);

            let mut inst = packs::install_pack(&paths, &server, "test-pack", &p)?;
            let dst = inst.game_dir(&paths);
            println!("installed {} at pack v{}, version_id {}", inst.id, inst.pack.as_ref().unwrap().version, inst.version_id);
            let has = |rel: &str| dst.join(rel).exists();
            println!("has sodium {} custom-a {} a.toml {} b.toml {} | must be false: disabled {} saves {} options {}", has(&format!("mods/{}", f.file_name)), has("mods/custom-a.jar"), has("config/sub/a.toml"), has("config/b.toml"), has("mods/off.jar.disabled"), has("saves/world/level.dat"), has("options.txt"));
            println!("update available now: {:?}", packs::update_available(&inst)?);

            // Publish an update: one mod replaced, both configs changed.
            std::fs::remove_file(game.join("mods/custom-a.jar"))?;
            std::fs::write(game.join("mods/custom-b.jar"), vec![9u8; 1000])?;
            std::fs::write(game.join("config/sub/a.toml"), b"value = 2\n")?;
            std::fs::write(game.join("config/b.toml"), b"keep = 2\n")?;
            let r = packs::upload_pack(&paths, &server, &src, "test-pack", "Test Pack", "desc", &selected, "", &p)?;
            println!("v{}: linked {} uploaded {} already {}", r.summary.version, r.linked, r.uploaded, r.already_there);
            // The player edited b.toml and added a mod of their own.
            std::fs::write(dst.join("config/b.toml"), b"keep = mine\n")?;
            std::fs::write(dst.join("mods/my-own.jar"), b"mine")?;
            println!("update available: {:?}", packs::update_available(&inst)?);
            let changed = packs::update_instance(&paths, &mut inst, &p)?;
            let read = |rel: &str| std::fs::read_to_string(dst.join(rel)).unwrap_or_default().trim().to_string();
            println!("updated {changed} to v{}: custom-a gone {} custom-b {} my-own kept {} a.toml=[{}] b.toml=[{}]", inst.pack.as_ref().unwrap().version, !has("mods/custom-a.jar"), has("mods/custom-b.jar"), has("mods/my-own.jar"), read("config/sub/a.toml"), read("config/b.toml"));
            println!("second update does nothing: {}", !packs::update_instance(&paths, &mut inst, &p)?);

            // Mod library.
            let e = packs::upload_mod(&server, &game.join("mods").join(&f.file_name), "Sodium", "1.21.1", Some(Loader::Fabric), "", &p)?;
            println!("library mod 1: {} link={}", e.name, e.url.is_some());
            let e2 = packs::upload_mod(&server, &game.join("mods/custom-b.jar"), "", "", None, "", &p)?;
            println!("library mod 2: {} link={}", e2.name, e2.url.is_some());
            std::fs::remove_file(dst.join("mods/custom-b.jar"))?;
            packs::install_server_mod(&paths, &server, &e2, &inst, &p)?;
            println!("library install ok: {} | list: {}", has("mods/custom-b.jar"), server.mods()?.len());
            let bad = packs::Server::new(&args[2], "wrong")?;
            println!("wrong password rejected: {}", packs::upload_mod(&bad, &game.join("mods/custom-b.jar"), "", "", None, "", &p).is_err());
            for line in p.snapshot().log.iter().filter(|l| l.contains("Kept") || l.contains("Removed") || l.contains("failed")) {
                println!("  log: {line}");
            }
        }
        Some("cf") => {
            use tl_core::sites::{self, Kind, Site};
            let key = std::env::var("TL_CF_KEY")?;
            let hits = sites::search(Site::CurseForge, &key, &args[2], Kind::Mod, Some("1.20.1"), Some(Loader::Forge))?;
            println!("mods: {} hits; first: {:?}", hits.len(), hits.iter().take(3).map(|h| format!("{} ({} dl)", h.title, h.downloads)).collect::<Vec<_>>());
            let files = sites::files(Site::CurseForge, &key, &hits[0].id, Some("1.20.1"), Some(Loader::Forge))?;
            println!("files: {}; first: {} url={} sha1={} versions={:?}", files.len(), files[0].file_name, files[0].url.is_some(), files[0].sha1.is_some(), files[0].game_versions);
            let f = files.iter().find(|f| f.url.is_some()).ok_or_else(|| anyhow!("no downloadable file"))?;
            let dest = paths.cache().join(&f.file_name);
            tl_core::net::download(&tl_core::net::Download { url: f.url.clone().unwrap(), path: dest.clone(), sha1: f.sha1.clone(), size: Some(f.size) }, &p)?;
            println!("downloaded {} bytes, hash checked", std::fs::metadata(&dest)?.len());
            let sha1 = tl_core::net::sha1_file(&dest)?;
            let links = tl_core::curseforge::lookup_files(&key, &[(sha1.clone(), dest.as_path())])?;
            println!("fingerprint lookup gives the same link: {:?}", links.get(&sha1).map(|u| u == f.url.as_ref().unwrap()));
            if args[3] == "-" {
                return Ok(());
            }
            let packs = sites::search(Site::CurseForge, &key, &args[3], Kind::Modpack, None, None)?;
            println!("modpacks: {} hits; first: {:?}", packs.len(), packs.iter().take(3).map(|h| h.title.clone()).collect::<Vec<_>>());
            let pf = sites::files(Site::CurseForge, &key, &packs[0].id, None, None)?;
            let f = pf.iter().find(|f| f.url.is_some()).ok_or_else(|| anyhow!("no downloadable pack file"))?;
            println!("pack file: {} ({} bytes) {:?}", f.file_name, f.size, f.game_versions);
            let zip = paths.cache().join(&f.file_name);
            tl_core::net::download(&tl_core::net::Download { url: f.url.clone().unwrap(), path: zip.clone(), sha1: f.sha1.clone(), size: Some(f.size) }, &p)?;
            let w = watch(&p);
            let r = tl_core::curseforge::install_modpack(&paths, &key, &zip, None, &p);
            p.cancel();
            let _ = w.join();
            let inst = r?;
            println!("installed pack {} -> {} ({} mods)", inst.id, inst.version_id, instance::list_mods(&paths, &inst).len());
        }
        Some("discover") => {
            for d in tl_core::import::discover() {
                println!("{:<18} {:<38} mc={:<8} {:<9} {:<22} guessed={} {}", d.launcher, d.name.chars().take(38).collect::<String>(), d.mc_version, d.loader.label(), d.loader_version, d.guessed, d.game_dir.display());
            }
        }
        Some("import") => {
            let w = watch(&p);
            let path = PathBuf::from(&args[2]);
            let (d, temp) = if path.is_dir() {
                (tl_core::import::detect_dir(&path).ok_or_else(|| anyhow!("nothing detected"))?, None)
            } else {
                let (d, t) = tl_core::import::open_archive(&paths, &path, &p)?;
                (d, Some(t))
            };
            println!("detected: {} | {} | mc {} | {} {} | guessed {}", d.launcher, d.name, d.mc_version, d.loader.label(), d.loader_version, d.guessed);
            let r = tl_core::import::import_dir(&paths, &d, &p);
            if let Some(t) = temp {
                let _ = std::fs::remove_dir_all(t);
            }
            p.cancel();
            let _ = w.join();
            let inst = r?;
            println!("imported as {} -> version {} ({} mods)", inst.id, inst.version_id, instance::list_mods(&paths, &inst).len());
        }
        _ => bail!("unknown command"),
    }
    Ok(())
}
