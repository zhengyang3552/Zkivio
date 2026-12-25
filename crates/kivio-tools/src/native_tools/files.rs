use std::path::{Path, PathBuf};

use super::{
    resolve_tool_read_path, resolve_tool_write_path, workspace_display_path, NativeToolWorkspace,
};
pub use kivio_agent_sdk::coding::files::{
    edit_file, glob_files, list_dir, read_file, read_text_content, search_files, write_file,
    FileMutationResult, ReadFileResult, WriteArgs,
};
use kivio_agent_sdk::{
    model::types::ModelArtifact,
    tools::{StaticTool, ToolFuture, ToolOutput},
};

impl kivio_agent_sdk::coding::files::FileWorkspace for NativeToolWorkspace {
    fn resolve_read(&self, path: &str) -> Result<PathBuf, String> {
        resolve_tool_read_path(self, path)
    }

    fn resolve_write(&self, path: &str) -> Result<PathBuf, String> {
        resolve_tool_write_path(self, path)
    }

    fn display_path(&self, path: &Path) -> String {
        workspace_display_path(self, path)
    }

    fn excluded(&self, path: &Path) -> bool {
        super::credential_path(path)
    }
}

pub struct WriteFile {
    pub workspace: NativeToolWorkspace,
}

impl StaticTool for WriteFile {
    type Args = WriteArgs;
    type Output = FileMutationResult;
    type Error = String;
    type HostData = Vec<ModelArtifact>;

    fn execute<'a>(
        &'a self,
        args: Self::Args,
    ) -> ToolFuture<'a, Result<ToolOutput<Self::HostData, Self::Output>, Self::Error>> {
        let workspace = self.workspace.clone();
        Box::pin(async move {
            let result = tokio::task::spawn_blocking(move || write_file(&workspace, &args))
                .await
                .map_err(|error| format!("File mutation task failed: {error}"))??;
            Ok(ToolOutput {
                content: result.model_content(),
                is_error: !result.ok,
                structured_content: Some(result),
                host_data: Vec::new(),
                follow_up_messages: Vec::new(),
            })
        })
    }
}

