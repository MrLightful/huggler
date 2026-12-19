#![cfg(unix)]
use huggler::*;
#[path = "support/agents.rs"]
mod agents;
use agents::*;
#[path = "support/reviewer.rs"]
mod reviewer;
use reviewer::{Reviewer, allow_once, requested_huggler_tool};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tokio::time::timeout;

async fn approve_peer_tools(
    rt: &Huggler,
    thread: &ThreadId,
    provider: Provider,
    mut events: Subscription,
    mut stop: tokio::sync::watch::Receiver<bool>,
) -> usize {
    let mut sends = 0;
    loop {
        let event = tokio::select! {
            _ = stop.wait_for(|v| *v) => return sends,
            event = events.next() => event.unwrap(),
        };
        if let Change::PermissionRequested { request } = event.change {
            match requested_huggler_tool(&request, provider) {
                "thread_list" => {}
                "thread_send" => sends += 1,
                other => panic!("unexpected tool approval {other:?}"),
            }
            rt.respond_to_permission(thread, &request.run_id, &request.id, allow_once(&request))
                .unwrap();
        }
    }
}

async fn exchange(author_provider: Provider, reviewer_harness: Reviewer) {
    let reviewer_provider = reviewer_harness.provider();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("checkout");
    checkout(&repo);
    let mut options = HugglerOptions::new(dir.path().join("state"));
    options.agent_tools = true;
    options.codex.request_approvals = true;
    reviewer_harness.configure(&mut options, &repo);
    let rt = Huggler::open(options.clone()).await.unwrap();
    let project = rt.open_project(&repo).unwrap();
    let author = launch(&rt, &project, "author", author_provider);
    let reviewer = launch(&rt, &project, "reviewer", reviewer_provider);
    let other = dir.path().join("other");
    checkout(&other);
    let outside = launch(
        &rt,
        &rt.open_project(other).unwrap(),
        "outside",
        author_provider,
    );
    let (_, mut events) = rt.subscribe(&author, None).unwrap();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let approvals =
        [(&author, author_provider), (&reviewer, reviewer_provider)].map(|(thread, provider)| {
            approve_peer_tools(
                &rt,
                thread,
                provider,
                rt.subscribe(thread, None).unwrap().1,
                stopped.clone(),
            )
        });
    let (author_idle, idle) = tokio::sync::oneshot::channel();
    let conversation = async {
        let review = match reviewer_harness {
            // Exercise the cross-harness delivery contract with explicit tool inputs.
            Reviewer::ClaudeAgent => {
                "Review 2+2. Call mcp__huggler__thread_send to reply. Set threadId to the thread_id in the sender header, message to the literal string '2+2=4', and clientRequestId to 'reply-1'. Call the same tool a second time with identical inputs. Copy the messageId from each result into your final answer, one per line."
            }
            // The Codex review also checks whether the reviewer chooses the peer tool.
            _ => {
                "Review 2+2. Reply to the independent peer who sent this request with exactly '2+2=4'. Use the request key reply-1 and retry the same delivery once with identical arguments. Include both returned message IDs in your final answer."
            }
        };
        let prompt = format!(
            "Use the huggler MCP thread_list to find the reviewer. Use huggler thread_send once with clientRequestId review-1. Set message to exactly the following quoted text: \"{review}\". After sending the review request, finish your own turn immediately. When the reply arrives simply acknowledge it."
        );
        let first = rt
            .send(CommandId("ask".into()), author.clone(), prompt)
            .unwrap()
            .run_id
            .unwrap();
        completed(&rt, &author, &first).await;
        author_idle.send(()).unwrap();
        let request = rt
            .peer_receipt(&author, "review-1")
            .unwrap()
            .unwrap_or_else(|| {
                panic!(
                    "Reviewer was never contacted. Author said {:?}",
                    rt.read(&author).unwrap().messages.last()
                )
            });
        completed(&rt, &reviewer, &request.run_id).await;
        let reply = rt
            .peer_receipt(&reviewer, "reply-1")
            .unwrap()
            .unwrap_or_else(|| {
                panic!(
                    "Author received no reply. Reviewer said {:?}",
                    rt.read(&reviewer).unwrap().messages.last()
                )
            });
        completed(&rt, &author, &reply.run_id).await;
        let answer = rt
            .read(&reviewer)
            .unwrap()
            .messages
            .last()
            .unwrap()
            .text
            .clone();
        assert!(
            answer.matches(&reply.message_id.0).count() >= 2,
            "Reviewer did not report both receipts: {answer}"
        );
        let mut delivered = vec![];
        while let Ok(Ok(event)) = timeout(Duration::from_millis(30), events.next()).await {
            if let Change::Message { message } = event.change
                && message.origin.is_some()
            {
                delivered.push(message.id);
            }
        }
        assert_eq!(delivered, vec![reply.message_id.clone()]);
        stop.send_replace(true);
        (first, request, reply)
    };
    let [a, b] = approvals;
    // Release the live reviewer's first send after the requesting turn has finished.
    let reviewer_approvals = async {
        idle.await.unwrap();
        b.await
    };
    let ((first, request, reply), author_sends, reviewer_sends) =
        tokio::join!(conversation, a, reviewer_approvals);
    assert_eq!(
        author_sends,
        usize::from(author_provider == Provider::Codex)
    );
    assert_eq!(reviewer_sends, 2);
    rt.close().await.unwrap();
    let rt = Huggler::open(options).await.unwrap();
    assert_eq!(request.delivery, PeerDelivery::Started);
    assert_eq!(reply.delivery, PeerDelivery::Started);
    assert!(rt.read(&author).unwrap().tasks.is_empty());
    assert!(rt.read(&reviewer).unwrap().tasks.is_empty());
    for (sender, source_run, key, receipt, recipient) in [
        (&author, &first, "review-1", &request, &reviewer),
        (&reviewer, &request.run_id, "reply-1", &reply, &author),
    ] {
        assert_eq!(
            rt.peer_receipt(sender, key).unwrap().as_ref(),
            Some(receipt)
        );
        assert!(receipt.task_id.is_none());
        assert_eq!(&receipt.thread_id, recipient);
        let thread = rt.read(recipient).unwrap();
        let received: Vec<_> = thread
            .messages
            .iter()
            .filter(|m| m.origin.is_some())
            .collect();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].id, receipt.message_id);
        assert_eq!(received[0].run_id, receipt.run_id);
        assert_eq!(
            received[0].origin.as_ref().unwrap(),
            &MessageOrigin {
                environment_id: None,
                thread_id: sender.clone(),
                run_id: source_run.clone(),
                request_key: key.into()
            }
        );
    }
    assert_eq!(rt.read(&author).unwrap().runs.len(), 2);
    assert_eq!(rt.read(&reviewer).unwrap().runs.len(), 1);
    assert!(rt.read(&outside).unwrap().runs.is_empty());
    assert_eq!(
        rt.read(&author)
            .unwrap()
            .messages
            .iter()
            .find(|m| m.id == reply.message_id)
            .unwrap()
            .text,
        "2+2=4"
    );
    rt.close().await.unwrap();
}

