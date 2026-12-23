//! Bakes an optional CurseForge API key into the launcher.
//!
//! The key comes from the `TORNADO_CF_KEY` environment variable at build
//! time (a GitHub Actions secret for release builds), so it is never in the
//! repository. It is stored scrambled so that it does not show up as plain
//! text in the program file. That only stops casual searching: anyone
//! determined can still recover it.

use std::{env, fs, path::Path};

/// Must match `CF_MASK` in `src/main.rs`.
const MASK: &[u8] = b"tornado-launcher-curseforge";

fn main() {
    println!("cargo:rerun-if-env-changed=TORNADO_CF_KEY");
    let key = env::var("TORNADO_CF_KEY").unwrap_or_default();
    let scrambled: Vec<u8> = key.trim().bytes().enumerate().map(|(i, b)| b ^ MASK[i % MASK.len()] ^ (i as u8).wrapping_mul(31)).collect();
    let out = env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    fs::write(Path::new(&out).join("cf_key.bin"), scrambled).expect("cannot write the key file");
}
