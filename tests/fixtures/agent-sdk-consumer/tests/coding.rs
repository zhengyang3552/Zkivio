#[path = "support/coding_replay.rs"]
mod coding_replay;

use kivio_agent_sdk::coding::{
    files::FileWorkspace,
    shell::{format_command_output, run_foreground, NoRedaction, OutputPolicy},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::process::Command;

#[derive(Clone)]
struct ProjectRoot(PathBuf);

impl FileWorkspace for ProjectRoot {
    fn resolve_read(&self, path: &str) -> Result<PathBuf, String> {
        let resolved = self
            .0
            .join(path)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if self.excluded(&resolved) {
            return Err("Outside approved project".into());
        }
        Ok(resolved)
    }

    fn resolve_write(&self, path: &str) -> Result<PathBuf, String> {
        self.resolve_read(path)
    }

    fn display_path(&self, path: &Path) -> String {
        path.strip_prefix(&self.0).unwrap().display().to_string()
    }

    fn excluded(&self, path: &Path) -> bool {
        !path.starts_with(&self.0)
    }
}

const INLINE: OutputPolicy = OutputPolicy::Inline { max_bytes: 1024 };

#[tokio::test]
async fn coding_agent_repairs_cross_file_call() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    coding_replay::repair(
        dir.path(),
        ProjectRoot(root.clone()),
        Arc::new(move || {
            let root = root.clone();
            Box::pin(async move {
                let mut build = Command::new("rustc");
                build.args(["--test", "lib.rs", "-o", "check-task.exe"]);
                let out =
                    run_foreground(build, root.clone(), Some(30_000), INLINE, NoRedaction).await?;
                if out.status_code != Some(0) {
                    return Err(format_command_output(&out));
                }
                let out = run_foreground(
                    Command::new(root.join("check-task.exe")),
                    root,
                    Some(30_000),
                    INLINE,
                    NoRedaction,
                )
                .await?;
                if out.status_code != Some(0) {
                    return Err(format_command_output(&out));
                }
                Ok(out.stdout)
            })
        }),
    )
    .await;
}

#[test]
fn rejected_edit_and_ambiguous_edit_preserve_the_original() {
    use kivio_agent_sdk::coding::files::edit_file;
    use serde_json::json;
    let outer = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir_in(&outer).unwrap();
    let ws = ProjectRoot(dir.path().canonicalize().unwrap());
    for (path, text) in [("../outside.rs", "old"), ("file.rs", "old old")] {
        let file = dir.path().join(path);
        std::fs::write(&file, text).unwrap();
        let mutation = edit_file(
            &ws,
            &json!({"path":path,"edits":[{"old_string":"old","new_string":"new"}]}),
        );
        assert!(mutation.is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), text);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_the_verification_reaps_the_process_group() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 30 & echo $! > child.pid; wait"]);
    let handle = tokio::spawn(run_foreground(
        command,
        dir.path().to_owned(),
        Some(10_000),
        INLINE,
        NoRedaction,
    ));
    let pid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(pid) = std::fs::read_to_string(dir.path().join("child.pid"))
                .ok()
                .and_then(|p| p.trim().parse::<u32>().ok())
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(alive());
    handle.abort();
    assert!(handle.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(4), async {
        while alive() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("child outlived cancelled verification");
}

#[cfg(unix)]
#[tokio::test]
async fn bounded_capture_drains_both_pipes_and_preserves_failed_status() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "printf '%200000s' x; printf '%200000s' y >&2; exit 5"]);
    let out = run_foreground(
        command,
        dir.path().to_owned(),
        Some(10_000),
        INLINE,
        NoRedaction,
    )
    .await
    .unwrap();
    assert_eq!(out.status_code, Some(5));
    for text in [out.stdout, out.stderr] {
        assert!(text.ends_with("[output truncated]"));
        assert!(text.len() < 1100);
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn file_tools_respect_host_exclusions_for_symbolic_links() {
    use kivio_agent_sdk::coding::files::{
        edit_file, glob_files, list_dir, read_file, search_files,
    };
    use serde_json::json;
    let outer = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir_in(&outer).unwrap();
    let ws = ProjectRoot(dir.path().canonicalize().unwrap());
    let other = outer.path().join("outside.rs");
    std::fs::write(&other, "other project").unwrap();
    std::os::unix::fs::symlink(&other, dir.path().join("linked.rs")).unwrap();
    assert!(read_file(&ws, &json!({"path":"linked.rs"})).is_err());
    assert!(edit_file(
        &ws,
        &json!({"path":"linked.rs","edits":[{"old_string":"other", "new_string":"our"}]})
    )
    .is_err());
    assert_eq!(std::fs::read_to_string(other).unwrap(), "other project");
    assert!(!list_dir(&ws, &json!({"path":"."}))
        .unwrap()
        .contains("linked.rs"));
    assert!(!glob_files(&ws, &json!({"pattern":"*.rs"}))
        .unwrap()
        .contains("linked.rs"));
    assert!(!search_files(&ws, &json!({"query":"other"}))
        .unwrap()
        .contains("linked.rs"));
}
