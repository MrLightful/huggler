//! Rust host in the packed SDK's cross-process continuation test.
use huggler::{CommandId, Huggler, HugglerOptions, Provider, ProviderInstance, ThreadId};
use std::path::PathBuf;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(std::env::args_os().nth(1).expect("consumer directory"));
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("saved.json"))?)?;
    let mut options = HugglerOptions::new(dir.join("state"));
    options.storage.database_path = dir.join("custom.sqlite");
    options.storage.worktree_root = huggler::WorktreeRoot::Shared(dir.join("trees"));
    options.output.version = "fixture-sdk".into();
    let python = PathBuf::from(std::env::var_os("HUGGLER_TEST_PYTHON").expect("test Python path"));
    let mut instance = ProviderInstance::new("recorded", Provider::Codex, &python);
    instance.args = vec![
        "-X".into(),
        "utf8".into(),
        dir.join("replay-codex.py")
            .into_os_string()
            .into_string()
            .expect("UTF-8 fixture path"),
    ];
    instance.home = Some(dir.join("codex-home"));
    options.instances.push(instance);
    let rt = Huggler::open(options).await?;
    let thread = ThreadId("conversation".into());
    let snapshot = rt.read(&thread)?;
    assert_eq!(snapshot.cursor.to_string(), saved["cursor"]);
    let message = &snapshot.messages[0];
    let receipt = rt.send(
        CommandId("send-first".into()),
        thread.clone(),
        message.text.clone(),
    )?;
    assert_eq!(
        serde_json::to_value(receipt.run_id)?,
        saved["sent"]["runId"]
    );
    let title = rt.thread_title(&thread)?;
    assert!(rt.set_thread_title_if_current(&title, "Resume replay fixture")?);
    rt.close().await?;
    Ok(())
}
