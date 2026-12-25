#[path = "../../../../tests/fixtures/agent-sdk-consumer/tests/support/coding_replay.rs"]
mod coding_replay;

use super::{run_command, NativeToolWorkspace};
use std::sync::Arc;

#[tokio::test]
async fn coding_agent_repairs_cross_file_call() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = NativeToolWorkspace::conversation(dir.path().to_owned());
    coding_replay::repair(
        dir.path(),
        workspace.clone(),
        Arc::new(move || {
            let workspace = workspace.clone();
            Box::pin(async move {
                let check = |command: &str| {
                    serde_json::json!({
                        "command": command,
                        "timeout_ms": 30_000,
                        "background": false
                    })
                };
                run_command(
                    &workspace,
                    &check("rustc --test lib.rs -o check-task.exe"),
                    None,
                    None,
                )
                .await?;
                run_command(&workspace, &check("./check-task.exe"), None, None).await
            })
        }),
    )
    .await;
}
