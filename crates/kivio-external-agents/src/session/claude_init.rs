use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncBufReadExt;
use uuid::Uuid;

use crate::registry::get_agent_def;
use crate::slash::is_claude_init;
use crate::spawn::{parse_json_line, spawn_agent, write_probe_stdin};
use crate::types::{RuntimeBuildOptions, RuntimeContext, RuntimeModelOption};

use crate::providers::claude::CLAUDE_BUILTIN_TIERS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeInitInfo {
    pub resolved_model: String,
    pub context_window_tokens: Option<u32>,
}

pub fn context_window_from_claude_resolved_model(resolved: &str) -> Option<u32> {
    let trimmed = resolved.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.to_ascii_lowercase().ends_with("[1m]") {
        return Some(1_000_000);
    }
    if trimmed.to_ascii_lowercase().contains("claude-") {
        return Some(200_000);
    }
    None
}

/// 某个 `--model` **别名**对应的上下文窗口。
///
/// **只有带 `[1m]` / `[1M]` 标记的别名能给出窗口**；裸别名（`opus` / `sonnet` / `haiku` /
/// `fable`）一律 `None`。
///
/// 改动原因（claude 2.1.220 本机 init 探测实测，2026-07-29）：
/// ```text
/// --model opus   -> claude-opus-4-8[1M]
/// --model sonnet -> claude-sonnet-5[1M]
/// --model fable  -> claude-fable-5[1M]
/// --model haiku  -> claude-sonnet-5
/// ```
/// 即**裸别名解析出什么模型完全由 CLI 当时的版本决定**，4 个里有 3 个是 1M。
/// 旧规则「在别名白名单里 ⇒ 200K」于是给出的是**小 5 倍的假分母**：`usage_ratio` 虚高 5 倍，
/// 压缩阈值在真实占用只有 20% 时就触发。spec 第 14e 条：假分母比没有分母更有害。
///
/// **为什么不改成硬编码「opus/sonnet/fable = 1M」**：那只是把同一张会过期的表换个值——
/// 下一个模型代次、`CLAUDE_CODE_MAX_CONTEXT_TOKENS` 环境覆盖、第三方 router 模型都会让它再错。
/// 真正的分母来源是 CLI 自己实报的 `result.modelUsage[model].contextWindow`
/// （见 `stream/claude.rs::context_window_from_model_usage`），它在**第一条回复之后**
/// 就成为 `context_window_for_external_model` 的最高优先级来源。首轮之前显示「满度未知」
/// 是诚实的代价，比一个错 5 倍的百分比好。
pub fn context_window_from_claude_model_alias(alias: &str) -> Option<u32> {
    let alias = alias.trim();
    if alias.is_empty() || alias == "default" {
        return None;
    }
    if alias.to_ascii_lowercase().contains("[1m]") {
        return Some(1_000_000);
    }
    None
}

pub fn label_for_claude_model(alias: &str, resolved: &str) -> String {
    let human = humanize_claude_resolved_model(resolved);
    if alias == "default" {
        format!("Default ({human})")
    } else if alias == "sonnet[1m]" {
        format!("Sonnet (1M context)")
    } else {
        human
    }
}

fn humanize_claude_resolved_model(resolved: &str) -> String {
    let mut base = resolved.trim().to_string();
    let has_1m = base.to_ascii_lowercase().ends_with("[1m]");
    if has_1m {
        base.truncate(base.len().saturating_sub(4));
    }
    if let Some(rest) = base.strip_prefix("claude-") {
        base = rest.to_string();
    }
    let parts: Vec<&str> = base.split('-').filter(|part| !part.is_empty()).collect();
    let label = if parts.is_empty() {
        base
    } else {
        let family = title_case_token(parts[0]);
        if parts.len() >= 3
            && parts[1].chars().all(|ch| ch.is_ascii_digit())
            && parts[2].chars().all(|ch| ch.is_ascii_digit())
        {
            format!("{family} {}.{}", parts[1], parts[2])
        } else if parts.len() >= 2 && parts[1].chars().all(|ch| ch.is_ascii_digit()) {
            format!("{family} {}", parts[1])
        } else {
            parts
                .iter()
                .map(|part| title_case_token(part))
                .collect::<Vec<_>>()
                .join(" ")
        }
    };
    if has_1m {
        format!("{label} (1M context)")
    } else {
        label
    }
}

fn title_case_token(token: &str) -> String {
    let lower = token.to_ascii_lowercase();
    if lower.is_empty() {
        return lower;
    }
    let mut chars = lower.chars();
    let first = chars.next().unwrap().to_ascii_uppercase().to_string();
    first + chars.as_str()
}