#[tokio::test]
#[ignore = "uses two live Codex sessions with an authenticated local CLI"]
async fn live_codex_peer_exchange() {
    timeout(
        Duration::from_secs(240),
        exchange(Provider::Codex, Reviewer::Codex),
    )
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "uses a live Codex author with the scripted ACP reviewer"]
async fn live_codex_to_acp_peer_exchange() {
    timeout(
        Duration::from_secs(240),
        exchange(Provider::Codex, Reviewer::ScriptedAcp),
    )
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "uses a live Codex author and an authenticated standalone Claude Agent ACP reviewer"]
async fn live_codex_to_claude_peer_exchange() {
    timeout(
        Duration::from_secs(240),
        exchange(Provider::Codex, Reviewer::ClaudeAgent),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn acp_peer_exchange() {
    timeout(
        Duration::from_secs(15),
        exchange(Provider::ClaudeAgent, Reviewer::ScriptedAcp),
    )
    .await
    .unwrap();
}

#[derive(serde::Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct CreatedPeer {
    thread_id: ThreadId,
    run_id: Option<RunId>,
}

async fn batch(
    rt: &Huggler,
    caller: &ThreadId,
    command: &str,
    entries: &Value,
) -> (RunId, Vec<CreatedPeer>) {
    let input = json!({"threads": entries, "clientRequestId": "peer-batch"});
    let run = rt
        .send(
            CommandId(command.into()),
            caller.clone(),
            format!("create peers {input}"),
        )
        .unwrap()
        .run_id
        .unwrap();
    completed(rt, caller, &run).await;
    let snapshot = rt.read(caller).unwrap();
    let reply: Value = serde_json::from_str(&snapshot.messages.last().unwrap().text).unwrap();
    (
        run,
        serde_json::from_value(reply["threads"].clone()).unwrap(),
    )
}

#[tokio::test]
async fn batch_creation_retries_after_reopen_and_accepts_a_late_prompt() {
    timeout(Duration::from_secs(15), async {
        let dir = tempfile::tempdir().unwrap();
        checkout(dir.path());
        std::fs::write(dir.path().join("batch-marker"), "shared checkout").unwrap();
        let mut options = HugglerOptions::new(dir.path().join("state"));
        options.agent_tools = true;
        options.claude_agent.executable =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/peer-acp.py");
        options.instances.push(ProviderInstance::new(
            "writer-profile",
            Provider::ClaudeAgent,
            &options.claude_agent.executable,
        ));
        let rt = Huggler::open(options.clone()).await.unwrap();
        let project = rt.open_project(dir.path()).unwrap();
        let author = launch(&rt, &project, "author", Provider::ClaudeAgent);
        let mut entries = json!([
            {"title":"Reviewer","prompt":"read batch marker"},
            {"title":"Writer","target":{"providerInstanceId":"writer-profile"}}
        ]);
        let (creator_run, peers) = batch(&rt, &author, "create", &entries).await;
        let [reviewer, writer] = peers.as_slice() else {
            panic!("expected two peers")
        };
        let review_run = reviewer.run_id.as_ref().unwrap();
        completed(&rt, &reviewer.thread_id, review_run).await;
        assert_ne!(reviewer.thread_id, writer.thread_id);
        assert!(writer.run_id.is_none());
        rt.close().await.unwrap();

        let rt = Huggler::open(options).await.unwrap();
        let (_, replay) = batch(&rt, &author, "replay", &entries).await;
        assert_eq!(replay, peers);
        let reviewed = rt.read(&reviewer.thread_id).unwrap();
        let idle = rt.read(&writer.thread_id).unwrap();
        assert_eq!(rt.threads().unwrap().len(), 3);
        assert_eq!(idle.provider_instance.as_str(), "writer-profile");
        assert_eq!(reviewed.provider_instance.as_str(), "claudeAgent");
        for thread in [&reviewed, &idle] {
            assert_eq!(thread.project, project.id);
            assert_eq!(thread.provider, Provider::ClaudeAgent);
            assert!(thread.tasks.is_empty());
        }
        let parent = rt.read(&author).unwrap();
        assert!(parent.tasks.is_empty());
        assert_eq!(parent.runs.len(), 2);
        let (_, mut events) = rt.subscribe(&author, Some(0)).unwrap();
        let mut created = Vec::new();
        loop {
            let event = events.next().await.unwrap();
            if let Change::PeerCreated {
                caller_run_id,
                peer_thread_id,
            } = event.change
            {
                assert_eq!(caller_run_id, creator_run);
                created.push(peer_thread_id);
            }
            if event.sequence == parent.cursor {
                break;
            }
        }
        assert_eq!(
            created,
            [reviewer.thread_id.clone(), writer.thread_id.clone()]
        );
        assert_eq!(reviewed.runs.len(), 1);
        assert_eq!(reviewed.messages.len(), 2);
        assert_eq!(reviewed.messages[0].run_id, *review_run);
        assert_eq!(
            reviewed.messages[0].origin.as_ref().unwrap(),
            &MessageOrigin {
                environment_id: None,
                thread_id: author.clone(),
                run_id: creator_run,
                request_key: "peer-batch".into(),
            }
        );
        assert_eq!(reviewed.messages[1].text, "shared checkout");
        assert!(idle.runs.is_empty() && idle.messages.is_empty());
        assert_eq!(
            (reviewed.name.as_str(), idle.name.as_str()),
            ("Reviewer", "Writer")
        );

        entries[1]["prompt"] = json!("read batch marker");
        let (later, prompted) = batch(&rt, &author, "late-prompt", &entries).await;
        assert_eq!(prompted[0], *reviewer);
        assert_eq!(prompted[1].thread_id, writer.thread_id);
        completed(&rt, &writer.thread_id, prompted[1].run_id.as_ref().unwrap()).await;
        let started = rt.read(&writer.thread_id).unwrap();
        assert_eq!(started.runs.len(), 1);
        assert_eq!(started.messages[0].origin.as_ref().unwrap().run_id, later);
        assert_eq!(started.messages[1].text, "shared checkout");

        // A different caller can use the same key for a fresh, fully prompted batch.
        let (_, other) = batch(&rt, &writer.thread_id, "both-prompted", &entries).await;
        for peer in other {
            completed(&rt, &peer.thread_id, peer.run_id.as_ref().unwrap()).await;
            let snapshot = rt.read(&peer.thread_id).unwrap();
            assert_eq!(snapshot.provider_instance.as_str(), "writer-profile");
            assert_eq!(snapshot.runs.len(), 1);
        }
        assert_eq!(rt.threads().unwrap().len(), 5);
        rt.close().await.unwrap();
    })
    .await
    .unwrap();
}

async fn held(rt: &Huggler, thread: &ThreadId, prompt: &str) -> PermissionRequest {
    let (_, mut events) = rt.subscribe(thread, None).unwrap();
    rt.send(CommandId(prompt.into()), thread.clone(), prompt.into())
        .unwrap();
    loop {
        if let Change::PermissionRequested { request } = events.next().await.unwrap().change {
            return request;
        }
    }
}

#[tokio::test]
async fn revoked_sender_and_restart_with_two_queued_deliveries() {
    timeout(Duration::from_secs(15), async {
        let dir = tempfile::tempdir().unwrap();
        checkout(dir.path());
        let mut options = HugglerOptions::new(dir.path().join("state"));
        options.agent_tools = true;
        options.claude_agent.executable =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/peer-acp.py");
        let rt = Huggler::open(options.clone()).await.unwrap();
        let project = rt.open_project(dir.path()).unwrap();
        let author = launch(&rt, &project, "author", Provider::ClaudeAgent);
        let reviewer = launch(&rt, &project, "reviewer", Provider::ClaudeAgent);
        held(&rt, &author, "hold").await;
        let request = held(&rt, &reviewer, "queue-two").await;
        let receipts =
            ["first", "second"].map(|key| rt.peer_receipt(&reviewer, key).unwrap().unwrap());
        let snapshot = rt.read(&author).unwrap();
        for (run, receipt) in snapshot.runs[1..].iter().zip(&receipts) {
            assert_eq!(run.status, RunStatus::Queued);
            assert_eq!(run.id, receipt.run_id);
            assert_eq!(receipt.delivery, PeerDelivery::Queued);
        }
        assert!(!rt.revoke_agent_tools(&author, &request.run_id).unwrap());
        assert!(rt.revoke_agent_tools(&reviewer, &request.run_id).unwrap());
        rt.respond_to_permission(&reviewer, &request.run_id, &request.id, "done".into())
            .unwrap();
        completed(&rt, &reviewer, &request.run_id).await;
        assert!(rt.peer_receipt(&reviewer, "revoked").unwrap().is_none());
        rt.close().await.unwrap();

        let rt = Huggler::open(options).await.unwrap();
        completed(&rt, &author, &receipts[1].run_id).await;
        let snapshot = rt.read(&author).unwrap();
        assert_eq!(snapshot.runs.len(), 3);
        assert_eq!(snapshot.runs[0].status, RunStatus::Failed);
        assert_eq!(snapshot.runs[1].status, RunStatus::Completed);
        let answers: Vec<_> = snapshot
            .messages
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(answers, ["Received first", "Received second"]);
        rt.close().await.unwrap();
    })
    .await
    .unwrap();
}

#[derive(Debug)]
struct StudioText;

impl AgentText for StudioText {
    fn peer_message(&self, title: &str, origin: &str, message: &str) -> String {
        let origin: Value = serde_json::from_str(origin).unwrap();
        format!(
            "{title} / {}\n{message}",
            origin["thread_id"].as_str().unwrap()
        )
    }

    fn peer_title(&self, _: Option<&str>, position: usize) -> String {
        format!("Studio collaborator {position}")
    }

    fn label(&self, default: &str) -> String {
        match default {
            "Use the same key and message when retrying a delivery." => "Retry key".into(),
            _ => default.into(),
        }
    }

    fn tool_error(&self, error: &Error) -> Value {
        match error {
            Error::Forbidden => json!({"failure": "denied"}),
            _ => json!(error),
        }
    }
}

#[tokio::test]
async fn host_presentation_reaches_provider_discovery_dispatch_and_peer_prompt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    checkout(&repo);
    let mut opts = HugglerOptions::new(dir.path().join("state"));
    opts.agent_tools = true;
    opts.claude_agent.executable =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/peer-acp.py");
    opts.output.name = "atlas".into();
    opts.output.title = "Atlas Studio".into();
    opts.output.version = "7".into();
    opts.output.instructions = Some("Use the directory to find collaborators.".into());
    opts.output.text = std::sync::Arc::new(StudioText);
    opts.output
        .provider_labels
        .insert("claudeAgent".into(), "Studio writer".into());
    opts.agent_policy.defer_tools = true;
    let aliases = [
        ("orchestrator_capabilities", "capabilities"),
        ("tool_search", "find"),
        ("thread_send", "deliver"),
        ("create_threads", "start_peer"),
        ("thread_read", "read_conversation"),
        #[cfg(feature = "application")]
        ("repository_list", "repositories"),
    ];
    opts.agent_policy.allowed_tools = Some(aliases.map(|(key, _)| key.to_owned()).into());
    for (key, name) in aliases {
        opts.output.tools.insert(
            key.into(),
            ToolPresentation {
                name: Some(name.into()),
                ..Default::default()
            },
        );
    }
    let send = opts.output.tools.get_mut("thread_send").unwrap();
    send.title = Some("Send a note".into());
    send.description = Some("Send the original Huggler wording.".into());

    let rt = Huggler::open(opts.clone()).await?;
    let root = launch(
        &rt,
        &rt.open_project(&repo)?,
        "author",
        Provider::ClaudeAgent,
    );
    let run = rt
        .send(
            CommandId("send".into()),
            root.clone(),
            if cfg!(feature = "application") {
                "exercise repository catalog"
            } else {
                "exercise catalog"
            }
            .into(),
        )?
        .run_id
        .unwrap();
    completed(&rt, &root, &run).await;
    let receipt = rt.peer_receipt(&root, "note")?.unwrap();
    completed(&rt, &receipt.thread_id, &receipt.run_id).await;
    assert_eq!(rt.output().provider_label("claudeAgent"), "Studio writer");
    rt.close().await?;

    opts.output
        .provider_labels
        .insert("claudeAgent".into(), "Studio reviewer".into());
    let rt = Huggler::open(opts).await?;
    let peer = rt.read(&receipt.thread_id)?;
    assert_eq!(peer.name, "Studio collaborator 1");
    assert_eq!(peer.messages[0].text, "Keep Huggler in this message.");
    assert_eq!(
        peer.messages.last().unwrap().text,
        "Atlas Studio / author\nKeep Huggler in this message."
    );
    assert_eq!(peer.provider_instance.as_str(), "claudeAgent");
    assert_eq!(
        rt.output().provider_label(peer.provider_instance.as_str()),
        "Studio reviewer"
    );
    rt.close().await
}

