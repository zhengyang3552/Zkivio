//! Host runtime transaction, persistence, and post-commit side-effect orchestration for settings.
use crate::host::{AppHandle, Emitter, Manager};
use crate::settings::{
    decode_stored_settings, external_cli_agents_changed, read_settings_document, sanitize_settings,
    settings_for_persistence, write_settings_document, Settings, SettingsChangedEvent,
    SettingsError, SettingsSnapshot, SettingsVersion, SETTINGS_CHANGED_EVENT, SETTINGS_STORE,
};
use crate::state::AppState;

pub(crate) fn settings_snapshot(state: &AppState) -> SettingsSnapshot {
    // Writers advance the generation while holding this same write lock, so reading the value
    // and generation under a read guard produces one coherent snapshot.
    let settings = state.settings_read();
    let revision = state.settings_revision();
    SettingsSnapshot {
        settings: settings.clone(),
        version: state.settings_version_at(revision),
    }
}

fn commit_settings_with(
    state: &AppState,
    expected_version: SettingsVersion,
    next: Settings,
    persist: impl FnOnce(&Settings) -> Result<(), String>,
) -> Result<SettingsSnapshot, SettingsError> {
    state.publish_settings_transaction(
        Some(expected_version),
        |_| {
            crate::network_proxy::validate(&next.network_proxy)?;
            Ok(sanitize_settings(next))
        },
        persist,
    )
}

fn update_settings_with(
    state: &AppState,
    update: impl FnOnce(&mut Settings) -> Result<(), String>,
    persist: impl FnOnce(&Settings) -> Result<(), String>,
) -> Result<SettingsSnapshot, SettingsError> {
    state.publish_settings_transaction(
        None,
        |current| {
            let mut next = current.clone();
            update(&mut next)?;
            crate::network_proxy::validate(&next.network_proxy)?;
            Ok(sanitize_settings(next))
        },
        persist,
    )
}

/// Canonical in-memory update for headless/runtime paths that intentionally have no AppHandle.
/// It still participates in the same revisioned serial history as durable settings writes.
pub(crate) fn update_settings_in_memory(
    state: &AppState,
    update: impl FnOnce(&mut Settings) -> Result<(), String>,
) -> Result<SettingsSnapshot, SettingsError> {
    update_settings_with(state, update, |_| Ok(()))
}

fn emit_settings_changed(app: &AppHandle, version: &SettingsVersion) {
    // Notification failure must not roll back a durable commit. Consumers recover by fetching the
    // latest snapshot when their webview is activated; the event intentionally carries no values
    // or credentials.
    let _ = app.emit(
        SETTINGS_CHANGED_EVENT,
        SettingsChangedEvent {
            version: version.clone(),
        },
    );
}

/// Atomically canonicalize, persist, and publish a settings mutation. Every writer that both
/// changes AppState and saves settings must use this interface so disk and memory advance as one
/// serial history.
pub(crate) fn update_settings(
    app: &AppHandle,
    state: &AppState,
    update: impl FnOnce(&mut Settings) -> Result<(), String>,
) -> Result<SettingsSnapshot, SettingsError> {
    let before_proxy = crate::network_proxy::generation();
    let snapshot =
        update_settings_with(state, update, |canonical| persist_settings(app, canonical))?;
    if crate::network_proxy::generation() != before_proxy {
        crate::im::on_network_proxy_changed(app);
    }
    emit_settings_changed(app, &snapshot.version);
    Ok(snapshot)
}

/// Publish a full settings snapshot only if no side writer committed since the client's original
/// read. Callers may safely do asynchronous preparation between [`settings_snapshot`] and this
/// call; the process epoch plus revision rejects both concurrent writes and pre-restart tokens.
pub(crate) fn commit_settings(
    app: &AppHandle,
    state: &AppState,
    expected_version: SettingsVersion,
    next: Settings,
) -> Result<SettingsSnapshot, SettingsError> {
    let before_proxy = crate::network_proxy::generation();
    let snapshot = commit_settings_with(state, expected_version, next, |canonical| {
        persist_settings(app, canonical)
    })?;
    if crate::network_proxy::generation() != before_proxy {
        crate::im::on_network_proxy_changed(app);
    }
    emit_settings_changed(app, &snapshot.version);
    Ok(snapshot)
}

