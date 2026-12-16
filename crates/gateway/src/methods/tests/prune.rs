use super::*;

fn config() -> Config {
    Config { kind: Default::default(), commandcode_env_zdr: None, cliproxyapi: None, base_url: "http://127.0.0.1:1/v1".into(), model: "fixture".into(), api_key: String::new() }
}

#[tokio::test]
async fn a_failed_delete_reports_committed_ids_and_restores_archive_state() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config())).await.unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    let mut ids = Vec::new();
    for title in ["First", "Second", "Third"] {
        let id = call("session.create", json!({"title":title})).await.unwrap()["session_id"].as_str().unwrap().to_owned();
        call("session.close", json!({"session_id":id})).await.unwrap();
        ids.push(id);
    }
    // Keep the foreground marker off the three so all of them are prune targets.
    let keeper = call("session.create", json!({"title":"Keeper"})).await.unwrap()["session_id"].as_str().unwrap().to_owned();
    call("session.close", json!({"session_id":keeper})).await.unwrap();
    // Reject only the second chat's catalog record removal: the first deletion
    // commits, the second fails, and the third is never tried.
    let db = rusqlite::Connection::open(dir.path().join("mercury.db")).unwrap();
    db.execute_batch(&format!(
        "CREATE TRIGGER reject_second_delete BEFORE DELETE ON records
         WHEN OLD.document = 'catalog' AND OLD.kind = 'session' AND OLD.id = '{}'
         BEGIN SELECT RAISE(ABORT, 'fixture rejected the second delete'); END;", ids[1])).unwrap();
    let failed = call("session.prune", json!({"ids": &ids})).await.unwrap_err();
    assert_eq!(failed.data["committed"], 1, "{failed:?}");
    assert_eq!(failed.data["committed_ids"], json!([&ids[0]]), "{failed:?}");
    assert_eq!(failed.data["stopped_at"], json!(&ids[1]), "{failed:?}");
    // Verify the stored archive state directly: the failed chat is not archived
    // (either the restore succeeded or the archive step never committed the flag).
    assert!(!shared.library.session(&ids[1]).unwrap().archived,
        "the failed chat keeps its archive state");
    assert!(shared.library.session(&ids[0]).is_err(), "the committed deletion is gone");
    assert!(!shared.library.session(&ids[2]).unwrap().archived, "the third chat is untouched");
    db.execute_batch("DROP TRIGGER reject_second_delete;").unwrap();
    // The retry finishes the two remaining chats and reports the committed one as skipped.
    let retried = call("session.prune", json!({"ids": &ids})).await.unwrap();
    assert_eq!(retried["deleted"], 2, "{retried}");
    assert_eq!(retried["skipped_ids"], json!([&ids[0]]), "{retried}");
    assert!(shared.library.session(&ids[1]).is_err());
    assert!(shared.library.session(&ids[2]).is_err());
    assert!(shared.library.session(&keeper).is_ok());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_interrupted_archive_is_cleaned_up_on_retry() {
    let dir = tempfile::tempdir().unwrap();
    let ids = {
        let gateway = Gateway::start(GatewayConfig::new(dir.path(), config())).await.unwrap();
        let local = peer(true);
        let call = async |method: &str, params: Value| gateway.shared.dispatch(method, &params, &local).await;
        let mut ids = Vec::new();
        for title in ["Interrupted", "Keeper", "Remaining"] {
            let id = call("session.create", json!({"title":title})).await.unwrap()["session_id"].as_str().unwrap().to_owned();
            call("session.close", json!({"session_id":id})).await.unwrap();
            ids.push(id);
        }
        // Simulate an interruption between archive and delete:
        // the archive write committed, the deletion never ran.
        call("catalog.session.set", json!({"session_id":ids[0],"archived":true})).await.unwrap();
        gateway.shutdown().await.unwrap();
        ids
    };
    // Reopen and prune all three with ids mode.
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config())).await.unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    let pruned = call("session.prune", json!({"ids": &ids})).await.unwrap();
    // The last created session (Remaining / ids[2]) is the active one in the
    // catalog; ids mode skips the active session.
    assert_eq!(pruned["deleted"], 2, "{pruned}");
    assert_eq!(pruned["skipped_ids"], json!([&ids[2]]), "{pruned}");
    assert!(shared.library.session(&ids[0]).is_err(), "the interrupted archive is cleaned up");
    assert!(shared.library.session(&ids[1]).is_err());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_chat_that_is_the_active_session_is_skipped_by_filters_mode() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config())).await.unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    // Create two chats. Close and archive both.
    let old = call("session.create", json!({"title":"Old"})).await.unwrap()["session_id"].as_str().unwrap().to_owned();
    call("session.close", json!({"session_id":old})).await.unwrap();
    call("catalog.session.set", json!({"session_id":old,"archived":true})).await.unwrap();
    let foreground = call("session.create", json!({"title":"Foreground"})).await.unwrap()["session_id"].as_str().unwrap().to_owned();
    call("session.close", json!({"session_id":foreground})).await.unwrap();
    call("catalog.session.set", json!({"session_id":foreground,"archived":true})).await.unwrap();
    // Make foreground the active session.
    call("session.resume", json!({"session_id":foreground})).await.unwrap();
    // Filters mode must skip the active chat.
    let pruned = call("session.prune", json!({"filters":{"older_than_days":0}})).await.unwrap();
    assert_eq!(pruned["deleted"], 1, "{pruned}");
    assert_eq!(pruned["skipped"], 1, "{pruned}");
    assert!(shared.library.session(&old).is_err(), "the idle archived chat is gone");
    assert!(shared.library.session(&foreground).is_ok(), "the active chat survives");
    gateway.shutdown().await.unwrap();
}

