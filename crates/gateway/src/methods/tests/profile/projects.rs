use super::*;

#[tokio::test]
async fn projects_delete_and_project_sessions_match_the_stored_state() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path().join("data"), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    let folder = dir.path().join("Design");
    fs::create_dir(&folder).unwrap();
    let made = call(
        "projects.create",
        json!({"name":"Design work","folders":[folder],"use":true}),
    )
    .await
    .unwrap();
    let id = made["project"]["id"].as_str().unwrap().to_owned();
    let chat = shared
        .library
        .create_session(Some(&id), Some("Project chat"))
        .unwrap();

    let node = call("projects.project_sessions", json!({"project_id":id}))
        .await
        .unwrap()["project"]
        .clone();
    assert_eq!(node["id"], id);
    assert_eq!(node["label"], "Design work");
    assert_eq!(node["sessionCount"].as_u64(), Some(1));
    assert_eq!(node["sessionIds"][0], chat.id);
    assert_eq!(node["repos"][0]["groups"][0]["sessions"][0]["id"], chat.id);
    assert_eq!(
        node["repos"][0]["groups"][0]["sessions"][0]["title"],
        "Project chat"
    );
    assert_eq!(
        call(
            "projects.project_sessions",
            json!({"project_id":"project-missing"})
        )
        .await
        .unwrap()["project"],
        json!(null)
    );
    assert!(call("projects.project_sessions", json!({})).await.is_err());

    // Detaching only the catalog entry strands a project-bound memory source.
    let mut saved = Settings {
        memory_binding: Some(CaptureBinding {
            profile_id: shared.profile_id.clone(),
            principal_id: "owner".into(),
            project_id: Some(id.clone()),
            rel_id: "rel".into(),
            phy_id: "phy".into(),
        }),
        ..Settings::default()
    };
    saved.save(&chat.directory).unwrap();
    assert!(call("projects.delete", json!({"id":id})).await.is_err());
    assert_eq!(
        shared
            .library
            .session(&chat.id)
            .unwrap()
            .project_id
            .as_deref(),
        Some(id.as_str())
    );
    assert_eq!(shared.library.selected_project().unwrap().unwrap().id, id);
    saved.memory_binding = None;
    saved.cwd = Some(folder.clone());
    saved.save(&chat.directory).unwrap();
    assert!(call("projects.delete", json!({"id":id})).await.is_err());
    saved.cwd = None;
    saved.save(&chat.directory).unwrap();

    let deleted = call("projects.delete", json!({"id":id})).await.unwrap();
    assert_eq!(deleted["projects"], json!([]));
    assert_eq!(deleted["active_id"], json!(null));
    assert!(call("projects.get", json!({"id":id})).await.is_err());
    assert!(call("projects.delete", json!({"id":id})).await.is_err());
    // The chat survives, detached from the deleted project.
    assert_eq!(shared.library.session(&chat.id).unwrap().project_id, None);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn projects_archive_and_restore_match_the_stored_state() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path().join("data"), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    let folder = dir.path().join("Design");
    fs::create_dir(&folder).unwrap();
    let made = call(
        "projects.create",
        json!({"name":"Design work","folders":[folder],"use":true}),
    )
    .await
    .unwrap();
    let id = made["project"]["id"].as_str().unwrap().to_owned();
    assert_eq!(made["project"]["archived"], json!(false));
    let chat = shared
        .library
        .create_session(Some(&id), Some("Project chat"))
        .unwrap();

    let archived = call("projects.archive", json!({"id":id})).await.unwrap();
    assert_eq!(archived["projects"].as_array().unwrap().len(), 1);
    assert_eq!(archived["projects"][0]["id"], id);
    assert_eq!(archived["projects"][0]["archived"], json!(true));
    assert_eq!(archived["active_id"], id);
    assert_eq!(
        call("projects.get", json!({"id":id})).await.unwrap()["project"]["archived"],
        json!(true)
    );
    // The chat stays linked to the archived project, unlike a deletion.
    assert_eq!(
        shared.library.session(&chat.id).unwrap().project_id,
        Some(id.clone())
    );
    assert_eq!(
        call("projects.project_sessions", json!({"project_id":id}))
            .await
            .unwrap()["project"]["sessionCount"],
        json!(1)
    );

    let restored = call("projects.archive", json!({"id":id,"restore":true}))
        .await
        .unwrap();
    assert_eq!(restored["projects"][0]["archived"], json!(false));
    assert_eq!(
        call("projects.get", json!({"id":id})).await.unwrap()["project"]["archived"],
        json!(false)
    );

    let missing = call("projects.archive", json!({"id":"project-missing"}))
        .await
        .unwrap_err();
    assert_eq!(missing.code, 4004);
    assert!(call("projects.archive", json!({})).await.is_err());
    // A non-local peer may look, and may not archive.
    let other = peer(false);
    assert!(
        shared
            .dispatch("projects.archive", &json!({"id":id}), &other)
            .await
            .is_err()
    );
    assert!(
        shared
            .dispatch("projects.list", &json!({}), &other)
            .await
            .is_ok()
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn projects_tree_discovery_and_folders_match_the_contract_shape() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path().join("data"), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    let site = dir.path().join("Site");
    let docs = dir.path().join("Docs");
    let elsewhere = dir.path().join("Elsewhere");
    for folder in [&site, &docs, &elsewhere] {
        fs::create_dir(folder).unwrap();
    }
    let made = call(
        "projects.create",
        json!({"name":"Site work","folders":[site,docs],"use":true}),
    )
    .await
    .unwrap();
    let id = made["project"]["id"].as_str().unwrap().to_owned();
    assert_eq!(made["project"]["folders"].as_array().unwrap().len(), 2);
    let chat = shared
        .library
        .create_session(Some(&id), Some("Project chat"))
        .unwrap();
    let docs_cwd = fs::canonicalize(&docs).unwrap();
    Settings {
        cwd: Some(docs_cwd.clone()),
        ..Default::default()
    }
    .save(&chat.directory)
    .unwrap();
    shared.library.touch_session(&chat.id).unwrap();
    let loose = shared
        .library
        .create_session(None, Some("Loose chat"))
        .unwrap();
    shared.library.touch_session(&loose.id).unwrap();

    let assert_docs_chat = |tree: &Value, primary: bool| {
        let node = tree["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == json!(id))
            .unwrap();
        assert_eq!(node["previewSessions"][0]["cwd"], json!(docs_cwd));
        assert!(node["previewSessions"][0]["git_repo_root"].is_null());
        let groups = node["repos"][0]["groups"].as_array().unwrap();
        let docs_group = groups
            .iter()
            .find(|group| group["path"] == json!(docs_cwd))
            .unwrap();
        assert_eq!(docs_group["sessions"][0]["id"], chat.id);
        assert_eq!(docs_group["isMain"], primary);
        assert!(groups.iter().all(|group| group.get("isKanban").is_none()));
        assert!(
            groups
                .iter()
                .filter(|group| group["path"] != json!(docs_cwd))
                .all(|group| group["sessions"].as_array().unwrap().is_empty())
        );
    };
    assert_docs_chat(&call("projects.tree", json!({})).await.unwrap(), false);
    let site_cwd = fs::canonicalize(&site).unwrap();
    let assert_discovered_counts = |reply: &Value| {
        let repos = reply["repos"].as_array().unwrap();
        let docs_row = repos
            .iter()
            .find(|row| row["root"] == json!(docs_cwd))
            .unwrap();
        assert_eq!(docs_row["sessions"], json!(1));
        assert!(docs_row["last_active"].as_f64().unwrap() > 0.0);
        let site_row = repos
            .iter()
            .find(|row| row["root"] == json!(site_cwd))
            .unwrap();
        assert_eq!(site_row["sessions"], json!(0));
        assert_eq!(site_row["last_active"].as_f64(), Some(0.0));
    };
    assert_discovered_counts(&call("projects.discover_repos", json!({})).await.unwrap());
    let switched = call("projects.set_primary", json!({"id":id,"path":docs}))
        .await
        .unwrap();
    assert_eq!(
        switched["project"]["primary_path"],
        json!(fs::canonicalize(&docs).unwrap())
    );
    assert_docs_chat(&call("projects.tree", json!({})).await.unwrap(), true);
    assert_discovered_counts(&call("projects.discover_repos", json!({})).await.unwrap());
    assert!(
        call("projects.set_primary", json!({"id":id,"path":elsewhere}))
            .await
            .is_err()
    );
    assert_eq!(
        call(
            "projects.set_primary",
            json!({"id":"project-missing","path":docs})
        )
        .await
        .unwrap_err()
        .code,
        4004
    );
    let removed = call("projects.remove_folder", json!({"id":id,"path":docs}))
        .await
        .unwrap();
    assert_eq!(removed["project"]["folders"].as_array().unwrap().len(), 1);
    assert_eq!(
        removed["project"]["primary_path"],
        json!(fs::canonicalize(&site).unwrap())
    );
    let unattached = call("projects.remove_folder", json!({"id":id,"path":docs}))
        .await
        .unwrap_err();
    assert_eq!(unattached.code, 4004);
    assert_eq!(unattached.message, "Folder not found in project");
    let readded = call(
        "projects.add_folder",
        json!({"id":id,"path":docs,"label":"Docs","is_primary":true}),
    )
    .await
    .unwrap();
    assert_eq!(readded["project"]["folders"].as_array().unwrap().len(), 2);
    assert!(
        readded["project"]["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|folder| folder["is_primary"] == json!(true) && folder["label"] == json!("Docs"))
    );
    call("projects.set_primary", json!({"id":id,"path":site}))
        .await
        .unwrap();

    call("projects.set_active", json!({"id":id})).await.unwrap();
    let tree = call("projects.tree", json!({})).await.unwrap();
    let nodes = tree["projects"].as_array().unwrap();
    let node = nodes
        .iter()
        .find(|node| node["id"] == json!(id))
        .expect("project node")
        .clone();
    assert_eq!(node["label"], json!("Site work"));
    assert_eq!(node["isAuto"], json!(false));
    assert_eq!(node["isNoProject"], json!(false));
    assert_eq!(node["sessionCount"], json!(1));
    assert_eq!(node["sessionIds"], json!([chat.id]));
    assert_eq!(node["previewSessions"][0]["id"], chat.id);
    assert_eq!(node["previewSessions"][0]["title"], json!("Project chat"));
    assert_eq!(node["repos"][0]["groups"].as_array().unwrap().len(), 2);
    assert_eq!(tree["scoped_session_ids"], json!([chat.id]));
    assert_eq!(tree["active_id"], json!(id));
    let home = nodes
        .iter()
        .find(|node| node["isNoProject"] == json!(true))
        .expect("home node");
    assert_eq!(home["label"], json!("Home"));
    assert_eq!(home["sessionIds"], json!([loose.id]));
    assert!(home["previewSessions"][0]["cwd"].is_null());
    assert!(home["previewSessions"][0]["git_repo_root"].is_null());
    let limited = call("projects.tree", json!({"preview_limit":0}))
        .await
        .unwrap();
    let limited_node = limited["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == json!(id))
        .unwrap();
    assert_eq!(limited_node["previewSessions"], json!([]));
    assert_eq!(limited_node["sessionCount"], json!(1));

    shared
        .library
        .create_session(Some(&id), Some("Unknown workspace"))
        .unwrap();
    let recorded = call(
        "projects.record_repos",
        json!({"repos":[{"root":elsewhere,"label":"Elsewhere"},{"root":""},{"x":1}]}),
    )
    .await
    .unwrap();
    assert_eq!(recorded["accepted"], json!(true));
    let discovered = call("projects.discover_repos", json!({})).await.unwrap();
    let roots: Vec<&str> = discovered["repos"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|repo| repo["root"].as_str())
        .collect();
    assert!(roots.iter().any(|root| root.ends_with("Site")), "{roots:?}");
    assert!(
        roots.iter().any(|root| root.ends_with("Elsewhere")),
        "{roots:?}"
    );
    assert_discovered_counts(&discovered);
    assert_discovered_counts(&recorded);
    let scanned = call("projects.discover_repos", json!({"scan":true}))
        .await
        .unwrap();
    assert_eq!(scanned["repos"], discovered["repos"]);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn projects_tree_never_rebuckets_archived_project_chats_to_home() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path().join("data"), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    let site = dir.path().join("Site");
    fs::create_dir(&site).unwrap();
    let made = call(
        "projects.create",
        json!({"name":"Site work","folders":[site]}),
    )
    .await
    .unwrap();
    let id = made["project"]["id"].as_str().unwrap().to_owned();
    let chat = shared
        .library
        .create_session(Some(&id), Some("Archived project chat"))
        .unwrap();
    shared.library.touch_session(&chat.id).unwrap();
    let loose = shared
        .library
        .create_session(None, Some("Loose chat"))
        .unwrap();
    shared.library.touch_session(&loose.id).unwrap();
    call("projects.archive", json!({"id":id})).await.unwrap();

    let tree = call("projects.tree", json!({})).await.unwrap();
    let text = tree.to_string();
    assert!(!text.contains(&chat.id), "archived chat leaked");
    assert!(
        !text.contains("Archived project chat"),
        "archived title leaked"
    );
    assert!(!text.contains(&id), "archived project leaked");
    assert!(text.contains(&loose.id), "loose chat missing");
    assert_eq!(tree["scoped_session_ids"], json!([]));

    let listed = call("projects.project_sessions", json!({"project_id":id}))
        .await
        .unwrap();
    assert_eq!(listed["project"]["sessionIds"], json!([chat.id]));
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn projects_for_cwd_ranks_by_longest_matching_folder() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path().join("data"), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    let base = fs::canonicalize(dir.path()).unwrap();
    let shallow = base.join("a");
    let deep = shallow.join("b");
    let inside = deep.join("sub");
    fs::create_dir_all(&inside).unwrap();
    let long_other = base.join("a-very-long-nonmatching-folder-for-ranking");
    let wide = call(
        "projects.create",
        json!({"name":"Wide","folders":[shallow,long_other]}),
    )
    .await
    .unwrap();
    let wide_id = wide["project"]["id"].as_str().unwrap().to_owned();
    let deep_made = call("projects.create", json!({"name":"Deep","folders":[deep]}))
        .await
        .unwrap();
    let deep_id = deep_made["project"]["id"].as_str().unwrap().to_owned();

    let found = call("projects.for_cwd", json!({"cwd":inside}))
        .await
        .unwrap();
    assert_eq!(found["project"]["id"], json!(deep_id));
    let shallow_found = call("projects.for_cwd", json!({"cwd":shallow}))
        .await
        .unwrap();
    assert_eq!(shallow_found["project"]["id"], json!(wide_id));
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn projects_create_blank_primary_path_falls_back_to_first_folder() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path().join("data"), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    let folder = dir.path().join("Design");
    fs::create_dir(&folder).unwrap();

    let made = call(
        "projects.create",
        json!({"primary_path":"  ","name":"Design work","folders":[folder],"use":true}),
    )
    .await
    .unwrap();
    assert_eq!(
        made["project"]["primary_path"],
        json!(fs::canonicalize(&folder).unwrap())
    );
    assert_eq!(made["project"]["folders"].as_array().unwrap().len(), 1);

    assert!(
        call(
            "projects.create",
            json!({"primary_path":"","name":"Nowhere"})
        )
        .await
        .is_err()
    );
    assert_eq!(shared.library.projects().unwrap().len(), 1);
    gateway.shutdown().await.unwrap();
}
