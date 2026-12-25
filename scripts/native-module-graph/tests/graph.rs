use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use serde::Deserialize;
use serde_json::{json, Value};

fn read_graph(root: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_kivio-native-module-graph"))
        .arg(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn edge_evidence(edge: &Value) -> String {
    format!(
        "{}:{} {} {} {}",
        edge["file"].as_str().unwrap(),
        edge["line"],
        edge["to"].as_str().unwrap(),
        edge["path"].as_str().unwrap(),
        edge["test_only"],
    )
}

// Existing non-test native dependency component (29 modules; `host`, `host_lifecycle`, `host_ipc`,
// `host_wiring`, `host_startup`, `connectors`, `native_tools`, `notes`, `offline_models`,
// `rapidocr`, `replace_translation`, `screenshot`, `windows`, `settings`, `computer_control`,
// `network_proxy`, `opencode_free`, and `provider_request` are outside the cycle).
// Shrink or split this baseline in the same commit whenever modules leave the cycle.
const HISTORICAL_COMPONENTS: &[&[&str]] = &[&[
    "agents",
    "api",
    "app_mcp",
    "automation",
    "backup",
    "bots",
    "chat",
    "commands",
    "dock",
    "external_agents",
    "html_preview",
    "html_render",
    "im",
    "kivio_link",
    "lens_commands",
    "market",
    "mcp",
    "peer_handoff",
    "plugins",
    "provider_oauth",
    "remote_web",
    "scheduled_tasks",
    "self_config",
    "shortcuts",
    "skills",
    "state",
    "updates",
    "usage",
    "web_search",
]];

fn check_cycle_baseline(graph: &Value, baseline: &[&[&str]]) -> Result<(), String> {
    let actual =
        Vec::<Vec<&str>>::deserialize(&graph["strongly_connected_without_test_only_references"])
            .unwrap();
    if actual
        .iter()
        .map(Vec::as_slice)
        .eq(baseline.iter().copied())
    {
        return Ok(());
    }

    let mut unexpected = Vec::new();
    for component in &actual {
        if baseline
            .iter()
            .any(|historical| component.iter().all(|member| historical.contains(member)))
        {
            continue;
        }
        unexpected.push(format!(
            "New or expanded non-test native dependency component: {}",
            component.join(", ")
        ));
        let mut directions = BTreeSet::new();
        let witnesses = graph["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|edge| {
                let from = edge["from"].as_str().unwrap();
                let to = edge["to"].as_str().unwrap();
                (!edge["test_only"].as_bool().unwrap()
                    && component.contains(&from)
                    && component.contains(&to)
                    && !baseline
                        .iter()
                        .any(|historical| historical.contains(&from) && historical.contains(&to))
                    && directions.insert((from, to)))
                .then(|| {
                    format!(
                        "  {from} -> {to} at {}:{}",
                        edge["file"].as_str().unwrap(),
                        edge["line"]
                    )
                })
            });
        unexpected.extend(witnesses.take(8));
    }

    if unexpected.is_empty() {
        Err(format!(
            "Historical native dependency components have changed. Shrink HISTORICAL_COMPONENTS in graph.rs to match the current non-test components:\n{actual:#?}"
        ))
    } else {
        Err(unexpected.join("\n"))
    }
}

#[test]
fn reports_test_only_edges_and_paths_with_source_lines() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/attribute-scope");
    let graph = read_graph(&fixture);
    assert_eq!(
        graph["modules"],
        json!(["owner", "production", "test_support"])
    );
    let edges = graph["edges"].as_array().unwrap();
    let outgoing: Vec<_> = edges
        .iter()
        .filter(|edge| edge["from"] == "owner")
        .map(edge_evidence)
        .collect();
    assert_eq!(
        outgoing,
        [
            "src-tauri/src/owner/inline/attached.rs:1 production super::super::super::production false",
            "src-tauri/src/relocated/attached.rs:1 production crate::production false",
            "src-tauri/src/owner.rs:5 test_support crate::test_support::read true",
            "src-tauri/src/owner.rs:9 test_support crate::test_support::Fixture true",
            "src-tauri/src/owner.rs:11 test_support super::test_support::read true",
        ]
    );
    assert_eq!(
        graph["strongly_connected"],
        json!([["owner", "test_support"]])
    );
    assert_eq!(
        graph["strongly_connected_without_test_only_references"],
        json!([])
    );
}