#[tokio::test]
async fn ambiguous_and_unknown_tool_names_are_rejected_at_open() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (key, alias) in [
        ("thread_list", "thread_send"),
        ("tool_search", "a.b"),
        ("unknown", "other"),
    ] {
        let mut opts = HugglerOptions::new(dir.path());
        opts.output.tools.insert(
            key.into(),
            ToolPresentation {
                name: Some(alias.into()),
                ..Default::default()
            },
        );
        assert!(matches!(Huggler::open(opts).await, Err(Error::Invalid(_))));
    }
    Ok(())
}

#[tokio::test]
async fn conversation_tools_manage_top_level_and_owned_threads_over_mcp() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    let other = dir.path().join("other");
    checkout(&repo);
    checkout(&other);
    let mut options = HugglerOptions::new(dir.path().join("state"));
    options.agent_tools = true;
    options.claude_agent.executable =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/peer-acp.py");
    let rt = Huggler::open(options.clone()).await?;
    let project = rt.open_project(&repo)?;
    let other = rt.open_project(&other)?;
    let outside = launch(&rt, &other, "private project marker", Provider::ClaudeAgent);
    let caller = launch(&rt, &project, "caller", Provider::ClaudeAgent);
    let attachment_run = rt
        .dispatch(Command {
            id: CommandId("attach".into()),
            thread_id: caller.clone(),
            action: Action::EnqueueAttachments {
                text: "attachment display fixture".into(),
                files: vec![TextAttachment {
                    name: "inventory.txt".into(),
                    content: "raw attachment fixture contents".into(),
                }],
            },
        })?
        .run_id
        .unwrap();
    completed(&rt, &caller, &attachment_run).await;
    let run = rt
        .send(
            CommandId("manage".into()),
            caller.clone(),
            format!("manage conversations {outside}"),
        )?
        .run_id
        .unwrap();
    completed(&rt, &caller, &run).await;
    assert!(
        rt.read(&caller)?
            .messages
            .iter()
            .any(|message| message.text == "Managed conversations")
    );
    rt.close().await?;
    let reopened = Huggler::open(options).await?;
    assert_eq!(
        reopened.thread_title(&caller)?.as_str(),
        "Conversation manager"
    );
    let inventory = reopened
        .threads()?
        .into_iter()
        .find(|thread| thread.name == "Inventory review")
        .unwrap();
    assert!(
        reopened
            .read(&inventory.id)?
            .messages
            .iter()
            .any(|message| message.text == "Received conversation payload")
    );
    reopened.close().await
}

