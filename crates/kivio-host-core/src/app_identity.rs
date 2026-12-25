//! Canonical Kivio application identity and data/home directory resolution,
//! independent of Tauri or any GUI runtime.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Effective application identifier, including `TAURI_CONFIG` CLI overlays.
pub const APP_IDENTIFIER: &str = env!("KIVIO_APP_IDENTIFIER");

/// Canonical Kivio application version sourced from `src-tauri/Cargo.toml`.
pub const APP_VERSION: &str = env!("KIVIO_APP_VERSION");

pub const fn is_dev_channel() -> bool {
    matches!(
        APP_IDENTIFIER.as_bytes(),
        b"com.zmair.kivio.dev" | b"com.zmair.kivio.test"
    )
}

const _: () =
    assert!(is_dev_channel() == matches!(env!("KIVIO_IS_DEV_CHANNEL").as_bytes(), b"true"));

pub fn product_name() -> &'static str {
    match APP_IDENTIFIER {
        "com.zmair.kivio.dev" => "Kivio Dev",
        "com.zmair.kivio.test" => "Kivio Test",
        _ => "Kivio Desktop",
    }
}

pub fn user_home_name() -> &'static str {
    match APP_IDENTIFIER {
        "com.zmair.kivio.dev" => ".kivio-dev",
        "com.zmair.kivio.test" => ".kivio-test",
        _ => ".kivio",
    }
}

pub fn oauth_service() -> &'static str {
    match APP_IDENTIFIER {
        "com.zmair.kivio.dev" => "Kivio.Dev.ModelOAuth",
        "com.zmair.kivio.test" => "Kivio.Test.ModelOAuth",
        _ => "Kivio.ModelOAuth",
    }
}

static APP_DATA_DIR_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

/// Sets a process-wide application data directory override for headless `kivio up --data-dir`.
pub fn set_app_data_dir_override(path: PathBuf) {
    let _ = APP_DATA_DIR_OVERRIDE.set(path);
}

fn resolve_app_data_dir_from_env(env_dir: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(raw) = env_dir.filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(raw));
    }
    directories::BaseDirs::new().map(|base| base.data_dir().join(APP_IDENTIFIER))
}

/// 与 Tauri `app_data_dir` = `dirs::data_dir()/<identifier>` 完全一致:
///   Windows: `%APPDATA%\com.zmair.kivio`(Roaming,无 `\data` 子目录)
///   macOS:   `~/Library/Application Support/com.zmair.kivio`
///   Linux:   `$XDG_DATA_HOME/com.zmair.kivio`(或 `~/.local/share/...`)
///
/// 注意:必须用 `BaseDirs::data_dir()`,不能用 `ProjectDirs::data_dir()`——
/// 后者在 Windows 会多追加一层 `\data`,导致读到错误路径。
/// 无法确定 home/data 目录时返回 `None`。
pub fn app_data_dir() -> Option<PathBuf> {
    if let Some(dir) = APP_DATA_DIR_OVERRIDE.get() {
        return Some(dir.clone());
    }
    resolve_app_data_dir_from_env(std::env::var_os("KIVIO_DATA_DIR").as_deref())
}

pub fn user_home_dir() -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    {
        std::env::var("USERPROFILE")
            .map(PathBuf::from)
            .map_err(|_| "USERPROFILE is not set".to_string())
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var("HOME")
            .map(PathBuf::from)
            .map_err(|_| "HOME is not set".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiled_identity_constants_are_internally_consistent() {
        assert!(!APP_VERSION.is_empty());
        assert_ne!(
            APP_VERSION,
            env!("CARGO_PKG_VERSION"),
            "APP_VERSION must resolve from src-tauri/Cargo.toml regardless of invocation CWD"
        );
        let (expected_name, expected_home, expected_service, expected_dev) = match APP_IDENTIFIER {
            "com.zmair.kivio.dev" => ("Kivio Dev", ".kivio-dev", "Kivio.Dev.ModelOAuth", true),
            "com.zmair.kivio.test" => ("Kivio Test", ".kivio-test", "Kivio.Test.ModelOAuth", true),
            "com.zmair.kivio" => ("Kivio Desktop", ".kivio", "Kivio.ModelOAuth", false),
            other => panic!("unexpected APP_IDENTIFIER: {other}"),
        };
        assert_eq!(product_name(), expected_name);
        assert_eq!(user_home_name(), expected_home);
        assert_eq!(oauth_service(), expected_service);
        assert_eq!(is_dev_channel(), expected_dev);
        assert_eq!(crate::settings::is_dev_channel(), expected_dev);
    }

    #[test]
    fn app_data_dir_honors_non_empty_env_and_falls_back_to_base_dirs() {
        let custom = PathBuf::from("/tmp/kivio-custom-data");
        assert_eq!(
            resolve_app_data_dir_from_env(Some(custom.as_os_str())),
            Some(custom)
        );
        let expected_default =
            directories::BaseDirs::new().map(|base| base.data_dir().join(APP_IDENTIFIER));
        assert_eq!(resolve_app_data_dir_from_env(None), expected_default);
        assert_eq!(
            resolve_app_data_dir_from_env(Some(OsStr::new(""))),
            expected_default
        );
    }

    #[test]
    fn user_home_dir_resolves_non_empty_path() {
        let home = user_home_dir().expect("home env var should be set in test environment");
        assert!(!home.as_os_str().is_empty());
    }
}
