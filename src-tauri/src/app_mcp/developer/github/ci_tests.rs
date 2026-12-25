use super::*;
use crate::{
    bots::{peer, types::BotCreateInput, Bots},
    chat::{
        agent::loop_::tests::{test_provider, MockModelServer, MockResponse},
        commands::catalog::{create_chat_conversation_configured, ConversationLaunch},
        orchestration::credential_grant,
        repository::ConversationRepository,
        storage::load_conversation,
    },
    state::AppState,
};

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn set_pr(root: &Path, head: &str, checks: &str) {
    let data = json!({"data":{"repository":{"pullRequest":{
        "number":42, "title":"App", "state":"OPEN", "headRefOid":head,
        "commits":{"nodes":[{"commit":{"oid":head,"statusCheckRollup":{"state":checks}}}]}
    }}}});
    std::fs::write(root.join("watch.json"), data.to_string()).unwrap();
}

fn host(root: &Path, server: &str) -> AppHandle {
    let app = AppHandle::new(root.join("app"));
    let mut settings = crate::settings::Settings::default();
    let mut provider = test_provider(server);
    provider.enabled_models = vec!["gpt-test".into()];
    settings.default_models.chat.provider_id = provider.id.clone();
    settings.default_models.chat.model = "gpt-test".into();
    settings.providers = vec![provider];
    app.manage(AppState::new_headless(settings, root.join("usage")));
    app.manage(ConversationRepository::default());
    app.manage(crate::scheduled_tasks::ScheduledTasks::load(root.join("scheduled_tasks")).unwrap());
    app.manage(crate::im::ImGateway::load(root.join("im")).unwrap());
    app.manage(OrchestrationQueue::load(&root.join("queue")).unwrap());
    app.manage(Bots::load(root.join("bots")).unwrap());
    app.manage(crate::app_mcp::KivioServer::default());
    app
}

#[tokio::test]
async fn ci_bot_reconciles_duplicate_failure_and_returns_to_original_thread() {
    // The fake gh must never affect tests running concurrently in this process.
    let test = "app_mcp::developer::github::watch::ci_tests::ci_bot_reconciles_duplicate_failure_and_returns_to_original_thread";
    let Ok(dir) = std::env::var("KIVIO_CI_TEST_CHILD") else {
        let fixture = super::super::tests::Fixture::new();
        let root = fixture.directory.path();
        std::fs::copy(
            &fixture.repository.gh,
            root.join(format!("gh{}", std::env::consts::EXE_SUFFIX)),
        )
        .unwrap();
        let path = std::env::join_paths(
            std::iter::once(root.to_path_buf())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env("PATH", path)
            .env("KIVIO_CI_TEST_CHILD", root)
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    };
    let root = Path::new(&dir);
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "-q"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/owner/project.git",
        ],
    ] {
        assert!(std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
    }
    let answer = |text: &str| {
        MockResponse::Sse(vec![
            json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]}).to_string(),
            "[DONE]".into(),
        ])
    };
    let server = MockModelServer::start(vec![
        answer("CI report build failed"),
        answer("CI result received"),
    ]);
    let app = host(root, &server.base_url);
    let bot = app
        .state::<Bots>()
        .store
        .create_bot(BotCreateInput {
            name: "CI Bot".into(),
            ..Default::default()
        })
        .unwrap()
        .0;
    let thread = create_chat_conversation_configured(
        &app,
        app.state::<AppState>().inner(),
        None,
        None,
        None,
        None,
        None,
        None,
        false,
        Some(ConversationLaunch {
            id: format!("conv_{}", uuid::Uuid::new_v4()),
            title: "CI test".into(),
            runtime: Some(Default::default()),
            thinking_level: None,
            cwd: Some(repo.to_string_lossy().into_owned()),
            worktree: None,
            bot_id: None,
        }),
    )
    .await
    .unwrap();
    let grant = credential_grant(&app, &thread.id).unwrap();
    let repository = Repository::resolve(&repo).await.unwrap();
    let state_dir = state_directory(&app).unwrap();
    let ctx = Context {
        cwd: &repo,
        state_dir: &state_dir,
        conversation_id: &thread.id,
        project_id: None,
    };
    let path = state_dir.join(WATCH_FILE);
    let read = || load_json::<Vec<Watch>>(&path).unwrap().remove(0);
    set_pr(&repo, SHA, "PENDING");
    change(
        &app,
        DeveloperTool::PullRequestWatch,
        &ctx,
        &repository,
        Some(&grant),
        &json!({"number":42,"until":"merged"}),
        Some(Some(bot.id.clone())),
    )
    .await
    .unwrap();
    let old = read();
    set_pr(&repo, SHA, "FAILURE");
    let (a, b) = tokio::join!(poll(&app, &path, old.clone()), poll(&app, &path, old));
    a.unwrap();
    b.unwrap();
    let key = ci_key(&read()).unwrap();
    let request = peer::ci_request(&app.state::<Bots>().store, &key)
        .unwrap()
        .unwrap();
    set_pr(&repo, &"b".repeat(40), "FAILURE");
    assert!(peer::check_ci_delivery(&app, &request).await.is_err());
    set_pr(&repo, SHA, "SUCCESS");
    assert!(peer::check_ci_delivery(&app, &request).await.is_err());
    set_pr(&repo, SHA, "FAILURE");
    drop(app);
    let app = host(root, &server.base_url);
    poll(&app, &path, read()).await.unwrap();
    let bots = app.state::<Bots>();
    assert_eq!(
        peer::ci_request(&bots.store, &key).unwrap().as_deref(),
        Some(request.as_str())
    );
    assert!(peer::check_ci_delivery(&app, &request).await.is_ok());
    peer::spawn_delivery_worker(app.clone());
    let home = bots
        .store
        .get_bot(&bot.id)
        .unwrap()
        .home_conversation_id
        .unwrap();
    for _ in 0..120 {
        let status = peer::peer_request_status(&bots.store, &request)
            .unwrap()
            .unwrap();
        if status.phase == "completed" {
            break;
        }
        assert!(
            !matches!(status.phase.as_str(), "failed" | "reply_failed"),
            "{status:?}"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let status = peer::peer_request_status(&bots.store, &request)
        .unwrap()
        .unwrap();
    assert_eq!(status.phase, "completed", "{status:?}");
    let received = load_conversation(&app, &home).unwrap();
    assert_eq!(
        received
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .count(),
        1
    );
    assert!(received.messages.iter().any(|m| m.id == request
        && m.content.contains(SHA)
        && m.content.contains("actions/runs/18")));
    let source = load_conversation(&app, &thread.id).unwrap();
    assert!(source.messages.iter().any(|m| m.role == "user"
        && m.content.contains(SHA)
        && m.content.contains("CI report build failed")));
    assert!(source
        .messages
        .iter()
        .any(|m| m.role == "assistant" && m.content.contains("CI result received")));
    poll(&app, &path, read()).await.unwrap();
    let (_, links) =
        crate::app_mcp::load_linked_pull_requests(&app, &thread.id, Some(repo.to_str().unwrap()))
            .await
            .unwrap();
    let ci = links[0].ci.as_ref().unwrap();
    assert_eq!(ci.phase, "completed");
    assert_eq!(ci.request_id.as_deref(), Some(request.as_str()));
    stop(&ctx, &repository, &[42]).await.unwrap();
    assert!(peer::check_ci_delivery(&app, &request).await.is_err());
}
