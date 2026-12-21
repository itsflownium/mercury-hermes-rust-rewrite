use super::*;
use crate::storage::legacy;
use mercury_engine::{Entry, Status};
use serde_json::json;
use std::fs;

#[test]
fn project_archive_search_uses_the_primary_capture_rel_and_honors_source_projects() {
    let temp = tempfile::tempdir().unwrap();
    let library = mercury_library::Library::open(temp.path().join("profile")).unwrap();
    let mut projects = Vec::new();
    for name in ["first", "second"] {
        let path = temp.path().join(name);
        fs::create_dir(&path).unwrap();
        projects.push(library.add_project(&path).unwrap());
    }
    ProfileSettings::update(
        library.root(),
        json!({"memory_persistent_agent":true}).as_object().unwrap(),
    )
    .unwrap();
    let memory = crate::storage::open(&library, "default", true)
        .unwrap()
        .unwrap();
    let chat = library.create_session(Some(&projects[0].id), None).unwrap();
    let binding = memory.binding_for_new_session(&chat).unwrap().unwrap();
    let routes = memory
        .archive_routes(&projects, Some(&projects[0].id), false)
        .unwrap();
    assert!(
        routes
            .iter()
            .any(|(owner, _)| owner.to_string() == binding.rel_id)
    );
    assert!(
        routes
            .iter()
            .any(|(owner, _)| *owner == memory.projects[&projects[0].id])
    );
    let copied = CopiedSource {
        binding,
        session_id: chat.id,
        source_sha256: [0; 32],
        import_id: "fixture".into(),
        latest_import: None,
        terminal: false,
        tombstoned: false,
    };
    assert!(memory.archive_source_visible(&copied, &projects, Some(&projects[0].id), false));
    assert!(!memory.archive_source_visible(&copied, &projects, Some(&projects[1].id), true));
    assert!(memory.archive_source_visible(&copied, &projects, None, true));
}

fn copy_chat(
    memory: &EmbeddedMemory,
    library: &mercury_library::Library,
) -> (CopiedSource, String) {
    // Unnamed empty chats can be reused, but each import here needs its own source.
    let chat = library
        .create_session(None, Some("Copied conversation"))
        .unwrap();
    let binding = memory.binding_for_new_session(&chat).unwrap().unwrap();
    let (owner, instance) = memory.route(&binding).unwrap();
    let turn = Turn {
        message_times: vec![],
        prompt: format!("Temporary note for {}", chat.id),
        entries: vec![Entry::Assistant {
            continuation: None,
            text: "Noted".into(),
            calls: vec![],
        }],
        status: Status::Complete,
        model: "fixture".into(),
        attachments: vec![],
        context: String::new(),
    };
    let capture =
        PendingMemoryCapture::new(&binding, &chat.id, "admission", 1, 0, 10, 11, &turn).unwrap();
    let message = capture.verified_rows(&turn).unwrap()[0].message_uid.clone();
    let imported = memory.stage(&capture, &turn, None).unwrap();
    let (runtime, _) = fixture_runtime();
    let report = instance
        .process_and_drain(
            owner,
            &runtime,
            ProcessOptions {
                import_id: Some(imported.import_id.clone()),
                destination: None,
                max_episodes: 1,
            },
        )
        .unwrap();
    assert_eq!(
        report.state,
        reliquary_memory::ProcessingState::Ready,
        "{report:?}"
    );
    let status = instance
        .native_import_status(owner, &imported.import_id)
        .unwrap()
        .unwrap();
    assert_eq!(status.state, NativeImportState::Completed);
    assert!(status.receipt_digest.is_some());
    let path = memory.source_path(&chat.id).unwrap();
    (read_state(File::open(path).unwrap()).unwrap(), message)
}

