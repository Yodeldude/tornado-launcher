# Tornado Launcher

A Minecraft launcher in Rust, plus a small server for custom modpacks.

| Folder | What it is |
|---|---|
| `launcher/` | The desktop app (egui). |
| `core/` | All launcher logic, no UI: installs, launching, accounts, mod sites, pack sync. |
| `server/` | `tornado-packs`, the pack server that runs on the host PC. |
| `common/` | Types shared by the launcher and the server. |

## Build

```
cargo build --release -p tornado-launcher -p tornado-packs
```

Windows and Linux builds for other people come from `.github/workflows/build.yml`.

## Launcher

- Installs any Minecraft version, with Fabric, Quilt, Forge or NeoForge.
- Downloads the Java each version needs, so players do not install Java.
- Searches and installs mods and modpacks from Modrinth and CurseForge
  (CurseForge needs an API key in Settings).
- Installs, updates and uploads custom modpacks on the pack server.
- Checks the mods of an instance for newer versions on Modrinth and
  CurseForge and updates the ones you tick. Updates that would move a mod
  from a release to a beta or alpha start unticked.
- Installs resource packs, shader packs and worlds (worlds from CurseForge),
  backs a world up to a zip, and adds a world from a zip.
- Server packs: what a server loads, kept in the launcher or placed
  straight into an existing server folder. Packs for Paper, Purpur, Folia,
  Spigot or Bukkit hold plugins (from Modrinth, Hangar and CurseForge);
  packs for Fabric, Quilt, Forge or NeoForge hold server-side mods. Both
  can be checked for updates.
- "Clone" copies an instance under a new name.
- Modpacks on the pack server show who uploaded them (the uploader's player
  name), and the list can be filtered by uploader.
- Each instance can have its own memory, Java program and Java options.
- Updates itself from this repository's releases: "Update launcher" appears
  in the side bar when a newer version exists.
- Imports instances from other launchers (Instances, "Import…"): Prism,
  MultiMC, the CurseForge app, the Modrinth app, ATLauncher, FTB, GDLauncher,
  Technic and the official launcher. It lists the ones found on the
  computer, and also takes a folder, a Modrinth `.mrpack`, a CurseForge zip
  or an exported instance zip. The original is copied, not changed. A folder
  that does not say which version it uses is guessed from its mods and shown
  for confirmation.
- Accounts: offline names, and Microsoft login once an Azure application id
  is set in Settings.

Data lives in `~/.local/share/tornado-launcher` on Linux and
`%APPDATA%\tornado-launcher` on Windows. Set `TORNADO_LAUNCHER_DATA` to use
another folder.

## Pack server

Reads are public; writes need the upload password as a bearer token.

| Setting (environment variable) | Default |
|---|---|
| `TORNADO_PACKS_ADDR` | `127.0.0.1:5830` |
| `TORNADO_PACKS_DATA` | `~/.local/share/tornado-packs` |
| `TORNADO_PACKS_PASSWORD_FILE` | `~/.config/tornado-packs/password` (created on first run) |
| `TORNADO_PACKS_NAME` | `Tornado Packs` |
| `TORNADO_PACKS_MAX_FILE_MB` | `4096` |

How an upload works:

1. The launcher hashes every selected file of the instance.
2. Files that Modrinth or CurseForge host are stored as download links.
3. The rest are uploaded one file at a time, in 16 MB chunks, and only if
   the server does not have them yet.
4. The file list is published as the next version of the pack.

An update downloads changed files, removes files the pack dropped, and
leaves alone any settings file the player changed.

## Tests

```
cargo test
cargo run -p tl-core --example smoke -- <data dir> install "Test" 1.21.1 fabric
cargo run -p tl-core --example smoke -- <data dir> launch test 120 "Backend library"
```
