#![cfg(all(unix, feature = "machine"))]

use huggler::{
    CommandId, EnvironmentId, Huggler, HugglerOptions, Role, RunStatus, ThreadId,
    machine::{self, Client, ClientError, Reply, Request},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

fn git_init(path: &Path) {
    assert!(
        Command::new("git")
            .arg("init")
            .arg("-q")
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

async fn identify(client: &Client) -> EnvironmentId {
    for _ in 0..100 {
        if let Ok(Reply::Machine(machine)) = client.request(Request::Identify).await {
            return machine.id;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("machine socket did not start");
}

#[tokio::test]
async fn railway_target_uses_the_daemon_socket_and_binds_environment() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::Builder::new()
        .prefix("hg-railway-")
        .tempdir_in("/tmp")
        .unwrap();
    let state = root.path().join("state");
    let socket = state.join("control.sock");
    let checkout = root.path().join("checkout");
    git_init(&checkout);
    let runtime = Arc::new(Huggler::open(HugglerOptions::new(state)).await.unwrap());
    let (stop, shutdown) = tokio::sync::oneshot::channel();
    let service = tokio::spawn(machine::serve(
        runtime.clone(),
        socket.clone(),
        async move {
            let _ = shutdown.await;
        },
    ));
    let environment = identify(&Client::new(&socket).unwrap()).await;

    // Replace the Railway CLI with its expected non-interactive SSH behavior.
    let executable = root.path().join("railway");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_hugglerd"), root.path().join("hugglerd"))
        .unwrap();
    fs::write(
        &executable,
        r#"#!/bin/sh
if [ "$#" = 3 ] && [ "$*" = 'ca list --json' ]; then
    cat <<'JSON'
[{"id":"ca_fixture","name":"fixture","projectId":"project-id","project":"Build","environmentId":"environment-id","environment":null,"status":"sleeping","createdAt":"2026-12-02T00:00:00Z"}]
JSON
    exit
fi
[ "$#" = 6 ] && [ "$*" = 'ca ssh ca_fixture -- hugglerd request' ] || exit 9
printf 'login banner\n'
dir=${0%/*}
HUGGLER_MACHINE_STATE_DIR="$dir/state" exec "$dir/hugglerd" request
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let agents = machine::railway::list_agents(Some(&executable))
        .await
        .unwrap();
    let [agent] = agents.as_slice() else {
        panic!("expected one Railway Cloud Agent");
    };
    assert_eq!(agent.status, "sleeping");
    assert_eq!(agent.project.as_deref(), Some("Build"));
    assert_eq!(agent.environment_id.0, "environment-id");
    assert_eq!(agent.environment, None);
    let railway_target = agent.target(Some(executable.clone()));
    let ready = railway_target.check_readiness().await.unwrap();
    assert_eq!(ready.id, environment);
    assert_eq!(ready.version, env!("CARGO_PKG_VERSION"));
    let target = machine::Target::RailwayCloudAgent(railway_target.clone());
    assert_eq!(
        serde_json::from_str::<machine::Target>(&serde_json::to_string(&target).unwrap()).unwrap(),
        target
    );
    let connection = machine::Connection::open(&target, Some(&environment))
        .await
        .unwrap();
    assert_eq!(connection.environment(), &environment);
    assert!(matches!(
        connection
            .client()
            .request(Request::OpenProject { checkout })
            .await
            .unwrap(),
        Reply::Project(_)
    ));
    let wrong = EnvironmentId("wrong".into());
    let result = machine::Connection::open(&target, Some(&wrong)).await;
    assert!(
        matches!(result, Err(error) if error.to_string().contains("different Huggler environment"))
    );
    assert!(matches!(
        connection.client().clone().for_environment(wrong)
            .request(Request::List { project: huggler::ProjectId("unknown".into()) }).await,
        Err(ClientError::Rejected(message)) if message.contains("different Huggler environment")
    ));
    assert!(matches!(
        connection.client().request(Request::OpenProject {
            checkout: PathBuf::from("x".repeat(2 * 1024 * 1024)),
        }).await,
        Err(ClientError::Rejected(message)) if message.contains("upload limit")
    ));
    let invalid = machine::Target::RailwayCloudAgent(machine::railway::Target {
        agent: "--help".into(),
        executable: Some(executable),
    });
    let result = machine::Connection::open(&invalid, None).await;
    assert!(
        matches!(result, Err(error) if error.to_string().contains("existing Cloud Agent name or ID"))
    );

    stop.send(()).unwrap();
    service.await.unwrap().unwrap();
    assert!(matches!(
        railway_target.check_readiness().await,
        Err(ClientError::Rejected(message)) if message.contains("hugglerd serve")
    ));
    runtime.close().await.unwrap();
}

#[tokio::test]
async fn machine_reconnect_reuses_the_receipt_and_recovers_the_turn() {
    let root = tempfile::Builder::new()
        .prefix("hg-test-")
        .tempdir_in("/tmp")
        .unwrap();
    let state = root.path().join("state");
    let checkout = root.path().join("remote-checkout");
    let other_checkout = root.path().join("other-checkout");
    git_init(&checkout);
    git_init(&other_checkout);
    fs::write(checkout.join("long-result"), "").unwrap();
    let socket = state.join("control.sock");
    let mut options = HugglerOptions::new(state);
    options.codex.executable =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/machine-codex.py");
    let runtime = Arc::new(Huggler::open(options).await.unwrap());
    let (stop, shutdown) = tokio::sync::oneshot::channel();
    let service = tokio::spawn(machine::serve(
        runtime.clone(),
        socket.clone(),
        async move {
            let _ = shutdown.await;
        },
    ));
    let unbound = Client::new(&socket).unwrap();
    let environment = identify(&unbound).await;
    let wrong = unbound
        .clone()
        .for_environment(EnvironmentId("other".into()));
    assert!(
        matches!(wrong.request(Request::OpenProject { checkout: checkout.clone() }).await, Err(ClientError::Rejected(message)) if message.contains("different Huggler environment"))
    );
    let client = unbound.for_environment(environment.clone());
    let Reply::Project(project) = client
        .request(Request::OpenProject {
            checkout: checkout.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("expected the remote project")
    };
    let Reply::Project(other) = client
        .request(Request::OpenProject {
            checkout: other_checkout,
        })
        .await
        .unwrap()
    else {
        panic!("expected the other project")
    };
    let thread = ThreadId("remote-thread".into());
    let Reply::Receipt(_) = client
        .request(Request::Launch {
            project: project.id.clone(),
            thread: thread.clone(),
            command: CommandId("open".into()),
            name: "Remote work".into(),
        })
        .await
        .unwrap()
    else {
        panic!("expected launch receipt")
    };
    assert!(
        matches!(client.request(Request::List { project: other.id.clone() }).await, Ok(Reply::Conversations(threads)) if threads.is_empty())
    );
    assert!(matches!(
        client
            .request(Request::Detail {
                project: other.id.clone(),
                thread: thread.clone(),
                after: None,
                before: None
            })
            .await,
        Err(ClientError::Rejected(_))
    ));
    let send = Request::Send {
        project: project.id.clone(),
        thread: thread.clone(),
        command: CommandId("first-message".into()),
        text: "Write the remote result.".into(),
    };
    let Reply::Receipt(receipt) = client.request(send.clone()).await.unwrap() else {
        panic!("expected send receipt")
    };
    let detail = |after| Request::Detail {
        project: project.id.clone(),
        thread: thread.clone(),
        after,
        before: None,
    };
    let Reply::Detail(initial) = client.request(detail(None)).await.unwrap() else {
        panic!("expected conversation detail")
    };
    drop(client);
    fs::write(checkout.join("finish-turn"), "").unwrap();

    let unbound = Client::new(&socket).unwrap();
    assert_eq!(identify(&unbound).await, environment);
    let client = unbound.for_environment(environment);
    assert!(
        matches!(client.request(send).await, Ok(Reply::Receipt(retried)) if retried == receipt)
    );
    let mut cursor = initial.history.sequence;
    let completed = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Reply::Detail(snapshot) = client.request(detail(Some(cursor))).await.unwrap() {
                cursor = snapshot.history.sequence;
                if snapshot
                    .latest_run
                    .as_ref()
                    .is_some_and(|run| run.status.terminal())
                {
                    break snapshot;
                }
            }
        }
    })
    .await
    .expect("remote turn should finish");
    assert_eq!(
        completed.latest_run.as_ref().unwrap().status,
        RunStatus::Completed
    );
    assert_eq!(
        completed
            .history
            .messages
            .iter()
            .filter(|item| item.message.role == Role::User)
            .count(),
        1
    );
    let assistant = completed
        .history
        .messages
        .iter()
        .find(|item| item.message.role == Role::Assistant)
        .expect("assistant reply");
    assert!(assistant.truncated);
    let message_body = |project| Request::MessageBody {
        project,
        thread: thread.clone(),
        message: assistant.message.id.clone(),
    };
    assert!(
        matches!(client.request(message_body(project.id.clone())).await, Ok(Reply::MessageBody(body))
            if body.starts_with(&assistant.message.text) && body.ends_with("End of remote result."))
    );
    assert!(matches!(
        client.request(message_body(other.id)).await,
        Err(ClientError::Rejected(_))
    ));
    assert_eq!(
        fs::read_to_string(checkout.join("turns.txt")).unwrap(),
        "turn/start\n"
    );
    assert_eq!(
        fs::read_to_string(checkout.join("remote-result.txt")).unwrap(),
        "Written by the remote provider.\n"
    );
    drop(client);
    stop.send(()).unwrap();
    service.await.unwrap().unwrap();
    runtime.close().await.unwrap();
    assert!(!socket.exists());
}
