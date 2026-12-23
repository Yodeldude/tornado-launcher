//! HTTP helpers: JSON requests and verified, resumable-by-skip downloads.

use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex, OnceLock,
    },
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use sha1::{Digest, Sha1};

use crate::Progress;

pub fn client() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent(concat!("tornado-launcher/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .timeout(None)
            .build()
            .expect("http client")
    })
}

/// Turns a failed response into a readable error that includes the body.
pub fn ok(resp: reqwest::blocking::Response) -> Result<reqwest::blocking::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let url = resp.url().to_string();
    let body = resp.text().unwrap_or_default();
    let detail = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
        .unwrap_or_else(|| body.chars().take(200).collect());
    bail!("{status} from {url}: {detail}")
}

pub fn get_json<T: DeserializeOwned>(url: &str) -> Result<T> {
    let resp = ok(client().get(url).timeout(Duration::from_secs(60)).send()?)?;
    resp.json().with_context(|| format!("unexpected reply from {url}"))
}

pub fn get_text(url: &str) -> Result<String> {
    Ok(ok(client().get(url).timeout(Duration::from_secs(60)).send()?)?.text()?)
}

pub fn sha1_file(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut h = Sha1::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

#[derive(Clone, Debug)]
pub struct Download {
    pub url: String,
    pub path: PathBuf,
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

impl Download {
    /// True when the file is already on disk and looks right. Only the size
    /// is compared here; the SHA-1 is checked when a file is downloaded.
    pub fn present(&self) -> bool {
        match fs::metadata(&self.path) {
            Ok(m) if m.is_file() => self.size.map_or(m.len() > 0, |s| s == m.len()),
            _ => false,
        }
    }
}

fn fetch_once(d: &Download, p: &Progress) -> Result<()> {
    if let Some(dir) = d.path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = d.path.with_extension(format!(
        "{}.part",
        d.path.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    let mut resp = ok(client().get(&d.url).send()?)?;
    let mut out = fs::File::create(&tmp)?;
    let mut h = Sha1::new();
    let mut buf = vec![0u8; 128 * 1024];
    let mut written = 0u64;
    loop {
        p.check()?;
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        h.update(&buf[..n]);
        written += n as u64;
        if d.size.is_some() {
            p.add(n as u64);
        }
    }
    out.flush()?;
    drop(out);
    let got = hex::encode(h.finalize());
    if let Some(want) = &d.sha1 {
        if !want.eq_ignore_ascii_case(&got) {
            let _ = fs::remove_file(&tmp);
            bail!("checksum mismatch for {}", d.url);
        }
    }
    if let Some(size) = d.size {
        if size != written {
            let _ = fs::remove_file(&tmp);
            bail!("size mismatch for {}", d.url);
        }
    }
    fs::rename(&tmp, &d.path)?;
    Ok(())
}

/// Downloads one file unless it is already present. Retries twice.
pub fn download(d: &Download, p: &Progress) -> Result<()> {
    if d.present() {
        return Ok(());
    }
    let mut last = anyhow!("download failed");
    for attempt in 0..3 {
        p.check()?;
        match fetch_once(d, p) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if e.to_string() == "cancelled" {
                    return Err(e);
                }
                last = e;
                std::thread::sleep(Duration::from_millis(500 * (attempt + 1)));
            }
        }
    }
    Err(last.context(format!("could not download {}", d.url)))
}

/// Downloads many files on a small thread pool. Progress counts bytes when
/// every file has a known size, otherwise it counts files.
pub fn download_all(list: Vec<Download>, p: &Progress) -> Result<()> {
    let todo: Vec<Download> = list.into_iter().filter(|d| !d.present()).collect();
    if todo.is_empty() {
        return Ok(());
    }
    let by_bytes = todo.iter().all(|d| d.size.is_some());
    let todo: Vec<Download> = if by_bytes {
        p.set_total(todo.iter().filter_map(|d| d.size).sum());
        todo
    } else {
        p.set_total(todo.len() as u64);
        todo.into_iter().map(|mut d| { d.size = None; d }).collect()
    };
    let next = AtomicUsize::new(0);
    let failure: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let threads = todo.len().min(8);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                if failure.lock().unwrap().is_some() {
                    return;
                }
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(d) = todo.get(i) else { return };
                match download(d, p) {
                    Ok(()) => {
                        if !by_bytes {
                            p.add(1);
                        }
                    }
                    Err(e) => {
                        failure.lock().unwrap().get_or_insert(e);
                        return;
                    }
                }
            });
        }
    });
    match failure.into_inner().unwrap() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