fn fixture_runtime() -> (
    reliquary_memory::ConfiguredRuntime,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    use reliquary_memory::{
        ConfiguredRuntime, EmbeddingEndpoint, EmbeddingEndpointError, EmbeddingNormalization,
        GeneralEndpoint, GeneralEndpointError, HostedEmbeddingInputSemantics,
        HostedInferenceIdentity, SwitchboardEmbeddingMode,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Endpoint(Arc<AtomicUsize>);
    impl GeneralEndpoint for Endpoint {
        fn model(&self) -> &str {
            "fixture"
        }
        fn complete_json(
            &self,
            _: &str,
            _: &str,
            name: &str,
            schema: &serde_json::Value,
        ) -> std::result::Result<serde_json::Value, GeneralEndpointError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            assert_eq!(name, "insomnia_authority_disposition_ledger");
            let turns = schema["properties"]["turns"]["required"].as_array().unwrap().iter().map(|uid| {
                (uid.as_str().unwrap().to_owned(), json!([{"disposition":"omit", "authority_kind":"direct", "category":"fact",
                    "type":"project", "lifecycle":"current", "proposition":"Temporary note", "authority_source_node_id":"",
                    "grounding_source_node_id":"", "reason":"Transient fixture content"}]))
            }).collect::<serde_json::Map<_, _>>();
            Ok(json!({"turns":turns,"evidence_requests":[]}))
        }
    }
    impl EmbeddingEndpoint for Endpoint {
        fn model(&self) -> Option<&str> {
            Some("fixture")
        }
        fn dimensions(&self) -> u32 {
            2
        }
        fn normalization(&self) -> EmbeddingNormalization {
            EmbeddingNormalization::None
        }
        fn supports_bounded_embedding(&self) -> bool {
            true
        }
        fn embed(
            &self,
            _: SwitchboardEmbeddingMode,
            texts: &[String],
        ) -> std::result::Result<Vec<Vec<f32>>, EmbeddingEndpointError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(vec![vec![1.0, 0.0]; texts.len()])
        }
        fn embed_bounded(
            &self,
            mode: SwitchboardEmbeddingMode,
            texts: &[String],
            _: usize,
        ) -> std::result::Result<Vec<Vec<f32>>, EmbeddingEndpointError> {
            self.embed(mode, texts)
        }
    }
    let endpoint = Arc::new(Endpoint::default());
    let identity = HostedInferenceIdentity::new(
        "fixture",
        "fixture",
        "fixture",
        "fixture",
        2,
        HostedEmbeddingInputSemantics::Shared,
        EmbeddingNormalization::None,
    )
    .unwrap();
    let runtime = ConfiguredRuntime::hosted(endpoint.clone(), endpoint.clone(), identity).unwrap();
    (runtime, endpoint.0.clone())
}

#[test]
fn moving_vectors_requires_the_same_embedding_identity_at_both_owners() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let library = mercury_library::Library::open(temp.path().join("profile"))?;
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace)?;
    let project = library.add_project(&workspace)?;
    let memory = crate::storage::open(&library, "default", true)?.unwrap();
    let mut chat = library.create_session(None, None)?;
    let from = memory.binding_for_new_session(&chat)?.unwrap();
    chat.project_id = Some(project.id);
    let to = memory.binding_for_new_session(&chat)?.unwrap();
    let (source, reader) = memory.route(&from)?;
    let (destination, _) = memory.route(&to)?;
    assert_ne!(source, destination);
    // No vectors means there is no embedding identity to copy.
    memory.bind_move_embeddings(&from, &to)?;

    let token = "move-vector-fixture-management-token";
    let (auth, _) = TrustedHostAdmission::new([HostCredentialBinding::new(
        &from.principal_id,
        token,
        [
            OwnerGrant::ManageRel(source),
            OwnerGrant::OperateRel(source),
        ],
    )])
    .install(&memory.gateway)?;
    let manager = auth.authenticate(token)?;
    manager.workspace_management(source)?.create_memory(
        "Seed".into(),
        "Vector fixture".into(),
        "fact".into(),
        "project".into(),
        1,
    )?;
    let (runtime, _) = fixture_runtime();
    manager.build_vectors(source, &runtime, 16)?;
    assert!(reader.has_active_vectors(source)?);
    memory.bind_move_embeddings(&from, &from)?;
    assert!(memory.bind_move_embeddings(&from, &to).is_err());

    let identities = memory.directory.join("embedding-identities-v1");
    ensure_directory(&identities)?;
    let identity = json!({"provider":"fixture", "model":"fixture", "dimensions":2,
        "normalization":"none", "input_type_handling":"shared"});
    let source_path = identities.join(format!("{source}.json"));
    let target_path = identities.join(format!("{destination}.json"));
    save_new_state(&source_path, &identity)?;
    memory.bind_move_embeddings(&from, &to)?;
    assert_eq!(
        read_state::<serde_json::Value>(File::open(&target_path)?)?,
        identity
    );
    let mut changed = identity;
    changed["model"] = json!("incompatible");
    save_state(&source_path, &changed, true)?;
    assert!(memory.bind_move_embeddings(&from, &to).is_err());
    Ok(())
}

