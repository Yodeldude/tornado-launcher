//! Tornado pack server: stores custom modpack manifests, a mod library, and
//! the files that have no public download link.
//!
//! Reads are public. Writes need `Authorization: Bearer <upload password>`.

use std::{
    net::SocketAddr,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use subtle::ConstantTimeEq;
use tl_common::*;
use tokio::{fs, io::AsyncWriteExt, sync::Mutex};

struct App {
    data: PathBuf,
    name: String,
    password_hash: [u8; 32],
    /// Serializes every write to manifests, the mod list and upload temp files.
    write_lock: Mutex<()>,
    max_blob: u64,
}

type Shared = Arc<App>;

struct Fail(StatusCode, String);

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        (self.0, Json(ApiError { error: self.1 })).into_response()
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        eprintln!("io error: {e}");
        Fail(StatusCode::INTERNAL_SERVER_ERROR, "server file error".into())
    }
}

fn bad(msg: impl Into<String>) -> Fail {
    Fail(StatusCode::BAD_REQUEST, msg.into())
}

fn not_found(msg: impl Into<String>) -> Fail {
    Fail(StatusCode::NOT_FOUND, msg.into())
}

type R<T> = Result<T, Fail>;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::Sha256;
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

async fn require_auth(app: &App, headers: &HeaderMap) -> R<()> {
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let ok: bool = sha256(given.as_bytes()).ct_eq(&app.password_hash).into();
    if ok && !given.is_empty() {
        Ok(())
    } else {
        // Slow down password guessing.
        tokio::time::sleep(Duration::from_millis(700)).await;
        Err(Fail(StatusCode::UNAUTHORIZED, "wrong or missing upload password".into()))
    }
}

impl App {
    fn blob_path(&self, sha1: &str) -> PathBuf {
        self.data.join("blobs").join(&sha1[..2]).join(sha1)
    }
    fn tmp_path(&self, sha1: &str) -> PathBuf {
        self.data.join("tmp").join(format!("{sha1}.part"))
    }
    fn pack_dir(&self, id: &str) -> PathBuf {
        self.data.join("packs").join(id)
    }
    fn mods_file(&self) -> PathBuf {
        self.data.join("mods.json")
    }

    async fn pack_versions(&self, id: &str) -> Vec<u32> {
        let mut out = vec![];
        if let Ok(mut rd) = fs::read_dir(self.pack_dir(id)).await {
            while let Ok(Some(e)) = rd.next_entry().await {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(n) = name.strip_suffix(".json").and_then(|n| n.parse::<u32>().ok()) {
                    out.push(n);
                }
            }
        }
        out.sort_unstable();
        out
    }

    async fn load_pack(&self, id: &str, version: Option<u32>) -> R<PackManifest> {
        let version = match version {
            Some(v) => v,
            None => *self
                .pack_versions(id)
                .await
                .last()
                .ok_or_else(|| not_found("no such modpack"))?,
        };
        let raw = fs::read(self.pack_dir(id).join(format!("{version}.json")))
            .await
            .map_err(|_| not_found("no such modpack version"))?;
        serde_json::from_slice(&raw).map_err(|_| {
            Fail(StatusCode::INTERNAL_SERVER_ERROR, "stored manifest is unreadable".into())
        })
    }

    async fn load_mods(&self) -> Vec<ModEntry> {
        match fs::read(self.mods_file()).await {
            Ok(raw) => serde_json::from_slice(&raw).unwrap_or_default(),
            Err(_) => vec![],
        }
    }

    async fn save_json<T: serde::Serialize>(&self, path: &FsPath, value: &T) -> R<()> {
        let tmp = path.with_extension("json.new");
        fs::write(&tmp, serde_json::to_vec_pretty(value).unwrap()).await?;
        fs::rename(&tmp, path).await?;
        Ok(())
    }
}

async fn info(State(app): State<Shared>) -> Json<ServerInfo> {
    Json(ServerInfo { name: app.name.clone(), api: API_VERSION })
}

