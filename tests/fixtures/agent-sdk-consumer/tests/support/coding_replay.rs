// Shared by the desktop native tool tests and the independently packaged SDK consumer.
// The model is scripted. The source files, mutation, subprocesses and snapshot are real.
use std::{
    collections::VecDeque,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use kivio_agent_sdk::{
    agent::{
        content::AgentToolStatus,
        execute::ToolProgress,
        provider_runtime::{ModelCall, ModelOutputSink, ModelRuntime, ProviderFuture},
        AgentSession, AgentSessionConfig, SessionSnapshot, ToolExecutionContext,
    },
    coding::files::{edit_file, read_file, search_files, FileWorkspace},
    model::{GenerateOutput, ModelArtifact, ModelError, ModelTool, PendingToolCall},
    tools::{StaticTool, ToolAuthorization, ToolDefinition, ToolError, ToolFuture, ToolOutput},
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

struct Replay(Mutex<VecDeque<GenerateOutput>>);

impl ModelRuntime for Replay {
    fn generate<'a>(
        &'a self,
        call: ModelCall,
        sink: &'a mut dyn ModelOutputSink,
    ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
        Box::pin(async move {
            sink.request_started(&call);
            Ok(self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected model call"))
        })
    }
}

fn task(id: &str, arguments: Value) -> GenerateOutput {
    let mut step = GenerateOutput::text(String::new(), None);
    step.tool_calls.push(PendingToolCall {
        id: id.into(),
        function_name: "project".into(),
        arguments_raw: arguments.to_string(),
        arguments,
        arguments_parse_error: None,
        signature: None,
    });
    step
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Search {
        query: String,
    },
    Read {
        path: String,
    },
    Edit {
        path: String,
        old_string: String,
        new_string: String,
    },
    Verify,
}

struct Authority {
    edit: bool,
    attempts: Arc<Mutex<Vec<String>>>,
}

impl ToolAuthorization for Authority {
    fn authorize<'a>(
        &'a self,
        _: &'a ToolProgress,
        _: &'a ToolExecutionContext,
        _: &'a ToolDefinition,
        args: &'a Value,
    ) -> ToolFuture<'a, Result<(), ToolError>> {
        Box::pin(async move {
            let action = args["action"].as_str().unwrap();
            self.attempts.lock().unwrap().push(action.into());
            if action == "edit" && !self.edit {
                return Err(ToolError::Execution("read-only project".into()));
            }
            Ok(())
        })
    }
}

type Verify = Arc<dyn Fn() -> ToolFuture<'static, Result<String, String>> + Send + Sync>;

struct Project<W> {
    workspace: W,
    verify: Verify,
}

impl<W: FileWorkspace> StaticTool for Project<W> {
    type Args = Action;
    type Output = Value;
    type HostData = Vec<ModelArtifact>;
    type Error = String;

    fn execute<'a>(
        &'a self,
        action: Action,
    ) -> ToolFuture<'a, Result<ToolOutput<Self::HostData, Self::Output>, Self::Error>> {
        Box::pin(async move {
            let output = match action {
                Action::Search { query } => {
                    search_files(&self.workspace, &json!({"query":query, "glob":"*.rs"}))?
                }
                Action::Read { path } => read_file(&self.workspace, &json!({"path":path}))?.content,
                Action::Edit {
                    path,
                    old_string,
                    new_string,
                } => edit_file(
                    &self.workspace,
                    &json!({
                        "path":path,"edits":[{"old_string":old_string,"new_string":new_string}]
                    }),
                )?
                .model_content(),
                Action::Verify => (self.verify)().await?,
            };
            Ok(ToolOutput::text(output))
        })
    }
}