#[test]
fn cleanup_after_switching_topologies_deletes_the_original_copied_archive() {
    use std::sync::atomic::Ordering;
    let (runtime, contacts) = fixture_runtime();
    for (persistent, shared_project) in [(false, false), (true, false), (true, true)] {
        let temp = tempfile::tempdir().unwrap();
        let library = mercury_library::Library::open(temp.path().join("profile")).unwrap();
        fs::create_dir(temp.path().join("workspace")).unwrap();
        let project = library.add_project(&temp.path().join("workspace")).unwrap();
        let memory = crate::storage::open(&library, "default", true)
            .unwrap()
            .unwrap();
        let chat = library.create_session(Some(&project.id), None).unwrap();
        let binding = memory.binding_for_new_session(&chat).unwrap().unwrap();
        let (owner, instance) = memory.route(&binding).unwrap();
        let topology = Topology::read(&memory.directory).unwrap();
        let original_path = topology
            .owner_path(&memory.directory, &topology.owners[&owner])
            .unwrap();
        let scope = CopyScope::new(binding.profile_id.clone(), chat.id.clone()).unwrap();
        let turn = Turn {
            message_times: vec![],
            prompt: "Temporary note".into(),
            entries: vec![Entry::Assistant {
                continuation: None,
                text: "Noted".into(),
                calls: vec![],
            }],
            status: Status::Complete,
            model: "fixture".into(),
            attachments: vec![],
            context: String::new(),
        };
        let capture =
            PendingMemoryCapture::new(&binding, &chat.id, "admission", 1, 0, 10, 11, &turn)
                .unwrap();
        let message = capture.verified_rows(&turn).unwrap()[0].message_uid.clone();
        let imported = memory.stage(&capture, &turn, None).unwrap();
        let report = instance
            .process_and_drain(
                owner,
                &runtime,
                ProcessOptions {
                    import_id: Some(imported.import_id.clone()),
                    destination: None,
                    max_episodes: 1,
                },
            )
            .unwrap();
        assert_eq!(
            report.state,
            reliquary_memory::ProcessingState::Ready,
            "{report:?}"
        );
        assert_eq!(
            instance
                .native_import_status(owner, &imported.import_id)
                .unwrap()
                .unwrap()
                .state,
            NativeImportState::Completed
        );
        assert!(
            instance
                .read_hermes_copy_source(owner, &scope, imported.source_sha256, &message, &message)
                .unwrap()
                .is_some()
        );
        let path = memory.source_path(&chat.id).unwrap();
        drop(memory);
        let replacement = Phylactery::create(temp.path().join("another.phy")).unwrap();
        let knowledge = Rel::create(temp.path().join("shared.rel")).unwrap();
        let shared = if shared_project {
            json!({project.id.clone():knowledge.path()})
        } else {
            json!({})
        };
        ProfileSettings::update(
            library.root(),
            json!({"memory_shared_phylactery":replacement.path(),
            "memory_persistent_agent":persistent,"memory_shared_project_rels":shared})
            .as_object()
            .unwrap(),
        )
        .unwrap();
        let memory = crate::storage::open(&library, "default", true)
            .unwrap()
            .unwrap();
        assert!(memory.route(&binding).is_err());
        let mut foreign = binding.clone();
        foreign.principal_id = "another principal".into();
        assert!(memory.copied_source_owner(&foreign).is_err());
        if persistent {
            let mut wrong_project = binding.clone();
            wrong_project.project_id = Some("another project".into());
            assert!(memory.copied_source_owner(&wrong_project).is_err());
        }
        let config = Config {
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            ..Default::default()
        };
        let before = contacts.load(Ordering::Relaxed);
        let error = memory
            .rewind_source(
                &foreign,
                &chat.id,
                "rewind",
                imported.source_sha256,
                Some(&message),
                &config,
            )
            .unwrap_err();
        assert!(error.to_string().contains("another principal"));
        if persistent {
            // A rejected Core operation must restore the knowledge reader before returning.
            let mut source: CopiedSource = read_state(File::open(&path).unwrap()).unwrap();
            let latest = source.latest_import.replace("invalid".into());
            save_state(&path, &source, true).unwrap();
            assert!(memory.terminal_source(&chat.id, &config).is_err());
            let query_owner = memory.projects[&project.id];
            assert!(memory.instances[&query_owner].rel_info(query_owner).is_ok());
            let mut source: CopiedSource = read_state(File::open(&path).unwrap()).unwrap();
            source.latest_import = latest;
            save_state(&path, &source, true).unwrap();
        }
        assert!(memory.terminal_source(&chat.id, &config).unwrap());
        assert!(
            read_state::<CopiedSource>(File::open(path).unwrap())
                .unwrap()
                .tombstoned
        );
        assert_eq!(
            contacts.load(Ordering::Relaxed),
            before,
            "deletion must not contact a provider"
        );
        if persistent {
            let query_owner = memory.projects[&project.id];
            assert_eq!(
                memory.instances[&query_owner]
                    .pin_anchor(
                        reliquary_memory::EgoScope::Rel(query_owner),
                        "forbidden".into(),
                        None
                    )
                    .unwrap_err()
                    .kind(),
                ProductErrorKind::Unauthorized
            );
            let token = "read-only-knowledge-mount-verification-token";
            let (auth, _) = TrustedHostAdmission::new([HostCredentialBinding::new(
                &binding.principal_id,
                token,
                [OwnerGrant::OperateRel(query_owner)],
            )])
            .install(&memory.gateway)
            .unwrap();
            assert_eq!(
                auth.authenticate(token)
                    .unwrap()
                    .pin_anchor(
                        reliquary_memory::EgoScope::Rel(query_owner),
                        "forbidden".into(),
                        None
                    )
                    .unwrap_err()
                    .kind(),
                ProductErrorKind::WriterUnavailable
            );
        }
        drop(memory);
        let gateway = Gateway::new();
        gateway
            .mount_owner_path(&original_path, OwnerKind::Rel, false, Some(owner))
            .unwrap();
        let token = "historical-copy-deletion-verification-token";
        let (admission, _) = TrustedHostAdmission::new([HostCredentialBinding::new(
            binding.principal_id,
            token,
            [OwnerGrant::ViewRel(owner)],
        )])
        .install(&gateway)
        .unwrap();
        assert!(
            admission
                .authenticate(token)
                .unwrap()
                .read_hermes_copy_source(owner, &scope, imported.source_sha256, &message, &message)
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_restarts_once_from_a_new_cut_and_rechecks_the_session() {
    use axum::{Json, Router, routing::post};
    use mercury_engine::credentials::EndpointStore;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::sync::Notify;
    #[derive(Default)]
    struct Gate {
        entered: Notify,
        release: Notify,
        hold: AtomicBool,
        queries: AtomicUsize,
    }
    struct Source {
        session: String,
        binding: CaptureBinding,
        valid: AtomicBool,
    }
    impl MemorySources for Source {
        fn check_session(&self, session: &str, binding: &CaptureBinding) -> Result<()> {
            ensure!(
                self.valid.load(Ordering::Acquire)
                    && session == self.session
                    && binding == &self.binding,
                "Fixture session changed"
            );
            Ok(())
        }
        fn copied_source_change_pending(&self, _: &str) -> Result<bool> {
            Ok(false)
        }
    }
    let gate = Arc::new(Gate::default());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let embeddings = gate.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener,Router::new()
            .route("/v1/embeddings",post(move |Json(request):Json<serde_json::Value>| {
                let gate=embeddings.clone();
                async move {
                    let inputs=request["input"].as_array().unwrap();
                    if inputs.iter().any(|input| input.as_str()==Some("needle")) {
                        gate.queries.fetch_add(1,Ordering::Relaxed);
                        if gate.hold.swap(false,Ordering::AcqRel) {
                            gate.entered.notify_one();
                            gate.release.notified().await;
                        }
                    }
                    let data=inputs.iter().enumerate().map(|(index,_)| json!({"index":index,"embedding":[1.0,0.0,0.0,0.0,0.0,0.0,0.0,0.0]})).collect::<Vec<_>>();
                    Json(json!({"model":request["model"],"data":data}))
                }
            }))
            .route("/v1/chat/completions",post(|| async {
                Json(json!({"choices":[{"index":0,"message":{"role":"assistant","content":
                    json!({"version":1,"approved":[]}).to_string()},"finish_reason":"stop"}]}))
            }))).await.unwrap();
    });
    let (temp, memory, binding, session, config, manager, owner) =
        tokio::task::spawn_blocking(move || {
            let temp = tempfile::tempdir().unwrap();
            let library = mercury_library::Library::open(temp.path().join("profile")).unwrap();
            let config = Config {
                base_url: format!("http://{address}/v1"),
                model: "fixture".into(),
                api_key: String::new(),
                ..Default::default()
            };
            let endpoint = EndpointStore::open(&library.root().join("providers"))
                .unwrap()
                .save(Some("embedding"), "Fixture", &config)
                .unwrap();
            ProfileSettings::update(
                library.root(),
                json!({"memory_context_enabled":false,
            "memory_embedding":{"endpoint_id":endpoint.id,"dimensions":8}})
                .as_object()
                .unwrap(),
            )
            .unwrap();
            let memory = Arc::new(
                crate::storage::open(&library, "default", true)
                    .unwrap()
                    .unwrap(),
            );
            let chat = library.create_session(None, None).unwrap();
            let binding = memory.binding_for_new_session(&chat).unwrap().unwrap();
            let (owner, instance) = memory.route(&binding).unwrap();
            let token = "query-cut-fixture-management-token";
            let (auth, _) = TrustedHostAdmission::new([HostCredentialBinding::new(
                &binding.principal_id,
                token,
                [OwnerGrant::ManageRel(owner), OwnerGrant::OperateRel(owner)],
            )])
            .install(&memory.gateway)
            .unwrap();
            let manager = auth.authenticate(token).unwrap();
            manager
                .workspace_management(owner)
                .unwrap()
                .create_memory(
                    "Seed".into(),
                    "Stored content".into(),
                    "fact".into(),
                    "project".into(),
                    1,
                )
                .unwrap();
            let runtime = memory.runtime(owner, instance, &config).unwrap().unwrap();
            manager.build_vectors(owner, &runtime, 16).unwrap();
            (temp, memory, binding, chat.id, config, manager, owner)
        })
        .await
        .unwrap();
    let sources = Arc::new(Source {
        session: session.clone(),
        binding: binding.clone(),
        valid: AtomicBool::new(true),
    });
    for (case, writes, revoked) in [
        ("fresh", 1, false),
        ("bounded", 2, false),
        ("revoked", 1, true),
    ] {
        let query = memory.clone().query(
            sources.clone(),
            binding.clone(),
            MemoryTurn {
                session_id: session.clone(),
                admission_id: format!("cut-fixture-{case}"),
                admitted_ns: 1,
                calendar_zone: "UTC".into(),
            },
        );
        gate.queries.store(0, Ordering::Relaxed);
        gate.hold.store(true, Ordering::Release);
        let config = config.clone();
        let operation = tokio::task::spawn_blocking(move || {
            query.invoke(
                mercury_engine::native_memory::MemoryRequest::Query {
                    query: "needle".into(),
                },
                &config,
            )
        });
        for write in 0..writes {
            tokio::time::timeout(std::time::Duration::from_secs(10), gate.entered.notified())
                .await
                .expect("Query never reached its held embedding");
            let manager = manager.clone();
            tokio::task::spawn_blocking(move || {
                let before = manager
                    .semantic_graph_inspection_cut(owner, OwnerKind::Rel)
                    .unwrap();
                manager
                    .workspace_management(owner)
                    .unwrap()
                    .create_memory(
                        format!("Concurrent {case} write {write}"),
                        "Another stored item".into(),
                        "fact".into(),
                        "project".into(),
                        2 + write,
                    )
                    .unwrap();
                let after = manager
                    .semantic_graph_inspection_cut(owner, OwnerKind::Rel)
                    .unwrap();
                assert_ne!(before, after, "Write must advance the captured cut");
            })
            .await
            .unwrap();
            if revoked {
                sources.valid.store(false, Ordering::Release);
            }
            gate.hold.store(write + 1 < writes, Ordering::Release);
            gate.release.notify_one();
        }
        let result = operation.await.unwrap();
        match case {
            "fresh" => {
                let mercury_engine::native_memory::MemorySelection::Result {
                    count,
                    content,
                    check_disclosure,
                } = result.unwrap()
                else {
                    panic!("Fresh query must return a valid selection");
                };
                assert_eq!(count, 0);
                assert!(content["search_id"].is_string() && content["result_id"].is_string());
                check_disclosure().unwrap();
                assert_eq!(gate.queries.load(Ordering::Relaxed), 2);
            }
            "bounded" => {
                let error = result
                    .err()
                    .expect("A second changed cut must stop the retry");
                assert_eq!(
                    error
                        .downcast_ref::<reliquary_memory::ProductError>()
                        .unwrap()
                        .kind(),
                    ProductErrorKind::Stale
                );
                assert_eq!(gate.queries.load(Ordering::Relaxed), 2);
            }
            _ => {
                assert!(
                    result
                        .err()
                        .expect("A revoked session must remain unavailable")
                        .to_string()
                        .contains("Fixture session changed")
                );
                assert_eq!(gate.queries.load(Ordering::Relaxed), 1);
            }
        }
    }
    drop((manager, memory, temp));
    server.abort();
}

