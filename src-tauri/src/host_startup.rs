//! Startup recovery runs before any scheduler, transport or chat can accept work.
//! No Tauri state is needed to decide whether this process may recover data.
use std::path::Path;

use crate::chat::orchestration_queue::OrchestrationQueue;
use crate::kivio_link::ownership::ServerOwnershipGuard;
use crate::scheduled_tasks::ScheduledTasks;

pub(crate) fn recover_data(
    root: &Path,
    owner: Option<&ServerOwnershipGuard>,
) -> Result<(), String> {
    let Some(owner) = owner else { return Ok(()) };
    let permit = owner.write_permit();
    permit.check()?;
    crate::backup::recover_at_startup(root)?;
    permit.check()?;
    crate::settings::migrate_legacy_app_data(root);
    permit.check()
}

pub(crate) struct HostWork {
    pub(crate) tasks: ScheduledTasks,
    pub(crate) queue: OrchestrationQueue,
}

impl HostWork {
    /// Loading either store can change on-disk task states. A client must not
    /// open either store. Publish the services only after both loads succeed.
    pub(crate) fn recover(
        root: &Path,
        owner: Option<&ServerOwnershipGuard>,
    ) -> Result<Option<Self>, String> {
        let Some(owner) = owner else { return Ok(None) };
        let permit = owner.write_permit();
        permit.check()?;
        let tasks = ScheduledTasks::load_owned(root.join("scheduled_tasks"), permit.clone())?;
        let queue = OrchestrationQueue::load_owned(&root.join("orchestration"), permit.clone())?;
        permit.check()?;
        Ok(Some(Self { tasks, queue }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Manager;
    use std::fs;

    #[test]
    fn daemon_client_startup_leaves_staged_restore_and_legacy_files_for_the_owner() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        let legacy = dir.path().join("com.zmair.keylingo");
        let stage = dir.path().join("app.chat-restore");
        fs::create_dir_all(stage.join("data/conversations")).unwrap();
        fs::write(stage.join("data/conversations/marker"), "restored").unwrap();
        fs::write(stage.join("ready"), crate::backup::chat_archive::FORMAT).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        fs::write(
            legacy.join("settings.json"),
            r#"{"settings":{"theme":"dark"}}"#,
        )
        .unwrap();

        let guard = ServerOwnershipGuard::acquire(&root).unwrap();
        recover_data(&root, None).unwrap();
        assert!(stage.join("ready").exists());
        assert!(!root.join("settings.json").exists());
        assert!(!root.join("conversations").exists());

        recover_data(&root, Some(&guard)).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("conversations/marker")).unwrap(),
            "restored"
        );
        assert!(!stage.exists());
        assert_eq!(
            root.join("settings.json").exists(),
            !crate::app_data::is_dev()
        );
    }

    #[test]
    fn invalid_queue_does_not_publish_half_recovered_services() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let guard = ServerOwnershipGuard::acquire(root).unwrap();
        let app = crate::host::AppHandle::new(root.to_owned());
        fs::create_dir_all(root.join("orchestration")).unwrap();
        fs::write(root.join("orchestration/orchestration-queue.json"), b"{").unwrap();
        assert!(crate::install_host_work(&app, root, Some(&guard)).is_err());
        assert!(app.try_state::<ScheduledTasks>().is_none());
        assert!(app.try_state::<OrchestrationQueue>().is_none());
    }
}
