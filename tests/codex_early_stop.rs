#![cfg(unix)]
use huggler::*;
use std::{fs, os::unix::fs::PermissionsExt, process::Command as ProcessCommand, time::Duration};

#[tokio::test]
async fn stop_and_resume_only_replays_confirmed_undelivered_codex_prompts() -> Result<()> {
    for scenario in [
        "dropped",
        "history-dropped",
        "history-admitted",
        "history-missing",
        "compacted",
        "admitted",
        "observed",
        "plan-observed",
        "unknown",
        "unresponsive",
        "resume-during-stop",
    ] {
        tokio::time::timeout(Duration::from_secs(10), check_stop_and_resume(scenario))
            .await
            .unwrap_or_else(|_| panic!("timed out in {scenario}"))?;
    }
    Ok(())
}

async fn check_stop_and_resume(scenario: &str) -> Result<()> {
    let recoverable = matches!(scenario, "dropped" | "history-dropped" | "compacted");
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    assert!(
        ProcessCommand::new("git")
            .args(["init", "--quiet"])
            .arg(&root)
            .status()?
            .success()
    );
    fs::write(root.join("scenario"), scenario)?;
    let shim = dir.path().join("codex");
    fs::write(&shim, include_bytes!("fixtures/early-stop-codex.py"))?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    let mut options = HugglerOptions::new(dir.path().join("state"));
    options.codex.executable = shim;
    let runtime = Huggler::open(options.clone()).await?;
    let project = runtime.open_project(&root)?;
    let thread = ThreadId("conversation".into());
    runtime.launch(
        CommandId("launch".into()),
        thread.clone(),
        project.id,
        "Early Stop".into(),
        None,
    )?;
    let (_, mut events) = runtime.subscribe(&thread, None)?;
    let sent = runtime.send(
        CommandId("send".into()),
        thread.clone(),
        "Original prompt".into(),
    )?;
    let original = sent.run_id.unwrap();
    let message = sent.message_id.unwrap();
    while !matches!(events.next().await?.change, Change::Run { run } if run.id == original && run.status == RunStatus::Running)
    {
    }
    let next = runtime
        .dispatch(Command {
            id: CommandId("enqueue".into()),
            thread_id: thread.clone(),
            action: Action::Enqueue {
                text: "Follow-up prompt".into(),
            },
        })?
        .run_id
        .unwrap();
    runtime.stop_thread(CommandId("stop".into()), thread.clone())?;

    if scenario == "resume-during-stop" {
        while !root.join("interrupt-received").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            runtime
                .resume_queue(CommandId("resume".into()), thread.clone())?
                .run_id
                .is_none()
        );
        fs::write(root.join("release-interrupt"), "")?;
        assert_eq!(
            runtime.wait(&thread, &original).await?.status,
            RunStatus::Completed
        );
        assert_eq!(
            runtime.wait(&thread, &next).await?.status,
            RunStatus::Completed
        );
        runtime.close().await?;
    } else {
        let (expected_status, expected_run) = if recoverable {
            (RunStatus::Queued, &original)
        } else {
            (RunStatus::Interrupted, &next)
        };
        loop {
            if let Change::Run { run } = events.next().await?.change
                && run.id == original
                && run.status == expected_status
            {
                assert_eq!(run.queue_held, recoverable);
                break;
            }
        }
        assert_eq!(
            fs::read_to_string(root.join("prompts.ndjson"))?
                .lines()
                .count(),
            1
        );
        runtime.close().await?;
        if scenario == "admitted" {
            // A held follow-up from the previous schema must still be resumable.
            rusqlite::Connection::open(options.state_dir.join(&options.storage.database_path))?
                .execute_batch(
                    "DROP TABLE workspace_launch;
                     ALTER TABLE turn_effect DROP COLUMN compact;
                     ALTER TABLE turn_effect DROP COLUMN stop_hold;
                     ALTER TABLE turn_effect DROP COLUMN retry_inline_context;
                     ALTER TABLE turn_effect DROP COLUMN submitted_app_context;
                     DROP TRIGGER attach_allocated_workspace;
                     DROP TRIGGER move_to_allocated_workspace;
                     ALTER TABLE allocated_workspace DROP COLUMN launch_until;
                     DROP TABLE build_cache;
                     DROP TABLE archived_checkout;
                     DROP TABLE archive_request;
                     DROP TABLE thread_rename_receipt;
                     DROP TABLE agent_project_access;
                     DROP TABLE agent_workspace_launch;
                     ALTER TABLE worktree DROP COLUMN attachment_only;
                     DROP TABLE build_cache_policy;
                     PRAGMA user_version=44;",
                )?;
        }
        let runtime = Huggler::open(options).await?;
        if scenario == "admitted" {
            let before = runtime.detail(&thread, None, "", 10)?;
            assert!(
                before.queue_held && before.queued_count == 1 && before.foreground_run.is_none()
            );
            assert!(matches!(
                runtime.dispatch(Command {
                    id: CommandId("compact-held".into()),
                    thread_id: thread.clone(),
                    action: Action::Compact,
                }),
                Err(Error::Busy)
            ));
            let after = runtime.detail(&thread, None, "", 10)?;
            assert!(after.queue_held && after.queued_count == 1 && after.foreground_run.is_none());
            assert_eq!(after.history.sequence, before.history.sequence);
        }
        assert!(
            runtime
                .read(&thread)?
                .messages
                .iter()
                .any(|entry| entry.id == message
                    && entry.run_id == original
                    && entry.role == Role::User)
        );
        let receipt = runtime.resume_queue(CommandId("resume".into()), thread.clone())?;
        assert_eq!(receipt.run_id.as_ref(), Some(expected_run));
        assert_eq!(
            runtime.wait(&thread, &next).await?.status,
            RunStatus::Completed
        );
        assert_eq!(
            runtime.wait(&thread, &original).await?.status,
            if recoverable {
                RunStatus::Completed
            } else {
                RunStatus::Interrupted
            }
        );
        let messages = runtime.read(&thread)?.messages;
        assert!(messages.iter().any(|entry| entry.id == message
            && entry.run_id == original
            && entry.role == Role::User));
        assert_eq!(
            messages
                .iter()
                .filter(|message| message.role == Role::User)
                .count(),
            2
        );
        runtime.close().await?;
    }
    let log = fs::read_to_string(root.join("prompts.ndjson"))?;
    let submitted: Vec<String> = log
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    let expected = if recoverable || scenario == "resume-during-stop" {
        vec!["Original prompt", "Original prompt", "Follow-up prompt"]
    } else {
        vec!["Original prompt", "Follow-up prompt"]
    };
    assert_eq!(submitted, expected, "{scenario}");
    Ok(())
}
