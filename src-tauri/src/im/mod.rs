//! Host assembly glue bridging `kivio-im` to Kivio's runtime services.
//!
//! All IM domain logic, storage (`im.sqlite`), private credential files (`im/credentials/*.json`),
//! protocol routing, and all 13 platform adapters live in the standalone `kivio-im` workspace crate.
//! This module only implements [`ImBotHost`], re-exports the crate's public paths for existing
//! callers, and adapts host lifecycle hooks and IPC commands.

pub mod commands;

pub mod adapters {
    #[cfg(target_os = "macos")]
    pub mod imessage {
        pub async fn test_without_prompt() -> kivio_im::types::ImTestResult {
            kivio_im::adapters::imessage::test_without_prompt(crate::app_data::product_name()).await
        }
    }
}

pub use kivio_im::{
    credentials, format, router, store, t2i, types, ImBotHost, ImGateway, IM_CHANGED_EVENT,
};

use std::path::PathBuf;
use std::sync::Arc;

use kivio_im::{BoxFuture, ImBotInfo, ImSendOutcome, ImSendRequest, ImTurnLease, WsStream};
use tokio_tungstenite::tungstenite::{
    handshake::client::Response as WsResponse, http::Request as WsRequest, Error as WsError,
};

use crate::chat::protocol::ChatProtocolEvent;
use crate::host::{AppHandle, Emitter, Manager, Runtime};
use crate::state::AppState;

/// Platform-supplied download and webhook URLs must stay on their validated host.
static UNREDIRECTED_HTTP: crate::network_proxy::SharedHttp =
    crate::network_proxy::SharedHttp::live(|| {
        let builder = crate::network_proxy::client_builder();
        #[cfg(test)]
        let builder = builder.no_proxy();
        builder
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build IM HTTP client without redirects")
    });

pub(crate) struct HostImBotHost {
    app: AppHandle,
}

impl HostImBotHost {
    pub(crate) fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

pub(crate) fn host_arc(app: &AppHandle) -> Arc<dyn ImBotHost> {
    Arc::new(HostImBotHost::new(app.clone()))
}

impl ImBotHost for HostImBotHost {
    fn product_name(&self) -> &str {
        crate::app_data::product_name()
    }

    fn runtime_handle(&self) -> tokio::runtime::Handle {
        crate::host::ensure_async_runtime().handle().clone()
    }

    fn http_client(&self) -> reqwest::Client {
        self.app.state::<AppState>().http()
    }

    fn http_client_builder(&self) -> reqwest::ClientBuilder {
        crate::network_proxy::client_builder()
    }

    fn unredirected_http_client(&self) -> reqwest::Client {
        UNREDIRECTED_HTTP.get()
    }

    fn connect_websocket(
        &self,
        request: WsRequest<()>,
    ) -> BoxFuture<'static, Result<(WsStream, WsResponse), WsError>> {
        Box::pin(crate::network_proxy::connect_websocket(request))
    }

    fn emit_im_changed(&self, snapshot: &types::ImSnapshot) {
        let _ = self.app.emit(IM_CHANGED_EVENT, snapshot);
    }

    fn get_bot(&self, bot_id: &str) -> Result<ImBotInfo, String> {
        let Some(service) = crate::bots::try_service(&self.app) else {
            return Err("Bot 服务尚未初始化".into());
        };
        let bot = service.store.get_bot(bot_id)?;
        let inbox_dir = service
            .store
            .bot_home_dir_by_id(bot_id)
            .ok()
            .map(|dir| dir.join("inbox").join("im"));
        Ok(ImBotInfo {
            id: bot.id,
            name: bot.name,
            paused: bot.paused,
            inbox_dir,
        })
    }