/// Deleting a chat must not hand its text to a model on the way out.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_an_unextracted_chat_contacts_no_provider() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let contacts = Arc::new(AtomicUsize::new(0));
    let seen = contacts.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            seen.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    tokio::task::spawn_blocking(move || {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("reliquary");
        fs::create_dir(&dir).unwrap();
        let general = Rel::create(tmp.path().join("general.rel")).unwrap();
        let phy = Phylactery::create(tmp.path().join("user.phy")).unwrap();
        let topology = json!({"version":2,"profile_id":"default","principal_id":"owner",
            "main_rel":general.owner_id(),"active_phy":phy.owner_id(),"projects":{},"owners":{
                general.owner_id().to_string():{"kind":"rel","path":general.path()},
                phy.owner_id().to_string():{"kind":"phylactery","path":phy.path()}}});
        fs::write(
            dir.join("capture-enrollment-v1.json"),
            br#"{"version":1,"cutoff":1}"#,
        )
        .unwrap();
        fs::write(
            dir.join("topology-v1.json"),
            serde_json::to_vec(&topology).unwrap(),
        )
        .unwrap();
        let config = Config {
            kind: Default::default(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
            base_url: format!("http://{address}/v1"),
            model: "fixture".into(),
            api_key: String::new(),
        };
        let endpoint =
            mercury_engine::credentials::EndpointStore::open(&tmp.path().join("providers"))
                .unwrap()
                .save(Some("embedding"), "Embedding", &config)
                .unwrap();
        let settings = json!({"memory_embedding":{"endpoint_id":endpoint.id,"dimensions":8}});
        ProfileSettings::update(tmp.path(), settings.as_object().unwrap()).unwrap();
        let mem = legacy(tmp.path(), "default").unwrap().unwrap();
        let library = mercury_library::Library::open(tmp.path().join("library")).unwrap();
        let chat = library.create_session(None, Some("Private")).unwrap();
        let binding = mem.binding_for_new_session(&chat).unwrap().unwrap();
        let turn = Turn {
            message_times: vec![],
            prompt: "a private message".into(),
            entries: vec![Entry::Assistant {
                continuation: None,
                text: "noted".into(),
                calls: vec![],
            }],
            status: Status::Complete,
            model: "mock".into(),
            attachments: vec![],
            context: String::new(),
        };
        let capture =
            PendingMemoryCapture::new(&binding, &chat.id, "admission", 1, 0, 10, 11, &turn)
                .unwrap();
        let receipt = mem.stage(&capture, &turn, None).unwrap();
        let status = || {
            let (owner, instance) = mem.route(&binding).unwrap();
            instance
                .native_import_status(owner, &receipt.import_id)
                .unwrap()
                .unwrap()
                .state
        };
        assert!(matches!(status(), NativeImportState::Staged));
        // Retried, as the gateway does: the removal waits for Core and the chat stays withheld.
        for _ in 0..3 {
            assert!(!mem.terminal_source(&chat.id, &config).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        assert!(matches!(status(), NativeImportState::Staged));
        assert_eq!(mem.unfinished_removals().unwrap(), [chat.id.clone()]);
        assert!(
            !mem.ensure_processing(&binding, &chat.id, &receipt, &config)
                .unwrap()
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
    })
    .await
    .unwrap();
    assert_eq!(contacts.load(Ordering::SeqCst), 0);
}

mod removal;
mod replay;
mod resume;
mod transfer;
