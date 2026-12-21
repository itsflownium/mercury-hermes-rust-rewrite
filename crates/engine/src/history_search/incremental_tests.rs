use crate::db;
use rusqlite::Connection;
use serde_json::json;

fn observe_changes(db: &Connection) {
    db.execute_batch(
        "CREATE TEMP TABLE touched (event TEXT);
         CREATE TEMP TRIGGER observe_insert AFTER INSERT ON main.search_messages BEGIN
           INSERT INTO touched VALUES ('insert ' || new.message_index);
         END;
         CREATE TEMP TRIGGER observe_update AFTER UPDATE ON main.search_messages BEGIN
           INSERT INTO touched VALUES ('update ' || new.message_index);
         END;
         CREATE TEMP TRIGGER observe_delete AFTER DELETE ON main.search_messages BEGIN
           INSERT INTO touched VALUES ('delete ' || old.message_index);
         END;",
    )
    .unwrap();
}

fn save(db: &Connection, body: &str, expected: &[&str]) {
    db.execute("DELETE FROM touched", []).unwrap();
    db.execute("UPDATE turns SET body = ?1", [body]).unwrap();
    let mut statement = db
        .prepare("SELECT event FROM touched ORDER BY event")
        .unwrap();
    let changes = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(changes, expected);
    // Compare every posting with the external content table, including removed text.
    db.execute(
        "INSERT INTO search_fts(search_fts, rank) VALUES ('integrity-check', 1)",
        [],
    )
    .unwrap();
}

fn matches(db: &Connection, term: &str) -> i64 {
    db.query_row(
        "SELECT count(*) FROM search_fts WHERE search_fts MATCH ?1",
        [term],
        |row| row.get(0),
    )
    .unwrap()
}

#[test]
fn only_changes_visible_messages_and_keeps_their_positions() {
    let root = tempfile::tempdir().unwrap();
    let db = db::open(root.path()).unwrap();
    db.execute_batch(
        r#"INSERT INTO conversations(id, format) VALUES ('sessions/example', 1);
           INSERT INTO turns VALUES ('sessions/example', 0, '{"prompt":"question"}');"#,
    )
    .unwrap();
    observe_changes(&db);
    let mut body = json!({
        "prompt": "question",
        "entries": [
            {"role":"assistant","text":"prelude"},
            {"role":"tool","result":"original"}
        ]
    });
    save(&db, &body.to_string(), &["insert 1", "insert 2"]);
    save(&db, &body.to_string(), &[]);
    body["status"] = json!("complete");
    save(&db, &body.to_string(), &[]);
    body["entries"][0]["role"] = json!("user");
    save(&db, &body.to_string(), &["update 1"]);
    let role: String = db
        .query_row(
            "SELECT role FROM search_messages WHERE message_index = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(role, "user");
    body["entries"][1]["result"] = json!("replacement");
    save(&db, &body.to_string(), &["update 2"]);
    assert_eq!(matches(&db, "original"), 0);
    assert_eq!(matches(&db, "replacement"), 1);
    body["entries"][0] = json!({"role": "system", "text":"hidden"});
    save(&db, &body.to_string(), &["delete 1"]);
    assert_eq!(matches(&db, "hidden"), 0);
    assert_eq!(matches(&db, "prelude"), 0);
    body["entries"] = json!([]);
    save(&db, &body.to_string(), &["delete 2"]);
    save(&db, "{malformed", &["delete 0"]);
    assert_eq!(matches(&db, "question"), 0);
    save(&db, &body.to_string(), &["insert 0"]);
    assert_eq!(matches(&db, "question"), 1);
}

#[test]
fn upgrades_old_triggers_in_place_and_keeps_reopens_read_only() {
    let root = tempfile::tempdir().unwrap();
    let db = db::open(root.path()).unwrap();
    db.execute_batch(
        r#"INSERT INTO conversations(id, format) VALUES ('sessions/example', 1);
           INSERT INTO turns VALUES ('sessions/example', 0, '{"prompt":"retained"}');
           DROP TRIGGER search_messages_update;
           DROP TRIGGER search_turn_update;
           CREATE TRIGGER search_turn_update AFTER UPDATE OF body ON turns BEGIN
             DELETE FROM search_messages WHERE conversation = old.conversation AND turn_index = old.position;
             INSERT INTO search_messages(conversation, turn_index, message_index, role, body)
             SELECT conversation, turn_index, message_index, role, body FROM search_projection
             WHERE conversation = new.conversation AND turn_index = new.position;
           END;"#,
    ).unwrap();
    drop(db);
    let upgraded = db::open_existing(root.path()).unwrap().unwrap();
    observe_changes(&upgraded);
    assert_eq!(matches(&upgraded, "retained"), 1);
    save(
        &upgraded,
        r#"{"prompt":"retained","entries":[{"role":"assistant","text":"reply"}]}"#,
        &["insert 1"],
    );
    save(
        &upgraded,
        r#"{"prompt":"revised"}"#,
        &["delete 1", "update 0"],
    );
    assert_eq!(matches(&upgraded, "revised"), 1);
    assert_eq!(matches(&upgraded, "retained"), 0);

    upgraded
        .execute("DROP TABLE skill_revision_integrity", [])
        .unwrap();
    drop(upgraded);
    let mut current = db::open(root.path()).unwrap();
    assert!(db::has_table(&current, "skill_revision_integrity").unwrap());
    let writer = db::writing(&mut current).unwrap();
    let reader = db::open_existing(root.path()).unwrap().unwrap();
    assert_eq!(matches(&reader, "revised"), 1);
    for (setting, value) in [
        ("synchronous", 2),
        ("secure_delete", 1),
        ("fullfsync", 1),
        ("checkpoint_fullfsync", 1),
    ] {
        assert_eq!(
            reader
                .pragma_query_value(None, setting, |row| row.get::<_, i32>(0))
                .unwrap(),
            value,
            "{setting}"
        );
    }
    writer.rollback().unwrap();
}