pub async fn repair(root: &Path, workspace: impl FileWorkspace, verify: Verify) {
    let original = "mod calc;\n#[test] fn check() { assert_eq!(calc::minus(5, 2), 7); }\n";
    fs::write(root.join("lib.rs"), original).unwrap();
    fs::write(
        root.join("calc.rs"),
        "pub fn minus(a:i32,b:i32)->i32{a-b}\npub fn plus(a:i32,b:i32)->i32{a+b}\n",
    )
    .unwrap();
    fs::write(root.join("notes.txt"), "user's unsaved notes").unwrap();
    let edit = json!({"action":"edit", "path":"lib.rs", "old_string":"calc::minus", "new_string":"calc::plus"});
    let replay = |steps| Arc::new(Replay(Mutex::new(steps)));
    let attempts = Arc::new(Mutex::new(vec![]));
    let session = |mut config: AgentSessionConfig, edit| {
        config
            .tools
            .register_static(
                ToolDefinition::new(ModelTool {
                    name: "project".into(),
                    description: "Inspect, edit and verify the fixture project".into(),
                    input_schema: Value::Null,
                }),
                Project {
                    workspace: workspace.clone(),
                    verify: verify.clone(),
                },
                Arc::new(Authority {
                    edit,
                    attempts: attempts.clone(),
                }),
            )
            .unwrap();
        AgentSession::new(config)
    };
    let first = replay(VecDeque::from([
        task("reproduce", json!({"action":"verify"})),
        task("locate", json!({"action":"search","query":"fn plus"})),
        task("inspect", json!({"action":"read","path":"lib.rs"})),
        task("fix", edit),
        task("validate", json!({"action":"verify"})),
        GenerateOutput::text("repaired".into(), None),
    ]));
    let agent = session(AgentSessionConfig::new(first, "offline"), true);
    let result = agent
        .prompt("Fix the incorrect operation and run the tests")
        .await
        .unwrap();
    assert_eq!(result.content, "repaired");
    assert_eq!(
        *attempts.lock().unwrap(),
        ["verify", "search", "read", "edit", "verify"]
    );
    let tools = &result.tool_records;
    assert_eq!(tools.len(), 5, "{tools:?}");
    assert_eq!(tools[0].status, AgentToolStatus::Error);
    assert!(
        tools[0].error.as_deref().unwrap().contains("1 failed"),
        "{:?}",
        tools[0]
    );
    assert!(
        tools[1..]
            .iter()
            .all(|t| t.status == AgentToolStatus::Success),
        "{tools:?}"
    );
    assert!(tools[1].output.as_deref().unwrap().contains("calc.rs"));
    assert_eq!(
        tools[2].output.as_deref().unwrap().trim_end(),
        original.trim_end()
    );
    assert!(tools[4].output.as_deref().unwrap().contains("1 passed"));
    let original_entries = agent.entries();

    let repaired = original.replace("calc::minus", "calc::plus");
    assert_eq!(fs::read_to_string(root.join("lib.rs")).unwrap(), repaired);
    let snapshot = root.join("session.json");
    fs::write(
        &snapshot,
        serde_json::to_vec(&agent.snapshot().unwrap()).unwrap(),
    )
    .unwrap();
    drop(agent);
    let saved: SessionSnapshot = serde_json::from_slice(&fs::read(&snapshot).unwrap()).unwrap();
    let second = replay(VecDeque::from([
        task(
            "denied",
            json!({"action":"edit","path":"lib.rs","old_string":"calc::plus","new_string":"calc::minus"}),
        ),
        GenerateOutput::text("read-only".into(), None),
    ]));
    let restored = session(
        AgentSessionConfig::from_snapshot(second, saved).unwrap(),
        false,
    );
    assert_eq!(restored.entries(), original_entries);
    let result = restored.prompt("Try to revert the edit").await.unwrap();
    assert_eq!(result.tool_records.len(), 1);
    assert_eq!(result.tool_records[0].status, AgentToolStatus::Skipped);
    assert_eq!(
        *attempts.lock().unwrap(),
        ["verify", "search", "read", "edit", "verify", "edit"]
    );
    assert_eq!(fs::read_to_string(root.join("lib.rs")).unwrap(), repaired);
    assert_eq!(
        fs::read_to_string(root.join("notes.txt")).unwrap(),
        "user's unsaved notes"
    );
}