async fn list_packs(State(app): State<Shared>) -> R<Json<Vec<PackSummary>>> {
    let mut out = vec![];
    if let Ok(mut rd) = fs::read_dir(app.data.join("packs")).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let id = e.file_name().to_string_lossy().to_string();
            if valid_id(&id) {
                if let Ok(m) = app.load_pack(&id, None).await {
                    out.push(m.summary());
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(Json(out))
}

async fn get_pack(State(app): State<Shared>, Path(id): Path<String>) -> R<Json<PackManifest>> {
    if !valid_id(&id) {
        return Err(bad("bad modpack id"));
    }
    Ok(Json(app.load_pack(&id, None).await?))
}

async fn get_pack_version(
    State(app): State<Shared>,
    Path((id, version)): Path<(String, u32)>,
) -> R<Json<PackManifest>> {
    if !valid_id(&id) {
        return Err(bad("bad modpack id"));
    }
    Ok(Json(app.load_pack(&id, Some(version)).await?))
}

async fn put_pack(
    State(app): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(mut m): Json<PackManifest>,
) -> R<Json<PackSummary>> {
    require_auth(&app, &headers).await?;
    if !valid_id(&id) {
        return Err(bad("modpack id may only use a-z, 0-9, - and _"));
    }
    if m.name.trim().is_empty() || m.name.len() > 100 || m.description.len() > 2000 {
        return Err(bad("modpack needs a name (max 100 characters)"));
    }
    if m.mc_version.is_empty() || m.mc_version.len() > 40 || m.loader_version.len() > 80 {
        return Err(bad("bad Minecraft or loader version"));
    }
    if m.files.len() > 20_000 {
        return Err(bad("too many files"));
    }
    m.uploader = m.uploader.map(|u| u.trim().to_string()).filter(|u| tl_common::valid_uploader(u));
    let mut seen = std::collections::HashSet::new();
    for f in &m.files {
        if !valid_rel_path(&f.path) {
            return Err(bad(format!("unsafe file path: {}", f.path)));
        }
        if !valid_sha1(&f.sha1) {
            return Err(bad(format!("bad sha1 for {}", f.path)));
        }
        if !seen.insert(f.path.to_lowercase()) {
            return Err(bad(format!("duplicate file path: {}", f.path)));
        }
        match &f.url {
            Some(u) if !valid_url(u) => {
                return Err(bad(format!("download link for {} must be https", f.path)))
            }
            Some(_) => {}
            None => {
                if fs::metadata(app.blob_path(&f.sha1)).await.is_err() {
                    return Err(bad(format!("file not uploaded yet: {}", f.path)));
                }
            }
        }
    }
    let _guard = app.write_lock.lock().await;
    let dir = app.pack_dir(&id);
    fs::create_dir_all(&dir).await?;
    m.id = id.clone();
    if let Ok(latest) = app.load_pack(&id, None).await {
        let same = latest.files == m.files
            && latest.name == m.name
            && latest.description == m.description
            && latest.mc_version == m.mc_version
            && latest.loader == m.loader
            && latest.loader_version == m.loader_version;
        if same {
            return Ok(Json(latest.summary()));
        }
        // A pack stays with whoever uploaded it first, also when someone
        // else publishes a new version.
        if latest.uploader.is_some() {
            m.uploader = latest.uploader;
        }
    }
    m.version = app.pack_versions(&id).await.last().copied().unwrap_or(0) + 1;
    m.updated = now();
    app.save_json(&dir.join(format!("{}.json", m.version)), &m).await?;
    println!("pack {id} -> version {} ({} files)", m.version, m.files.len());
    Ok(Json(m.summary()))
}

async fn delete_pack(
    State(app): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> R<StatusCode> {
    require_auth(&app, &headers).await?;
    if !valid_id(&id) {
        return Err(bad("bad modpack id"));
    }
    let _guard = app.write_lock.lock().await;
    let dir = app.pack_dir(&id);
    if fs::metadata(&dir).await.is_err() {
        return Err(not_found("no such modpack"));
    }
    fs::remove_dir_all(&dir).await?;
    println!("pack {id} deleted");
    Ok(StatusCode::NO_CONTENT)
}

async fn check_blobs(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<BlobCheck>,
) -> R<Json<BlobMissing>> {
    require_auth(&app, &headers).await?;
    let mut missing = vec![];
    for s in req.sha1s {
        if !valid_sha1(&s) {
            return Err(bad("bad sha1"));
        }
        if fs::metadata(app.blob_path(&s)).await.is_err() {
            missing.push(s);
        }
    }
    Ok(Json(BlobMissing { missing }))
}

#[derive(Deserialize)]
struct ChunkQuery {
    offset: u64,
    total: u64,
}

/// Uploads one chunk of a file. Chunks must arrive in order; offset 0
/// restarts the upload. The file is accepted only if its SHA-1 matches.
async fn put_blob(
    State(app): State<Shared>,
    Path(sha1): Path<String>,
    Query(q): Query<ChunkQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> R<Json<ChunkResult>> {
    require_auth(&app, &headers).await?;
    if !valid_sha1(&sha1) {
        return Err(bad("bad sha1"));
    }
    if q.total > app.max_blob {
        return Err(Fail(StatusCode::PAYLOAD_TOO_LARGE, "file is larger than the server allows".into()));
    }
    let _guard = app.write_lock.lock().await;
    let dest = app.blob_path(&sha1);
    if fs::metadata(&dest).await.is_ok() {
        return Ok(Json(ChunkResult { received: q.total, complete: true }));
    }
    let tmp = app.tmp_path(&sha1);
    let have = if q.offset == 0 { 0 } else { fs::metadata(&tmp).await.map(|m| m.len()).unwrap_or(0) };
    if q.offset != have {
        return Err(Fail(
            StatusCode::CONFLICT,
            format!("expected offset {have}, got {}; restart from 0", q.offset),
        ));
    }
    if have + body.len() as u64 > q.total {
        return Err(bad("more data than the declared total"));
    }
    let mut f = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(q.offset == 0)
        .append(q.offset != 0)
        .open(&tmp)
        .await?;
    f.write_all(&body).await?;
    f.flush().await?;
    drop(f);
    let received = have + body.len() as u64;
    if received < q.total {
        return Ok(Json(ChunkResult { received, complete: false }));
    }
    let tmp2 = tmp.clone();
    let actual = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
        let mut file = std::fs::File::open(tmp2)?;
        let mut h = Sha1::new();
        std::io::copy(&mut file, &mut h)?;
        Ok(hex::encode(h.finalize()))
    })
    .await
    .map_err(|_| Fail(StatusCode::INTERNAL_SERVER_ERROR, "hashing failed".into()))??;
    if actual != sha1 {
        let _ = fs::remove_file(&tmp).await;
        return Err(bad("uploaded data does not match its sha1"));
    }
    fs::create_dir_all(dest.parent().unwrap()).await?;
    fs::rename(&tmp, &dest).await?;
    Ok(Json(ChunkResult { received, complete: true }))
}

async fn get_blob(State(app): State<Shared>, Path(sha1): Path<String>) -> R<Response> {
    if !valid_sha1(&sha1) {
        return Err(bad("bad sha1"));
    }
    let path = app.blob_path(&sha1);
    let file = fs::File::open(&path).await.map_err(|_| not_found("no such file"))?;
    let len = file.metadata().await?.len();
    let stream = tokio_util::io::ReaderStream::with_capacity(file, 256 * 1024);
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, len.to_string()),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable".to_string()),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

async fn list_mods(State(app): State<Shared>) -> Json<Vec<ModEntry>> {
    Json(app.load_mods().await)
}

async fn put_mod(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(mut m): Json<ModEntry>,
) -> R<Json<ModEntry>> {
    require_auth(&app, &headers).await?;
    if !valid_sha1(&m.sha1) || !valid_filename(&m.filename) {
        return Err(bad("bad mod file name or sha1"));
    }
    if m.name.trim().is_empty() || m.name.len() > 120 || m.mc_version.len() > 40 {
        return Err(bad("mod needs a name (max 120 characters)"));
    }
    match &m.url {
        Some(u) if !valid_url(u) => return Err(bad("download link must be https")),
        Some(_) => {}
        None => {
            if fs::metadata(app.blob_path(&m.sha1)).await.is_err() {
                return Err(bad("mod file not uploaded yet"));
            }
        }
    }
    m.uploaded = now();
    let _guard = app.write_lock.lock().await;
    let mut mods = app.load_mods().await;
    mods.retain(|x| x.sha1 != m.sha1);
    mods.push(m.clone());
    mods.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    app.save_json(&app.mods_file(), &mods).await?;
    println!("mod added: {}", m.filename);
    Ok(Json(m))
}

async fn delete_mod(
    State(app): State<Shared>,
    Path(sha1): Path<String>,
    headers: HeaderMap,
) -> R<StatusCode> {
    require_auth(&app, &headers).await?;
    let _guard = app.write_lock.lock().await;
    let mut mods = app.load_mods().await;
    let before = mods.len();
    mods.retain(|x| x.sha1 != sha1);
    if mods.len() == before {
        return Err(not_found("no such mod"));
    }
    app.save_json(&app.mods_file(), &mods).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Lets the launcher test a password without changing anything.
async fn auth_check(State(app): State<Shared>, headers: HeaderMap) -> R<StatusCode> {
    require_auth(&app, &headers).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn env_path(var: &str, default: PathBuf) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or(default)
}

fn load_or_create_password(path: &FsPath) -> anyhow::Result<String> {
    if let Ok(s) = std::fs::read_to_string(path) {
        let s = s.trim().to_string();
        if s.len() >= 8 {
            return Ok(s);
        }
        anyhow::bail!("{} must hold a password of at least 8 characters", path.display());
    }
    let mut raw = [0u8; 18];
    getrandom::getrandom(&mut raw).map_err(|e| anyhow::anyhow!("no random source: {e}"))?;
    let pw = hex::encode(raw);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        writeln!(f, "{pw}")?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, format!("{pw}\n"))?;
    println!("generated a new upload password in {}", path.display());
    Ok(pw)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| ".".into()));
    let data = env_path("TORNADO_PACKS_DATA", home.join(".local/share/tornado-packs"));
    let pw_file = env_path("TORNADO_PACKS_PASSWORD_FILE", home.join(".config/tornado-packs/password"));
    let addr: SocketAddr = std::env::var("TORNADO_PACKS_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:5830".into())
        .parse()?;
    let name = std::env::var("TORNADO_PACKS_NAME").unwrap_or_else(|_| "Tornado Packs".into());
    let max_blob = std::env::var("TORNADO_PACKS_MAX_FILE_MB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(4096)
        * 1024
        * 1024;

    for sub in ["blobs", "packs", "tmp"] {
        std::fs::create_dir_all(data.join(sub))?;
    }
    // Half-finished uploads from an earlier run cannot be resumed safely.
    if let Ok(rd) = std::fs::read_dir(data.join("tmp")) {
        for e in rd.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let password = load_or_create_password(&pw_file)?;
    let app = Arc::new(App {
        data: data.clone(),
        name,
        password_hash: sha256(password.as_bytes()),
        write_lock: Mutex::new(()),
        max_blob,
    });

    let router = Router::new()
        .route("/api/info", get(info))
        .route("/api/auth", get(auth_check))
        .route("/api/packs", get(list_packs))
        .route("/api/packs/{id}", get(get_pack).put(put_pack).delete(delete_pack))
        .route("/api/packs/{id}/versions/{version}", get(get_pack_version))
        .route("/api/blobs/check", post(check_blobs))
        .route("/api/blobs/{sha1}", get(get_blob).put(put_blob))
        .route("/api/mods", get(list_mods).put(put_mod))
        .route("/api/mods/{sha1}", delete(delete_mod))
        .layer(DefaultBodyLimit::max(MAX_CHUNK_BODY))
        .with_state(app);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("tornado-packs listening on http://{addr}, data in {}", data.display());
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
