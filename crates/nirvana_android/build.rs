//! Bakes the engine's build identity (git commit and build time) into the library, so the
//! app can show which engine it actually carries and warn when that engine is older than
//! the app (a stale `libnirvana_engine.so` left in `android/app/src/main/jniLibs`).

use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `YYYY-MM-DD HH:MM UTC` for a Unix time (civil-from-days, proleptic Gregorian).
fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rem / 3_600,
        (rem % 3_600) / 60
    )
}

fn main() {
    let hash = git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".to_string());
    let dirty =
        git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    let built = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| utc_stamp(d.as_secs()))
        .unwrap_or_default();
    println!(
        "cargo:rustc-env=NIRVANA_ENGINE_GIT={hash}{}",
        if dirty { "-dirty" } else { "" }
    );
    println!("cargo:rustc-env=NIRVANA_ENGINE_BUILT={built}");

    // Bind the library's own symbols inside it. The AV1 decoder's ARM64 assembly reads
    // rav1d's tables (Rust `#[no_mangle]` statics, so exported) PC-relative, which the
    // linker only allows in a shared library when those symbols cannot be replaced from
    // outside (docs/handoff/languages.md, round 8).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-Bsymbolic");
    }

    // Run again whenever the checked-out commit changes.
    println!("cargo:rerun-if-changed=build.rs");
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        let dir = Path::new(&dir);
        for file in ["HEAD", "packed-refs", "index"] {
            let path = dir.join(file);
            if path.exists() {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
        if let Some(head_ref) = git(&["symbolic-ref", "-q", "HEAD"]) {
            let path = dir.join(head_ref);
            if path.exists() {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }
}
