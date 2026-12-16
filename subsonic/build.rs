//! Bakes the version into the binary as `APP_VERSION`.
//!
//! Comes from `git describe`: the release tag (`v1`, `v2`, ...) on a tagged
//! commit, `v3-2-gabc1234-dirty` past one, or `dev` outside a git checkout.

use std::process::Command;

fn main() {
    let version = git_describe().unwrap_or_else(|| "dev".into());
    println!("cargo:rustc-env=APP_VERSION={version}");
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_describe() -> Option<String> {
    // Rebuild when HEAD moves, a tag lands, or the work tree changes.
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        for p in ["HEAD", "index", "refs/tags", "packed-refs"] {
            println!("cargo:rerun-if-changed={dir}/{p}");
        }
    }
    git(&["describe", "--tags", "--match", "v[0-9]*", "--dirty", "--always"]).filter(|v| !v.is_empty())
}
