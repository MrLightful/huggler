#![cfg(unix)]

use huggler::*;
use std::{fs, os::unix::fs::PermissionsExt, process::Command as ProcessCommand, time::Duration};

#[tokio::test]
async fn compacts_existing_codex_thread_without_sending_a_prompt() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), check_compaction())
        .await
        .expect("timed out testing native compaction")
}

async fn check_compaction() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    assert!(
        ProcessCommand::new("git")
            .args(["init", "--quiet"])
            .arg(&root)
            .status()?
            .success()
    );
    let shim = dir.path().join("codex");
    fs::write(&shim, include_bytes!("fixtures/manual-compact-codex.py"))?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    let mut options = HugglerOptions::new(dir.path().join("state"));
    options.codex.executable = shim;
    let runtime = Huggler::open(options).await?;
    let project = runtime.open_project(&root)?;
    let thread = ThreadId("conversation".into());
    runtime.launch(
        CommandId("launch".into()),
        thread.clone(),
        project.id.clone(),
        "Conversation".into(),
        None,
    )?;

    let compact = |id: &str| Command {
        id: CommandId(id.into()),
        thread_id: thread.clone(),
        action: Action::Compact,
    };
    assert!(matches!(
        runtime.dispatch(compact("compact")),
        Err(Error::Invalid(_))
    ));
    assert!(runtime.detail(&thread, None, "", 10)?.latest_run.is_none());
    let unsupported = ThreadId("unsupported".into());
    runtime.dispatch(Command {
        id: CommandId("launch-unsupported".into()),
        thread_id: unsupported.clone(),
        action: Action::LaunchProvider {
            project: project.id,
            name: "Unsupported".into(),
            model: None,
            provider: Provider::ClaudeAgent,
        },
    })?;
    assert!(matches!(
        runtime.dispatch(Command {
            thread_id: unsupported.clone(),
            ..compact("unsupported")
        }),
        Err(Error::Unsupported(_))
    ));
    assert!(
        runtime
            .detail(&unsupported, None, "", 10)?
            .latest_run
            .is_none()
    );

    let seed = runtime
        .send(CommandId("seed".into()), thread.clone(), "Seed".into())?
        .run_id
        .unwrap();
    assert_eq!(
        runtime.wait(&thread, &seed).await?.status,
        RunStatus::Completed
    );
    let snapshot = runtime.read(&thread)?;
    assert_eq!(
        snapshot.native_thread,
        Some(NativeThreadId("native-conversation".into()))
    );
    let (_, mut events) = runtime.subscribe(&thread, None)?;
    // A rejected command leaves its identity available for retry once eligible.
    let receipt = runtime.dispatch(compact("compact"))?;
    assert!(receipt.message_id.is_none());
    assert_eq!(runtime.dispatch(compact("compact"))?, receipt);
    let run = receipt.run_id.unwrap();
    loop {
        match events.next().await?.change {
            Change::ActivityChanged { run_id } if run_id == run => break,
            Change::Run { run: changed } if changed.id == run => {
                assert!(
                    matches!(changed.status, RunStatus::Starting | RunStatus::Running),
                    "{changed:?}"
                );
            }
            _ => {}
        }
    }
    let detail = runtime.detail(&thread, None, "", 10)?;
    let foreground = detail.foreground_run.unwrap();
    assert_eq!(foreground.id, run);
    assert_eq!(foreground.status, RunStatus::Running);
    assert_eq!(
        foreground.native_turn,
        Some(NativeTurnId("compact-turn".into()))
    );
    assert!(matches!(
        runtime.dispatch(compact("while-active")),
        Err(Error::Busy)
    ));
    assert!(matches!(
        runtime.dispatch(Command {
            action: Action::Steer {
                active: run.clone(),
                text: "Unexpected input".into()
            },
            ..compact("steer")
        }),
        Err(Error::Invalid(_))
    ));
    assert_eq!(runtime.read(&thread)?.messages, snapshot.messages);

    fs::write(root.join("finish-compaction"), "")?;
    let completed = runtime.wait(&thread, &run).await?;
    assert_eq!(completed.status, RunStatus::Completed, "{completed:?}");
    while !matches!(events.next().await?.change, Change::Run { run: changed } if changed.id == run && changed.status == RunStatus::Completed)
    {
    }
    let detail = runtime.detail(&thread, None, "", 10)?;
    let activity = detail
        .activity
        .iter()
        .find(|activity| activity.run_id == run)
        .unwrap();
    assert_eq!(activity.status, RunStatus::Completed);
    assert_eq!(activity.items.len(), 1);
    assert_eq!(activity.items[0].kind, ActivityKind::Compaction);
    assert_eq!(activity.items[0].status, ActivityStatus::Completed);
    assert_eq!(activity.items[0].id, "compaction-item");
    assert_eq!(runtime.read(&thread)?.messages, snapshot.messages);

    let follow_up = runtime
        .dispatch(Command {
            action: Action::SendAuto {
                text: "Follow up".into(),
            },
            ..compact("follow-up")
        })?
        .run_id
        .unwrap();
    assert_eq!(
        runtime.wait(&thread, &follow_up).await?.status,
        RunStatus::Completed
    );
    let continued = runtime.read(&thread)?;
    assert_eq!(continued.native_thread, snapshot.native_thread);
    assert_eq!(
        continued
            .messages
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>(),
        ["Seed", "Seed reply", "Follow up", "Reply after compaction"]
    );
    assert_eq!(fs::read_to_string(root.join("stage"))?, "continued");
    runtime.close().await
}
