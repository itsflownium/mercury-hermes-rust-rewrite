//! Manual storage measurements on a temporary profile. The timed section
//! uses the same transaction, row changes and receipt as the native writer.
use super::*;
use serde_json::json;
use std::time::{Duration, Instant};

const ROUNDS: usize = 50;

fn measure<T>(samples: &mut Vec<Duration>, step: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let value = step();
    samples.push(start.elapsed());
    value
}

fn report(label: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let p50 = times[times.len().div_ceil(2) - 1];
    let p95 = times[(times.len() * 95).div_ceil(100) - 1];
    println!(
        "storage {label} samples={} p50_us={} p95_us={}",
        times.len(),
        p50.as_micros(),
        p95.as_micros()
    );
}

fn append_result(record: &mut NativeRecord, index: usize) {
    let finished = index == ROUNDS;
    let turn = &mut record.history.turns[0];
    let id = format!("call-{index}");
    turn.entries.push(Entry::Assistant {
        continuation: None,
        text: String::new(),
        calls: vec![ToolCall {
            id: id.clone(),
            name: "read_file".into(),
            arguments: "{}".into(),
        }],
    });
    turn.entries.push(Entry::Tool {
        id,
        name: "read_file".into(),
        approved: true,
        result: "x".repeat(2048),
        content: None,
    });
    if finished {
        turn.entries.push(Entry::Assistant {
            continuation: None,
            text: "done".into(),
            calls: vec![],
        });
        turn.status = Status::Complete;
    }
    record.authority = Some(json!({"receipts":[{
        "id":"one","turn_index":0,"generation":1,
        "status":if finished {"terminal"} else {"started"}
    }]}));
}

#[test]
#[ignore = "manual disk benchmark with 50 tool results and full durability"]
fn measure_tool_turn_storage() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("sessions").join("one");
    fs::create_dir_all(&dir).unwrap();
    let (root, id) = db::place(&dir);
    let mut writer = db::open(&root).unwrap();
    let mut before = None;
    let mut record = NativeRecord::default();
    record.history.turns.push(Turn {
        prompt: "Measure tool saves".into(),
        context: String::new(),
        model: "fixture".into(),
        entries: vec![],
        status: Status::Running,
        attachments: vec![],
        message_times: vec![],
    });
    let (mut opens, mut begins, mut writes, mut commits) = (vec![], vec![], vec![], vec![]);
    for index in 1..=ROUNDS {
        // A live chat retains its writer. Profile reads open separately.
        drop(measure(&mut opens, || {
            db::open_existing(&root).unwrap().unwrap()
        }));
        append_result(&mut record, index);
        let change = measure(&mut begins, || db::writing(&mut writer).unwrap());
        measure(&mut writes, || {
            write_changes(&change, &id, before.as_ref(), &record).unwrap()
        });
        measure(&mut commits, || change.commit().unwrap());
        before = Some(record.clone());
    }
    drop(writer);
    assert_eq!(
        read_conversation(&dir).unwrap(),
        (record.history, record.authority)
    );
    report("open_existing", opens);
    report("begin_immediate", begins);
    report("write_changes", writes);
    report("commit", commits);
}
