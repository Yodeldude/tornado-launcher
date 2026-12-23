//! Builds the Java command line for a version and starts the game.

use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
};

use anyhow::{anyhow, Context, Result};
use serde_json::Value;

use crate::{
    auth::Account,
    classpath_separator,
    mojang::{self, rules_allow},
    Paths, Progress, LAUNCHER_NAME, LAUNCHER_VERSION,
};

pub struct LaunchSpec {
    pub version_id: String,
    pub game_dir: PathBuf,
    pub account: Account,
    pub memory_mb: u32,
    /// Use this Java instead of Mojang's runtime.
    pub java: Option<PathBuf>,
    pub extra_jvm_args: Vec<String>,
}

fn collect_args(list: Option<&Value>, out: &mut Vec<String>) {
    let Some(list) = list.and_then(|l| l.as_array()) else { return };
    for item in list {
        match item {
            Value::String(s) => out.push(s.clone()),
            Value::Object(o) => {
                if !rules_allow(o.get("rules"), &[]) {
                    continue;
                }
                match o.get("value") {
                    Some(Value::String(s)) => out.push(s.clone()),
                    Some(Value::Array(a)) => out.extend(a.iter().filter_map(|x| x.as_str().map(String::from))),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn substitute(arg: &str, vars: &HashMap<&str, String>) -> String {
    let mut out = arg.to_string();
    if !out.contains("${") {
        return out;
    }
    for (k, v) in vars {
        out = out.replace(&format!("${{{k}}}"), v);
    }
    out
}

/// The full command: program, arguments and working directory.
pub struct GameCommand {
    pub java: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

/// Installs anything missing, then works out the command to run.
pub fn prepare(paths: &Paths, spec: &LaunchSpec, p: &Progress) -> Result<GameCommand> {
    let version = mojang::install(paths, &spec.version_id, p)?;
    let java = match &spec.java {
        Some(j) => j.clone(),
        None => mojang::ensure_java(paths, &mojang::java_component(&version), p)?,
    };
    p.stage("Starting Minecraft");
    fs::create_dir_all(&spec.game_dir)?;

    let lib_root = paths.libraries();
    let mut classpath: Vec<String> = mojang::libraries(&version)
        .iter()
        .filter(|l| !l.extract)
        .map(|l| lib_root.join(&l.rel).to_string_lossy().to_string())
        .collect();
    classpath.push(mojang::version_jar_path(paths, &spec.version_id).to_string_lossy().to_string());

    let index_id = version
        .get("assetIndex")
        .and_then(|a| a.get("id"))
        .and_then(|i| i.as_str())
        .or_else(|| version.get("assets").and_then(|a| a.as_str()))
        .unwrap_or("legacy")
        .to_string();
    mojang::prepare_game_resources(paths, &index_id, &spec.game_dir)?;
    let assets_root = paths.assets();
    let game_assets = if mojang::uses_legacy_assets(paths, &index_id) {
        mojang::legacy_assets_dir(paths, &index_id)
    } else {
        assets_root.clone()
    };
    let natives = mojang::natives_dir(paths, &spec.version_id);
    fs::create_dir_all(&natives)?;

    let s = |p: &PathBuf| p.to_string_lossy().to_string();
    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("auth_player_name", spec.account.name.clone());
    vars.insert("version_name", spec.version_id.clone());
    vars.insert("game_directory", s(&spec.game_dir));
    vars.insert("assets_root", s(&assets_root));
    vars.insert("game_assets", s(&game_assets));
    vars.insert("assets_index_name", index_id);
    vars.insert("auth_uuid", spec.account.uuid.clone());
    vars.insert("auth_access_token", spec.account.access_token.clone());
    vars.insert("auth_session", spec.account.access_token.clone());
    vars.insert("clientid", String::new());
    vars.insert("auth_xuid", String::new());
    vars.insert("user_type", if spec.account.is_microsoft() { "msa".into() } else { "legacy".into() });
    vars.insert("user_properties", "{}".into());
    vars.insert(
        "version_type",
        version.get("type").and_then(|t| t.as_str()).unwrap_or("release").to_string(),
    );
    vars.insert("natives_directory", s(&natives));
    vars.insert("launcher_name", LAUNCHER_NAME.into());
    vars.insert("launcher_version", LAUNCHER_VERSION.into());
    vars.insert("classpath", classpath.join(classpath_separator()));
    vars.insert("classpath_separator", classpath_separator().into());
    vars.insert("library_directory", s(&lib_root));

    let mut jvm = vec![];
    let args = version.get("arguments");
    if args.and_then(|a| a.get("jvm")).is_some() {
        collect_args(args.and_then(|a| a.get("jvm")), &mut jvm);
    } else {
        jvm.extend(
            ["-Djava.library.path=${natives_directory}", "-cp", "${classpath}"].map(String::from),
        );
    }
    let mut game = vec![];
    if let Some(legacy) = version.get("minecraftArguments").and_then(|a| a.as_str()) {
        game.extend(legacy.split_whitespace().map(String::from));
    }
    collect_args(args.and_then(|a| a.get("game")), &mut game);

    let main_class = version
        .get("mainClass")
        .and_then(|m| m.as_str())
        .ok_or_else(|| anyhow!("version {} has no main class", spec.version_id))?;

    let mem = spec.memory_mb.max(512);
    let mut all = vec![format!("-Xmx{mem}M"), format!("-Xms{}M", mem.min(512))];
    all.extend(spec.extra_jvm_args.iter().cloned());
    all.extend(jvm.iter().map(|a| substitute(a, &vars)));
    all.push(main_class.to_string());
    all.extend(game.iter().map(|a| substitute(a, &vars)));

    Ok(GameCommand { java, args: all, cwd: spec.game_dir.clone() })
}

/// Starts the game with its output piped back to the launcher.
pub fn spawn(cmd: &GameCommand) -> Result<Child> {
    let mut c = Command::new(&cmd.java);
    c.args(&cmd.args)
        .current_dir(&cmd.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // no console window
    }
    c.spawn().with_context(|| format!("could not start {}", cmd.java.display()))
}
