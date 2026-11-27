//! Sets `PROTOAGENT_VERSION`: the Cargo semver plus `git describe` of the checkout, so two builds
//! of one release tell apart. Without git (a source tarball) it is the semver alone.
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

fn main() {
    let semver = std::env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
    // rerun on commit/checkout only: watching the index would rebuild the workspace on every `git add`
    for p in ["HEAD", "packed-refs"] {
        if let Some(path) = git(&["rev-parse", "--git-path", p]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    if let Some(head) = git(&["symbolic-ref", "-q", "HEAD"]) {
        if let Some(path) = git(&["rev-parse", "--git-path", &head]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    // `--long` gives `v0.1.0-12-g3f9a1c2` (12 commits after the tag), or a bare hash with no tag
    let version = match git(&["describe", "--tags", "--long", "--always", "--match", "v*"]) {
        Some(d) => match d.rsplitn(3, '-').collect::<Vec<_>>()[..] {
            [_, "0", _] => semver,
            [hash, n, _] => format!("{semver}+{n}.{hash}"),
            _ => format!("{semver}+g{d}"),
        },
        None => semver,
    };
    println!("cargo:rustc-env=PROTOAGENT_VERSION={version}");
}
