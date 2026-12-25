//! Host-side development operations. Full control requires a verified device
//! key (or local admin). A browser cookie never conveys shell access.
use super::*;
use crate::dock::{fs, git, pull_requests, terminal};
use crate::kivio_link::auth::AuthSessionMethod;
use serde::Deserialize;

pub(in crate::remote_web) fn owner(session: &AuthenticatedEnvironmentSession) -> Option<&str> {
    if session.is_local_admin() && session.method == AuthSessionMethod::LocalAdminBearer {
        return Some("admin");
    }
    if session.method != AuthSessionMethod::Dpop
        || !session
            .scopes
            .iter()
            .any(|scope| scope == "environment:full")
    {
        return None;
    }
    session
        .proof_key_thumbprint
        .as_deref()
        .filter(|key| !key.is_empty())
}

// This enum is both the extra allowlist and the dispatcher. New commands
// cannot be routed by matching a prefix alone.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::remote_web) enum Command {
    DockFsCreate,
    DockFsWrite,
    DockFsMove,
    DockFsRename,
    DockFsDelete,
    DockGitInit,
    DockGitStage,
    DockGitStageAll,
    DockGitUnstage,
    DockGitUnstageAll,
    DockGitDiscard,
    DockGitDiscardAll,
    DockGitCommit,
    DockGitPush,
    DockGitPull,
    DockGitPublishReadiness,
    DockGitPublish,
    DockGitSwitchBranch,
    DockGitCreateBranch,
    DockGitAddToGitignore,
    DockPrCheckout,
    DockPrCreate,
    DockPrWatch,
    DockProjectPreview,
    ChatCreateConversationWorktree,
    ChatGenerateCommitMessage,
    DockTerminalCreate,
    DockTerminalRead,
    DockTerminalWrite,
    DockTerminalResize,
    DockTerminalClose,
}

