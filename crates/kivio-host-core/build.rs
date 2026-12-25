#[path = "src/build_channel.rs"]
mod build_channel;

use std::path::Path;

fn read_host_package_version(cargo_toml: &Path) -> Option<String> {
    let content = std::fs::read_to_string(cargo_toml).ok()?;
    let mut in_package = false;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "version" {
            continue;
        }
        let value = value.split('#').next().unwrap_or("").trim();
        let trimmed = value.strip_prefix('"')?.strip_suffix('"')?;
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn main() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tauri_conf = manifest_dir.join("../../src-tauri/tauri.conf.json");
    let host_manifest = manifest_dir.join("../../src-tauri/Cargo.toml");

    println!("cargo:rerun-if-env-changed=TAURI_CONFIG");
    println!("cargo:rerun-if-changed={}", tauri_conf.display());
    println!("cargo:rerun-if-changed={}", host_manifest.display());

    let base = std::fs::read_to_string(&tauri_conf).ok();
    let overlay = std::env::var("TAURI_CONFIG").ok();
    let identifier = build_channel::resolve_app_identifier(base.as_deref(), overlay.as_deref());
    assert!(
        matches!(
            identifier,
            "com.zmair.kivio" | "com.zmair.kivio.dev" | "com.zmair.kivio.test"
        ),
        "unsupported Kivio identity: {identifier}"
    );
    let is_dev = build_channel::is_dev_identifier(identifier);
    println!("cargo:rustc-env=KIVIO_APP_IDENTIFIER={identifier}");
    println!("cargo:rustc-env=KIVIO_IS_DEV_CHANNEL={is_dev}");

    let version = read_host_package_version(&host_manifest)
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    println!("cargo:rustc-env=KIVIO_APP_VERSION={version}");
}