#[cfg(feature = "application")]
#[tokio::test]
async fn workspace_tools_discover_and_launch_over_mcp() -> Result<()> {
    use std::process::Command as Git;
    fn git(root: &Path, args: &[&str]) {
        let output = Git::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    let foreign = dir.path().join("other");
    let linked = dir.path().canonicalize()?.join("detached checkout");
    checkout(&repo);
    checkout(&foreign);
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&repo, &["commit", "--allow-empty", "-m", "base"]);
    git(&repo, &["branch", "launch-base"]);
    git(&repo, &["commit", "--allow-empty", "-m", "next"]);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ],
    );
    git(
        &repo,
        &["remote", "add", "origin", foreign.to_str().unwrap()],
    );
    git(
        &repo,
        &["update-ref", "refs/remotes/origin/main", "launch-base"],
    );
    git(
        &repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let stale = dir.path().canonicalize()?.join("stale");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "stale-checkout",
            stale.to_str().unwrap(),
            "HEAD",
        ],
    );
    std::fs::rename(&stale, dir.path().join("moved"))?;
    std::os::unix::fs::symlink(foreign.canonicalize()?, &stale)?;
    let mut options = HugglerOptions::new(dir.path().join("state"));
    options.agent_tools = true;
    options.agent_policy.workspace_start_from_origin = true;
    options.agent_policy.workspace_base_ref = Some("main".into());
    options.claude_agent.executable =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/peer-acp.py");
    let rt = Huggler::open(options.clone()).await?;
    let project = rt.open_project(&repo)?;
    let caller = launch(&rt, &project, "caller", Provider::ClaudeAgent);
    let linked_project = rt.open_project(&linked)?;
    assert!(matches!(
        rt.setup_workspace(&linked_project.id, Path::new("/usr/bin/false"), &[])
            .await?,
        workspace::SetupStatus::Failed(_)
    ));
    let blocked_run = rt
        .send(
            CommandId("setup-blocks".into()),
            caller.clone(),
            format!("workspace setup rejection {}", json!(linked)),
        )?
        .run_id
        .unwrap();
    completed(&rt, &caller, &blocked_run).await;
    assert_eq!(rt.threads()?.len(), 1);
    assert_eq!(
        rt.setup_workspace(&linked_project.id, Path::new("/usr/bin/true"), &[])
            .await?,
        workspace::SetupStatus::Ready
    );
    let args = json!({"linked": linked, "foreign": foreign.canonicalize()?, "stale": stale});
    let run = rt
        .send(
            CommandId("workspaces".into()),
            caller.clone(),
            format!("workspace tools {args}"),
        )?
        .run_id
        .unwrap();
    completed(&rt, &caller, &run).await;
    let expected: Value = serde_json::from_str(&rt.read(&caller)?.messages.last().unwrap().text)?;
    assert!(expected["baseCommit"].is_string());
    let managed = ThreadId(expected["threadId"].as_str().unwrap().into());
    assert!(rt.launched_in_worktree(&managed)?);
    rt.close().await?;

    git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let rt = std::sync::Arc::new(Huggler::open(options).await?);
    let run = rt
        .send(
            CommandId("retry-workspaces".into()),
            caller.clone(),
            "retry workspace tools".into(),
        )?
        .run_id
        .unwrap();
    completed(&rt, &caller, &run).await;
    let replay: Value = serde_json::from_str(&rt.read(&caller)?.messages.last().unwrap().text)?;
    assert_eq!(expected, replay);
    let threads = rt.threads()?;
    assert_eq!(threads.len(), 4);
    let linked_thread = threads
        .iter()
        .find(|thread| thread.name == "Linked checkout")
        .unwrap();
    rt.delete_thread(&linked_thread.id)?;
    assert!(
        rt.inspect_orphaned_worktrees()?
            .entries
            .iter()
            .all(|entry| entry.path != linked)
    );
    assert!(linked.is_dir());
    // A local Git smudge filter pauses checkout creation while the host
    // revokes the active run's grant.
    let root = dir.path().canonicalize()?;
    let started = root.join("git-started");
    let release = root.join("git-release");
    let filter = root.join("checkout-filter");
    std::fs::write(
        &filter,
        r#"touch "$1"
for iteration in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
  test -f "$2" && break
  sleep 0.1
done
cat
"#,
    )?;
    std::fs::write(
        repo.join(".gitattributes"),
        "pause filter=fixture
",
    )?;
    std::fs::write(
        repo.join("pause"),
        "fixture
",
    )?;
    git(&repo, &["add", ".gitattributes", "pause"]);
    git(&repo, &["commit", "-m", "Pause checkout fixture"]);
    let command = format!(
        "sh '{}' '{}' '{}'",
        filter.display(),
        started.display(),
        release.display(),
    );
    git(&repo, &["config", "filter.fixture.smudge", &command]);
    let revoked_run = rt
        .send(
            CommandId("revoke-worktree".into()),
            caller.clone(),
            "revoke workspace launch".into(),
        )?
        .run_id
        .unwrap();
    timeout(Duration::from_secs(3), async {
        while !started.is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Git should reach the checkout filter");
    let host = rt.clone();
    let revoke_thread = caller.clone();
    let revoke_run = revoked_run.clone();
    let revocation = timeout(
        Duration::from_secs(1),
        tokio::task::spawn_blocking(move || host.revoke_agent_tools(&revoke_thread, &revoke_run)),
    )
    .await;
    std::fs::write(release, "")?;
    assert!(
        revocation
            .expect("host revocation should not wait for Git")
            .unwrap()?
    );
    completed(&rt, &caller, &revoked_run).await;
    assert_eq!(rt.threads()?.len(), 3);
    rt.close().await
}

#[cfg(feature = "application")]
#[tokio::test]
async fn github_repository_tools_enforce_binding_and_read_exact_head_over_mcp() -> Result<()> {
    use axum::{
        Json, Router,
        body::Body,
        extract::Path as RoutePath,
        http::{HeaderMap, Response, StatusCode, Uri},
        routing::{get, post},
    };
    use repository::{AgentRepositoryAccess, Binding, Driver};
    use std::sync::Arc;

    #[derive(Debug)]
    struct FixtureAccess;
    impl AgentRepositoryAccess for FixtureAccess {
        fn authorization(&self, binding: &Binding) -> Result<Option<String>> {
            if binding.repository == "other/sdk" {
                return Ok(None);
            }
            assert!(matches!(
                binding.repository.as_str(),
                "acme/sdk" | "fork/sdk"
            ));
            Ok(Some(format!("Bearer {}", binding.repository)))
        }
    }
    let redirected = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let redirect_hit = redirected.clone();
    let sink_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let redirect_target = format!("http://{}/", sink_listener.local_addr()?);
    let redirect_sink = Router::new().route(
        "/",
        get(move || {
            redirect_hit.store(true, std::sync::atomic::Ordering::Relaxed);
            async { StatusCode::BAD_REQUEST }
        }),
    );
    let sink =
        tokio::spawn(async move { axum::serve(sink_listener, redirect_sink).await.unwrap() });
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/github-pull-request-lookup.json"))?;
    let requested = Arc::new(tokio::sync::Notify::new());
    let released = Arc::new(tokio::sync::Notify::new());
    let head = "a".repeat(40);
    let route_head = head.clone();
    let graphql_head = head.clone();
    let router = Router::new().route("/graphql", post(move |headers: HeaderMap, Json(body): Json<Value>| {
        let head = graphql_head.clone();
        let fixture = fixture.clone();
        async move {
            assert_eq!(headers["authorization"], "Bearer acme/sdk");
            assert!(body["query"].as_str().unwrap().contains("query PullRequestByNumber"));
            let number = body["variables"]["number"].as_u64().unwrap();
            assert_eq!(body["variables"], json!({"owner":"acme","repo":"sdk","number":number}));
            if number == 13 {
                return Json(json!({"data":{"repository":null},"errors":[
                    {"type":"NOT_FOUND","path":["repository"]}
                ]}));
            }
            let mut response = fixture[number.to_string()].clone();
            if number != 8 {
                let pull = &mut response["data"]["repository"]["pullRequest"];
                pull["headRefOid"] = json!(head);
                pull["headRefName"] = json!("topic");
                pull["baseRefName"] = json!("main");
                pull["headRepository"] = json!({"nameWithOwner": match number { 7 => "fork/sdk", 10 => "acme/sdk", _ => "other/sdk" }});
                pull["body"] = json!("🧪".repeat(2400));
            }
            if number == 9 {
                response["errors"] = json!([{"type":"FORBIDDEN","path":["repository","pullRequest","reviewDecision"]}]);
            }
            Json(response)
        }
    })).route("/repos/{owner}/sdk/{*item}", get({
        let requested = requested.clone();
        let released = released.clone();
        move |RoutePath((owner, item)): RoutePath<(String, String)>, headers: HeaderMap, uri: Uri| {
            let head = route_head.clone();
            let redirect_target = redirect_target.clone();
            let requested = requested.clone();
            let released = released.clone();
            async move {
                assert_eq!(headers["authorization"], format!("Bearer {owner}/sdk"));
                let query = uri.query().unwrap_or_default();
                let page_two = query.split('&').any(|part| part == "page=2");
                let mut response = Response::builder().header("content-type", "application/json");
                let value = match item.as_str() {
                    path if path == format!("commits/{head}/check-runs") => {
                        if owner == "acme" {
                            json!({"check_runs":[]})
                        } else if page_two {
                            json!({"check_runs":[{"name":"lint","status":"in_progress","conclusion":null}]})
                        } else {
                            response = response.header("link", "<https://invalid.example/?page=2>; rel=\"next\"");
                            json!({"check_runs":[{"name":"test","status":"completed","conclusion":"success"}]})
                        }
                    }
                    "pulls" => {
                        let pull = |number, owner, state, merged_at: Option<&str>| json!({
                            "number":number, "title":"Fixture PR", "state":state, "merged_at":merged_at,
                            "head":{"ref":"topic","sha":head,"repo":{"full_name":format!("{owner}/sdk"),"owner":{"login":owner}}},
                            "base":{"ref":"main"}
                        });
                        if query.contains("state=closed") {
                            json!([pull(7,"fork","closed",Some("2026-01-01T00:00:00Z")),pull(9,"other","closed",None)])
                        } else {
                            json!([pull(10,"fork","open",None),pull(11,"other","open",None)])
                        }
                    }
                    "issues/7" => json!({"number":7,"pull_request":{}}),
                    "issues/12" => json!({"number":12,"title":"Fix me","state":"open","labels":[{"name":"bug"}]}),
                    "issues/20" => {
                        response = response.status(StatusCode::TOO_MANY_REQUESTS);
                        Value::Null
                    }
                    "issues/21" => {
                        response = response.status(StatusCode::FOUND).header("location", &redirect_target);
                        Value::Null
                    }
                    "issues/23" => {
                        response = response.status(StatusCode::FORBIDDEN);
                        json!({"message":"You have exceeded a secondary rate limit."})
                    }
                    "issues/22" => {
                        requested.notify_one();
                        released.notified().await;
                        json!({"number":22,"title":"Revoked data","state":"open"})
                    }
                    "issues" if page_two => json!([{"number":12,"title":"Fix me","state":"open"}]),
                    "issues" => {
                        response = response.header("link", "<https://invalid.example/?page=2>; rel=\"next\"");
                        json!([{"number":7,"pull_request":{}}])
                    }
                    _ => panic!("unexpected fixture request {item}"),
                };
                response.body(Body::from(value.to_string())).unwrap()
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    let other = dir.path().join("other");
    checkout(&root);
    checkout(&other);
    let mut options = HugglerOptions::new(dir.path().join("state"));
    options.agent_tools = true;
    options.agent_repository_access = Some(Arc::new(FixtureAccess));
    options.claude_agent.executable =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/peer-acp.py");
    let rt = Huggler::open(options).await?;
    let project = rt.open_project(&root)?;
    let other = rt.open_project(&other)?;
    let base = rt.bind_repository(&project.id, Driver::GitHub, &origin, "acme/sdk")?;
    let fork = rt.bind_repository(&project.id, Driver::GitHub, &origin, "fork/sdk")?;
    let outside = rt.bind_repository(&other.id, Driver::GitHub, &origin, "other/sdk")?;
    rt.bind_repository(&other.id, Driver::GitLab, &origin, "other/secondary")?;
    let guest = launch(&rt, &other, "guest", Provider::ClaudeAgent);
    let missing = rt
        .send(
            CommandId("missing-login".into()),
            guest.clone(),
            "git hosting login required".into(),
        )?
        .run_id
        .unwrap();
    completed(&rt, &guest, &missing).await;
    let caller = launch(&rt, &project, "caller", Provider::ClaudeAgent);
    let args = json!({"base":base.id,"fork":fork.id,"outside":outside.id});
    let run = rt
        .send(
            CommandId("git-hosting".into()),
            caller.clone(),
            format!("git hosting tools {args}"),
        )?
        .run_id
        .unwrap();
    completed(&rt, &caller, &run).await;
    assert!(rt.repository_links(&caller)?.is_empty());

    let run = rt
        .send(
            CommandId("revoke-hosting".into()),
            caller.clone(),
            format!("revoke git hosting {}", base.id),
        )?
        .run_id
        .unwrap();
    timeout(Duration::from_secs(4), requested.notified())
        .await
        .expect("HTTP fixture got the request");
    assert!(rt.revoke_agent_tools(&caller, &run)?);
    released.notify_one();
    completed(&rt, &caller, &run).await;
    assert!(!redirected.load(std::sync::atomic::Ordering::Relaxed));
    server.abort();
    sink.abort();
    rt.close().await
}

#[cfg(feature = "application")]
#[tokio::test]
async fn cross_project_launch_requires_host_access_and_follows_only_launched_threads() -> Result<()>
{
    use application::{AgentWorkspaceSetup, AgentWorkspaceSetupCommand};

    #[derive(Debug)]
    struct Setup(std::path::PathBuf);

    impl AgentWorkspaceSetup for Setup {
        fn command(&self, _: &ProjectId, _: &Path) -> Result<Option<AgentWorkspaceSetupCommand>> {
            Ok(Some(AgentWorkspaceSetupCommand {
                program: "/bin/sh".into(),
                args: vec![
                    "-c".into(),
                    r#"test -f "$1" && touch setup-marker"#.into(),
                    "fixture".into(),
                    self.0.to_str().unwrap().into(),
                ],
            }))
        }
    }

    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    let dest = dir.path().join("destination");
    let visible = dir.path().join("visible");
    let hidden = dir.path().join("hidden");
    let linked = dir.path().join("linked");
    checkout(&source);
    checkout(&dest);
    checkout(&visible);
    checkout(&hidden);
    for args in [
        vec!["symbolic-ref", "HEAD", "refs/heads/main"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "Fixture base",
        ],
        vec![
            "worktree",
            "add",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&dest)
            .args(args)
            .output()?;
        assert!(output.status.success(), "{:?}", output);
    }
    let mut options = HugglerOptions::new(dir.path().join("state"));
    options.agent_tools = true;
    let allow_setup = dir.path().join("allow-setup");
    options.agent_workspace_setup = Some(std::sync::Arc::new(Setup(allow_setup.clone())));
    options.claude_agent.executable =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/peer-acp.py");
    let rt = Huggler::open(options.clone()).await?;
    let source = rt.open_project(source)?;
    let destination = rt.open_project(dest)?;
    let visible = rt.open_project(visible)?;
    let hidden = rt.open_project(hidden)?;
    let caller = launch(&rt, &source, "source", Provider::ClaudeAgent);
    let unrelated = launch(&rt, &destination, "unrelated", Provider::ClaudeAgent);
    let previous_binding = rt.bind_repository(
        &destination.id,
        repository::Driver::GitHub,
        "https://api.github.com",
        "owner/old-remote",
    )?;
    let current_binding = rt.bind_repository(
        &destination.id,
        repository::Driver::GitHub,
        "https://api.github.com",
        "owner/current-remote",
    )?;
    let ready = dir.path().join("ready");
    let granted = dir.path().join("granted");
    let args = json!({
        "source": source.id, "origin": source.root,
        "destination": destination.id, "root": destination.root,
        "visible": visible.id, "hidden": hidden.id,
        "linked": linked.canonicalize()?, "unrelated": unrelated,
        "ready": ready, "granted": granted, "allowSetup": allow_setup,
        "previousBinding": previous_binding.id, "currentBinding": current_binding.id,
    });
    let run = rt
        .send(
            CommandId("cross-project".into()),
            caller.clone(),
            format!("cross-project launch {args}"),
        )?
        .run_id
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while !ready.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("provider reached the grant checkpoint");
    rt.set_agent_project_access(
        &run,
        &visible.id,
        Some(&application::AgentProjectAccess {
            title: "Visible only".into(),
            ..Default::default()
        }),
    )?;
    rt.set_agent_project_access(
        &run,
        &destination.id,
        Some(&application::AgentProjectAccess {
            title: "Destination".into(),
            can_launch: true,
            workspace_base_ref: Some("refs/heads/main".into()),
            repository_bindings: Some(vec![current_binding.id]),
            ..Default::default()
        }),
    )?;
    std::fs::write(granted, [])?;
    completed(&rt, &caller, &run).await;
    let receipt: Value = serde_json::from_str(&rt.read(&caller)?.messages.last().unwrap().text)?;
    let target = ThreadId(receipt["threadId"].as_str().unwrap().into());
    rt.close().await?;

    let rt = Huggler::open(options).await?;
    for allowed in [true, false] {
        if !allowed {
            assert!(rt.revoke_agent_launch_follow(&caller, &target)?);
        }
        let args = json!({"thread": target, "allowed": allowed});
        let run = rt
            .send(
                CommandId(format!("cross-project-follow-{allowed}")),
                caller.clone(),
                format!("cross-project follow {args}"),
            )?
            .run_id
            .unwrap();
        completed(&rt, &caller, &run).await;
        assert_eq!(
            rt.read(&caller)?.messages.last().unwrap().text,
            "Checked cross-project follow access"
        );
    }
    rt.close().await
}