    fn ensure_home_conversation<'a>(
        &'a self,
        bot_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let conv = crate::bots::ensure_home_conversation(&self.app, bot_id).await?;
            Ok(conv.id)
        })
    }

    fn create_bot_topic_conversation<'a>(
        &'a self,
        bot_id: &'a str,
        title: Option<String>,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let conv = crate::bots::create_bot_topic_conversation(&self.app, bot_id, title).await?;
            Ok(conv.id)
        })
    }

    fn is_valid_external_topic(&self, bot_id: &str, conversation_id: &str) -> bool {
        crate::chat::storage::load_conversation(&self.app, conversation_id).is_ok_and(|conv| {
            !conv.archived
                && conv.bot_id.as_deref() == Some(bot_id)
                && !crate::bots::is_bot_home_conversation(&self.app, &conv)
        })
    }

    fn conversation_attachments_dir(&self, conversation_id: &str) -> Option<PathBuf> {
        crate::chat::storage::conversation_attachments_path(&self.app, conversation_id).ok()
    }

    fn send_im_user_message_when_idle<'a>(
        &'a self,
        request: ImSendRequest,
        on_acquired: Box<dyn FnOnce() -> Option<ImTurnLease> + Send + 'a>,
    ) -> BoxFuture<'a, Result<ImSendOutcome, String>> {
        Box::pin(async move {
            let outcome = crate::chat::commands::send::send_im_user_message_when_idle(
                &self.app,
                &request.conversation_id,
                request.content,
                request.attachments,
                request.isolated_thread,
                request.cancelled,
                on_acquired,
            )
            .await?;
            Ok(match outcome {
                crate::chat::commands::send::ImSendOutcome::Sent {
                    reply_text,
                    artifacts,
                } => ImSendOutcome::Sent {
                    reply_text,
                    artifacts,
                },
                crate::chat::commands::send::ImSendOutcome::Cancelled => ImSendOutcome::Cancelled,
                crate::chat::commands::send::ImSendOutcome::Interrupted => {
                    ImSendOutcome::Interrupted
                }
            })
        })
    }

    fn respond_tool_approval(&self, interaction_id: &str, approved: bool, always: bool) -> bool {
        let state = self.app.state::<AppState>();
        let ok = state.chat_interactions().respond_tool_approval(
            interaction_id,
            crate::chat::interaction_state::ToolApprovalOutcome {
                approved,
                permission_mode: None,
                always: approved && always,
            },
            approved && always,
        );
        if ok {
            crate::chat::protocol::withdraw_tool_approval(&self.app, interaction_id);
        }
        ok
    }

    fn active_send_reservation(&self, conversation_id: &str) -> Option<String> {
        self.app
            .state::<AppState>()
            .chat_runtime()
            .active_send_reservation(conversation_id)
    }

    fn cancel_reserved_stream<'a>(
        &'a self,
        conversation_id: &'a str,
        reservation_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(crate::chat::commands::interaction::cancel_reserved_stream(
            &self.app,
            conversation_id,
            reservation_id,
        ))
    }

    fn stt_providers(&self) -> Vec<crate::settings::ModelProvider> {
        self.app
            .state::<AppState>()
            .settings_read()
            .providers
            .clone()
    }

    fn http_client_for_provider(
        &self,
        provider: &crate::settings::ModelProvider,
    ) -> reqwest::Client {
        self.app.state::<AppState>().client_for(provider)
    }

    fn render_html_card_png<'a>(
        &'a self,
        html: &'a str,
        width: u32,
    ) -> BoxFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(crate::html_render::render_html_card_png(
            &self.app, html, width,
        ))
    }
}

// ===== Cross-Domain Hooks (Called by lib.rs, daemon.rs, host/lifecycle.rs, protocol.rs, bots, scheduled_tasks, state) =====

pub fn start_all(app: &AppHandle) {
    if let Some(gw) = app.try_state::<ImGateway>() {
        gw.start_all(&host_arc(app));
    }
}

pub fn shutdown(app: &AppHandle) {
    if let Some(gw) = app.try_state::<ImGateway>() {
        gw.shutdown_all();
    }
}

pub fn observe_protocol<R: Runtime>(app: &AppHandle<R>, event: &ChatProtocolEvent) {
    if let Some(gw) = app.try_state::<ImGateway>() {
        gw.observe_protocol(event);
    }
}

pub fn on_bot_pause_changed(app: &AppHandle, bot_id: &str) {
    if let Some(gw) = app.try_state::<ImGateway>() {
        gw.on_bot_pause_changed(&host_arc(app), bot_id);
    }
}

pub fn on_bot_deleted(app: &AppHandle, bot_id: &str) {
    if let Some(gw) = app.try_state::<ImGateway>() {
        let host = HostImBotHost::new(app.clone());
        gw.on_bot_deleted(&host, bot_id);
    }
}

pub fn notify_proactive_for_bot(app: &AppHandle, bot_id: &str, title: &str, body: &str) {
    if let Some(gw) = app.try_state::<ImGateway>() {
        gw.notify_proactive_for_bot(&host_arc(app), bot_id, title, body);
    }
}

pub(crate) fn push_qq_bot_text(app: &AppHandle, bot_id: &str, message: String) {
    if let Some(gw) = app.try_state::<ImGateway>() {
        gw.push_qq_bot_text(&host_arc(app), bot_id, message);
    }
}

