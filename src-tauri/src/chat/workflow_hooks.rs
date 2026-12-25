//! Awaited workflow hooks. Legacy `hooks.rs` remains an observational channel.
//! Input follows Claude/Codex event envelopes; decisions never bypass host approval.
use crate::chat::agent::history::RuntimeMessage;
#[cfg(test)]
use kivio_tools::plugins::workflow_hooks::{compatible_input, native_input};
pub use kivio_tools::plugins::workflow_hooks::{
    expand, parse, parse_output, Handler, Hook, Outcome, Runtime, EVENTS, OUTPUT_LIMIT,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
#[cfg(test)]
use std::time::Duration;

type SessionCell = std::sync::Arc<tokio::sync::Mutex<Option<Vec<String>>>>;
fn session_cell(runtime: &Runtime, session: &str) -> SessionCell {
    use std::hash::{Hash, Hasher};
    static CACHE: std::sync::OnceLock<std::sync::Mutex<BTreeMap<String, SessionCell>>> =
        std::sync::OnceLock::new();
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    format!("{:?}:{:?}", runtime.cwd, runtime.hooks).hash(&mut hash);
    let key = format!("{session}:{}", hash.finish());
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 256 && !cache.contains_key(&key) {
        if let Some(oldest) = cache.keys().next().cloned() {
            cache.remove(&oldest);
        }
    }
    cache.entry(key).or_default().clone()
}

/// Cancellation covers stdin, process output and all handlers, not only tool execution.
pub async fn run_for_host(
    host: &dyn crate::chat::tool_runtime::ApplicationHost,
    control: crate::chat::agent::control::AgentRunHandle,
    event: &str,
    input: Value,
) -> Result<Outcome, String> {
    let Some(runtime) = host.workflow_hooks() else {
        return Ok(Outcome::default());
    };
    if !control.active() {
        return Err("cancelled".into());
    }
    tokio::select! {
        result = runtime.run(event, input) => result,
        _ = control.wait_inactive() => Err("cancelled".into()),
    }
}

pub async fn start_context(
    host: &dyn crate::chat::tool_runtime::ApplicationHost,
    control: crate::chat::agent::control::AgentRunHandle,
    session: &str,
    resumed: bool,
    subagent: bool,
) -> Result<Vec<String>, String> {
    let Some(runtime) = host.workflow_hooks() else {
        return Ok(vec![]);
    };
    if runtime.hooks.is_empty() {
        return Ok(vec![]);
    }
    let cell = session_cell(runtime, session);
    let mut cached = tokio::select! {
        guard = cell.lock() => guard,
        _ = control.wait_inactive() => return Err("cancelled".into()),
    };
    if let Some(context) = &*cached {
        return Ok(context.clone());
    }
    let event = if subagent {
        "SubagentStart"
    } else {
        "SessionStart"
    };
    let mut input = runtime.input(event, session);
    if !subagent {
        input["source"] = json!(if resumed { "resume" } else { "startup" });
    }
    let out = run_for_host(host, control, event, input).await?;
    if let Some(reason) = out.denied {
        return Err(reason);
    }
    *cached = Some(out.context.clone());
    Ok(out.context)
}

pub async fn remember_context(runtime: &Runtime, session: &str, context: &[String]) {
    if context.is_empty() {
        return;
    }
    let cell = session_cell(runtime, session);
    let mut cached = cell.lock().await;
    let values = cached.get_or_insert_with(Vec::new);
    for text in context {
        if values.last() != Some(text) {
            values.push(text.clone());
        }
    }
    while values.iter().map(String::len).sum::<usize>() > OUTPUT_LIMIT {
        values.remove(0);
    }
}

pub async fn compact_context(
    host: &dyn crate::chat::tool_runtime::ApplicationHost,
    control: crate::chat::agent::control::AgentRunHandle,
    session: &str,
) -> Result<Vec<String>, String> {
    let Some(runtime) = host.workflow_hooks().filter(|r| !r.hooks.is_empty()) else {
        return Ok(vec![]);
    };
    let mut input = runtime.input("SessionStart", session);
    input["source"] = json!("compact");
    let outcome = run_for_host(host, control, "SessionStart", input).await?;
    if let Some(reason) = outcome.denied {
        return Err(reason);
    }
    remember_context(runtime, session, &outcome.context).await;
    Ok(outcome.context)
}

pub(crate) fn inject_context(
    messages: &mut Vec<RuntimeMessage>,
    context: &[String],
) -> Option<RuntimeMessage> {
    if context.is_empty() {
        return None;
    }
    let message = crate::chat::agent_preparation::context_message(format!(
        "[Workflow hook context]\n{}",
        context.join("\n\n")
    ));
    messages.push(message.clone());
    Some(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::model::ModelRole;
    #[test]
    fn hook_context_appends_without_changing_cached_prefix() {
        let mut messages = vec![
            RuntimeMessage::system("policy"),
            RuntimeMessage::text(ModelRole::User, "task"),
        ];
        let prefix = messages.clone();
        let recorded = inject_context(&mut messages, &["hook result".into()]).unwrap();
        assert_eq!(&messages[..prefix.len()], prefix.as_slice());
        assert_eq!(recorded.role(), Some(ModelRole::User));
        assert_eq!(messages.last(), Some(&recorded));
        assert!(inject_context(&mut messages, &[]).is_none());
    }

    #[test]
    fn compatibility_translation_preserves_native_schema_and_agent_namespace() {
        let original = json!({"tool_name":"write","tool_input":{"path":"old","content":"x"}});
        let translated = compatible_input(&original);
        assert_eq!(translated["tool_name"], "Write");
        assert_eq!(translated["tool_input"]["file_path"], "old");
        let updated = native_input(&original, json!({"file_path":"new","content":"y"}));
        assert_eq!(updated, json!({"path":"new","content":"y"}));
        let task = json!({"tool_name":"task","tool_input":{"tasks":[{"agent":"review","task":"inspect","solutionSpace":"open"}]}});
        let input = compatible_input(&task);
        assert_eq!(input["tool_name"], "Agent");
        assert_eq!(input["kivio_tool_name"], "task");
        assert_eq!(input["tool_input"], task["tool_input"]);
        assert_eq!(
            native_input(&task, input["tool_input"].clone()),
            task["tool_input"]
        );
        let subagent = compatible_input(&json!({"agent_type":"example:review"}));
        assert_eq!(subagent["agent_type"], "review");
    }

    // Process startup competes with the full suite on Windows CI. These tests
    // assert hook behavior, not a five-second Node startup performance budget.
    const PROCESS_TEST_TIMEOUT: u64 = 30;

    fn node_hook(dir: &std::path::Path, script: &str, timeout: u64) -> Runtime {
        let hooks = parse(&json!({"SessionStart":[{"hooks":[{"type":"command","command":"node","args":["-e",script],"timeout":timeout}]}]}), "fixture", dir, dir).unwrap();
        Runtime {
            hooks,
            cwd: dir.into(),
            ..Default::default()
        }
    }
    #[tokio::test]
    async fn dropping_a_hook_future_terminates_its_process() {
        use crate::proc::NoConsoleWindow;

        let dir = tempfile::tempdir().unwrap();
        let runtime = node_hook(dir.path(), "const fs=require('fs');fs.writeFileSync('started',String(process.pid));setInterval(()=>{},1000);process.stdin.resume()", PROCESS_TEST_TIMEOUT);
        let task = tokio::spawn(async move {
            runtime
                .run("SessionStart", runtime.input("SessionStart", "s"))
                .await
        });
        let started = tokio::time::timeout(Duration::from_secs(PROCESS_TEST_TIMEOUT), async {
            while !dir.path().join("started").exists() {
                assert!(
                    !task.is_finished(),
                    "hook exited before signalling readiness"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        // Always cancel and join, including a readiness timeout, to avoid
        // leaving a child process behind when the test fails.
        task.abort();
        let cancelled = task.await;
        started.expect("hook actually started");
        assert!(
            cancelled
                .expect_err("hook must remain alive until cancellation")
                .is_cancelled(),
            "the test must cancel the hook before its own timeout"
        );
        let pid = std::fs::read_to_string(dir.path().join("started")).unwrap();
        let status = tokio::process::Command::new("node")
            .args([
                "-e",
                "try { process.kill(Number(process.argv[1]),0); process.exit(1) } catch (error) { process.exit(error.code === 'ESRCH' ? 0 : 2) }",
                &pid,
            ])
            .kill_on_drop(true)
            .no_console_window()
            .status()
            .await
            .unwrap();
        assert!(
            status.success(),
            "cancelled hook process must exit: {status}"
        );
    }
    #[tokio::test]
    async fn direct_argv_delivers_utf8_input_and_plugin_environment() {
        let dir = tempfile::Builder::new()
            .prefix("hook 中文 spaces ")
            .tempdir()
            .unwrap();
        let runtime = node_hook(dir.path(), "let s='';process.stdin.setEncoding('utf8');process.stdin.on('data',x=>s+=x);process.stdin.on('end',()=>process.stdout.write(JSON.stringify({hookSpecificOutput:{hookEventName:'SessionStart',additionalContext:JSON.parse(s).session_id+'|'+process.env.PLUGIN_ROOT}})))", PROCESS_TEST_TIMEOUT);
        let output = runtime
            .run(
                "SessionStart",
                runtime.input("SessionStart", "测试-session"),
            )
            .await
            .unwrap();
        assert_eq!(
            output.context,
            [format!("测试-session|{}", dir.path().display())]
        );
    }
    #[tokio::test]
    async fn timeout_covers_a_script_that_never_reads_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = node_hook(dir.path(), "setInterval(()=>{},1000)", 1);
        let mut input = runtime.input("SessionStart", "s");
        input["prompt"] = json!("x".repeat(200_000));
        let started = std::time::Instant::now();
        assert!(runtime
            .run("SessionStart", input)
            .await
            .unwrap_err()
            .contains("timed out"));
        assert!(started.elapsed().as_secs() < 5);
    }
    #[tokio::test]
    async fn oversized_output_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = node_hook(
            dir.path(),
            "process.stdin.resume();process.stdout.write('x'.repeat(70000))",
            PROCESS_TEST_TIMEOUT,
        );
        let error = runtime
            .run("SessionStart", runtime.input("SessionStart", "s"))
            .await
            .unwrap_err();
        assert!(error.contains("64 KiB"), "unexpected hook failure: {error}");
    }
    #[test]
    fn event_output_is_not_interchangeable() {
        assert!(parse_output(
            "PreToolUse",
            r#"{"hookSpecificOutput":{"hookEventName":"SessionStart"}}"#,
            0,
            ""
        )
        .is_err());
        assert!(parse_output("PreToolUse", "diagnostic", 0, "")
            .unwrap()
            .context
            .is_empty());
        assert_eq!(
            parse_output("SessionStart", "rules", 0, "")
                .unwrap()
                .context,
            ["rules"]
        );
    }
    #[test]
    fn decisions_and_updated_input() {
        let out = parse_output("PreToolUse", r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"no","updatedInput":{"path":"safe"}}}"#, 0, "").unwrap();
        assert_eq!(out.denied.as_deref(), Some("no"));
        assert_eq!(out.updated_input.unwrap()["path"], "safe");
        assert!(parse_output("PreToolUse", "", 2, "blocked")
            .unwrap()
            .denied
            .is_some());
        assert!(parse_output("SessionStart", "{broken", 0, "").is_err());
    }
    #[test]
    fn unsupported_config_fails_before_execution() {
        let root = std::path::Path::new(".");
        assert!(parse(&json!({"Stop": []}), "test", root, root).is_err());
        assert!(parse(
            &json!({"PreToolUse": [{"matcher":"[", "hooks":[]}]}),
            "test",
            root,
            root
        )
        .is_err());
        assert!(parse(
            &json!({"SessionStart": [{"hooks":[{"type":"prompt", "command":"hi"}]}]}),
            "test",
            root,
            root
        )
        .is_err());
    }
    #[tokio::test]
    async fn runner_delivers_json_and_consumes_output() {
        let dir = tempfile::tempdir().unwrap();
        let script = if cfg!(windows) {
            "echo hook-context"
        } else {
            "cat >/dev/null; printf hook-context"
        };
        let hooks = parse(
            &json!({"SessionStart":[{"hooks":[{"type":"command","command":script}]}]}),
            "fixture",
            dir.path(),
            dir.path(),
        )
        .unwrap();
        let runtime = Runtime {
            hooks,
            cwd: dir.path().into(),
            ..Default::default()
        };
        assert_eq!(
            runtime
                .run("SessionStart", runtime.input("SessionStart", "s"))
                .await
                .unwrap()
                .context,
            ["hook-context"]
        );
    }
}