pub async fn probe_claude_init(
    resolved_bin: &Path,
    cwd: &Path,
    model_alias: Option<&str>,
) -> Option<ClaudeInitInfo> {
    let def = get_agent_def("claude")?;
    let runtime_ctx = RuntimeContext {
        extra_allowed_dirs: Vec::new(),
        resume_session_id: None,
        new_session_id: Some(Uuid::new_v4().to_string()),
        include_partial_messages: false,
    };
    let build_options = RuntimeBuildOptions {
        model: model_alias
            .filter(|value| !value.is_empty() && *value != "default")
            .map(str::to_string),
        reasoning: None,
        sandbox: None,
    };
    // 探测是一次性子进程，只为读 `system/init`。不加 `--no-session-persistence` 的话
    // claude 会把它记成一个真实会话，用户的会话列表里就多一个只含 `"."` 的空壳
    // （真机核实见 `providers::claude::ephemeral_probe_args` 的注释）。
    let args = crate::providers::claude::ephemeral_probe_args(&(def.build_args)(
        &runtime_ctx,
        &build_options,
        None,
    ));
    let extra_env = std::collections::HashMap::new();
    let mut spawned = spawn_agent(def, resolved_bin, &args, cwd, &extra_env)
        .await
        .ok()?;
    write_probe_stdin(&mut spawned.child).await.ok()?;

    let init = read_claude_init_value(&mut spawned.child, Duration::from_secs(20)).await?;
    let _ = spawned.child.start_kill();
    let _ = spawned.child.wait().await;

    parse_claude_init_info(&init)
}

/// 只读本地配置，模型列表无需额外启动 Claude。
pub async fn detect_claude_models(
    _resolved_bin: &Path,
    _cwd: &Path,
) -> Option<(Vec<RuntimeModelOption>, Option<String>)> {
    Some(build_claude_model_catalog())
}

fn parse_json_bytes_strip_bom(bytes: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()
}

fn build_claude_model_catalog() -> (Vec<RuntimeModelOption>, Option<String>) {
    let read =
        |path: PathBuf| -> Option<Value> { parse_json_bytes_strip_bom(&std::fs::read(path).ok()?) };
    let live = claude_config_dir().and_then(|dir| read(dir.join("settings.json")));
    let overlay = crate::provider_profile::claude_settings_override("claude").and_then(read);
    claude_catalog_from_settings(overlay.as_ref(), live.as_ref())
}

fn claude_catalog_from_settings(
    overlay: Option<&Value>,
    live: Option<&Value>,
) -> (Vec<RuntimeModelOption>, Option<String>) {
    let settings = |key: &str| {
        [overlay, live]
            .into_iter()
            .flatten()
            .find_map(|root| root.pointer(key)?.as_str())
    };
    // 供应商 overlay 的空串会主动屏蔽旧配置，按优先级取值后再过滤。
    let env = |key: &str| {
        settings(&format!("/env/{key}"))
            .map(str::to_owned)
            .or_else(|| std::env::var(key).ok())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let main = env("ANTHROPIC_MODEL");
    let fallback = env("ANTHROPIC_DEFAULT_MODEL");
    let current = settings("/model")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(main.as_deref())
        .or(fallback.as_deref());
    let option = |id: &str, label: &str| RuntimeModelOption {
        capabilities: None,
        id: id.to_owned(),
        label: label.to_owned(),
        context_window_tokens: None,
    };
    let mut models = vec![option("default", "Default")];
    models.extend(
        CLAUDE_BUILTIN_TIERS
            .iter()
            .map(|(id, label)| option(id, label)),
    );

    // 档位别名可以指向同一个中转模型。只追加具体 ID，保留内置目录的名称和版本。
    let mut current = current.map(str::to_owned);
    let mut extra = vec![main, fallback];
    let mut families = Vec::new();
    for &(slug, _) in CLAUDE_BUILTIN_TIERS {
        let Some(family) = slug.split('-').nth(1) else {
            continue;
        };
        families.push(family);
        let route = env(&format!(
            "ANTHROPIC_DEFAULT_{}_MODEL",
            family.to_ascii_uppercase()
        ));
        if current
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(family))
        {
            current = Some(route.as_deref().unwrap_or(slug).to_owned());
        }
        extra.push(route);
    }
    for id in extra.iter().chain([&current]).flatten() {
        if families
            .iter()
            .any(|family| id.eq_ignore_ascii_case(family))
            || models.iter().any(|model| model.id == *id)
        {
            continue;
        }
        models.push(option(id, id));
    }
    (models, current)
}

/// 默认交给 CLI。启动、重连、热切换与落盘都保留显式选择的具体 ID。
pub fn claude_wire_model(selected: Option<&str>) -> Option<String> {
    selected
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != "default")
        .map(str::to_owned)
}

