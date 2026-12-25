use super::types::AutomationRunEvent;
use super::AutomationHost;

pub const EVENT: &str = "automation-run";
pub const CHANGED: &str = "automation-changed";

pub fn run_started(host: &dyn AutomationHost, automation_id: &str, run_id: &str) {
    host.emit_run_event(AutomationRunEvent {
        kind: "run_started".into(),
        automation_id: automation_id.into(),
        run_id: run_id.into(),
        node_id: None,
        status: Some("running".into()),
        output: None,
        error: None,
    });
}

pub fn node_started(host: &dyn AutomationHost, automation_id: &str, run_id: &str, node_id: &str) {
    host.emit_run_event(AutomationRunEvent {
        kind: "node_started".into(),
        automation_id: automation_id.into(),
        run_id: run_id.into(),
        node_id: Some(node_id.into()),
        status: Some("running".into()),
        output: None,
        error: None,
    });
}

pub fn node_finished(
    host: &dyn AutomationHost,
    automation_id: &str,
    run_id: &str,
    node_id: &str,
    status: &str,
    output: Option<String>,
    error: Option<String>,
) {
    host.emit_run_event(AutomationRunEvent {
        kind: "node_finished".into(),
        automation_id: automation_id.into(),
        run_id: run_id.into(),
        node_id: Some(node_id.into()),
        status: Some(status.into()),
        output,
        error,
    });
}

pub fn run_finished(
    host: &dyn AutomationHost,
    automation_id: &str,
    run_id: &str,
    status: &str,
    error: Option<String>,
) {
    host.emit_run_event(AutomationRunEvent {
        kind: "run_finished".into(),
        automation_id: automation_id.into(),
        run_id: run_id.into(),
        node_id: None,
        status: Some(status.into()),
        output: None,
        error,
    });
}