#[test]
fn application_utilities_do_not_reintroduce_feature_cycles() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let graph = read_graph(&root);
    let violations: Vec<_> = graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| {
            !edge["test_only"].as_bool().unwrap()
                && matches!(
                    (edge["from"].as_str().unwrap(), edge["to"].as_str().unwrap()),
                    ("app_data" | "proc" | "utils" | "path_env", "chat" | "dock")
                )
        })
        .map(edge_evidence)
        .collect();
    assert!(
        violations.is_empty(),
        "Shared native modules must not depend on Chat or Dock:\n{}",
        violations.join("\n")
    );
    if let Err(error) = check_cycle_baseline(&graph, HISTORICAL_COMPONENTS) {
        panic!("{error}");
    }
}

#[test]
fn rejects_new_cycles_and_independent_modules_joining_historical_cycles() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/production-cycles");
    let graph = read_graph(&fixture);
    let current: &[&[&str]] = &[
        &["historical_left", "historical_right", "rejoined"],
        &["independent_left", "independent_right"],
    ];
    let baseline: &[&[&str]] = &[&["historical_left", "historical_right"]];
    let error = check_cycle_baseline(&graph, baseline).unwrap_err();
    assert_eq!(
        error,
        concat!(
            "New or expanded non-test native dependency component: historical_left, historical_right, rejoined\n",
            "  historical_right -> rejoined at src-tauri/src/lib.rs:7\n",
            "  rejoined -> historical_right at src-tauri/src/lib.rs:11\n",
            "New or expanded non-test native dependency component: independent_left, independent_right\n",
            "  independent_left -> independent_right at src-tauri/src/lib.rs:15\n",
            "  independent_right -> independent_left at src-tauri/src/lib.rs:19",
        )
    );

    let previous: &[&[&str]] = &[&[
        "historical_left",
        "historical_right",
        "independent_left",
        "independent_right",
        "rejoined",
        "retired",
    ]];
    let error = check_cycle_baseline(&graph, previous).unwrap_err();
    assert!(error.starts_with("Historical native dependency components have changed."));
    assert!(!error.contains("retired"));
    assert_eq!(check_cycle_baseline(&graph, current), Ok(()));
}

#[test]
fn settings_has_zero_upward_business_dependencies() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let graph = read_graph(&root);
    let violations: Vec<_> = graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| {
            !edge["test_only"].as_bool().unwrap() && edge["from"].as_str().unwrap() == "settings"
        })
        .map(edge_evidence)
        .collect();
    assert!(
        violations.is_empty(),
        "`settings` must have zero upward business reverse dependencies:\n{}",
        violations.join("\n")
    );
}

#[test]
fn outer_domains_do_not_reference_tauri_directly() {
    fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut violations = Vec::new();
    let mut scan_roots = vec![
        root.join("src-tauri/src/im"),
        root.join("src-tauri/src/kivio_link"),
        root.join("src-tauri/src/remote_web"),
        root.join("src-tauri/src/external_agents"),
        root.join("crates/kivio-providers/src"),
        root.join("crates/kivio-chat-core/src"),
        root.join("crates/kivio-tools/src"),
        root.join("crates/kivio-work/src"),
        root.join("crates/kivio-im/src"),
        root.join("crates/kivio-remote/src"),
        root.join("crates/kivio-external-agents/src"),
    ];
    for scan_root in scan_roots.drain(..) {
        let mut files = Vec::new();
        collect_rs_files(&scan_root, &mut files);
        for file in files {
            let content = std::fs::read_to_string(&file).unwrap();
            let rel = file.strip_prefix(&root).unwrap().display().to_string();
            for (idx, line) in content.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.starts_with("//") {
                    continue;
                }
                if trimmed.contains("tauri::")
                    || trimmed.contains("tauri_plugin_")
                    || trimmed.contains(".desktop(")
                {
                    violations.push(format!("{rel}:{}: {trimmed}", idx + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "Outer domains (im, kivio_link, remote_web, external_agents) must route Tauri capabilities through `crate::host`:\n{}",
        violations.join("\n")
    );
}