pub fn on_network_proxy_changed(app: &AppHandle) {
    if let Some(gw) = app.try_state::<ImGateway>() {
        gw.reconcile_network_channels(&host_arc(app));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::chat::commands::send::{
        im_turn_outcome, im_turn_outcome_with_outputs, ImSendOutcome as ChatImSendOutcome,
    };

    fn im_reply(
        text: &str,
        artifacts: serde_json::Value,
        tools: serde_json::Value,
    ) -> Result<ChatImSendOutcome, String> {
        im_turn_outcome(
            &json!({"conversation":{"messages":[
                {"id":"previous","role":"assistant","artifacts":[{"name":"private.txt","mime_type":"text/plain","data_url":"data:text/plain;base64,b2xk"}]},
                {"id":"question","role":"user","content":"send"},
                {"id":"answer","role":"assistant","content":text,"artifacts":artifacts,"tool_calls":tools},
                {"id":"next","role":"user","content":"later"}
            ]}}),
            "question",
            |_| panic!("unexpected artifact lookup"),
        )
    }

    #[test]
    fn only_user_facing_markdown_links_select_output_files() {
        let file = |id: &str| json!({"id": id, "name": "a.pdf", "mime_type":"application/pdf","data_url":""});
        let tools = json!([
            {"name":"write","status":"success","artifacts":[file("art_draft"),file("art_final"),file("art_code")]},
            {"name":"present_artifacts","source":"native","status":"success",
                "structured_content":{"type":"artifact_presentation","mode":"prepare","artifactIds":["art_skip", "art_report"]},
                "artifacts":[file("art_skip"),file("art_report")]}
        ]);
        let text = "~~~md\n[样例](artifact:art_code)\n~~~\n[文档](https://example.org/?example=artifact:art_draft)\n[报告](artifact:art_report)\n[成品](artifact:art_final)";
        let ChatImSendOutcome::Sent { artifacts, .. } = im_reply(text, json!([]), tools).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            artifacts
                .iter()
                .map(|a| a.id.as_deref().unwrap())
                .collect::<Vec<_>>(),
            ["art_report", "art_final"]
        );
    }

    #[test]
    fn completed_turn_delivers_linked_files_from_its_own_output_directory() {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("im-output-question");
        std::fs::create_dir(&output).unwrap();
        let image = output.join("chart.png");
        let report = output.join("report final.pdf");
        let draft = output.join("draft.txt");
        let previous = root.path().join("private.pdf");
        std::fs::write(&image, include_bytes!("../../icons/32x32.png")).unwrap();
        std::fs::write(&report, b"%PDF-1.4").unwrap();
        std::fs::write(&draft, b"unlinked").unwrap();
        std::fs::write(&previous, b"private").unwrap();
        let url = |path: &std::path::Path| url::Url::from_file_path(path).unwrap();
        let reply = json!({"conversation":{"messages":[
            {"id":"question","role":"user"},
            {"id":"answer","role":"assistant","content":format!(
                "完成。\n![图片]({})\n[报告]({})\n[历史文件]({})",
                url(&image), url(&report).path(), url(&previous)
            )}
        ]}});
        let base = im_turn_outcome(&reply, "question", |_| None).unwrap();
        assert!(matches!(base, ChatImSendOutcome::Sent { artifacts, .. } if artifacts.is_empty()));
        let ChatImSendOutcome::Sent {
            reply_text,
            artifacts,
        } = im_turn_outcome_with_outputs(&reply, "question", Some(&output), |_| {
            panic!("unexpected history lookup")
        })
        .unwrap()
        else {
            panic!("expected a completed reply")
        };
        assert_eq!(
            artifacts
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>(),
            ["chart.png", "report final.pdf"],
        );
        assert_eq!(artifacts[0].mime_type, "image/png");
        assert_eq!(artifacts[1].mime_type, "application/pdf");
        assert!(!reply_text.contains("file:"));
        assert!(!reply_text.contains("chart.png"));
        assert!(!reply_text.contains("report final.pdf"));
    }

    #[test]
    fn cli_user_messages_survive_an_empty_answer_and_are_not_repeated() {
        let message = |server: &str, text: &str| {
            json!({"name":"send_to_user","source":"mcp",
            "server_id":server,"status":"success","structured_content":{"kivioMessage":text}})
        };
        let tools = json!([
            message("Kivio-server", "报告已生成"),
            message("third-party", "ignore")
        ]);
        for (text, expected) in [
            ("", "报告已生成"),
            ("报告已生成", "报告已生成"),
            ("NO_REPLY", "NO_REPLY"),
        ] {
            let ChatImSendOutcome::Sent { reply_text, .. } =
                im_reply(text, json!([]), tools.clone()).unwrap()
            else {
                panic!()
            };
            assert_eq!(reply_text, expected);
        }
    }

    #[test]
    fn file_links_do_not_make_duplicate_cli_captions_look_different() {
        let tools = json!([
            {"name":"send_to_user","source":"mcp","server_id":"Kivio-server","status":"success",
             "structured_content":{"kivioMessage":"报告已生成"}},
            {"name":"write","status":"success","artifacts":[{"id":"art_doc","name":"报告.pdf","mime_type":"application/pdf","data_url":""}]},
            {"name":"mixer_generate_image","source":"mcp","status":"success","artifacts":[{"id":"art_spoof","name":"unrequested.png","mime_type":"image/png","data_url":""}]}
        ]);
        let ChatImSendOutcome::Sent {
            reply_text,
            artifacts,
        } = im_reply("报告已生成 [文件](artifact:art_doc)", json!([]), tools).unwrap()
        else {
            panic!()
        };
        assert_eq!(reply_text, "报告已生成");
        assert_eq!(artifacts.len(), 1);
    }

    #[test]
    fn preview_of_a_prior_read_must_go_through_the_conversation_resolver() {
        let file = json!({"id":"art_old","name":"private.txt","mime_type":"text/plain","data_url":"data:text/plain;base64,b2xk"});
        let reply = json!({"conversation":{"messages":[
            {"id":"question","role":"user","content":"send"},
            {"id":"answer","role":"assistant","content":"", "tool_calls":[
                {"name":"read","source":"native","status":"success","artifacts":[file]},
                {"name":"present_artifacts","source":"native","status":"success",
                 "structured_content":{"type":"artifact_presentation","mode":"preview","artifactIds":["art_old"],"caption":"旧报告"}},
                {"name":"present_artifacts","source":"native","status":"success",
                 "structured_content":{"type":"artifact_presentation","mode":"prepare","artifactIds":["art_skip"],"caption":"未选草稿"}}
            ]}
        ]}});
        for isolated in [false, true] {
            let ChatImSendOutcome::Sent {
                reply_text,
                artifacts,
            } = im_turn_outcome(&reply, "question", |id| {
                assert_eq!(id, "art_old");
                isolated.then(|| serde_json::from_value(file.clone()).unwrap())
            })
            .unwrap()
            else {
                panic!()
            };
            assert_eq!(artifacts.len(), usize::from(isolated));
            assert_eq!(reply_text.contains("无法在当前会话中读取"), !isolated);
            assert!(reply_text.contains("旧报告"));
            assert!(!reply_text.contains("未选草稿"));
        }
    }

    #[test]
    fn only_the_selected_reply_and_deliberately_presented_files_can_leave_chat() {
        let file = |id: &str| json!({"id": id, "name": "a.pdf", "mime_type": "application/pdf", "data_url":""});
        let mut reply = json!({"conversation":{"group_selections":{"g":"winner"},"messages":[
            {"id":"question","role":"user","group_id":"g"},
            {"id":"other","role":"assistant","group_id":"g","content":"another answer","artifacts":[file("art_other")]},
            {"id":"winner","role":"assistant","group_id":"g","content":"","artifacts":[file("art_final")]}
        ]}});
        let outcome = |reply: &serde_json::Value| {
            im_turn_outcome(reply, "question", |_| panic!("unexpected history lookup")).unwrap()
        };
        let ChatImSendOutcome::Sent {
            reply_text,
            artifacts,
        } = outcome(&reply)
        else {
            panic!()
        };
        assert_eq!(reply_text, "");
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].id.as_deref(), Some("art_final"));
        reply["conversation"]["messages"][0]["stream_outcome"] = json!("interrupted");
        assert!(matches!(outcome(&reply), ChatImSendOutcome::Interrupted));
        let tools = json!([
            {"name":"write","status":"success","artifacts":[file("art_draft"),file("art_done")]},
            {"name":"read","status":"success","artifacts":[file("art_input")]},
            {"name":"mixer_generate_image","status":"error","artifacts":[file("art_err")]},
            {"name":"other","status":"success","artifacts":[file("art_second")]},
            {"name":"present_artifacts","source":"native","status":"success",
              "structured_content":{"type":"artifact_presentation","artifactIds":["art_second"]}},
            {"name":"present_artifacts","source":"mcp","status":"success",
              "structured_content":{"type":"artifact_presentation","artifactIds":["art_prior"]}}
        ]);
        let ChatImSendOutcome::Sent { artifacts, .. } = im_reply(
            "这里是[成品](artifact:art_done) 和代码样例 `[草稿](artifact:art_draft)`",
            json!([]),
            tools,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            artifacts
                .iter()
                .map(|a| a.id.as_deref().unwrap())
                .collect::<Vec<_>>(),
            ["art_done", "art_second"]
        );
    }
}