/// Whether a live session must `set_model` to match `selected`.
///
/// Returns `Some(runtime_id)` when a change is needed, `None` when already on that runtime
/// (or when Auto/empty — leave session model alone).
pub fn needs_set_model(active: Option<&str>, selected: &str) -> Option<String> {
    let runtime = claude_wire_model(Some(selected))?;
    if active.map(str::trim) == Some(runtime.as_str()) {
        None
    } else {
        Some(runtime)
    }
}

/// Config dir Claude Code reads: `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
fn claude_config_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
        let dir = dir.trim();
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    directories::BaseDirs::new().map(|base| base.home_dir().join(".claude"))
}

/// 用户在 Claude Code 里配的推理档位（`settings.json` 的 `effortLevel` / `ultracode`，
/// 或进程环境的 `CLAUDE_CODE_EFFORT_LEVEL`）。
///
/// 与 codex/pi/kimi 的「读本地配置回填当前档位」是同一件事——claude 此前漏了这条，
/// 于是胶囊上恒显示「自动」，哪怕用户明明配了 `effortLevel: "high"`。
///
/// 优先级（与 CLI 自身一致，2.1.220 二进制核实）：
/// `CLAUDE_CODE_EFFORT_LEVEL` 环境变量 > `settings.json` 的 `ultracode: true`
/// （CLI 里 `if(settings.ultracode===true) return "xhigh"`，我们回填成 `ultracode` 档）
/// > `settings.json` 的 `effortLevel`。
///
/// **环境变量名此前是错的**：原来读的是 `CLAUDE_EFFORT`，但二进制里那是个**输出**变量——
/// CLI 把「本轮实际生效的档位」导给 hook / Bash 用（zod 描述原文："Also exposed to hook
/// commands and Bash as the CLAUDE_EFFORT env var"）。真正的输入覆盖是
/// `CLAUDE_CODE_EFFORT_LEVEL`（`ait()` 只读它，且 `unset` / `auto` 视为「没配」）。
/// Kivio 从 Claude Code 启动时，`CLAUDE_EFFORT` 表示宿主轮次的档位。
///
/// 返回值必须落在 `defs/claude.rs` 的 `REASONING` 选项 id 集合内，否则前端选不中；
/// 认不出的值一律 `None`（显示「自动」），不猜、不 panic。
pub fn claude_config_effort() -> Option<String> {
    const KNOWN: &[&str] = &["low", "medium", "high", "xhigh", "max", "ultracode"];
    let normalize = |raw: &str| -> Option<String> {
        let value = raw.trim().to_ascii_lowercase();
        // CLI 自己把这两个当「没配」（`ait()`），我们跟随，否则会显示一个不存在的档位。
        if value == "unset" || value == "auto" {
            return None;
        }
        KNOWN.contains(&value.as_str()).then_some(value)
    };

    if let Ok(raw) = std::env::var("CLAUDE_CODE_EFFORT_LEVEL") {
        if let Some(effort) = normalize(&raw) {
            return Some(effort);
        }
    }

    let text = claude_config_dir()
        .and_then(|dir| std::fs::read_to_string(dir.join("settings.json")).ok())?;
    let value =
        serde_json::from_str::<Value>(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()?;
    if value.get("ultracode").and_then(|v| v.as_bool()) == Some(true) {
        return Some("ultracode".to_string());
    }
    normalize(value.get("effortLevel")?.as_str()?)
}

pub fn parse_claude_init_info(value: &Value) -> Option<ClaudeInitInfo> {
    if !is_claude_init(value) {
        return None;
    }
    let resolved_model = value.get("model").and_then(|v| v.as_str())?.trim();
    if resolved_model.is_empty() {
        return None;
    }
    Some(ClaudeInitInfo {
        resolved_model: resolved_model.to_string(),
        context_window_tokens: context_window_from_claude_resolved_model(resolved_model),
    })
}

async fn read_claude_init_value(
    child: &mut crate::spawn::AgentChild,
    timeout: Duration,
) -> Option<Value> {
    let stdout = child.stdout.as_mut()?;
    let mut reader = tokio::io::BufReader::new(stdout).lines();
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), reader.next_line()).await {
            Ok(Ok(Some(line))) => {
                if line.trim().is_empty() {
                    continue;
                }
                if let Some(value) = parse_json_line(&line) {
                    if is_claude_init(&value) {
                        return Some(value);
                    }
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(_)) => break,
            Err(_) => continue,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `CLAUDE_CONFIG_DIR` / `CLAUDE_CODE_EFFORT_LEVEL` 是**进程级**环境变量，而 cargo 默认
    /// 并发跑测试 —— 两个都改它们的用例并行时会读到对方的 settings.json（实测：一条用例
    /// 期望 `ultracode` 却拿到另一条写的 `high`）。用一把锁串起来，别靠运气。
    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn context_window_from_resolved_model() {
        assert_eq!(
            context_window_from_claude_resolved_model("claude-test[1m]"),
            Some(1_000_000)
        );
        assert_eq!(
            context_window_from_claude_resolved_model("claude-test"),
            Some(200_000)
        );
    }

    #[test]
    fn context_window_from_alias() {
        assert_eq!(
            context_window_from_claude_model_alias("sonnet[1m]"),
            Some(1_000_000)
        );
        // 裸别名一律 None。本机实测（claude 2.1.220）`--model sonnet` 解析为
        // `claude-sonnet-5[1M]`、`opus` → `claude-opus-4-8[1M]`、`fable` → `claude-fable-5[1M]`，
        // 只有 `haiku` → `claude-sonnet-5`。旧规则「白名单里 ⇒ 200K」于是 4 个里错 3 个，
        // 且是**小 5 倍的假分母**（压缩阈值在 20% 就触发）。真正的分母走 CLI 实报的
        // `result.modelUsage[model].contextWindow`。
        assert_eq!(context_window_from_claude_model_alias("sonnet"), None);
        assert_eq!(context_window_from_claude_model_alias("opus"), None);
        assert_eq!(context_window_from_claude_model_alias("haiku"), None);
        assert_eq!(context_window_from_claude_model_alias("fable"), None);
        assert_eq!(context_window_from_claude_model_alias("default"), None);
        // 大写 `[1M]`（CLI 实际输出的形态）同样要认。
        assert_eq!(
            context_window_from_claude_model_alias("opus[1M]"),
            Some(1_000_000)
        );
    }

    /// 把 CLAUDE_CONFIG_DIR 指到空目录，避免读到本机真实 `~/.claude/settings.json`。
    fn isolate_claude_config() -> (PathBuf, Option<String>) {
        let dir = std::env::temp_dir().join(format!(
            "kivio-claude-cfg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var("CLAUDE_CONFIG_DIR").ok();
        std::env::set_var("CLAUDE_CONFIG_DIR", &dir);
        for key in [
            "ANTHROPIC_MODEL",
            "ANTHROPIC_DEFAULT_MODEL",
            "ANTHROPIC_DEFAULT_FABLE_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
            "ANTHROPIC_DEFAULT_OPUS_MODEL",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        ] {
            std::env::remove_var(key);
        }
        (dir, prev)
    }

    fn restore_claude_config(dir: PathBuf, prev: Option<String>) {
        match prev {
            Some(v) => std::env::set_var("CLAUDE_CONFIG_DIR", v),
            None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 2.1.236：没有顶层 `model` / `ANTHROPIC_MODEL` 时，新会话走 `ANTHROPIC_DEFAULT_MODEL`。
    #[test]
    fn default_model_env_fills_current_when_no_forced_model() {
        let _guard = env_lock();
        let (dir, prev) = isolate_claude_config();
        std::env::set_var("ANTHROPIC_DEFAULT_MODEL", "claude-sonnet-5");
        let (_, current) = build_claude_model_catalog();
        assert_eq!(current.as_deref(), Some("claude-sonnet-5"));
        std::env::remove_var("ANTHROPIC_DEFAULT_MODEL");
        restore_claude_config(dir, prev);
    }

    #[test]
    fn catalog_uses_builtin_tiers_and_keeps_legacy_selection() {
        let _guard = env_lock();
        let (dir, prev) = isolate_claude_config();
        let (models, _) = build_claude_model_catalog();
        assert_eq!(models.len(), CLAUDE_BUILTIN_TIERS.len() + 1);
        assert_eq!(models[0].id, "default");
        for (i, (id, label)) in CLAUDE_BUILTIN_TIERS.iter().enumerate() {
            assert_eq!(models[i + 1].id, *id);
            assert_eq!(models[i + 1].label, *label);
        }
        let legacy = "claude-haiku-4-5-20251001";
        assert_eq!(claude_wire_model(Some(legacy)).as_deref(), Some(legacy));
        // 裸别名不得出现。
        assert!(!models.iter().any(|m| m.id == "sonnet" || m.id == "opus"));
        restore_claude_config(dir, prev);
    }

    #[test]
    fn global_fable_default_keeps_explicit_models_and_switches() {
        let _guard = env_lock();
        let (dir, prev) = isolate_claude_config();
        std::fs::write(
            dir.join("settings.json"),
            r#"{"env":{"ANTHROPIC_MODEL":"claude-fable-5-2"}}"#,
        )
        .unwrap();
        let (models, current) = build_claude_model_catalog();
        let args = crate::providers::claude::build_claude_args(
            &RuntimeContext {
                extra_allowed_dirs: vec![],
                resume_session_id: Some("resume-test".into()),
                new_session_id: None,
                include_partial_messages: false,
            },
            &RuntimeBuildOptions {
                model: Some("claude-opus-5-5".into()),
                reasoning: None,
                sandbox: None,
            },
            None,
        );
        assert_eq!(
            crate::providers::claude::claude_model_from_args(&args).as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(current.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(models.len(), CLAUDE_BUILTIN_TIERS.len() + 1);
        for &(id, label) in CLAUDE_BUILTIN_TIERS {
            assert_eq!(models.iter().find(|m| m.id == id).unwrap().label, label);
            assert_eq!(claude_wire_model(Some(id)).as_deref(), Some(id));
            assert_eq!(needs_set_model(Some(id), id), None);
        }
        assert_eq!(
            needs_set_model(current.as_deref(), "claude-opus-5-5").as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(claude_wire_model(Some("default")), None);
        assert_eq!(claude_wire_model(None), None);
        restore_claude_config(dir, prev);
    }

    #[test]
    fn configured_routes_are_deduplicated_and_overlay_masks_stale_routes() {
        let _guard = env_lock();
        let live = serde_json::json!({"model":"opus","env":{
            "ANTHROPIC_DEFAULT_OPUS_MODEL":"stale",
            "ANTHROPIC_DEFAULT_SONNET_MODEL":"gateway/opus[1m]",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL":"hidden"
        }});
        let overlay = serde_json::json!({"env":{
            "ANTHROPIC_DEFAULT_OPUS_MODEL":"gateway/opus[1m]",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL":"",
            "ANTHROPIC_DEFAULT_FABLE_MODEL":"claude-fable-5-2"
        }});
        let (models, current) = claude_catalog_from_settings(Some(&overlay), Some(&live));
        assert_eq!(current.as_deref(), Some("gateway/opus[1m]"));
        assert_eq!(
            models.iter().filter(|m| m.id == "gateway/opus[1m]").count(),
            1
        );
        assert!(!models
            .iter()
            .any(|m| matches!(m.id.as_str(), "hidden" | "stale" | "opus")));
        assert_eq!(claude_wire_model(current.as_deref()), current);
        assert_eq!(
            claude_wire_model(Some("claude-opus-5-5")).as_deref(),
            Some("claude-opus-5-5")
        );
    }

    #[test]
    fn labels_match_cli_picker() {
        assert_eq!(
            label_for_claude_model("default", "claude-opus-93-8[1m]"),
            "Default (Opus 93.8 (1M context))"
        );
        assert_eq!(
            label_for_claude_model("sonnet[1m]", "claude-sonnet-4-6[1m]"),
            "Sonnet (1M context)"
        );
    }

    #[test]
    fn parse_init_info() {
        let init = json!({
            "type": "system",
            "subtype": "init",
            "model": "claude-test[1m]"
        });
        let info = parse_claude_init_info(&init).unwrap();
        assert_eq!(info.resolved_model, "claude-test[1m]");
        assert_eq!(info.context_window_tokens, Some(1_000_000));
    }

    /// `effortLevel` 必须能被读出来并落在 `defs/claude.rs` 的 REASONING id 集合内，
    /// 否则前端选不中、胶囊恒显示「自动」——这正是修复前的症状。
    #[test]
    fn reads_effort_level_from_settings_json() {
        let _guard = env_lock();
        let dir = std::env::temp_dir().join(format!(
            "kivio-claude-effort-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // 复刻本机真实 settings.json 的相关片段。
        std::fs::write(
            dir.join("settings.json"),
            r#"{"effortLevel":"high","model":"opus","env":{"ANTHROPIC_AUTH_TOKEN":"sk-x"}}"#,
        )
        .unwrap();

        let prev_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
        let prev_effort = std::env::var("CLAUDE_CODE_EFFORT_LEVEL").ok();
        std::env::set_var("CLAUDE_CONFIG_DIR", &dir);
        std::env::remove_var("CLAUDE_CODE_EFFORT_LEVEL");

        assert_eq!(claude_config_effort().as_deref(), Some("high"));

        // 环境变量优先于 settings.json（与 CLI 自身的优先级一致）。
        std::env::set_var("CLAUDE_CODE_EFFORT_LEVEL", "max");
        assert_eq!(claude_config_effort().as_deref(), Some("max"));

        // 认不出的值一律 None（显示「自动」），不猜。
        std::env::set_var("CLAUDE_CODE_EFFORT_LEVEL", "turbo");
        assert_eq!(
            claude_config_effort().as_deref(),
            Some("high"),
            "环境变量非法时应回落 settings.json，而不是整个放弃"
        );

        std::fs::write(dir.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
        std::env::remove_var("CLAUDE_CODE_EFFORT_LEVEL");
        assert_eq!(
            claude_config_effort(),
            None,
            "没配 effortLevel 时不得编一个出来"
        );

        match prev_dir {
            Some(v) => std::env::set_var("CLAUDE_CONFIG_DIR", v),
            None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
        }
        match prev_effort {
            Some(v) => std::env::set_var("CLAUDE_CODE_EFFORT_LEVEL", v),
            None => std::env::remove_var("CLAUDE_CODE_EFFORT_LEVEL"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `settings.json` 的 `ultracode: true` 要回填成 `ultracode` 档，而不是「自动」。
    /// 另外 `unset` / `auto` 是 CLI 自己认的「没配」，不能当成一个真实档位显示。
    #[test]
    fn reads_ultracode_and_treats_unset_auto_as_unconfigured() {
        let _guard = env_lock();
        let dir = std::env::temp_dir().join(format!(
            "kivio-claude-ultracode-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let prev_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
        let prev_effort = std::env::var("CLAUDE_CODE_EFFORT_LEVEL").ok();
        std::env::set_var("CLAUDE_CONFIG_DIR", &dir);
        std::env::remove_var("CLAUDE_CODE_EFFORT_LEVEL");

        // ultracode 优先于 effortLevel（CLI 里也是这个顺序）。
        std::fs::write(
            dir.join("settings.json"),
            r#"{"ultracode":true,"effortLevel":"low"}"#,
        )
        .unwrap();
        assert_eq!(claude_config_effort().as_deref(), Some("ultracode"));

        // ultracode:false 不算配置，继续看 effortLevel。
        std::fs::write(
            dir.join("settings.json"),
            r#"{"ultracode":false,"effortLevel":"low"}"#,
        )
        .unwrap();
        assert_eq!(claude_config_effort().as_deref(), Some("low"));

        // 环境变量的 unset / auto = 「没配」，要落回文件而不是显示一个假档位。
        std::env::set_var("CLAUDE_CODE_EFFORT_LEVEL", "auto");
        assert_eq!(claude_config_effort().as_deref(), Some("low"));
        std::env::set_var("CLAUDE_CODE_EFFORT_LEVEL", "unset");
        assert_eq!(claude_config_effort().as_deref(), Some("low"));
        // 环境变量也认 ultracode。
        std::env::set_var("CLAUDE_CODE_EFFORT_LEVEL", "ultracode");
        assert_eq!(claude_config_effort().as_deref(), Some("ultracode"));

        match prev_dir {
            Some(v) => std::env::set_var("CLAUDE_CONFIG_DIR", v),
            None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
        }
        match prev_effort {
            Some(v) => std::env::set_var("CLAUDE_CODE_EFFORT_LEVEL", v),
            None => std::env::remove_var("CLAUDE_CODE_EFFORT_LEVEL"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_json_with_utf8_bom_is_parsed_for_catalog_and_effort() {
        let _guard = env_lock();
        let (dir, prev) = isolate_claude_config();
        let prev_effort = std::env::var("CLAUDE_CODE_EFFORT_LEVEL").ok();
        std::env::remove_var("CLAUDE_CODE_EFFORT_LEVEL");
        std::fs::write(
            dir.join("settings.json"),
            "\u{feff}{\"model\":\"claude-sonnet-5-6\",\"effortLevel\":\"xhigh\"}",
        )
        .unwrap();

        let (_, current) = build_claude_model_catalog();
        assert_eq!(current.as_deref(), Some("claude-sonnet-5-6"));
        assert_eq!(claude_config_effort().as_deref(), Some("xhigh"));

        match prev_effort {
            Some(v) => std::env::set_var("CLAUDE_CODE_EFFORT_LEVEL", v),
            None => std::env::remove_var("CLAUDE_CODE_EFFORT_LEVEL"),
        }
        restore_claude_config(dir, prev);
    }
}

/// 真机验收：探测残渣与思考档位这两类「效果对不对」的改动，单测只能证明 flag 拼进了命令行，
/// 证明不了 CLI 真的照做（spec 第 15 条）。这里断言可证伪的量：探测前后的会话文件数、
/// 同一 prompt 下 thinking 块的个数。
#[cfg(test)]
mod live_probe_hygiene_tests {
    use super::*;
    use crate::spawn::{resolve_binary, spawn_agent, stream_json_user_line, write_probe_stdin};

    /// claude 把会话落在 `~/.claude/projects/<cwd 编码>/<session-id>.jsonl`。
    /// 编码规则：cwd 里每个**非字母数字**字符逐个换成 `-`（不折叠连续分隔符）。
    /// 本机核验：`C:\Users\11028\AppData\Roaming\com.zmair.kivio\chat-workspaces\__global__`
    /// → `C--Users-11028-AppData-Roaming-com-zmair-kivio-chat-workspaces---global--`。
    fn claude_project_dir_for(cwd: &Path) -> PathBuf {
        let encoded: String = cwd
            .to_string_lossy()
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
            .collect();
        claude_config_dir()
            .expect("claude config dir")
            .join("projects")
            .join(encoded)
    }

    fn count_session_files(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| {
                        e.path()
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    /// 起一次探测子进程，读到 `system/init` 后**再多活 5 秒**才收尾。
    ///
    /// 那 5 秒是关键：CLI 是在处理完第一条用户消息之后才把会话写盘的（本机实测 init 约
    /// 3.3s 到达、写盘还要再晚一点）。生产代码读到 init 就立刻 kill，往往抢在写盘之前，
    /// 于是残渣是**概率性**出现的 —— 若不加这段等待，对照组可能一个文件都不落，测试就
    /// 变成了一条永远绿的假验证。
    async fn probe_once(bin: &Path, cwd: &Path, ephemeral: bool) -> bool {
        let def = get_agent_def("claude").expect("claude def");
        let base = (def.build_args)(
            &RuntimeContext {
                extra_allowed_dirs: Vec::new(),
                resume_session_id: None,
                new_session_id: Some(Uuid::new_v4().to_string()),
                include_partial_messages: false,
            },
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: None,
            },
            None,
        );
        let args = if ephemeral {
            crate::providers::claude::ephemeral_probe_args(&base)
        } else {
            base
        };
        let Ok(mut spawned) =
            spawn_agent(def, bin, &args, cwd, &std::collections::HashMap::new()).await
        else {
            return false;
        };
        if write_probe_stdin(&mut spawned.child).await.is_err() {
            return false;
        }
        let got_init = read_claude_init_value(&mut spawned.child, Duration::from_secs(30))
            .await
            .is_some();
        tokio::time::sleep(Duration::from_secs(5)).await;
        let _ = spawned.child.start_kill();
        let _ = spawned.child.wait().await;
        // 给 CLI 收尾写盘留一点时间。
        tokio::time::sleep(Duration::from_millis(1500)).await;
        got_init
    }

    /// **探测不得在用户的 claude 会话列表里留下空壳会话。**
    /// 对照组（不带 flag）必须真的落一个文件，否则这条测试证明不了任何事。
    #[tokio::test]
    #[ignore = "spawns the real claude CLI and inspects ~/.claude/projects"]
    async fn live_probe_leaves_no_shell_session() {
        let def = get_agent_def("claude").expect("claude def");
        let Some(bin) = resolve_binary(def).await else {
            eprintln!("skip: claude 不在 PATH 上");
            return;
        };

        let cwd = std::env::temp_dir().join(format!(
            "kivio-probe-hygiene-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&cwd).unwrap();
        let project_dir = claude_project_dir_for(&cwd);
        eprintln!("探测 cwd      : {}", cwd.display());
        eprintln!("会话落盘目录  : {}", project_dir.display());

        // 对照组：不带 --no-session-persistence。
        if !probe_once(&bin, &cwd, false).await {
            eprintln!(
                "skip: 探测没能拿到 system/init（未登录 / 网络问题？先手动跑一次 `claude -p hi`）"
            );
            let _ = std::fs::remove_dir_all(&cwd);
            return;
        }
        let baseline = count_session_files(&project_dir);
        eprintln!("不带 flag 探测一次后：{baseline} 个会话文件");
        assert!(
            baseline >= 1,
            "对照组没落下任何会话文件，这条测试无法证伪 —— 要么 claude 改了落盘时机，\
             要么等待时间不够。看 {}",
            project_dir.display()
        );

        // 实验组：带上 flag，文件数**不得增加**。
        assert!(
            probe_once(&bin, &cwd, true).await,
            "带 --no-session-persistence 后探测拿不到 init 了 —— 这个 flag 不能用"
        );
        let after = count_session_files(&project_dir);
        eprintln!("带 flag 再探一次后：{after} 个会话文件");
        assert_eq!(
            after, baseline,
            "带了 --no-session-persistence 还是落了会话文件（{baseline} → {after}）"
        );

        let _ = std::fs::remove_dir_all(&project_dir);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// 跑完一整轮，返回 assistant 帧里 `thinking` 块的个数（`None` = 这一轮没跑起来）。
    async fn count_thinking_blocks(bin: &Path, cwd: &Path, reasoning: Option<&str>) -> Option<u32> {
        use tokio::io::AsyncBufReadExt;

        let def = get_agent_def("claude").expect("claude def");
        let args = crate::providers::claude::ephemeral_probe_args(&(def.build_args)(
            &RuntimeContext {
                extra_allowed_dirs: Vec::new(),
                resume_session_id: None,
                new_session_id: Some(Uuid::new_v4().to_string()),
                include_partial_messages: false,
            },
            &RuntimeBuildOptions {
                model: None,
                reasoning: reasoning.map(str::to_string),
                sandbox: None,
            },
            None,
        ));
        eprintln!("  args: {}", args.join(" "));
        let mut spawned = spawn_agent(def, bin, &args, cwd, &std::collections::HashMap::new())
            .await
            .ok()?;
        // 一道需要推导的题：思考开着时模型基本一定会思考，关掉后必须一个块都没有。
        let prompt = "A bat and a ball cost 1.10 in total. The bat costs 1.00 more than the ball. \
                      How much does the ball cost? Think it through carefully before answering.";
        {
            use tokio::io::AsyncWriteExt;
            let mut stdin = spawned.child.stdin.take()?;
            stdin
                .write_all(stream_json_user_line(prompt, &[]).ok()?.as_bytes())
                .await
                .ok()?;
        }
        let stdout = spawned.child.stdout.take()?;
        let mut reader = tokio::io::BufReader::new(stdout).lines();
        let mut thinking = 0u32;
        let mut ok = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(240);
        while tokio::time::Instant::now() < deadline {
            let line = match tokio::time::timeout(Duration::from_secs(5), reader.next_line()).await
            {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) | Ok(Err(_)) => break,
                Err(_) => continue,
            };
            let Some(value) = parse_json_line(&line) else {
                continue;
            };
            match value.get("type").and_then(|v| v.as_str()) {
                Some("assistant") => {
                    if let Some(blocks) =
                        value.pointer("/message/content").and_then(|v| v.as_array())
                    {
                        thinking += blocks
                            .iter()
                            .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("thinking"))
                            .count() as u32;
                    }
                }
                Some("result") => {
                    ok = value.get("is_error").and_then(|v| v.as_bool()) != Some(true);
                    if !ok {
                        eprintln!(
                            "  result 报错：{}",
                            value.get("result").unwrap_or(&Value::Null)
                        );
                    }
                    break;
                }
                _ => {}
            }
        }
        let _ = spawned.child.start_kill();
        let _ = spawned.child.wait().await;
        ok.then_some(thinking)
    }

    /// **「关闭思考」这一档必须真的关掉思考。** 单测只能证明 `--thinking disabled` 拼进了
    /// 命令行；这条断言同一 prompt 下 thinking 块个数从「有」变成 0。
    #[tokio::test]
    #[ignore = "spawns the real claude CLI and burns two full turns"]
    async fn live_thinking_off_really_stops_thinking() {
        let def = get_agent_def("claude").expect("claude def");
        let Some(bin) = resolve_binary(def).await else {
            eprintln!("skip: claude 不在 PATH 上");
            return;
        };
        let cwd = std::env::temp_dir();

        eprintln!("--- 档位 high（对照组）---");
        let Some(with_thinking) = count_thinking_blocks(&bin, &cwd, Some("high")).await else {
            eprintln!("skip: 对照组这一轮没跑成（未登录 / 网络问题？）");
            return;
        };
        eprintln!("--- 档位 off ---");
        let Some(without) = count_thinking_blocks(&bin, &cwd, Some("off")).await else {
            eprintln!("skip: off 这一轮没跑成（未登录 / 网络问题？）");
            return;
        };
        eprintln!("thinking 块个数：high={with_thinking} off={without}");
        assert!(
            with_thinking > 0,
            "对照组一个 thinking 块都没有，这条测试无法证伪（换个更需要推导的 prompt）"
        );
        assert_eq!(without, 0, "选了「关闭思考」却仍在思考");
    }

    /// `--effort ultracode` 必须被 CLI 认下来。判据是**可证伪的**：CLI 对认不出的
    /// `--effort` 会在 stderr 打 `Warning: Unknown --effort value …` 然后按默认档跑，
    /// 所以「胡编的值有这句 warning、ultracode 没有」就证明了它是合法取值。
    #[tokio::test]
    #[ignore = "spawns the real claude CLI"]
    async fn live_ultracode_is_a_recognized_effort_value() {
        let def = get_agent_def("claude").expect("claude def");
        let Some(bin) = resolve_binary(def).await else {
            eprintln!("skip: claude 不在 PATH 上");
            return;
        };

        async fn stderr_of(bin: &Path, effort: &str) -> String {
            let out = crate::spawn::cli_command(bin)
                .args(["-p", "--effort", effort, "--no-session-persistence"])
                .current_dir(std::env::temp_dir())
                .stdin(std::process::Stdio::null())
                .output()
                .await;
            out.map(|o| String::from_utf8_lossy(&o.stderr).to_string())
                .unwrap_or_default()
        }

        let bogus = stderr_of(&bin, "totallybogus").await;
        eprintln!("bogus stderr: {}", bogus.trim());
        if !bogus.to_lowercase().contains("unknown --effort value") {
            eprintln!("skip: CLI 不再打这句 warning，判据失效——换判据前别改结论");
            return;
        }
        let ultracode = stderr_of(&bin, "ultracode").await;
        eprintln!("ultracode stderr: {}", ultracode.trim());
        assert!(
            !ultracode.to_lowercase().contains("unknown --effort value"),
            "CLI 不认 `--effort ultracode` 了，这一档会静默降级成默认档"
        );
    }
}
