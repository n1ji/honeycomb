use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    // The commit and checkout this binary was built from, for the "builds behind" check.
    let commit = git(&["rev-parse", "HEAD"]).unwrap_or_default();
    // The checkout path is only baked into debug builds, which compare
    // themselves with it; release builds compare with GitHub's releases.
    let repo = if std::env::var("PROFILE").as_deref() == Ok("debug") {
        git(&["rev-parse", "--show-toplevel"]).unwrap_or_default()
    } else {
        String::new()
    };
    // "owner/name" of the GitHub repo, for builds that check releases instead of a checkout.
    let github = git(&["remote", "get-url", "origin"])
        .and_then(|url| {
            let rest = url.split("github.com").nth(1)?;
            let slug = rest.trim_start_matches([':', '/']).trim_end_matches('/').trim_end_matches(".git");
            (slug.split('/').count() == 2).then(|| slug.to_string())
        })
        .unwrap_or_else(|| "n1ji/honeycomb".into());
    println!("cargo:rustc-env=HONEYCOMB_COMMIT={commit}");
    println!("cargo:rustc-env=HONEYCOMB_REPO={repo}");
    println!("cargo:rustc-env=HONEYCOMB_GITHUB={github}");
    println!("cargo:rerun-if-env-changed=PROFILE");
    // Rebuild when HEAD moves (commit, pull, checkout).
    for p in ["../.git/HEAD", "../.git/refs/heads", "../.git/packed-refs", "../.git/config"] {
        if Path::new(p).exists() {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows_attributes()))
        .expect("tauri-build failed");
}

/// The message box in comctl32 that the app links to only exists in version 6,
/// which Windows loads for programs whose manifest asks for it. tauri-build puts
/// that manifest in the app but not in test programs, which then can't start.
///
/// Cargo can't pass linker arguments to a library's unit tests alone, so with
/// MSVC the linker embeds the manifest in everything built here, and tauri-build
/// leaves its own out: two manifests in one program are a link error.
fn windows_attributes() -> tauri_build::WindowsAttributes {
    let target = |key: &str| std::env::var(key).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") != "windows" || target("CARGO_CFG_TARGET_ENV") != "msvc" {
        return tauri_build::WindowsAttributes::new();
    }
    let manifest = Path::new(&target("CARGO_MANIFEST_DIR")).join("windows-app-manifest.xml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    // Only what the file says, without the linker's own administrator-rights section.
    println!("cargo:rustc-link-arg=/MANIFESTUAC:NO");
    tauri_build::WindowsAttributes::new_without_app_manifest()
}