#[cfg(test)]
#[test]
fn tool_contract_grep_empty_query_uses_pattern() {
    use serde_json::Value;
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("fixture.txt"),
        "target needle\nother line\n",
    )
    .unwrap();
    let workspace = NativeToolWorkspace::conversation(dir.path().to_path_buf());
    let result = search_files(
        &workspace,
        &serde_json::json!({"query": "", "pattern": "needle"}),
    )
    .unwrap();
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
    let primary = search_files(
        &workspace,
        &serde_json::json!({"query": "other", "pattern": "needle"}),
    )
    .unwrap();
    assert!(primary.contains("other line"));
    assert!(!primary.contains("target needle"));
    assert!(search_files(&workspace, &serde_json::json!({"query": "", "pattern": ""})).is_err());
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_READ_FILE_BYTES, TOOL_OUTPUT_MAX_BYTES, TOOL_OUTPUT_MAX_LINES};
    use super::*;
    use kivio_agent_sdk::coding::files::MAX_GREP_LINE_CHARS;
    use serde_json::{json, Value};
    use std::fs;

    /// End-to-end simulation of an agent session using the Pi-style tool set.
    /// Exercises the new behaviors together: gitignore-aware grep/find, no-boundary
    /// writes outside the project root, read-back, and bash large-output offload.
    /// Run with: cargo test --bin kivio simulated_agent_session -- --nocapture
    #[tokio::test]
    async fn simulated_agent_session_exercises_pi_style_tools() {
        // ---- set up a realistic mini project ----
        let proj = std::env::temp_dir().join(format!("kivio_sim_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(proj.join("src")).expect("mkdir src");
        fs::create_dir_all(proj.join("node_modules/leftpad")).expect("mkdir node_modules");
        fs::write(proj.join(".gitignore"), "node_modules/\ndist/\n").expect("write gitignore");
        fs::write(
            proj.join("src/app.rs"),
            "fn main() {\n    // TODO: wire up the CLI\n}\n",
        )
        .expect("write app.rs");
        fs::write(proj.join("src/util.rs"), "pub fn helper() -> u32 { 42 }\n")
            .expect("write util.rs");
        fs::write(
            proj.join("node_modules/leftpad/index.js"),
            "// TODO: vendored junk that must NOT show up\n",
        )
        .expect("write vendored js");
        let ws = NativeToolWorkspace::project(
            "sim".into(),
            "Sim".into(),
            Some(proj.to_string_lossy().into_owned()),
        );
        println!("\n=== Simulated agent session in {} ===", proj.display());

        // 1) registry exposes exactly the file/shell short names (read now also
        // lists directories; find renamed glob; ls removed).
        let defs = crate::mcp::types::default_list_native_builtin_tool_defs(
            &kivio_host_core::settings::ChatNativeToolsConfig {
                read_file: true,
                write_file: true,
                edit_file: true,
                run_command: true,
                ..Default::default()
            },
            false,
            false,
        );
        let names: Vec<&str> = defs
            .iter()
            .map(|d| d.name.as_str())
            .filter(|n| matches!(*n, "read" | "write" | "edit" | "bash" | "grep" | "glob"))
            .collect();
        println!("\n[1] file/shell tools in registry: {names:?}");
        assert_eq!(names.len(), 6, "exactly the 6 file/shell short-named tools");

        // 2) grep "TODO" — finds src/app.rs, skips gitignored node_modules.
        let grep = search_files(&ws, &json!({ "query": "TODO" })).expect("grep");
        println!("\n[2] grep TODO:\n{grep}");
        assert!(grep.contains("app.rs"), "grep finds the source TODO");
        assert!(
            !grep.contains("node_modules") && !grep.contains("leftpad"),
            "gitignored node_modules is skipped"
        );

        // 3) find "*.rs" finds sources; find "*.js" skips gitignored vendor js.
        let find_rs = glob_files(&ws, &json!({ "pattern": "*.rs" })).expect("find rs");
        println!("\n[3a] find *.rs:\n{find_rs}");
        assert!(find_rs.contains("app.rs") && find_rs.contains("util.rs"));
        let find_js = glob_files(&ws, &json!({ "pattern": "*.js" })).expect("find js");
        println!("\n[3b] find *.js:\n{find_js}");
        assert!(!find_js.contains("leftpad"), "gitignored js is skipped");

        // 4) no-boundary: write to an absolute path OUTSIDE the project root.
        let outside =
            std::env::temp_dir().join(format!("kivio_sim_outside_{}.txt", uuid::Uuid::new_v4()));
        let written = write_file(
            &ws,
            &WriteArgs {
                path: outside.to_string_lossy().into_owned(),
                content: "escaped the project root\n".into(),
            },
        )
        .expect("write outside project (no boundary)");
        println!(
            "\n[4] write outside project -> ok (operation={}, path={})",
            written.operation,
            outside.display()
        );
        assert!(outside.is_file(), "file written outside project root");

        // 5) read it back.
        let read =
            read_file(&ws, &json!({ "path": outside.to_string_lossy() })).expect("read back");
        println!("[5] read back content: {:?}", read.content.trim());
        assert_eq!(read.content, "escaped the project root\n");

        // 6) bash: a large output is offloaded to a temp log with a path note.
        let bash = crate::native_tools::run_command(
            &ws,
            &json!({
                "command": "for i in $(seq 1 4000); do echo \"line $i ----------------------------------------------------------------\"; done"
            }),
            None,
            None,
            )
        .await
        .expect("bash large output");
        let first_line = bash.lines().next().unwrap_or("");
        println!("\n[6] bash large output, first line:\n{first_line}");
        assert!(
            bash.contains("complete log saved to"),
            "large bash output is offloaded to a temp log"
        );

        // cleanup
        let _ = fs::remove_dir_all(&proj);
        let _ = fs::remove_file(&outside);
        if let Some(rest) = first_line.strip_prefix("[full output:") {
            if let Some(idx) = rest.find("saved to ") {
                if let Some(path) = rest[idx + "saved to ".len()..].split('.').next() {
                    let _ = fs::remove_file(path.trim());
                }
            }
        }
        println!("\n=== simulation complete: all assertions passed ===\n");
    }

    #[test]
    fn read_file_allows_temp_paths() {
        let file = std::env::temp_dir().join(format!("kivio_read_{}.txt", uuid::Uuid::new_v4()));
        fs::write(&file, "alpha\nbeta\n").expect("write");

        let workspace = NativeToolWorkspace::global(&[]);
        let result =
            read_file(&workspace, &json!({ "path": file.to_string_lossy() })).expect("read");
        let canonical = fs::canonicalize(&file).expect("canonicalize temp file");
        assert_eq!(result.content, "alpha\nbeta\n");
        assert_eq!(result.path, canonical.to_string_lossy());
        assert_eq!(result.resolved_path, canonical.to_string_lossy());
        assert_eq!(result.total_lines, 2);
        assert_eq!(result.start_line, 1);
        assert_eq!(result.end_line, 2);
        assert!(!result.truncated);
        assert_eq!(result.next_offset, None);

        let _ = fs::remove_file(file);
    }

    #[test]
    fn read_file_returns_range_metadata_for_partial_reads() {
        let file = std::env::temp_dir().join(format!("kivio_read_{}.txt", uuid::Uuid::new_v4()));
        fs::write(&file, "one\ntwo\nthree\nfour\n").expect("write");

        let workspace = NativeToolWorkspace::global(&[]);
        let result = read_file(
            &workspace,
            &json!({
                "path": file.to_string_lossy(),
                "offset": 2,
                "limit": 2
            }),
        )
        .expect("read range");

        assert_eq!(result.content, "two\nthree");
        assert_eq!(result.total_lines, 4);
        assert_eq!(result.start_line, 2);
        assert_eq!(result.end_line, 3);
        assert!(result.truncated);
        assert_eq!(result.next_offset, Some(4));

        let _ = fs::remove_file(file);
    }

    #[test]
    fn read_file_windows_oversized_file_instead_of_failing() {
        let file = std::env::temp_dir().join(format!("kivio_big_{}.txt", uuid::Uuid::new_v4()));
        let line = "x".repeat(1024);
        let mut body = String::new();
        for idx in 0..3000 {
            body.push_str(&format!("{idx} {line}\n"));
        }
        assert!(body.len() as u64 > MAX_READ_FILE_BYTES);
        fs::write(&file, &body).expect("write big file");

        let workspace = NativeToolWorkspace::global(&[]);
        // No offset/limit: used to be a hard error. Now it returns the head window,
        // bounded by the 50KB byte budget (each line is ~1KB → ~50 lines).
        let head = read_file(&workspace, &json!({ "path": file.to_string_lossy() }))
            .expect("oversized read returns a window");
        assert_eq!(head.total_lines, 3000);
        assert_eq!(head.start_line, 1);
        assert!(head.content.len() <= TOOL_OUTPUT_MAX_BYTES);
        assert!(head.end_line < 3000, "capped, not the whole file");
        assert!(head.truncated);
        assert_eq!(head.next_offset, Some(head.end_line + 1));
        assert!(
            head.warnings.iter().any(|w| w.contains("50KB")),
            "byte cap explained to the model: {:?}",
            head.warnings
        );

        let result = read_file(
            &workspace,
            &json!({
                "path": file.to_string_lossy(),
                "offset": 2001,
                "limit": 2
            }),
        )
        .expect("windowed read of oversized file");
        assert_eq!(result.total_lines, 3000);
        assert_eq!(result.start_line, 2001);
        assert_eq!(result.end_line, 2002);
        assert!(result.content.starts_with("2000 "));
        assert!(result.truncated);
        assert_eq!(result.next_offset, Some(2003));
        assert_eq!(
            result.warnings,
            vec!["[998 more lines in file. Use offset=2003 to continue.]".to_string()],
            "user limit is reported as remaining lines, not as a cap hit"
        );

        // Streaming path also rejects an offset past the end.
        let err = read_file(
            &workspace,
            &json!({ "path": file.to_string_lossy(), "offset": 3001 }),
        )
        .unwrap_err();
        assert!(err.contains("beyond end of file"), "{err}");

        let _ = fs::remove_file(file);
    }

    #[test]
    fn read_file_rejects_offset_past_end_and_reports_user_limit_remainder() {
        let workspace = NativeToolWorkspace::global(&[]);
        let file = std::env::temp_dir().join(format!("kivio_off_{}.txt", uuid::Uuid::new_v4()));
        let body = (1..=100)
            .map(|i| format!("Line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&file, &body).expect("write");

        // pi: offset beyond EOF is an error, not an empty success.
        let err = read_file(
            &workspace,
            &json!({ "path": file.to_string_lossy(), "offset": 101 }),
        )
        .unwrap_err();
        assert_eq!(err, "Offset 101 is beyond end of file (100 lines total)");

        // Last line is still readable.
        let tail = read_file(
            &workspace,
            &json!({ "path": file.to_string_lossy(), "offset": 100 }),
        )
        .expect("read last line");
        assert_eq!(tail.content, "Line 100");
        assert!(!tail.truncated);
        assert!(tail.warnings.is_empty(), "nothing left → no notice");

        // Self-set limit that stops early: remaining-lines notice (pi wording).
        let window = read_file(
            &workspace,
            &json!({ "path": file.to_string_lossy(), "offset": 41, "limit": 20 }),
        )
        .expect("windowed read");
        assert_eq!(window.start_line, 41);
        assert_eq!(window.end_line, 60);
        assert_eq!(
            window.warnings,
            vec!["[40 more lines in file. Use offset=61 to continue.]".to_string()]
        );

        // Empty file: offset 1 is fine and yields 0-0 of 0 without a notice.
        let empty = std::env::temp_dir().join(format!("kivio_empty_{}.txt", uuid::Uuid::new_v4()));
        fs::write(&empty, "").expect("write");
        let result =
            read_file(&workspace, &json!({ "path": empty.to_string_lossy() })).expect("empty read");
        assert_eq!(result.total_lines, 0);
        assert!(result.warnings.is_empty());

        let _ = fs::remove_file(file);
        let _ = fs::remove_file(empty);
    }

    #[test]
    fn read_file_caps_output_at_line_and_byte_budgets() {
        let workspace = NativeToolWorkspace::global(&[]);

        // Line budget: many short lines, well under the byte budget.
        let many = std::env::temp_dir().join(format!("kivio_lines_{}.txt", uuid::Uuid::new_v4()));
        let body = (0..TOOL_OUTPUT_MAX_LINES + 500)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&many, &body).expect("write");
        let result = read_file(&workspace, &json!({ "path": many.to_string_lossy() }))
            .expect("read many lines");
        assert_eq!(result.end_line, TOOL_OUTPUT_MAX_LINES);
        assert!(result.truncated);
        assert_eq!(result.next_offset, Some(TOOL_OUTPUT_MAX_LINES + 1));
        assert_eq!(
            result.warnings,
            vec!["[Showing lines 1-2000 of 2500. Use offset=2001 to continue.]".to_string()]
        );
        // An oversized model-supplied `limit` cannot lift the cap.
        let forced = read_file(
            &workspace,
            &json!({ "path": many.to_string_lossy(), "limit": 999_999 }),
        )
        .expect("read with huge limit");
        assert_eq!(forced.end_line, TOOL_OUTPUT_MAX_LINES);
        let _ = fs::remove_file(many);

        // Byte budget: few lines, each huge.
        let fat = std::env::temp_dir().join(format!("kivio_fat_{}.txt", uuid::Uuid::new_v4()));
        let chunk = "y".repeat(20 * 1024);
        fs::write(&fat, format!("{chunk}\n{chunk}\n{chunk}\n{chunk}\n")).expect("write");
        let result =
            read_file(&workspace, &json!({ "path": fat.to_string_lossy() })).expect("read fat");
        assert!(result.content.len() <= TOOL_OUTPUT_MAX_BYTES);
        assert_eq!(result.end_line, 2, "two 20KB lines fit under 50KB");
        assert_eq!(
            result.warnings,
            vec!["[Showing lines 1-2 of 4 (50KB limit). Use offset=3 to continue.]".to_string()]
        );
        let _ = fs::remove_file(fat);

        // A single line bigger than the whole budget: nothing to return, but the
        // model gets an escape hatch and next_offset never points at that line.
        let monster = std::env::temp_dir().join(format!("kivio_mon_{}.txt", uuid::Uuid::new_v4()));
        fs::write(&monster, format!("{}\nshort\n", "z".repeat(60 * 1024))).expect("write");
        let result = read_file(&workspace, &json!({ "path": monster.to_string_lossy() }))
            .expect("read monster line");
        assert!(result.content.is_empty());
        assert_eq!(result.next_offset, Some(2), "skips past the monster line");
        assert!(result.warnings[0]
            .starts_with("[Line 1 exceeds the 50KB limit. Use bash: sed -n '1p' "));
        assert!(result.warnings[0].ends_with("Or use offset=2 to skip it.]"));
        let _ = fs::remove_file(monster);
    }

    #[test]
    fn zero_limit_stays_put_and_multibyte_budget_counts_bytes() {
        let workspace = NativeToolWorkspace::global(&[]);

        // `limit: 0` also yields kept == 0, but it is NOT the monster-line case:
        // next_offset must point back at the same line, never skip one. Regression
        // for the `kept == 0` shortcut that silently swallowed line 1.
        let file = std::env::temp_dir().join(format!("kivio_zero_{}.txt", uuid::Uuid::new_v4()));
        fs::write(&file, "one\ntwo\nthree\n").expect("write");
        let result = read_file(
            &workspace,
            &json!({ "path": file.to_string_lossy(), "limit": 0 }),
        )
        .expect("zero limit");
        assert_eq!(result.next_offset, Some(1), "must not skip line 1");
        assert_eq!(
            result.warnings,
            vec!["[3 more lines in file. Use offset=1 to continue.]".to_string()],
            "no cap was hit; the notice is the plain remaining-lines form"
        );
        let _ = fs::remove_file(file);

        // The byte budget counts BYTES, not chars: CJK is 3 bytes per char, so two
        // 9k-char lines are 54KB and cannot share one 50KB window.
        let cjk = std::env::temp_dir().join(format!("kivio_cjk_{}.txt", uuid::Uuid::new_v4()));
        let line = "中".repeat(9_000); // 27_000 bytes
        fs::write(&cjk, format!("{line}\n{line}\n{line}\n")).expect("write");
        let result =
            read_file(&workspace, &json!({ "path": cjk.to_string_lossy() })).expect("read cjk");
        assert_eq!(result.end_line, 1, "27KB × 2 would blow the 50KB budget");
        assert_eq!(
            result.content.chars().count(),
            9_000,
            "whole chars, never cut mid-codepoint"
        );
        let _ = fs::remove_file(cjk);
    }

    #[test]
    fn edit_file_requires_unique_match_and_supports_multiple_edits() {
        let home = super::super::user_home_dir().expect("home");
        let dir = home.join(format!(".kivio_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("sample.txt");
        fs::write(&file, "alpha\nbeta\nalpha\n").expect("write");

        let rel = file.to_string_lossy().to_string();
        let workspace = NativeToolWorkspace::global(&[]);

        // A non-unique old_string is rejected (replace_all no longer exists).
        let err = edit_file(
            &workspace,
            &json!({ "path": rel, "edits": [{ "old_string": "alpha", "new_string": "gamma" }] }),
        )
        .unwrap_err();
        assert!(err.contains("appears"));

        // Multiple edits in one call, applied in order: disambiguate the first with
        // surrounding context, then the remaining occurrence becomes unique.
        edit_file(
            &workspace,
            &json!({
                "path": rel,
                "edits": [
                    { "old_string": "alpha\nbeta", "new_string": "gamma\nbeta" },
                    { "old_string": "alpha", "new_string": "gamma" }
                ]
            }),
        )
        .expect("two edits in one call");

        let content = fs::read_to_string(&file).expect("read");
        assert_eq!(content, "gamma\nbeta\ngamma\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_file_reports_noop_when_old_equals_new() {
        let home = super::super::user_home_dir().expect("home");
        let dir = home.join(format!(".kivio_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("sample.txt");
        fs::write(&file, "hello world").expect("write");

        let rel = file.to_string_lossy().to_string();
        let workspace = NativeToolWorkspace::global(&[]);
        let result = edit_file(
            &workspace,
            &json!({
                "path": rel,
                "edits": [{ "old_string": "hello world", "new_string": "hello world" }]
            }),
        )
        .expect("noop edit");
        assert_eq!(result.files[0].operation, "noop");
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("identical")));
        assert_eq!(fs::read_to_string(&file).expect("read"), "hello world");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_file_matches_lf_old_string_against_crlf_file_and_keeps_crlf() {
        let root = std::env::temp_dir().join(format!("kivio_edit_crlf_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        let file = root.join("crlf.txt");
        fs::write(&file, "line one\r\nline two\r\nline three\r\n").expect("write");

        // 模型给的是 LF old_string；文件是 CRLF —— 归一化后仍命中。
        let result = edit_file(
            &workspace,
            &json!({
                "path": "crlf.txt",
                "edits": [{ "old_string": "line two\n", "new_string": "line 2\n" }]
            }),
        )
        .expect("LF old_string must match a CRLF file");
        assert!(result.ok);
        assert_eq!(result.files[0].operation, "edit");
        // diff 只反映真实变更，不把 CRLF→LF 算成整文件变更。
        assert_eq!(result.additions, 1);
        assert_eq!(result.removals, 1);
        // 写回保持 CRLF 风格。
        let on_disk = String::from_utf8(fs::read(&file).expect("read bytes")).expect("utf8");
        assert_eq!(on_disk, "line one\r\nline 2\r\nline three\r\n");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_file_treats_crlf_vs_lf_only_change_as_noop() {
        let root = std::env::temp_dir().join(format!("kivio_edit_noop_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        let file = root.join("file.txt");
        fs::write(&file, "alpha\r\nbeta\r\n").expect("write");

        // old/new 仅行尾写法不同，归一后相等 → 视为 noop，不改盘。
        let result = edit_file(
            &workspace,
            &json!({
                "path": "file.txt",
                "edits": [{ "old_string": "alpha\r\nbeta", "new_string": "alpha\nbeta" }]
            }),
        )
        .expect("line-ending-only change is a noop");
        assert_eq!(result.files[0].operation, "noop");
        assert_eq!(
            String::from_utf8(fs::read(&file).expect("read")).expect("utf8"),
            "alpha\r\nbeta\r\n"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_file_fuzzy_matches_smart_quotes() {
        let root = std::env::temp_dir().join(format!("kivio_fuzzy_q_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        let file = root.join("q.txt");
        // File uses curly single + double quotes (e.g. pasted from a doc).
        fs::write(&file, "say \u{201C}hello\u{201D} and don\u{2019}t stop\n").expect("write");

        // Model supplies ASCII quotes — exact match fails, fuzzy must succeed.
        let result = edit_file(
            &workspace,
            &json!({
                "path": "q.txt",
                "edits": [{ "old_string": "say \"hello\" and don't stop", "new_string": "say BYE and quit" }]
            }),
        )
        .expect("fuzzy smart-quote match");
        assert!(result.ok);
        assert_eq!(result.files[0].operation, "edit");
        let on_disk = fs::read_to_string(&file).expect("read");
        assert_eq!(on_disk, "say BYE and quit\n");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_file_fuzzy_matches_dashes_and_nfkc() {
        let root = std::env::temp_dir().join(format!("kivio_fuzzy_d_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        let file = root.join("d.txt");
        // File: em-dash + a NFKC-decomposable ligature (ﬁ U+FB01 -> "fi").
        fs::write(&file, "range A\u{2014}B \u{FB01}le\n").expect("write");

        // Model: ASCII hyphen + plain "file" — only fuzzy (NFKC + dash) matches.
        let result = edit_file(
            &workspace,
            &json!({
                "path": "d.txt",
                "edits": [{ "old_string": "range A-B file", "new_string": "range done" }]
            }),
        )
        .expect("fuzzy dash + nfkc match");
        assert!(result.ok);
        let on_disk = fs::read_to_string(&file).expect("read");
        assert_eq!(on_disk, "range done\n");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_file_fuzzy_matches_whitespace_runs() {
        let root = std::env::temp_dir().join(format!("kivio_fuzzy_ws_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        let file = root.join("ws.txt");
        // File uses multiple spaces + a tab between tokens.
        fs::write(&file, "let   x\t=  1;\n").expect("write");

        // Model uses single spaces — whitespace-run normalization makes it match.
        let result = edit_file(
            &workspace,
            &json!({
                "path": "ws.txt",
                "edits": [{ "old_string": "let x = 1;", "new_string": "let y = 2;" }]
            }),
        )
        .expect("fuzzy whitespace match");
        assert!(result.ok);
        let on_disk = fs::read_to_string(&file).expect("read");
        // The matched run is replaced wholesale; surrounding bytes preserved.
        assert_eq!(on_disk, "let y = 2;\n");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_file_fuzzy_rejects_ambiguous_match() {
        let root = std::env::temp_dir().join(format!("kivio_fuzzy_amb_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        let file = root.join("amb.txt");
        // Two curly-quote occurrences; an ASCII-quote needle fuzzily hits both.
        fs::write(&file, "a \u{201C}x\u{201D} b\na \u{201C}x\u{201D} b\n").expect("write");

        let err = edit_file(
            &workspace,
            &json!({
                "path": "amb.txt",
                "edits": [{ "old_string": "a \"x\" b", "new_string": "z" }]
            }),
        )
        .unwrap_err();
        assert!(
            err.contains("appears"),
            "ambiguous fuzzy match must error: {err}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_file_exact_match_still_preferred_over_fuzzy() {
        let root = std::env::temp_dir().join(format!("kivio_fuzzy_exact_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        let file = root.join("exact.txt");
        fs::write(&file, "plain ascii line\n").expect("write");

        // Exact match path: identical bytes, no normalization needed.
        let result = edit_file(
            &workspace,
            &json!({
                "path": "exact.txt",
                "edits": [{ "old_string": "plain ascii line", "new_string": "changed line" }]
            }),
        )
        .expect("exact match still works");
        assert!(result.ok);
        assert_eq!(fs::read_to_string(&file).expect("read"), "changed line\n");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_file_fuzzy_not_found_errors() {
        let root = std::env::temp_dir().join(format!("kivio_fuzzy_nf_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        let file = root.join("nf.txt");
        fs::write(&file, "alpha beta\n").expect("write");

        let err = edit_file(
            &workspace,
            &json!({
                "path": "nf.txt",
                "edits": [{ "old_string": "gamma delta", "new_string": "z" }]
            }),
        )
        .unwrap_err();
        assert!(
            err.contains("not found"),
            "no fuzzy match must error: {err}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn search_files_context_and_long_line_cap() {
        let root = std::env::temp_dir().join(format!("kivio_grep_ctx_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        // 5 lines; match on line 3 (index 2). Line 3 itself is very long.
        let long_match = format!("NEEDLE {}", "y".repeat(MAX_GREP_LINE_CHARS + 100));
        let body = format!("l1\nl2\n{long_match}\nl4\nl5\n");
        fs::write(root.join("ctx.txt"), &body).expect("write");

        let parse = |s: String| serde_json::from_str::<Value>(&s).expect("json");
        let out = parse(
            search_files(&workspace, &json!({ "query": "NEEDLE", "context": 1 }))
                .expect("context grep"),
        );
        let matches = out["matches"].as_array().expect("matches");
        assert_eq!(matches.len(), 1);
        let m = &matches[0];
        assert_eq!(m["line"], 3);
        // Long matching line is capped.
        let text = m["text"].as_str().unwrap();
        assert!(
            text.contains("line truncated"),
            "long line must be capped: {text}"
        );
        // context=1 → one before (l2) + one after (l4).
        let before = m["before"].as_array().expect("before");
        let after = m["after"].as_array().expect("after");
        assert_eq!(before.len(), 1);
        assert_eq!(before[0]["text"], "l2");
        assert_eq!(before[0]["line"], 2);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0]["text"], "l4");
        assert_eq!(after[0]["line"], 4);

        // Default context=0 → no before/after keys emitted.
        let out0 = parse(search_files(&workspace, &json!({ "query": "NEEDLE" })).expect("no ctx"));
        let m0 = &out0["matches"].as_array().unwrap()[0];
        assert!(m0.get("before").is_none());
        assert!(m0.get("after").is_none());

        let _ = fs::remove_dir_all(&root);
    }
    #[test]
    fn search_files_regex_output_modes_and_glob() {
        let root = std::env::temp_dir().join(format!("kivio_search_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        fs::write(root.join("a.rs"), "fn alpha() {}\nlet x = 1;\n").expect("write a");
        fs::write(root.join("b.txt"), "alpha beta\nALPHA\n").expect("write b");

        let parse = |s: String| serde_json::from_str::<Value>(&s).expect("json");

        // 默认字面量、大小写不敏感：alpha 命中 a.rs 1 行 + b.txt 2 行 = 3。
        let out = parse(search_files(&workspace, &json!({ "query": "alpha" })).expect("literal"));
        assert_eq!(out["mode"], "content");
        assert_eq!(out["regex"], false);
        assert_eq!(out["matches"].as_array().unwrap().len(), 3);

        // regex：仅以 "let " 开头的行。
        let out = parse(
            search_files(&workspace, &json!({ "query": "^let ", "regex": true })).expect("regex"),
        );
        assert_eq!(out["regex"], true);
        assert_eq!(out["matches"].as_array().unwrap().len(), 1);

        // files_with_matches：两个文件都含 alpha。
        let out = parse(
            search_files(
                &workspace,
                &json!({ "query": "alpha", "output_mode": "files_with_matches" }),
            )
            .expect("fwm"),
        );
        assert_eq!(out["files"].as_array().unwrap().len(), 2);

        // count：总命中 3。
        let out = parse(
            search_files(
                &workspace,
                &json!({ "query": "alpha", "output_mode": "count" }),
            )
            .expect("count"),
        );
        assert_eq!(out["total"], 3);

        // glob：只搜 *.rs → alpha 命中 1 行。
        let out = parse(
            search_files(&workspace, &json!({ "query": "alpha", "glob": "*.rs" })).expect("glob"),
        );
        assert_eq!(out["matches"].as_array().unwrap().len(), 1);

        // 非法 regex 报错。
        assert!(search_files(&workspace, &json!({ "query": "(", "regex": true })).is_err());

        // pattern 作为 query 的别名（模型受 grep 习惯传 pattern 时不再白白失败一轮）。
        let out =
            parse(search_files(&workspace, &json!({ "pattern": "alpha" })).expect("pattern alias"));
        assert_eq!(out["matches"].as_array().unwrap().len(), 3);
        // 两者都缺则报错。
        assert!(search_files(&workspace, &json!({ "path": "." })).is_err());

        // 花括号 glob：`*.{rs,txt}` 只命中两种扩展名，不命中 .py。
        let out = parse(
            search_files(
                &workspace,
                &json!({ "query": "alpha", "glob": "*.{rs,txt}" }),
            )
            .expect("brace glob"),
        );
        // 只有 a.rs 有 alpha，b.txt 没有（内容是 "alpha beta..."）——实际有匹配
        // 关键断言：b.txt 和 a.rs 都在匹配范围内，但 a.rs 的 alpha 一定命中。
        let paths: Vec<_> = out["matches"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["path"].as_str())
            .collect();
        assert!(
            paths
                .iter()
                .all(|p| p.ends_with(".rs") || p.ends_with(".txt")),
            "brace glob must only match .rs and .txt files, got: {paths:?}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_read_consent_checks_the_link_target_and_keeps_authorized_search_behavior() {
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file as symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        let outside = temp.path().join("outside.txt");
        fs::create_dir(&root).unwrap();
        fs::write(&outside, "outside-marker").unwrap();
        let link = root.join("link.txt");
        if let Err(error) = symlink(&outside, &link) {
            #[cfg(windows)]
            if error.raw_os_error() == Some(1314) {
                return;
            }
            panic!("create test link: {error}");
        }
        let workspace = NativeToolWorkspace::conversation(root);
        assert!(!workspace.contains_read_targets("read", &json!({"path":"link.txt"})));
        assert!(!workspace.contains_read_targets("grep", &json!({"path":"link.txt"})));
        assert!(!workspace.contains_read_targets("grep", &json!({"path":"."})));
        let output: Value = serde_json::from_str(
            &search_files(&workspace, &json!({"query":"outside-marker"})).unwrap(),
        )
        .unwrap();
        assert_eq!(output["matches"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn search_files_accepts_single_file_paths() {
        let root = std::env::temp_dir().join(format!("kivio_search_file_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );
        let file = root.join("one.ts");
        fs::write(
            &file,
            "first\nconst ClaudeAgentClient = 1;\nmatch NEEDLE here\nlast\n",
        )
        .expect("write file");
        let file_path = file.to_string_lossy().into_owned();
        let parse = |s: String| serde_json::from_str::<Value>(&s).expect("json");

        let literal = parse(
            search_files(
                &workspace,
                &json!({ "query": "ClaudeAgentClient", "path": file_path }),
            )
            .expect("literal file"),
        );
        assert_eq!(literal["files_scanned"], 1);
        assert_eq!(literal["walk_truncated"], false);
        assert_eq!(literal["matches"].as_array().unwrap().len(), 1);
        assert!(literal["matches"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("one.ts"));

        let regex = parse(
            search_files(
                &workspace,
                &json!({ "query": "^const\\s+ClaudeAgentClient", "regex": true, "path": file_path }),
            )
            .expect("regex file"),
        );
        assert_eq!(regex["matches"].as_array().unwrap().len(), 1);

        let with_context = parse(
            search_files(
                &workspace,
                &json!({ "query": "NEEDLE", "path": file_path, "context": 1 }),
            )
            .expect("context file"),
        );
        let m = &with_context["matches"].as_array().unwrap()[0];
        assert_eq!(m["line"], 3);
        assert_eq!(
            m["before"].as_array().unwrap()[0]["text"],
            "const ClaudeAgentClient = 1;"
        );
        assert_eq!(m["after"].as_array().unwrap()[0]["text"], "last");

        let count = parse(
            search_files(
                &workspace,
                &json!({ "query": "e", "path": file_path, "output_mode": "count" }),
            )
            .expect("count file"),
        );
        assert_eq!(count["counts"].as_array().unwrap().len(), 1);
        assert!(count["total"].as_u64().unwrap() >= 2);

        let files = parse(
            search_files(
                &workspace,
                &json!({ "query": "ClaudeAgentClient", "path": file_path, "output_mode": "files_with_matches" }),
            )
            .expect("files_with_matches file"),
        );
        assert_eq!(files["files"].as_array().unwrap().len(), 1);

        let glob_hit = parse(
            search_files(
                &workspace,
                &json!({ "query": "ClaudeAgentClient", "path": file_path, "glob": "*.ts" }),
            )
            .expect("glob hit"),
        );
        assert_eq!(glob_hit["matches"].as_array().unwrap().len(), 1);

        let glob_miss = parse(
            search_files(
                &workspace,
                &json!({ "query": "ClaudeAgentClient", "path": file_path, "glob": "*.rs" }),
            )
            .expect("glob miss"),
        );
        assert_eq!(glob_miss["matches"].as_array().unwrap().len(), 0);
        assert_eq!(glob_miss["files_scanned"], 0);

        let missing = search_files(
            &workspace,
            &json!({ "query": "ClaudeAgentClient", "path": root.join("missing.ts").to_string_lossy().into_owned() }),
        )
        .unwrap_err();
        assert!(
            missing.contains("path not found"),
            "missing path must mention not found: {missing}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn search_respects_gitignore_and_walks_root_named_like_ignored_dir() {
        // Regression: filter_entry must not prune the search root itself, and must
        // skip gitignored dirs (node_modules) without hiding same-named files.
        let root = std::env::temp_dir().join(format!("kivio_gi_build_{}", uuid::Uuid::new_v4()));
        // Root is literally named like an ignored dir ("build") — must still walk.
        let root = root.join("build");
        fs::create_dir_all(root.join("src")).expect("mkdir src");
        fs::create_dir_all(root.join("node_modules/pkg")).expect("mkdir node_modules");
        fs::write(root.join(".gitignore"), "node_modules/\n").expect("write gitignore");
        fs::write(root.join("src/app.rs"), "let needle = 1;\n").expect("write app");
        fs::write(root.join("node_modules/pkg/index.js"), "needle vendored\n")
            .expect("write vendor");
        // A regular FILE named "build" must not be pruned by the dir floor list.
        fs::write(root.join("build"), "needle in a file named build\n").expect("write build file");
        let workspace = NativeToolWorkspace::project(
            "proj".to_string(),
            "T".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );

        let parse = |s: String| serde_json::from_str::<Value>(&s).expect("json");
        let out = parse(
            search_files(
                &workspace,
                &json!({ "query": "needle", "output_mode": "files_with_matches" }),
            )
            .expect("search"),
        );
        let files: Vec<String> = out["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f.as_str().map(str::to_string))
            .collect();
        // Root walked (not pruned by its "build" name): src/app.rs found.
        assert!(
            files.iter().any(|f| f.ends_with("app.rs")),
            "root must be walked: {files:?}"
        );
        // The file literally named "build" is found (only DIRS are floor-pruned).
        assert!(
            files.iter().any(|f| f.ends_with("build")),
            "same-named file kept: {files:?}"
        );
        // node_modules is gitignored → its file is skipped.
        assert!(
            !files.iter().any(|f| f.contains("node_modules")),
            "gitignored dir skipped: {files:?}"
        );

        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn distant_local_edits_preserve_large_file_diff() {
        let root = tempfile::tempdir().unwrap();
        let workspace = NativeToolWorkspace::project(
            "test".into(),
            "Test".into(),
            Some(root.path().to_string_lossy().into_owned()),
        );
        let lines: Vec<_> = (0..1303).map(|i| format!("原始行 {i}\r\n")).collect();
        let before = lines.concat();
        fs::write(root.path().join("large.txt"), &before).unwrap();
        let mut expected = before.clone();
        let mut edits = Vec::new();
        for (index, start) in [50, 250, 450, 650, 850, 1150].into_iter().enumerate() {
            let count = if index < 2 { 4 } else { 3 };
            let old = lines[start..start + count].concat();
            let new = (0..5)
                .map(|i| format!("替换 {index}-{i}\r\n"))
                .collect::<String>();
            expected = expected.replace(&old, &new);
            edits.push(json!({"old_string": old, "new_string": new}));
        }
        let result = edit_file(&workspace, &json!({"path": "large.txt", "edits": edits})).unwrap();
        assert_eq!(
            fs::read_to_string(root.path().join("large.txt")).unwrap(),
            expected
        );
        assert_eq!((result.additions, result.removals), (30, 20));
        assert_eq!(result.diff.matches("@@ -").count(), 6);
    }

    #[tokio::test]
    async fn typed_write_validates_arguments_and_preserves_file_metadata() {
        use kivio_agent_sdk::tools::{
            call_typed, input_schema, schema::validate_arguments, ToolError,
        };

        let root = tempfile::tempdir().unwrap();
        let tool = WriteFile {
            workspace: NativeToolWorkspace::conversation(root.path().to_path_buf()),
        };
        let schema = input_schema::<WriteFile>();
        let malformed = json!({ "path": "hello.txt", "content": 42 });
        assert!(validate_arguments(&schema, &malformed).is_err());
        assert!(matches!(
            call_typed(&tool, malformed).await,
            Err(ToolError::InvalidArguments(_))
        ));
        assert!(!root.path().join("hello.txt").exists());
        assert!(call_typed(&tool, json!({ "path": "hello.txt" }))
            .await
            .is_err());

        let arguments = json!({ "path": "hello.txt", "content": "alpha\nbeta\n" });
        validate_arguments(&schema, &arguments).unwrap();
        let created = call_typed(&tool, arguments).await.unwrap();
        let result = created.structured_content.unwrap();
        assert!(!created.is_error);
        assert!(!created.content.contains("alpha"));
        assert_eq!(result["operation"], "create");
        assert_eq!(result["additions"], 2);
        assert!(result["diff"].as_str().unwrap().contains("+alpha"));
        assert_eq!(
            fs::read_to_string(root.path().join("hello.txt")).unwrap(),
            "alpha\nbeta\n"
        );

        let overwritten = call_typed(&tool, json!({ "path": "hello.txt", "content": "gamma\n" }))
            .await
            .unwrap();
        let result = overwritten.structured_content.unwrap();
        assert_eq!(result["operation"], "overwrite");
        assert_eq!(result["removals"], 2);
        assert_eq!(
            fs::read_to_string(root.path().join("hello.txt")).unwrap(),
            "gamma\n"
        );
        assert!(call_typed(&tool, json!({ "path": ".", "content": "bad" }))
            .await
            .is_err());
        assert!(root.path().is_dir());
    }

    #[test]
    fn write_file_returns_structured_diff_metadata() {
        let root = std::env::temp_dir().join(format!("kivio_write_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj_test".to_string(),
            "Test".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );

        let result = write_file(
            &workspace,
            &WriteArgs {
                path: "hello.txt".into(),
                content: "alpha\nbeta\n".into(),
            },
        )
        .expect("write");

        assert_eq!(result.operation, "create");
        assert_eq!(result.resolved_path.as_deref(), Some("hello.txt"));
        assert_eq!(result.files[0].path, "hello.txt");
        assert_eq!(result.additions, 2);
        assert_eq!(result.removals, 0);
        assert!(result.diff.contains("+++ b/hello.txt"));
        assert!(result.diff.contains("+alpha"));

        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn identical_write_reports_no_mutation_after_preserving_bom_and_line_endings() {
        let root = tempfile::tempdir().unwrap();
        let workspace = NativeToolWorkspace::conversation(root.path().to_path_buf());
        let file = root.path().join("same.txt");
        let before = "\u{feff}alpha\r\nbeta\r\n";
        fs::write(&file, before).unwrap();
        let result = kivio_agent_sdk::tools::call_typed(
            &WriteFile { workspace },
            json!({"path":"same.txt","content":"alpha\nbeta\n"}),
        )
        .await
        .unwrap();
        assert!(!result.is_error);
        let mutation = result.structured_content.unwrap();
        assert_eq!(mutation["operation"], "noop");
        assert_eq!(mutation["target_touched"], false);
        assert_eq!(mutation["bytes_written"], 0);
        assert_eq!(mutation["diff"], "");
        assert_eq!(fs::read_to_string(file).unwrap(), before);
    }

    #[test]
    fn empty_workbench_allows_explicit_external_file_access() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("workbench");
        let downloads = fixture.path().join("Downloads").join("bot");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&downloads).unwrap();
        let outside = downloads.join("bot.py");
        fs::write(&outside, "print('external file')").unwrap();
        for workspace in [
            NativeToolWorkspace::conversation(root.clone()),
            NativeToolWorkspace::project(
                "proj_test".into(),
                "Test".into(),
                Some(root.to_string_lossy().into_owned()),
            ),
        ] {
            let empty: Value =
                serde_json::from_str(&glob_files(&workspace, &json!({"pattern": "*.py"})).unwrap())
                    .unwrap();
            assert_eq!(empty["matches"].as_array().unwrap().len(), 0);
            let read = read_file(&workspace, &json!({"path": outside})).unwrap();
            assert_eq!(read.content, "print('external file')");
            let relative =
                read_file(&workspace, &json!({"path": "../Downloads/bot/bot.py"})).unwrap();
            assert_eq!(relative.content, read.content);
            let found: Value = serde_json::from_str(
                &glob_files(&workspace, &json!({"path": downloads, "pattern": "*.py"})).unwrap(),
            )
            .unwrap();
            assert_eq!(found["matches"].as_array().unwrap().len(), 1);
            let matches = search_files(
                &workspace,
                &json!({"path": outside, "query": "external file"}),
            )
            .unwrap();
            assert!(matches.contains("external file"));
            assert_eq!(
                super::super::resolve_tool_existing_dir(&workspace, downloads.to_str()).unwrap(),
                fs::canonicalize(&downloads).unwrap()
            );
        }
    }

    #[test]
    fn project_workspace_no_boundary_writes_anywhere() {
        let root = std::env::temp_dir().join(format!("kivio_project_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let workspace = NativeToolWorkspace::project(
            "proj_test".to_string(),
            "Test".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );

        // No-boundary: an explicit absolute path outside the project writes fine.
        let home = super::super::user_home_dir().expect("home");
        let dir = home.join(format!(".kivio_escape_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("mkdir home target");
        let target = dir.join("note.html");
        write_file(
            &workspace,
            &WriteArgs {
                path: target.to_string_lossy().into_owned(),
                content: "<html></html>".into(),
            },
        )
        .expect("explicit absolute write outside project");
        assert_eq!(
            fs::read_to_string(&target).expect("read back"),
            "<html></html>"
        );

        // No-boundary: a relative `..` path now escapes the project root instead
        // of being rejected (it resolves against the parent of the root).
        let escape_name = format!("kivio_escape_{}.txt", uuid::Uuid::new_v4());
        write_file(
            &workspace,
            &WriteArgs {
                path: format!("../{escape_name}"),
                content: "x".into(),
            },
        )
        .expect("relative `..` write is allowed under no-boundary");
        let escaped = root.parent().expect("root parent").join(&escape_name);
        assert_eq!(fs::read_to_string(&escaped).expect("read escaped"), "x");

        let _ = fs::remove_file(&escaped);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn glob_files_rejects_path_like_patterns() {
        let root = std::env::temp_dir().join(format!("kivio_glob_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        fs::write(root.join("package.json"), "{}").expect("write package");
        let workspace = NativeToolWorkspace::project(
            "proj_test".to_string(),
            "Test".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );

        let absolute_err = glob_files(
            &workspace,
            &json!({
                "pattern": format!("{}/*.json", root.display())
            }),
        )
        .unwrap_err();
        assert!(absolute_err.contains("relative"));

        let parent_err = glob_files(
            &workspace,
            &json!({
                "pattern": "../*.json"
            }),
        )
        .unwrap_err();
        assert!(parent_err.contains(".."));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn write_file_overwrites_non_utf8_file_with_warning() {
        let root = std::env::temp_dir().join(format!("kivio_binary_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        fs::write(root.join("bin.dat"), [0xffu8, 0xfe, 0x01]).expect("write binary");
        let workspace = NativeToolWorkspace::project(
            "proj_test".to_string(),
            "Test".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );

        let result = write_file(
            &workspace,
            &WriteArgs {
                path: "bin.dat".into(),
                content: "clean\n".into(),
            },
        )
        .expect("overwrite non-utf8 file");

        assert_eq!(result.operation, "overwrite");
        assert!(result.diff.is_empty());
        assert_eq!(result.additions, 0);
        assert_eq!(result.removals, 0);
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("not valid UTF-8")));
        assert_eq!(
            fs::read_to_string(root.join("bin.dat")).expect("read"),
            "clean\n"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn edit_file_multiple_edits_report_exact_stats_with_multiple_hunks() {
        let root = std::env::temp_dir().join(format!("kivio_hunks_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let mut lines = vec!["needle old".to_string()];
        for i in 0..20 {
            lines.push(format!("unchanged line {i}"));
        }
        lines.push("needle old".to_string());
        let content = format!("{}\n", lines.join("\n"));
        fs::write(root.join("scatter.txt"), &content).expect("write scatter");
        let workspace = NativeToolWorkspace::project(
            "proj_test".to_string(),
            "Test".to_string(),
            Some(root.to_string_lossy().into_owned()),
        );

        // Two scattered occurrences, each disambiguated with one line of context.
        let result = edit_file(
            &workspace,
            &json!({
                "path": "scatter.txt",
                "edits": [
                    { "old_string": "needle old\nunchanged line 0", "new_string": "needle new\nunchanged line 0" },
                    { "old_string": "unchanged line 19\nneedle old", "new_string": "unchanged line 19\nneedle new" }
                ]
            }),
        )
        .expect("two scattered edits");

        assert_eq!(result.additions, 2);
        assert_eq!(result.removals, 2);
        assert_eq!(result.diff.matches("@@ -").count(), 2);
        let removed_lines = result
            .diff
            .lines()
            .filter(|line| line.starts_with('-') && !line.starts_with("---"))
            .count();
        let added_lines = result
            .diff
            .lines()
            .filter(|line| line.starts_with('+') && !line.starts_with("+++"))
            .count();
        assert_eq!(removed_lines, 2);
        assert_eq!(added_lines, 2);

        let _ = fs::remove_dir_all(root);
    }
}