pub fn persist_settings(app: &AppHandle, settings: &Settings) -> Result<(), String> {
    let (canonical, to_persist) = settings_for_persistence(settings);
    let path = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join(SETTINGS_STORE);
    let previous = read_settings_document(&path)?;
    if previous
        .get("settings")
        .is_some_and(|value| serde_json::from_value::<Settings>(value.clone()).is_err())
    {
        let backup =
            path.with_file_name(format!("settings-recovery-{}.json", uuid::Uuid::new_v4()));
        write_settings_document(&backup, &previous)?;
        eprintln!(
            "[settings] preserved incompatible settings at {}",
            backup.display()
        );
    }
    let previous_settings = previous
        .get("settings")
        .cloned()
        .and_then(|value| decode_stored_settings(value).ok())
        .map(sanitize_settings)
        .unwrap_or_default();
    let mut next = previous.clone();
    next.insert(
        "settings".into(),
        serde_json::to_value(&to_persist).map_err(|e| e.to_string())?,
    );
    let external_agents_changed = external_cli_agents_changed(&previous_settings, &canonical);
    crate::external_agents::provider_profile::retry_profile_recovery()?;
    let _resource = if external_agents_changed {
        Some(
            crate::external_agents::session::live::ResourceLease::acquire(
                crate::external_agents::provider_profile::settings_resource_keys(
                    &previous_settings,
                    &canonical,
                ),
                true,
            )?,
        )
    } else {
        None
    };
    let _launch_update =
        crate::external_agents::overrides::begin_launch_update(&previous_settings, &canonical);
    let result = if external_agents_changed {
        crate::external_agents::session::live::MAINTENANCE_OWNER.sync_scope(
            _resource.as_ref().expect("profile resource").clone(),
            || {
                crate::external_agents::provider_profile::persist_with_profiles(
                    &previous_settings,
                    &canonical,
                    || write_settings_document(&path, &next),
                )
            },
        )
    } else {
        write_settings_document(&path, &next)
    };
    result?;
    crate::external_agents::overrides::sync_from_settings(&canonical);

    // Only CLI configuration changes invalidate discovery; unrelated preferences keep the cache warm.
    if external_agents_changed {
        if let Some(state) = app.try_state::<AppState>() {
            state
                .external_discovery()
                .clear_all_external_agent_models_cache();
            state.external_discovery().clear_detected_agents_cache();
        }
    }
    Ok(())
}

