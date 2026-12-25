//! Thin Tauri command wrappers and re-exports for `kivio-tools::skills`.

use std::path::{Path, PathBuf};

use crate::host::{AppHandle, Manager};
#[cfg(feature = "desktop")]
use tauri_plugin_shell::ShellExt;

use crate::state::AppState;

pub use kivio_tools::skills::{
    activate_skill, download_skill_zip_into, ensure_skill_source, extract_skill_name,
    for_assistant, for_run, format_catalog_with_preferences, home_agents_skills_dir,
    install_skill_zip_bytes, legacy_app_data_skills_dir, parse, parse_skill_markdown,
    project_skill_dirs, read_selected, read_skill_record, skill_global_unavailable_error,
    skill_globally_available, slugify, substitute_arguments, SkillDetail, SkillImportResult,
    SkillListResult, SkillMeta, SkillOpenFolderResult, SkillReadResult, SkillRecord, SkillRegistry,
    SkillRunContext, SkillTool,
};

fn bundled_skills_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .resource_dir()
        .ok()
        .map(|dir| dir.join("skills"))
        .filter(|dir| dir.is_dir())
}

pub fn kivio_skills_dir() -> Option<PathBuf> {
    kivio_tools::skills::kivio_skills_dir()
}

pub fn user_skills_dir(_app: &AppHandle) -> Result<PathBuf, String> {
    kivio_tools::skills::user_skills_dir()
}

pub fn build_registry(app: &AppHandle, extra_paths: &[String]) -> Result<SkillRegistry, String> {
    build_registry_in(app, extra_paths, None)
}

pub fn build_registry_in(
    app: &AppHandle,
    extra_paths: &[String],
    project_cwd: Option<&Path>,
) -> Result<SkillRegistry, String> {
    kivio_tools::skills::build_registry_in(
        extra_paths,
        project_cwd,
        bundled_skills_dir(app).as_deref(),
    )
}

pub(crate) fn build_registry_with_plugins(
    app: &AppHandle,
    extra_paths: &[String],
    project_cwd: Option<&Path>,
    plugins: &[kivio_tools::plugins::packages::Resolved],
) -> Result<SkillRegistry, String> {
    kivio_tools::skills::build_registry_with_plugins(
        extra_paths,
        project_cwd,
        bundled_skills_dir(app).as_deref(),
        plugins,
    )
}

pub fn read_skill_detail(
    app: &AppHandle,
    extra_paths: &[String],
    skill_id: &str,
) -> Result<SkillDetail, String> {
    read_skill_detail_in(app, extra_paths, skill_id, None)
}

pub fn read_skill_detail_in(
    app: &AppHandle,
    extra_paths: &[String],
    skill_id: &str,
    project_cwd: Option<&Path>,
) -> Result<SkillDetail, String> {
    kivio_tools::skills::read_skill_detail_in(
        extra_paths,
        skill_id,
        project_cwd,
        bundled_skills_dir(app).as_deref(),
    )
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_skills_list(
    app: AppHandle,
    skill_scan_paths: Option<Vec<String>>,
    project_cwd: Option<String>,
) -> SkillListResult {
    crate::host::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let paths = skill_scan_paths
            .unwrap_or_else(|| state.settings_read().chat_tools.skill_scan_paths.clone());
        let cwd = project_cwd
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        kivio_tools::skills::list_skills(
            &paths,
            cwd.as_deref(),
            bundled_skills_dir(&app).as_deref(),
        )
    })
    .await
    .unwrap_or_else(|err| SkillListResult {
        success: false,
        skills: Vec::new(),
        warnings: Vec::new(),
        error: Some(format!("Skill detection failed: {err}")),
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_skills_read(
    app: AppHandle,
    skill_id: String,
    project_cwd: Option<String>,
) -> SkillReadResult {
    crate::host::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let settings = state.settings_read().chat_tools.clone();
        let cwd = project_cwd
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        kivio_tools::skills::read_skill(
            &settings,
            &skill_id,
            cwd.as_deref(),
            bundled_skills_dir(&app).as_deref(),
        )
    })
    .await
    .unwrap_or_else(|error| SkillReadResult {
        success: false,
        skill: None,
        error: Some(format!("Skill read failed: {error}")),
    })
}

#[cfg(feature = "desktop")]
#[tauri::command]
#[allow(deprecated)]
pub fn chat_skills_open_folder(app: tauri::AppHandle) -> SkillOpenFolderResult {
    match user_skills_dir(&app.clone().into()) {
        Ok(dir) => {
            let path = dir.display().to_string();
            if let Err(err) = app.shell().open(&path, None) {
                SkillOpenFolderResult {
                    success: false,
                    path: Some(path),
                    error: Some(err.to_string()),
                }
            } else {
                SkillOpenFolderResult {
                    success: true,
                    path: Some(path),
                    error: None,
                }
            }
        }
        Err(err) => SkillOpenFolderResult {
            success: false,
            path: None,
            error: Some(err),
        },
    }
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_skills_import(app: AppHandle, path: String) -> SkillImportResult {
    crate::host::async_runtime::spawn_blocking(move || import_skill(app, path))
        .await
        .unwrap_or_else(|error| SkillImportResult {
            success: false,
            skill: None,
            error: Some(format!("Skill import failed: {error}")),
        })
}

pub(crate) fn import_skill(_app: AppHandle, path: String) -> SkillImportResult {
    kivio_tools::skills::import_skill(path)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_skills_uninstall(_app: AppHandle, id: String) -> Result<(), String> {
    crate::host::async_runtime::spawn_blocking(move || kivio_tools::skills::uninstall_skill(&id))
        .await
        .map_err(|error| format!("chat_skills_uninstall failed: {error}"))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_skills_install_from_url(_app: AppHandle, url: String) -> SkillImportResult {
    kivio_tools::skills::install_skill_from_url_result(&url).await
}
