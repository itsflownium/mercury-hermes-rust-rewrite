use super::*;

#[test]
fn identity_event_is_opaque_for_scoped_readers_at_the_same_sequence() {
    let identity = json!({"type":"approval.request", "seq":17, "session_id":"s",
        "replay_epoch":"epoch", "payload":{"tool_name":"ego_identity", "identity_draft":{"text":"private"}}});
    let projected = project_event(&identity, true);
    assert_eq!(projected["type"], "event.redacted");
    assert!(projected["payload"].is_null());
    assert_eq!(projected["seq"], 17);
    assert_eq!(projected["replay_epoch"], "epoch");
    assert_eq!(project_event(&identity, false), identity);
    let marker_only = json!({"type":"approval.request", "seq":18, "payload":{"identity_draft":"private"}});
    assert_eq!(project_event(&marker_only, true)["type"], "event.redacted");
    let ordinary = json!({"type":"approval.request", "seq":19, "payload":{"tool_name":"terminal"}});
    assert_eq!(project_event(&ordinary, true), ordinary);
}

#[test]
fn message_count_matches_transcript_row_count() {
    let empty = History::default();
    assert_eq!(message_count(&empty), 0);
    assert_eq!(message_count(&empty), transcript("sid", &empty, None).len());

    let mut single_prompt = History::default();
    single_prompt.turns.push(mercury_engine::Turn {
        prompt: "hello".into(),
        attachments: Vec::new(),
        context: String::new(),
        model: "test".into(),
        entries: Vec::new(),
        status: mercury_engine::Status::Complete,
        message_times: Vec::new(),
    });
    assert_eq!(message_count(&single_prompt), 1);
    assert_eq!(message_count(&single_prompt), transcript("sid", &single_prompt, None).len());

    let mut multi = single_prompt.clone();
    multi.turns.push(mercury_engine::Turn {
        prompt: "next".into(),
        attachments: Vec::new(),
        context: String::new(),
        model: "test".into(),
        entries: vec![
            Entry::Assistant { text: "reply".into(), calls: Vec::new(), continuation: None },
            Entry::Tool {
                id: "call-1".into(),
                name: "echo".into(),
                result: "ok".into(),
                approved: true,
                content: None,
            },
        ],
        status: mercury_engine::Status::Complete,
        message_times: Vec::new(),
    });
    assert_eq!(message_count(&multi), 4);
    assert_eq!(message_count(&multi), transcript("sid", &multi, None).len());
}

#[tokio::test]
async fn live_listing_bounds_previews_and_respects_scoped_rows() {
    let home = tempfile::tempdir().unwrap();
    let gateway = Gateway::start(GatewayConfig::new(home.path(), Config::default()))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let chat = shared
        .library
        .create_session(None, Some("Listing"))
        .unwrap();
    let session = shared.session(&chat.id).await.unwrap();
    let catalog = shared.library.catalog_snapshot().unwrap();
    let sessions = HashMap::from([(chat.id.clone(), session.clone())]);
    let mut filter = ListFilter {
        title: None,
        query: None,
        workspace: None,
        archive: mercury_library::ArchiveFilter::Active,
        include_hidden: false,
        live_only: true,
        canonical: true,
        compact: false,
        scoped_sessions: None,
    };
    let row = |filter: &ListFilter| {
        shared
            .list_row(&sessions, filter, None, &catalog, &chat)
            .unwrap()
            .unwrap()
    };
    assert_eq!(row(&filter)["message_count"], 0);
    {
        let mut view = lock(&session.view);
        view.history.turns.push(mercury_engine::Turn {
            prompt: "界".repeat(161),
            context: String::new(),
            attachments: vec![],
            model: "fixture".into(),
            entries: vec![Entry::Assistant {
                text: "é".repeat(161),
                continuation: None,
                calls: vec![],
            }],
            status: Status::Running,
            message_times: vec![],
        });
        view.running = true;
    }
    let canonical = row(&filter);
    assert_eq!(canonical["preview"], "界".repeat(160));
    assert_eq!(canonical["message_count"], 2);
    assert_eq!(canonical["last_reply"], "é".repeat(160));
    assert_eq!(canonical["running"], true);
    filter.canonical = false;
    filter.compact = true;
    let compact = row(&filter);
    assert_eq!(compact["preview"], canonical["preview"]);
    assert_eq!(compact["message_count"], 2);
    assert_eq!(compact["status"], "running");
    assert!(compact.get("last_reply").is_none());
    filter.scoped_sessions = Some([chat.id.clone()].into());
    let scoped = row(&filter);
    assert!(scoped.get("preview").is_none());
    assert!(scoped.get("message_count").is_none());
    assert!(scoped.get("last_reply").is_none());
    lock(&session.view).running = false;
    gateway.shutdown().await.unwrap();
}