/// 旧目录迁移只在持锁宿主启动时执行。桌面客户端和普通读取不得触发整目录复制。
pub fn load_settings(app: &AppHandle) -> Settings {
    let settings = app
        .path()
        .app_data_dir()
        .ok()
        .and_then(|root| {
            let path = root.join(SETTINGS_STORE);
            read_settings_document(&path)
                .map_err(|error| eprintln!("[settings] {}: {error}", path.display()))
                .ok()
        })
        .and_then(|mut document| document.remove("settings"))
        .and_then(|value| decode_stored_settings(value).ok())
        .unwrap_or_default();
    sanitize_settings(settings)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::settings::ChatMcpServer;
    use crate::state::test_app_state;

    #[test]
    fn reading_translation_language_migrates_once_and_stays_independent() {
        for (legacy, expected, prompt_language) in [
            ("auto", "zh", "Simplified Chinese"),
            ("ja", "ja", "Japanese"),
            ("zh-Hant", "zh-Hant", "Traditional Chinese"),
            ("es", "es", "Spanish"),
            ("ar", "ar", "Arabic"),
            ("th", "th", "Thai"),
        ] {
            let old: Settings =
                serde_json::from_value(serde_json::json!({"targetLang": legacy})).unwrap();
            let migrated = sanitize_settings(old);
            let mut saved = serde_json::to_value(migrated).unwrap();
            assert_eq!(saved["readingTargetLang"], expected);
            saved["targetLang"] = serde_json::json!("ko");
            let reopened = sanitize_settings(serde_json::from_value(saved).unwrap());
            assert_eq!(
                crate::utils::language_name(&reopened.reading_target_lang),
                prompt_language
            );
            let saved = serde_json::to_value(reopened).unwrap();
            assert_eq!(saved["readingTargetLang"], expected);
            assert_eq!(saved["targetLang"], "ko");
        }
    }

    #[test]
    fn settings_side_write_commits_the_same_canonical_value_that_is_persisted() {
        let state = test_app_state();
        let persisted = RefCell::new(None);

        let committed = update_settings_with(
            &state,
            |settings| {
                settings.chat_tools.servers.push(ChatMcpServer {
                    id: " spaced ".into(),
                    name: " Spaced server ".into(),
                    command: " npx ".into(),
                    args: vec!["  package-name  ".into()],
                    ..Default::default()
                });
                Ok(())
            },
            |canonical| {
                *persisted.borrow_mut() = Some(canonical.clone());
                Ok(())
            },
        )
        .expect("side write should commit");

        let in_memory = state.settings_read().clone();
        let persisted = persisted.into_inner().expect("persist called");
        assert_eq!(committed.settings.chat_tools.servers[0].id, "spaced");
        assert_eq!(committed.settings.chat_tools.servers[0].command, "npx");
        assert_eq!(
            committed.settings.chat_tools.servers[0].args,
            ["package-name"]
        );
        assert_eq!(in_memory.chat_tools.servers[0].id, "spaced");
        assert_eq!(persisted.chat_tools.servers[0].id, "spaced");
    }

    #[test]
    fn settings_reads_remain_available_until_durable_commit() {
        let state = test_app_state();
        let before = settings_snapshot(&state);
        let committed = update_settings_with(
            &state,
            |settings| {
                settings.theme = "light".into();
                Ok(())
            },
            |_| {
                let current = state
                    .try_settings_read()
                    .expect("slow persistence must not block snapshot readers");
                assert_eq!(current.theme, before.settings.theme);
                assert_eq!(state.settings_revision(), before.version.revision);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(settings_snapshot(&state).settings.theme, "light");
        assert_eq!(committed.version.revision, before.version.revision + 1);
    }

    #[test]
    fn failed_settings_persist_does_not_publish_or_advance_the_version() {
        let state = test_app_state();
        let before = settings_snapshot(&state);

        let error = update_settings_with(
            &state,
            |settings| {
                settings.theme = "light".into();
                Ok(())
            },
            |_| Err("disk full".into()),
        )
        .expect_err("a failed durable action must abort the transaction");

        assert!(matches!(error, SettingsError::OperationFailed { .. }));
        let after = settings_snapshot(&state);
        assert_eq!(after.version, before.version);
        assert_eq!(after.settings.theme, before.settings.theme);
    }

    #[test]
    fn settings_change_event_contains_only_the_version() {
        let version = SettingsVersion {
            epoch: "process-epoch".into(),
            revision: 7,
        };
        let payload = serde_json::to_value(SettingsChangedEvent {
            version: version.clone(),
        })
        .expect("event payload should serialize");

        assert_eq!(payload, serde_json::json!({ "version": version }));
        assert!(payload.get("settings").is_none());
    }

    #[test]
    fn settings_conflict_error_has_a_stable_tagged_wire_shape() {
        let expected = SettingsVersion {
            epoch: "old-process".into(),
            revision: 3,
        };
        let actual = SettingsVersion {
            epoch: "new-process".into(),
            revision: 1,
        };
        let payload = serde_json::to_value(SettingsError::version_conflict(
            expected.clone(),
            actual.clone(),
        ))
        .expect("settings errors should serialize");

        assert_eq!(payload["code"], "versionConflict");
        assert_eq!(payload["expectedVersion"], serde_json::json!(expected));
        assert_eq!(payload["actualVersion"], serde_json::json!(actual));
        assert!(payload["message"]
            .as_str()
            .is_some_and(|text| !text.is_empty()));
    }

    #[test]
    fn stale_full_save_cannot_overwrite_a_newer_side_write() {
        let state = test_app_state();
        let full_save = settings_snapshot(&state);
        let persisted = RefCell::new(Settings::default());

        update_settings_with(
            &state,
            |settings| {
                settings.favorite_models = vec!["provider:newer".into()];
                Ok(())
            },
            |canonical| {
                *persisted.borrow_mut() = canonical.clone();
                Ok(())
            },
        )
        .expect("side write should commit first");

        let mut stale = full_save.settings;
        stale.theme = "light".into();
        let error = commit_settings_with(&state, full_save.version, stale, |canonical| {
            *persisted.borrow_mut() = canonical.clone();
            Ok(())
        })
        .expect_err("stale full save must report a conflict");

        assert!(matches!(error, SettingsError::VersionConflict { .. }));
        assert_eq!(
            state.settings_read().favorite_models,
            ["provider:newer"],
            "the newer in-memory side write must survive"
        );
        assert_eq!(
            persisted.borrow().favorite_models,
            ["provider:newer"],
            "the newer persisted side write must survive"
        );
    }

    #[test]
    fn two_full_saves_from_the_same_client_version_cannot_both_commit() {
        let state = test_app_state();
        let first = settings_snapshot(&state);
        let second = first.clone();

        let mut first_settings = first.settings;
        first_settings.theme = "light".into();
        let committed = commit_settings_with(&state, first.version, first_settings, |_| Ok(()))
            .expect("the first full save should commit");

        let mut second_settings = second.settings;
        second_settings.target_lang = "ja".into();
        let error =
            commit_settings_with(&state, second.version.clone(), second_settings, |_| Ok(()))
                .expect_err("the queued stale full save must conflict");

        assert!(matches!(
            error,
            SettingsError::VersionConflict {
                expected_version,
                actual_version,
                ..
            } if expected_version == second.version && actual_version == committed.version
        ));
        assert_eq!(state.settings_read().theme, "light");
        assert_ne!(state.settings_read().target_lang, "ja");
    }

    #[test]
    fn settings_version_rejects_a_snapshot_from_another_process_epoch() {
        let previous_process = test_app_state();
        let restarted_process = test_app_state();
        let foreign = settings_snapshot(&previous_process);
        let current = settings_snapshot(&restarted_process);
        assert_eq!(foreign.version.revision, current.version.revision);
        assert_ne!(foreign.version.epoch, current.version.epoch);

        let error = commit_settings_with(
            &restarted_process,
            foreign.version.clone(),
            foreign.settings,
            |_| Ok(()),
        )
        .expect_err("a previous process snapshot must not be accepted");

        assert!(matches!(
            error,
            SettingsError::VersionConflict {
                expected_version,
                actual_version,
                ..
            } if expected_version == foreign.version && actual_version == current.version
        ));
    }

    #[test]
    fn saving_an_invalid_custom_proxy_is_rejected_and_keeps_the_old_route() {
        let state = crate::state::test_app_state();
        let error = update_settings_in_memory(&state, |settings| {
            settings.network_proxy.mode = crate::network_proxy::MODE_CUSTOM.into();
            settings.network_proxy.url = "127.0.0.1:7890".into();
            Ok(())
        })
        .expect_err("invalid proxy must not save");
        assert!(error.to_string().contains("proxy"), "{error}");
        assert_eq!(
            state.settings_read().network_proxy.mode,
            crate::network_proxy::MODE_SYSTEM
        );

        let saved = update_settings_in_memory(&state, |settings| {
            settings.network_proxy.mode = crate::network_proxy::MODE_CUSTOM.into();
            settings.network_proxy.url = " socks5://127.0.0.1:1080 ".into();
            Ok(())
        })
        .expect("valid proxy saves");
        assert_eq!(saved.settings.network_proxy.url, "socks5://127.0.0.1:1080");
        // Leave the process on the default route for other tests.
        update_settings_in_memory(&state, |settings| {
            settings.network_proxy = Default::default();
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn hidden_retry_settings_use_the_fixed_budget_after_upgrade() {
        use crate::api::effective_retry_attempts;

        assert_eq!(effective_retry_attempts(&Settings::default()), 11);
        for stored in [
            serde_json::json!({"retryEnabled": true, "retryAttempts": 3}),
            serde_json::json!({"retryEnabled": false, "retryAttempts": 6}),
        ] {
            let legacy = decode_stored_settings(stored).unwrap();
            let loaded = sanitize_settings(legacy.clone());
            assert_eq!(effective_retry_attempts(&loaded), 11);

            let (canonical, persisted) = settings_for_persistence(&legacy);
            assert_eq!(effective_retry_attempts(&canonical), 11);
            let reopened =
                decode_stored_settings(serde_json::to_value(persisted).unwrap()).unwrap();
            assert_eq!(effective_retry_attempts(&reopened), 11);
        }
    }

    #[test]
    fn persist_settings_recovers_from_non_object_stored_settings_without_leaking_backups() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppHandle::new(dir.path().to_path_buf());
        let path = dir.path().join(SETTINGS_STORE);
        std::fs::write(&path, r#"{"settings":"corrupt"}"#).unwrap();

        // load_settings falls back to defaults instead of crashing.
        let loaded = load_settings(&app);
        assert_eq!(loaded.theme, Settings::default().theme);

        // First persist must back up the incompatible payload once and repair settings.json.
        let mut updated = loaded;
        updated.theme = "dark".into();
        persist_settings(&app, &updated).expect("persist_settings should recover non-object store");
        assert_eq!(load_settings(&app).theme, "dark");

        let recovery_count = || {
            std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("settings-recovery-")
                })
                .count()
        };
        assert_eq!(recovery_count(), 1, "expected exactly one recovery backup");

        // Second persist must not create additional recovery backups.
        updated.theme = "light".into();
        persist_settings(&app, &updated).expect("subsequent persist should succeed cleanly");
        assert_eq!(load_settings(&app).theme, "light");
        assert_eq!(
            recovery_count(),
            1,
            "repaired settings.json must not trigger more recovery backups"
        );
    }
}