impl Command {
    pub(in crate::remote_web) fn parse(cmd: &str) -> Option<Self> {
        if !cmd.starts_with("dock_")
            && !matches!(
                cmd,
                "chat_create_conversation_worktree" | "chat_generate_commit_message"
            )
        {
            return None;
        }
        Self::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(cmd))
            .ok()
    }

    pub(in crate::remote_web) fn requires_receipt(self) -> bool {
        !matches!(
            self,
            Self::DockTerminalRead
                | Self::DockTerminalWrite
                | Self::DockTerminalResize
                | Self::DockGitPublishReadiness
                | Self::DockProjectPreview
        )
    }

    pub(super) async fn dispatch(
        self,
        app: AppHandle,
        session: &AuthenticatedEnvironmentSession,
        cmd: &str,
        args: Value,
    ) -> ApiResult<RpcBody> {
        use Command::*;
        let owner = owner(session).ok_or_else(ApiError::forbidden)?;
        let check = app.clone();
        let name = cmd.to_owned();
        let (wd, args) = run_blocking(move || {
            let workdir = checked_workdir(&check, &name, &args, true)?;
            Ok((workdir, args))
        })
        .await?;
        let path = || req_arg::<String>(&args, "path", "path");
        match self {
            DockFsWrite => ok_result(
                fs::dock_fs_write(wd, path()?, req_arg(&args, "content", "content")?).await,
            ),
            DockFsCreate => {
                ok_result(fs::dock_fs_create(wd, path()?, req_arg(&args, "kind", "kind")?).await)
            }
            DockFsMove => ok_result(
                fs::dock_fs_move(
                    wd,
                    req_arg(&args, "fromPath", "from_path")?,
                    req_arg(&args, "toDir", "to_dir")?,
                )
                .await,
            ),
            DockFsRename => ok_result(
                fs::dock_fs_rename(
                    wd,
                    req_arg(&args, "fromPath", "from_path")?,
                    req_arg(&args, "toPath", "to_path")?,
                )
                .await,
            ),
            DockFsDelete => ok_result(fs::dock_fs_delete(wd, path()?).await),
            DockGitInit => {
                ok_result(git::dock_git_init(wd, opt_arg(&args, "branch", "branch")?).await)
            }
            DockGitStage => ok_result(git::dock_git_stage(wd, path()?).await),
            DockGitStageAll => ok_result(git::dock_git_stage_all(wd).await),
            DockGitUnstage => ok_result(git::dock_git_unstage(wd, path()?).await),
            DockGitUnstageAll => ok_result(git::dock_git_unstage_all(wd).await),
            DockGitDiscard => ok_result(
                git::dock_git_discard(wd, path()?, opt_arg(&args, "oldPath", "old_path")?).await,
            ),
            DockGitDiscardAll => ok_result(git::dock_git_discard_all(wd).await),
            DockGitCommit => {
                ok_result(git::dock_git_commit(wd, req_arg(&args, "message", "message")?).await)
            }
            DockGitPush => ok_result(git::dock_git_push(wd).await),
            DockGitPull => ok_result(git::dock_git_pull(wd).await),
            DockGitPublishReadiness => ok_result(git::dock_git_publish_readiness(wd).await),
            DockGitPublish => ok_result(
                git::dock_git_publish(
                    wd,
                    req_arg(&args, "repository", "repository")?,
                    req_arg(&args, "private", "private")?,
                )
                .await,
            ),
            DockGitSwitchBranch => ok_result(
                git::dock_git_switch_branch(wd, req_arg(&args, "branch", "branch")?).await,
            ),
            DockGitCreateBranch => ok_result(
                git::dock_git_create_branch(
                    wd,
                    req_arg(&args, "branch", "branch")?,
                    opt_arg(&args, "startPoint", "start_point")?,
                )
                .await,
            ),
            DockGitAddToGitignore => ok_result(git::dock_git_add_to_gitignore(wd, path()?).await),
            DockPrCheckout => ok_result(
                pull_requests::dock_pr_checkout(wd, req_arg(&args, "number", "number")?).await,
            ),
            DockPrCreate => ok_result(
                pull_requests::dock_pr_create(
                    wd,
                    req_arg(&args, "title", "title")?,
                    req_arg(&args, "body", "body")?,
                    req_arg(&args, "base", "base")?,
                    req_arg(&args, "draft", "draft")?,
                )
                .await,
            ),
            DockPrWatch => ok_result(
                crate::app_mcp::dock_pr_watch(
                    app,
                    wd,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "number", "number")?,
                    req_arg(&args, "watching", "watching")?,
                    req_arg(&args, "repository", "repository")?,
                    opt_arg(&args, "ciBotId", "ci_bot_id")?,
                )
                .await,
            ),
            DockProjectPreview => ok_result(
                crate::html_render::live::dock_project_preview(
                    app,
                    wd,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    req_arg(&args, "action", "action")?,
                )
                .await,
            ),
            ChatCreateConversationWorktree => ok_result(
                crate::chat::commands::worktree::chat_create_conversation_worktree(
                    app,
                    req_arg(&args, "conversationId", "conversation_id")?,
                    opt_arg(&args, "baseBranch", "base_branch")?,
                    opt_arg(&args, "repository", "repository")?,
                )
                .await,
            ),
            ChatGenerateCommitMessage => ok_result(
                crate::chat::commands::worktree::chat_generate_commit_message(
                    app.clone(),
                    app.state::<crate::state::AppState>(),
                    wd,
                    opt_arg(&args, "conversationId", "conversation_id")?,
                )
                .await,
            ),
            DockTerminalCreate | DockTerminalRead | DockTerminalWrite | DockTerminalResize
            | DockTerminalClose => {
                let service = app
                    .try_state::<Arc<terminal::TerminalService>>()
                    .ok_or_else(ApiError::forbidden)?
                    .inner()
                    .clone();
                let mut args = args;
                args["workdir"] = Value::String(wd);
                ok_result(terminal::remote_rpc(service, owner.to_owned(), cmd, &args).await)
            }
        }
    }
}

pub(super) async fn capabilities(
    app: AppHandle,
    session: &AuthenticatedEnvironmentSession,
    args: Value,
) -> ApiResult<RpcBody> {
    let terminal = app.try_state::<Arc<terminal::TerminalService>>().is_some();
    let granted = owner(session).is_some()
        && run_blocking(
            move || match checked_workdir(&app, "dock_capabilities", &args, true) {
                Ok(_) => Ok(true),
                Err(ApiError(StatusCode::FORBIDDEN, _)) => Ok(false),
                Err(err) => Err(err),
            },
        )
        .await?;
    ok_body(json!({
        "filePages": true, "projectPreview": granted,
        "fileWrite": granted, "gitWrite": granted, "pullRequestWrite": granted,
        "terminal": granted && terminal,
    }))
}

