use super::*;
use std::{
    cell::Cell,
    io::{Cursor, Read},
    rc::Rc,
};

struct CountedRead<R> {
    inner: R,
    calls: Rc<Cell<usize>>,
}

impl<R: Read> Read for CountedRead<R> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.calls.set(self.calls.get() + 1);
        self.inner.read(bytes)
    }
}

#[test]
fn settings_decode_reads_in_blocks() {
    let source = "g".repeat(32_000);
    let bytes = serde_json::to_vec(&json!({"source": source, "model":"fixture"})).unwrap();
    let calls = Rc::new(Cell::new(0));
    let input = CountedRead {
        inner: Cursor::new(bytes),
        calls: calls.clone(),
    };
    let settings = Settings::decode(input).unwrap();
    assert_eq!(settings.source, source);
    assert_eq!(settings.model.as_deref(), Some("fixture"));
    assert!(calls.get() <= 6, "settings required {} reads", calls.get());
}

#[test]
fn settings_read_keeps_missing_invalid_and_fresh_file_behavior() {
    let directory = tempfile::tempdir().unwrap();
    assert!(
        Settings::read_for_move(directory.path())
            .unwrap()
            .model
            .is_none()
    );
    let path = directory.path().join("gateway.json");
    fs::write(&path, br#"{"model":"first"}"#).unwrap();
    assert_eq!(
        Settings::read_for_move(directory.path())
            .unwrap()
            .model
            .as_deref(),
        Some("first")
    );
    fs::write(&path, br#"{"model":"second"}"#).unwrap();
    assert_eq!(
        Settings::read_for_move(directory.path())
            .unwrap()
            .model
            .as_deref(),
        Some("second")
    );
    for malformed in [r#"{"model":17}"#, r#"{"model":"ok"} trailing"#, "{"] {
        fs::write(&path, malformed).unwrap();
        let error = Settings::read_for_move(directory.path()).err().unwrap();
        assert!(
            error
                .to_string()
                .contains("Invalid gateway session settings")
        );
    }
}

#[test]
#[ignore = "manual settings read benchmark"]
fn compare_settings_file_reads() {
    use std::{hint::black_box, time::Instant};
    let directory = tempfile::tempdir().unwrap();
    let value = Settings {
        source: "gui".into(),
        model: Some("fixture-model".into()),
        cwd: Some(PathBuf::from("/work/project")),
        creation_key: Some("00000000-0000-0000-0000-000000000000".into()),
        creation_fingerprint: Some("0123456789abcdef".repeat(4)),
        creation_model: Some("fixture-model".into()),
        metadata_revision: 10,
        ..Default::default()
    };
    value.save(directory.path()).unwrap();
    let path = directory.path().join("gateway.json");
    let bytes = fs::metadata(&path).unwrap().len();
    for buffered in [false, true, true, false] {
        let calls = Rc::new(Cell::new(0));
        let started = Instant::now();
        for _ in 0..5_000 {
            let reader = CountedRead {
                inner: File::open(&path).unwrap(),
                calls: calls.clone(),
            };
            let parsed: Settings = if buffered {
                Settings::decode(reader).unwrap()
            } else {
                serde_json::from_reader(reader).unwrap()
            };
            assert_eq!(parsed.model, value.model);
            black_box(parsed);
        }
        println!(
            "buffered={buffered} bytes={bytes} files=5000 reads={} elapsed_us={}",
            calls.get(),
            started.elapsed().as_micros()
        );
    }
}
