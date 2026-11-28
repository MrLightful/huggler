use super::*;
use std::{hint::black_box, time::Instant};

fn open_conversation(directory: &Path) -> Result<(Database, ThreadId)> {
    let mut db = Database::open(directory)?;
    let project = db.project(directory)?;
    let thread = ThreadId("benchmark".into());
    db.dispatch(&Command {
        id: CommandId("launch".into()),
        thread_id: thread.clone(),
        action: Action::Launch {
            project: project.id,
            name: "Benchmark".into(),
            model: None,
        },
    })?;
    Ok((db, thread))
}

fn measure(label: &str, mut sample: impl FnMut() -> Result<()>) -> Result<()> {
    const SAMPLES: usize = 11;
    sample()?;
    let mut elapsed = [0.0; SAMPLES];
    for duration in &mut elapsed {
        let start = Instant::now();
        sample()?;
        *duration = start.elapsed().as_secs_f64() * 1000.0;
    }
    elapsed.sort_by(f64::total_cmp);
    eprintln!(
        "{label}, median of {SAMPLES} reads: {:.3} ms",
        elapsed[SAMPLES / 2]
    );
    Ok(())
}

fn live_activity(count: usize, excerpt_bytes: usize) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (mut db, thread) = open_conversation(directory.path())?;
    let (receipt, _) = db.dispatch(&Command {
        id: CommandId("send".into()),
        thread_id: thread.clone(),
        action: Action::Send {
            text: "Review the patch".into(),
        },
    })?;
    let run = receipt.run_id.unwrap();
    db.update(&thread, &run, Update::Started(None))?;
    let excerpt = "x".repeat(excerpt_bytes);
    for index in 0..count {
        db.update(
            &thread,
            &run,
            Update::Activity(
                ActivityItem {
                    id: format!("tool-{index}"),
                    kind: ActivityKind::Tool,
                    title: "Read file".into(),
                    status: ActivityStatus::Completed,
                    timestamp_ms: None,
                },
                None,
                ToolTracePayload {
                    input: Some(excerpt.clone()),
                    result: Some(excerpt.clone()),
                },
            ),
        )?;
    }
    let detail = db.detail(&thread, None, "", 32)?;
    let activity = &detail.activity[0];
    assert_eq!(activity.counts.unwrap().tools as usize, count);
    assert_eq!(activity.items.len(), count.min(64));
    measure(
        &format!("{count} tools, {excerpt_bytes} bytes per input and result"),
        || {
            black_box(db.detail(&thread, None, "", 32)?);
            Ok(())
        },
    )
}

#[test]
#[ignore = "performance benchmark, run in isolation"]
fn live_activity_typical() -> Result<()> {
    live_activity(12, 256)
}

#[test]
#[ignore = "performance benchmark, run in isolation"]
fn live_activity_payload_heavy() -> Result<()> {
    live_activity(1500, 16 * 1024)
}