// Check both Git pointers. A directory name resembling a managed worktree,
// or a copied .git file pointing into another checkout, is not an authority.
fn linked_checkout(workdir: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let checkout = workdir
        .ancestors()
        .find(|dir| dir.join(".git").symlink_metadata().is_ok())?;
    let marker = checkout.join(".git");
    let pointer = |path: &Path| {
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 8192 {
            return None;
        }
        std::fs::read_to_string(path).ok()
    };
    let raw = pointer(&marker)?;
    let admin = checkout
        .join(raw.strip_prefix("gitdir:")?.trim())
        .canonicalize()
        .ok()?;
    let metadata = admin.parent()?.parent()?;
    if !metadata.ends_with(".git")
        || !admin.parent()?.ends_with("worktrees")
        || !roots.iter().any(|root| metadata.starts_with(root))
    {
        return None;
    }
    let reverse = pointer(&admin.join("gitdir"))?;
    (admin.join(reverse.trim()).canonicalize().ok()? == marker).then(|| checkout.to_path_buf())
}

pub(in crate::remote_web) fn checked_workdir(
    app: &AppHandle,
    cmd: &str,
    args: &Value,
    developer: bool,
) -> ApiResult<String> {
    use crate::chat::storage;
    // Resolve optional relative repository against the host-owned thread project.
    // Never substitute a client-supplied workdir.
    let raw: String = if cmd == "chat_create_conversation_worktree" {
        let id: String = req_arg(args, "conversationId", "conversation_id")?;
        let conversation =
            storage::load_conversation(app, &id).map_err(|_| ApiError::forbidden())?;
        let root = storage::resolve_conversation_project(app, &conversation)
            .map_err(|_| ApiError::forbidden())?
            .and_then(|project| project.root_path)
            .ok_or_else(ApiError::forbidden)?;
        let repository: Option<String> = opt_arg(args, "repository", "repository")?;
        git::worktree_repository(&root, repository.as_deref()).map_err(|_| ApiError::forbidden())?
    } else {
        req_arg(args, "workdir", "workdir")?
    };
    let workdir = Path::new(raw.trim());
    if !workdir.is_absolute() {
        return Err(ApiError::forbidden());
    }
    let workdir = workdir.canonicalize().map_err(|_| ApiError::forbidden())?;
    let data = data_root(app)?;
    if !workdir.is_dir() || workdir.starts_with(&data) || data.starts_with(&workdir) {
        return Err(ApiError::forbidden());
    }
    let roots: Vec<_> = storage::load_project_index(app)
        .map_err(|_| ApiError::internal())?
        .projects
        .into_iter()
        .filter_map(|p| p.root_path)
        .filter_map(|path| Path::new(&path).canonicalize().ok())
        .collect();
    let allowed = roots
        .iter()
        .find(|root| workdir.starts_with(root))
        .cloned()
        .or_else(|| {
            developer
                .then(|| linked_checkout(&workdir, &roots))
                .flatten()
        })
        .ok_or_else(ApiError::forbidden)?;
    let wd = workdir.to_str().ok_or_else(ApiError::forbidden)?;
    let git_operation =
        cmd.starts_with("dock_git_") || cmd.starts_with("dock_pr_") || cmd.starts_with("chat_");
    // Git searches parent directories. A registered subfolder cannot confer
    // access to its enclosing repository (notably stage/discard-all).
    let mut path_base = workdir.clone();
    if git_operation && Command::parse(cmd).is_some() {
        if let Some(repo) = git::discover_repo(wd).map_err(|_| ApiError::forbidden())? {
            path_base = Path::new(&repo)
                .canonicalize()
                .map_err(|_| ApiError::forbidden())?;
            if !path_base.starts_with(&allowed) || data.starts_with(&path_base) {
                return Err(ApiError::forbidden());
            }
        }
    }
    for key in [
        "path",
        "oldPath",
        "old_path",
        "fromPath",
        "from_path",
        "toPath",
        "to_path",
        "toDir",
        "to_dir",
    ] {
        if let Some(path) = args[key].as_str() {
            let normalized = path.trim().replace('\\', "/");
            let relative = Path::new(&normalized);
            if relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
            {
                return Err(ApiError::forbidden());
            }
            let target = path_base.join(relative);
            // For a new entry check its nearest existing parent as well.
            if let Some(existing) = target
                .ancestors()
                .find(|path| path.symlink_metadata().is_ok())
            {
                if !existing
                    .canonicalize()
                    .is_ok_and(|path| path.starts_with(&path_base))
                {
                    return Err(ApiError::forbidden());
                }
            }
        }
    }
    Ok(wd.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{
        storage,
        types::{ChatProject, ChatProjectIndex},
    };
    use crate::kivio_link::auth::{GRANT_TYPE_TOKEN_EXCHANGE, TOKEN_TYPE_BOOTSTRAP};
    use crate::kivio_link::crypto::DpopClientKeyPair;
    use crate::remote_web::{server::serve, RemoteWebGateway};
    use chrono::Utc;
    use tokio_util::sync::CancellationToken;

    fn project(app: &AppHandle, repo: &Path) {
        storage::save_project_index(
            app,
            &ChatProjectIndex {
                projects: vec![ChatProject {
                    id: "project".into(),
                    name: "project".into(),
                    root_path: Some(repo.to_string_lossy().to_string()),
                    description: None,
                    color: None,
                    created_at: 0,
                    updated_at: 0,
                }],
            },
        )
        .unwrap();
    }

    fn git(repo: &Path, args: &[&str]) -> String {
        let result = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn linked_checkout_requires_bidirectional_registration_and_no_escape() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let app = AppHandle::new(root.join("data"));
        let repo = root.join("project");
        let checkout = root.join("secondary");
        std::fs::create_dir(&repo).unwrap();
        project(&app, &repo);
        git(&repo, &["init", "-q"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=Kivio",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "seed",
            ],
        );
        git(
            &repo,
            &["worktree", "add", "--detach", checkout.to_str().unwrap()],
        );
        let args = json!({"workdir":checkout, "path":"hello.txt"});
        assert!(checked_workdir(&app, "dock_git_stage", &args, true).is_ok());
        assert!(checked_workdir(&app, "dock_fs_list", &args, false).is_err());
        let fake = root.join("fake");
        std::fs::create_dir(&fake).unwrap();
        std::fs::copy(checkout.join(".git"), fake.join(".git")).unwrap();
        assert!(checked_workdir(&app, "dock_fs_write", &json!({"workdir":fake}), true).is_err());
        assert!(checked_workdir(
            &app,
            "dock_fs_move",
            &json!({"workdir":repo,"fromPath":"a","toDir":"../escape"}),
            true
        )
        .is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&fake, repo.join("escape")).unwrap();
            assert!(checked_workdir(
                &app,
                "dock_fs_create",
                &json!({"workdir":repo,"path":"escape/new.txt"}),
                true
            )
            .is_err());
        }
        let child = repo.join("child");
        std::fs::create_dir(&child).unwrap();
        project(&app, &child);
        assert!(
            checked_workdir(&app, "dock_git_stage_all", &json!({"workdir":child}), true).is_err()
        );
        assert!(checked_workdir(&app, "dock_fs_write", &args, true).is_err());
    }

    #[tokio::test]
    async fn signed_developer_commands_use_real_host_and_replay_never_writes_twice() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppHandle::new(dir.path().join("data"));
        let gateway = Arc::new(RemoteWebGateway::load(dir.path().join("data/remote_web")).unwrap());
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.name", "Kivio"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        project(&app, &repo);
        app.manage(Arc::new(terminal::TerminalService::default()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(serve(
            listener,
            gateway.clone(),
            HostBackend(app),
            None,
            None,
            shutdown.clone(),
        ));
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(12))
            .build()
            .unwrap();
        let token_url = format!("{url}/oauth/token");
        let rpc_url = format!("{url}/api/v1/rpc");
        for full in [false, true] {
            let credential = gateway
                .kivio_link()
                .auth()
                .issue_pairing_credential(
                    &url,
                    None,
                    (!full).then(|| vec!["access:write".into()]),
                    Utc::now(),
                )
                .unwrap();
            let key = DpopClientKeyPair::generate().unwrap();
            let token = client
                .post(&token_url)
                .header(
                    "DPoP",
                    key.sign_proof("POST", &token_url, Utc::now().timestamp(), None, None)
                        .unwrap(),
                )
                .form(&[
                    ("grant_type", GRANT_TYPE_TOKEN_EXCHANGE),
                    ("subject_token", credential.code.as_str()),
                    ("subject_token_type", TOKEN_TYPE_BOOTSTRAP),
                ])
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            let access = token["access_token"].as_str().unwrap();
            let rpc = |cmd: &str, args: Value, id: Option<&str>| {
                client
                    .post(&rpc_url)
                    .header("Authorization", format!("DPoP {access}"))
                    .header(
                        "DPoP",
                        key.sign_proof(
                            "POST",
                            &rpc_url,
                            Utc::now().timestamp(),
                            None,
                            Some(access),
                        )
                        .unwrap(),
                    )
                    .json(&json!({"cmd":cmd,"args":args,"commandId":id}))
                    .send()
            };
            let dir_args = json!({"workdir":repo});
            let caps: Value = rpc("dock_capabilities", dir_args.clone(), None)
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            for field in ["gitWrite", "fileWrite", "pullRequestWrite", "terminal"] {
                assert_eq!(caps[field], full, "{caps}");
            }
            let create = json!({"workdir":repo,"kind":"file","path":"example.txt"});
            if !full {
                for (name, args) in [
                    ("dock_fs_create", create),
                    ("dock_terminal_create", dir_args),
                    (
                        "remote_web_create_pairing",
                        json!({"bindToSessionKey":true}),
                    ),
                ] {
                    assert_eq!(
                        rpc(name, args, Some("denied")).await.unwrap().status(),
                        StatusCode::FORBIDDEN
                    );
                }
                assert!(!repo.join("example.txt").exists());
                continue;
            }
            assert_eq!(
                rpc("dock_fs_create", create.clone(), None)
                    .await
                    .unwrap()
                    .status(),
                StatusCode::BAD_REQUEST
            );
            let mut outside = create.clone();
            outside["workdir"] = json!(dir.path());
            assert_eq!(
                rpc("dock_fs_create", outside, Some("outside"))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
            rpc("dock_fs_create", create, Some("create"))
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            let write = json!({"workdir":repo, "path":"example.txt", "content":"original"});
            rpc("dock_fs_write", write.clone(), Some("write"))
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            rpc("dock_git_stage_all", dir_args.clone(), Some("stage"))
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            let commit = json!({"workdir":repo, "message":"remote commit"});
            rpc("dock_git_commit", commit, Some("commit"))
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            assert_eq!(git(&repo, &["show", "HEAD:example.txt"]), "original");
            std::fs::write(repo.join("example.txt"), "newer").unwrap();
            assert_eq!(
                rpc("dock_fs_write", write, Some("write"))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::CONFLICT
            );
            assert_eq!(
                std::fs::read_to_string(repo.join("example.txt")).unwrap(),
                "newer"
            );
            let action = json!({"workdir":repo,"cols":80,"rows":24,"action":{"id":"smoke","name":"Smoke","command":"echo host-ready"}});
            let result: Value = rpc("dock_terminal_create", action, Some("open"))
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let id = result["sessionId"].as_str().unwrap();
            let input = json!({"workdir":repo,"sessionId":id,"cursor":0});
            let mut output = Vec::new();
            let mut read = input.clone();
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                use base64::{engine::general_purpose::STANDARD, Engine as _};
                loop {
                    let page: Value = rpc("dock_terminal_read", read.clone(), None)
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap()
                        .json()
                        .await
                        .unwrap();
                    output.extend(STANDARD.decode(page["data"].as_str().unwrap()).unwrap());
                    read["cursor"] = page["cursor"].clone();
                    if !page["code"].is_null() {
                        assert_eq!(page["code"], 0);
                        break;
                    }
                }
            })
            .await
            .unwrap();
            assert!(String::from_utf8_lossy(&output).contains("host-ready"));
            assert_eq!(
                rpc("dock_terminal_write", input.clone(), Some("write-input"))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::BAD_REQUEST
            );
            rpc("dock_terminal_close", input, Some("close"))
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        shutdown.cancel();
        task.await.unwrap();
    }
}
