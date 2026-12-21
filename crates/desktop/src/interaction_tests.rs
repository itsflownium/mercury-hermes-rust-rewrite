//! Drive the normal Desktop bootstrap, Send, Approve and Close handlers without a display.
mod composer;
mod navigation;

use super::*;
use iced::futures::StreamExt;
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};

struct FixtureProcess(std::process::Child);
impl Drop for FixtureProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) struct Window {
    pub(crate) app: Mercury,
    tx: tokio::sync::mpsc::UnboundedSender<Message>,
    rx: tokio::sync::mpsc::UnboundedReceiver<Message>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}
impl Window {
    pub(crate) fn new() -> Self {
        let (app, boot) = Mercury::new();
        let mut window = Self::from_app(app);
        window.schedule(boot);
        window
    }
    pub(crate) fn from_app(app: Mercury) -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            app,
            tx,
            rx,
            tasks: vec![],
        }
    }
    pub(crate) fn schedule(&mut self, task: Task<Message>) {
        if let Some(mut stream) = iced_runtime::task::into_stream(task) {
            let tx = self.tx.clone();
            self.tasks.retain(|task| !task.is_finished());
            self.tasks.push(tokio::spawn(async move {
                while let Some(action) = stream.next().await {
                    if let iced_runtime::Action::Output(message) = action
                        && tx.send(message).is_err()
                    {
                        break;
                    }
                }
            }));
        }
    }
    pub(crate) fn dispatch(&mut self, msg: Message) {
        let work = self.app.update(msg);
        self.schedule(work);
    }
    pub(crate) async fn until(&mut self, ready: impl Fn(&Mercury) -> bool) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !ready(&self.app) {
                let message = self.rx.recv().await.expect("window tasks disappeared");
                self.dispatch(message);
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "Desktop timed out. Last banner: {:?}",
                self.app.banner.as_ref().map(|b| &b.text)
            )
        });
    }
    pub(crate) fn send(&mut self, text: &str) {
        self.app.composer = text_editor::Content::with_text(text);
        self.dispatch(Message::Send);
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

#[tokio::test]
async fn an_archive_notice_restores_the_native_chat_without_replacing_the_new_draft() {
    if !in_isolated_profile() {
        return;
    }
    let root = std::path::PathBuf::from(std::env::var_os("MERCURY_DATA_DIR").unwrap());
    let config = mercury_engine::Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "archive-fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    Preferences::save(&config, None).unwrap();
    let gateway = mercury_gateway::GatewayHost::bind(([127, 0, 0, 1], 0).into())
        .await
        .unwrap();
    let _owner = gateway
        .start_profile(mercury_gateway::GatewayConfig::new(&root, config))
        .await
        .unwrap();
    let mut window = Window::new();
    window.until(|app| app.chat.ready).await;
    let original = window.app.current.as_ref().unwrap().id.clone();
    window.dispatch(Message::ArchiveSession(original.clone(), true));
    window
        .until(|app| {
            app.chat.ready
                && app.current.as_ref().is_some_and(|chat| chat.id != original)
                && crate::archive_undo::available(app).is_some()
        })
        .await;
    let library = window.app.library.as_ref().unwrap().clone();
    assert!(library.session(&original).unwrap().archived);
    let new_chat = window.app.current.as_ref().unwrap().id.clone();
    assert_ne!(new_chat, original);
    window.app.composer = iced::widget::text_editor::Content::with_text("Keep the next draft");
    let token = crate::archive_undo::available(&window.app)
        .unwrap()
        .token
        .clone();
    window.dispatch(Message::UndoArchive(token.clone()));
    assert!(
        window.app.banner.as_ref().unwrap().undo.is_some(),
        "native restore awaits the owner"
    );
    assert!(
        crate::archive_undo::available(&window.app).is_none(),
        "a pending restore disables another click"
    );
    window.dispatch(Message::UndoArchive(token.clone()));
    window
        .until(|app| {
            app.banner
                .as_ref()
                .is_some_and(|banner| banner.undo.is_none())
                && !library.session(&original).unwrap().archived
        })
        .await;
    assert_eq!(window.app.current.as_ref().unwrap().id, new_chat);
    assert_eq!(window.app.composer.text(), "Keep the next draft");
    assert!(
        !mercury_library::Library::open(library.root())
            .unwrap()
            .session(&original)
            .unwrap()
            .archived
    );
    window.dispatch(Message::UndoArchive(token));
    assert!(!library.session(&original).unwrap().archived);
    window.dispatch(Message::Close);
    drop(window);
    gateway.shutdown().await.unwrap();
}

#[cfg(test)]
#[path = "interaction_tests/archive_restore_tests.rs"]
mod archive_restore;
#[path = "interaction_tests/files_pane_tests.rs"]
mod files_pane;
#[path = "../../engine/test_support/terminal_host.rs"]
pub(crate) mod fixture_host;
#[path = "interaction_tests/remote_inbox_tests.rs"]
mod remote_inbox;

fn test_root() -> PathBuf {
    let path = PathBuf::from(
        std::env::var_os("MERCURY_DATA_DIR").expect("provide an empty scratch profile"),
    );
    assert!(path.is_absolute() && path.is_dir() && path.read_dir().unwrap().next().is_none());
    path
}

fn isolated_command() -> std::process::Command {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    for key in [
        "MERCURY_BASE_URL",
        "MERCURY_PROVIDER_KIND",
        "MERCURY_API_KEY",
        "MERCURY_MODEL",
    ] {
        child
            .env_remove(key)
            .env_remove(mercury_engine::environment::legacy(key).unwrap());
    }
    child
}

#[test]
fn saved_credentials_precede_chat_bootstrap_and_remote_tabs_keep_their_targets() {
    const CHILD: &str = "MERCURY_DESKTOP_ISOLATED_BOOTSTRAP_TEST";
    if std::env::var_os(CHILD).is_none() {
        let isolated = tempfile::tempdir().unwrap();
        let profile = isolated.path().join("profile");
        std::fs::create_dir(&profile).unwrap();
        let result = isolated_command()
            .args(["--exact", "interaction_tests::saved_credentials_precede_chat_bootstrap_and_remote_tabs_keep_their_targets", "--test-threads=1", "--nocapture"])
            .env(CHILD, "1").env("MERCURY_DATA_DIR", &profile)
            .env("HERMES_HOME", isolated.path().join("stock-home"))
            .env_remove("OPENROUTER_API_KEY").env_remove("OPENAI_API_KEY").env_remove("ANTHROPIC_API_KEY")
            .output().unwrap();
        assert!(
            result.status.success(),
            "isolated bootstrap failed:\n{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let root = test_root();
    assert!(std::env::var_os("MERCURY_BASE_URL").is_none());
    assert!(std::env::var_os("MERCURY_API_KEY").is_none());
    assert!(std::env::var_os("MERCURY_MODEL").is_none());
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: mercury_engine::OPENAI.into(),
        model: "saved-model".into(),
        api_key: "synthetic-saved-key".into(),
    };
    let vault = mercury_engine::credentials::EndpointStore::open(&root.join("providers")).unwrap();
    vault.save(None, "Saved provider", &config).unwrap();
    Preferences::save(&config, None).unwrap();
    let (mut app, boot) = Mercury::new();
    assert!(
        app.chat.has_startup_provider(&config),
        "the gateway captures the restored credential"
    );
    drop(boot);
    let root = app.library.as_ref().unwrap().root().to_owned();
    app.connections.config.mode = connections::Mode::Remote;
    let origin = "http://127.0.0.1:1";
    app.connections.config.url = origin.into();
    connections::save_test_token(&root, origin, "test-token").unwrap();
    app.refresh_gateway_route();
    let view_key = remote::Route::remote(&root, origin, "")
        .unwrap()
        .view_key()
        .unwrap();
    let a =
        remote::remote_summary(&root, &view_key, &json!({"id":"remote-a","title":"A"})).unwrap();
    let b =
        remote::remote_summary(&root, &view_key, &json!({"id":"remote-b","title":"B"})).unwrap();
    app.open_gateway_chat(a);
    app.open_gateway_chat(b);
    app.sessions.clear(); // A search/filter can omit either tab from the sidebar.
    let _ = app.tab_action(tabs::Action::Select("remote-a".into()));
    assert_eq!(app.current.as_ref().unwrap().id, "remote-a");
    let _ = app.tab_action(tabs::Action::Close("remote-a".into()));
    assert_eq!(app.current.as_ref().unwrap().id, "remote-b");
    let _ = app.tab_action(tabs::Action::Reopen);
    assert_eq!(app.current.as_ref().unwrap().id, "remote-a");
    let c =
        remote::remote_summary(&root, &view_key, &json!({"id":"remote-c","title":"C"})).unwrap();
    app.open_gateway_chat(c);
    let order = |app: &Mercury| {
        app.tabs
            .entries
            .iter()
            .map(|tab| tab.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(order(&app), ["remote-b", "remote-a", "remote-c"]);
    // Dragging a tab over another moves it there; the drag ends with the button.
    let _ = app.tab_action(tabs::Action::Press("remote-c".into()));
    let _ = app.tab_action(tabs::Action::Hover(Some("remote-b".into())));
    let _ = app.tab_action(tabs::Action::Release);
    let _ = app.tab_action(tabs::Action::Hover(Some("remote-a".into())));
    assert_eq!(
        order(&app),
        ["remote-c", "remote-b", "remote-a"],
        "hovering after release does not move a tab"
    );
    let _ = app.tab_action(tabs::Action::Menu("remote-c".into()));
    assert_eq!(app.tabs.menu.as_deref(), Some("remote-c"));
    let _ = app.tab_action(tabs::Action::CloseToRight("remote-b".into()));
    assert_eq!(order(&app), ["remote-c", "remote-b"]);
    assert!(app.tabs.menu.is_none());
    let _ = app.tab_action(tabs::Action::CloseOthers("remote-b".into()));
    assert_eq!(order(&app), ["remote-b"]);
    assert_eq!(app.current.as_ref().unwrap().id, "remote-b");
    let _ = app.tab_action(tabs::Action::Reopen);
    assert_eq!(app.current.as_ref().unwrap().id, "remote-c");
    let route = remote::Route::remote(&root, origin, "").unwrap();
    let directory = app.current.as_ref().unwrap().directory.clone();
    std::fs::create_dir_all(&directory).unwrap();
    app.chat.ready = true;
    let scope = app.archive_scope().unwrap();
    let results = json!({"hits":[{"rel":"General","text":"Previous search result"}]});
    let _ = app.update(Message::ArchiveResults(scope.clone(), Ok(results.clone())));
    assert!(app.archive_results.is_some());
    app.composer = text_editor::Content::with_text("Unsent draft owned by this login");
    let _ = app.gateway_policy(route.clone(), false);
    assert!(app.current.is_none());
    assert!(app.composer.text().is_empty());
    let _ = app.update(Message::ArchiveResults(scope, Ok(results)));
    assert!(app.archive_results.is_none());
    assert_eq!(
        std::fs::read_to_string(directory.join("draft.txt")).unwrap(),
        "Unsent draft owned by this login"
    );
    let _ = app.gateway_policy(route, true);
    assert!(!directory.exists());
    app.connections.config.mode = connections::Mode::Local;
    app.refresh_gateway_route();
    assert!(
        app.tabs
            .entries
            .iter()
            .all(|tab| !tab.id.starts_with("remote-"))
    );
    assert!(
        app.sessions
            .iter()
            .all(|session| !session.id.starts_with("remote-"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_desktop_viewers_resume_the_same_tool_turn() {
    if !in_isolated_profile() {
        return;
    }
    use axum::{Json, Router, http::header, routing::post};
    let root = test_root();
    let _fixture_host = fixture_host::FixtureHost::for_profile(&root);
    let workspace = root.join("fixture-project");
    std::fs::create_dir_all(&workspace).unwrap();
    let library = Library::open(&root).unwrap();
    let project = library.add_project(&workspace).unwrap();
    library.select_project(Some(&project.id)).unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let provider = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/v1/chat/completions",post(|Json(body):Json<Value>| async move {
            let message = body["messages"].as_array().unwrap().last().unwrap();
            if message["content"] == "provider-error" {
                return ([(header::CONTENT_TYPE,"text/event-stream")], "data: {\"error\":{\"message\":\"fixture rejected\"}}\n\n".to_owned());
            }
            let (delta, finish) = if message["role"] == "tool" { (json!({"content":"Clock read."}), "stop") }
                else { (json!({"tool_calls":[{"index":0,"id":"clock","function":{"name":"get_current_time","arguments":"{}"}}]}), "tool_calls") };
            let frame = json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
            ([(header::CONTENT_TYPE,"text/event-stream")], format!("data: {frame}\n\ndata: [DONE]\n\n"))
        }))).await.unwrap();
    });
    let mut changes = serde_json::Map::new();
    changes.insert("approval_mode".into(), json!("manual"));
    mercury_engine::settings::ProfileSettings::update(&root, &changes).unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: format!("http://{addr}/v1"),
        model: "fixture-model".into(),
        api_key: String::new(),
    };
    let mut child = None;
    let mut remote_owner = None;
    if let Some(exe) = std::env::var_os("MERCURY_TEST_DESKTOP_EXE") {
        use std::process::{Command, Stdio};
        Preferences::save(&config, None).unwrap();
        let mut command = Command::new(exe);
        command
            .args([
                "gateway",
                "run",
                "--ephemeral-token",
                "--port",
                "0",
                "--data-dir",
            ])
            .arg(&root)
            .env("MERCURY_DATA_DIR", &root)
            .env("MERCURY_BASE_URL", &config.base_url)
            .env("MERCURY_MODEL", &config.model)
            .env("MERCURY_API_KEY", "")
            .stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        child = Some(FixtureProcess(
            command
                .spawn()
                .expect("launch installed desktop executable as gateway"),
        ));
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if mercury_gateway::owner::discover(&root)
                    .await
                    .unwrap()
                    .is_some()
                {
                    break;
                }
                assert!(
                    child.as_mut().unwrap().0.try_wait().unwrap().is_none(),
                    "headless owner exited during startup"
                );
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("independent owner did not publish a control endpoint");
    } else {
        let gateway =
            mercury_gateway::Gateway::start(mercury_gateway::GatewayConfig::new(&root, config))
                .await
                .unwrap();
        std::fs::write(
            root.join("connection.json"),
            json!({"mode":"remote","url":gateway.http_url()}).to_string(),
        )
        .unwrap();
        std::fs::write(root.join("connection-token"), gateway.token()).unwrap();
        remote_owner = Some(gateway);
    }
    let mut a = Window::new();
    a.until(|app| app.chat.ready).await;
    if remote_owner.is_some() {
        assert!(a.app.chat.is_remote());
        // The remote gateway can submit even when the viewer's local Nous account is signed out.
        a.app.config = a.app.portal_config();
        a.app.portal_connected = false;
        a.app.free_tier.status = None;
    }
    #[cfg(windows)]
    let terminal = if std::env::var_os("MERCURY_TEST_INCLUDE_TERMINAL").is_some() {
        assert!(
            child.is_some(),
            "joint test requires MERCURY_TEST_DESKTOP_EXE"
        );
        Some(crate::terminal::acceptance::open(&mut a).await)
    } else {
        None
    };
    let sid = a.app.current.as_ref().unwrap().id.clone();
    let mut b = Window::new();
    // Make selection explicit independently of the user's reopen-last-chat display preference.
    let selected = a.app.current.clone().unwrap();
    b.app.open_chat(selected);
    let attach = Task::batch(std::mem::take(&mut b.app.chat.tasks));
    b.schedule(attach);
    b.until(|app| app.chat.ready && app.current.as_ref().is_some_and(|s| s.id == sid))
        .await;
    a.send("clock");
    assert!(
        a.app.starter.held.is_none(),
        "the active gateway must receive the message"
    );
    a.until(|app| !app.approvals.is_empty()).await;
    a.dispatch(Message::Close);
    drop(a);
    b.until(|app| !app.approvals.is_empty()).await;
    let prompt = &b.app.approvals[0];
    b.dispatch(Message::Approve(
        prompt.call.id.clone(),
        prompt.generation,
        true,
    ));
    b.until(|app| {
        !app.running
            && app.history.turns.last().is_some_and(|t| {
                t.entries
                    .iter()
                    .any(|e| matches!(e, Entry::Assistant {text,..} if text == "Clock read."))
            })
    })
    .await;
    assert_eq!(b.app.history.turns.len(), 1);
    assert_eq!(
        b.app.history.turns[0]
            .entries
            .iter()
            .filter(|e| matches!(e, Entry::Tool { .. }))
            .count(),
        1
    );
    let expected = b.app.history.clone();
    let summary = b.app.current.clone().unwrap();
    b.dispatch(Message::Close);
    drop(b);
    let mut reopened = Window::new();
    reopened.app.open_chat(summary);
    let attach = Task::batch(std::mem::take(&mut reopened.app.chat.tasks));
    reopened.schedule(attach);
    reopened
        .until(|app| app.chat.ready && app.history == expected)
        .await;
    #[cfg(windows)]
    if let Some(terminal) = terminal {
        terminal.resume(&mut reopened).await;
    }
    reopened.send("provider-error");
    reopened
        .until(|app| {
            !app.running
                && app
                    .history
                    .turns
                    .last()
                    .is_some_and(|t| matches!(t.status, mercury_engine::Status::Failed(_)))
        })
        .await;
    reopened.send("clock");
    reopened
        .until(|app| app.running && !app.approvals.is_empty())
        .await;
    reopened.dispatch(Message::Stop);
    reopened
        .until(|app| {
            !app.running
                && app
                    .history
                    .turns
                    .last()
                    .is_some_and(|t| t.status == mercury_engine::Status::Interrupted)
        })
        .await;
    drop(reopened);
    if let Some(gateway) = remote_owner {
        gateway.shutdown().await.unwrap();
    }
    if child.is_some() {
        mercury_gateway::owner::discover(&root)
            .await
            .unwrap()
            .unwrap()
            .stop()
            .await
            .unwrap();
    }
    provider.abort();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Nous Portal OAuth, a running local owner, and a new temporary profile"]
async fn nous_qwen_send_approve_stream_and_reopen() {
    let _ = test_root();
    Preferences::save(
        &Config {
            kind: Default::default(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
            base_url: portal::INFERENCE.into(),
            model: "qwen/qwen4-max:free".into(),
            api_key: String::new(),
        },
        None,
    )
    .unwrap();
    let mut a = Window::new();
    a.until(|app| app.chat.ready).await;
    a.send("Call get_current_time exactly once with an empty arguments object. Then report its exact UTC timestamp.");
    let mut granted = HashSet::new();
    loop {
        a.until(|app| {
            app.approvals.iter().any(|p| !granted.contains(&p.call.id))
                || (!app.running
                    && app
                        .history
                        .turns
                        .last()
                        .is_some_and(|t| t.status != mercury_engine::Status::Running))
        })
        .await;
        let Some(card) = a
            .app
            .approvals
            .iter()
            .find(|p| !granted.contains(&p.call.id))
        else {
            break;
        };
        assert_eq!(card.call.name, "get_current_time");
        granted.insert(card.call.id.clone());
        a.dispatch(Message::Approve(
            card.call.id.clone(),
            card.generation,
            true,
        ));
    }
    assert_eq!(granted.len(), 1);
    let expected = a.app.history.clone();
    assert_eq!(
        expected.turns.last().unwrap().status,
        mercury_engine::Status::Complete
    );
    let summary = a.app.current.clone().unwrap();
    a.dispatch(Message::Close);
    drop(a);
    let mut reopened = Window::new();
    reopened.app.open_chat(summary);
    let attach = Task::batch(std::mem::take(&mut reopened.app.chat.tasks));
    reopened.schedule(attach);
    reopened
        .until(|app| app.chat.ready && app.history == expected)
        .await;
}

#[path = "interaction_tests/isolation_tests.rs"]
mod isolation;
#[cfg(feature = "onboarding-guide")]
mod onboarding_guide_tests;
mod profile_environment;
pub(crate) use isolation::{in_isolated_profile, in_profile_with, isolated_ui_test};

/// Where the label of the control under the pointer `at` is drawn, in a window of size `window`.
pub(super) fn label_shown(
    mut element: Element<'_, Message>,
    window: iced::Size,
    at: iced::Point,
) -> iced::Rectangle {
    use iced_core::{
        Event, Layout, Shell, clipboard, layout::Limits, mouse, renderer::Headless, widget::Tree,
    };
    let renderer = iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
        appearance::UI_FONT,
        16.into(),
        Some("tiny-skia"),
    ))
    .unwrap();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &Limits::new(iced::Size::ZERO, window),
    );
    let (layout, viewport) = (Layout::new(&node), iced::Rectangle::with_size(window));
    let mut messages = Vec::new();
    element.as_widget_mut().update(
        &mut tree,
        &Event::Mouse(mouse::Event::CursorMoved { position: at }),
        layout,
        mouse::Cursor::Available(at),
        &renderer,
        &mut clipboard::Null,
        &mut Shell::new(&mut messages),
        &viewport,
    );
    let mut overlay = element
        .as_widget_mut()
        .overlay(&mut tree, layout, &renderer, &viewport, iced::Vector::ZERO)
        .expect("the pointer is on a labelled control");
    let shown = overlay.as_overlay_mut().layout(&renderer, window);
    // The label is the innermost overlay: the one that holds only its text.
    let mut label = Layout::new(&shown);
    while let Some(inner) = label
        .children()
        .next()
        .filter(|inner| inner.children().next().is_some())
    {
        label = inner;
    }
    label.bounds()
}

#[test]
fn a_rail_button_shows_its_label_beside_it_on_the_side_that_faces_into_the_window() {
    isolated_ui_test(|| {
        let window = iced::Size::new(1220.0, 800.0);
        let (mut app, _boot) = Mercury::new();
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        // Terminal, the developer rail's second button: 30 wide in the middle of its column.
        let terminal = iced::Point::new(
            window.width - portal_shell::DEV_RAIL / 2.0,
            portal_shell::DEV_RAIL_TOP + 65.0,
        );
        let label = label_shown(app.view(), window, terminal);
        assert_eq!(
            label.x + label.width,
            terminal.x - 15.0 - 8.0,
            "the label ends a gap before the button"
        );
        assert!(
            label.x >= 0.0 && label.y < terminal.y && terminal.y < label.y + label.height,
            "and stays level with it"
        );
        // Chats, the global rail's first button: 36 wide in the middle of its column.
        let chats = iced::Point::new(portal_shell::RAIL / 2.0, 88.0);
        let label = label_shown(app.view(), window, chats);
        assert_eq!(
            label.x,
            chats.x + 18.0 + 8.0,
            "the label starts a gap after the button"
        );
        assert!(label.y < chats.y && chats.y < label.y + label.height);
    });
}

#[test]
fn the_developer_rail_fills_the_button_of_the_pane_that_is_open() {
    isolated_ui_test(|| {
        use iced_core::renderer::Headless;
        let (mut app, _boot) = Mercury::new();
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        app.right_pane = Some(RightPane::Files);
        let theme = ui::theme_for(app.dark);
        let mut renderer = iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
            appearance::UI_FONT,
            16.into(),
            Some("tiny-skia"),
        ))
        .unwrap();
        let mut ui = iced_runtime::UserInterface::build(
            app.view(),
            iced::Size::new(1220.0, 800.0),
            iced_runtime::user_interface::Cache::new(),
            &mut renderer,
        );
        ui.draw(
            &mut renderer,
            &theme,
            &iced_core::renderer::Style {
                text_color: theme.palette().text,
            },
            iced::mouse::Cursor::Unavailable,
        );
        let pixels = renderer.screenshot(iced::Size::new(1220, 800), 1.0, iced::Color::BLACK);
        // A button's fill, in its corner clear of the glyph. The rail's buttons are 30 wide and 40 apart, from 10 under its top.
        let fill = |button: usize| {
            let (x, y) = (
                1220 - portal_shell::DEV_RAIL as usize / 2 - 11,
                portal_shell::DEV_RAIL_TOP as usize + 10 + 40 * button + 4,
            );
            pixels[(y * 1220 + x) * 4..][..4].to_vec()
        };
        // Library is never a pane, so its button shows the rail's plain fill over the same artwork.
        let apart = |button: usize| {
            fill(button)
                .iter()
                .zip(fill(3))
                .map(|(one, other)| u32::from(one.abs_diff(other)))
                .sum::<u32>()
        };
        let (files, terminal) = (apart(0), apart(1));
        assert!(
            files > 3 * terminal.max(2),
            "only Files is open: it is {files} from the plain fill, Terminal {terminal}"
        );
    });
}

#[test]
fn a_first_launch_reserves_the_free_tier_and_its_sign_in_leads_to_the_nous_account() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let status = app.free_tier.status.clone().unwrap();
        assert!(
            status.enabled && !status.available && !status.has_guest,
            "a new install may claim the trial"
        );
        assert!(
            !app.free_tier.sign_in_open(),
            "nothing to sign out of before a claim"
        );
        // A later launch of the same install still knows it was new.
        let (again, _boot) = Mercury::new();
        assert!(again.free_tier.status.unwrap().enabled);
        app.free_tier.status = Some(mercury_engine::free_tier::Status {
            has_guest: true,
            available: true,
            ..status
        });
        assert!(app.free_tier.sign_in_open());
        let _ = app.update(Message::FreeTier(free_tier::Action::SignIn));
        assert_eq!(
            (app.screen, app.settings_view),
            (Screen::Provider, settings::View::Accounts)
        );
    });
}

#[test]
fn library_image_cards_are_laid_out_on_the_page() {
    use iced_core::{
        Rectangle,
        renderer::Headless,
        widget::{Id, Operation},
    };
    struct Texts(Vec<(String, Rectangle)>);
    impl Operation for Texts {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<()>)) {
            operate(self)
        }
        fn text(&mut self, _id: Option<&Id>, bounds: Rectangle, text: &str) {
            self.0.push((text.to_owned(), bounds));
        }
    }
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        screens::seed_library(&app);
        app.artifacts.load_now(app.library.as_ref().unwrap());
        let _ = app.update(Message::Navigate(Screen::Artifacts));
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Artifacts(artifacts::Message::Portal(
            artifacts::PortalMsg::Tab(artifacts::Filter::Images),
        )));
        app.artifacts.portal_settle();
        let mut renderer = iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
            appearance::UI_FONT,
            16.into(),
            None,
        ))
        .unwrap();
        let size = iced::Size::new(1220.0, 800.0);
        let mut ui = iced_runtime::UserInterface::build(
            app.view(),
            size,
            iced_runtime::user_interface::Cache::new(),
            &mut renderer,
        );
        let mut texts = Texts(Vec::new());
        ui.operate(&renderer, &mut texts);
        // Each card's "chat · date" line, under its thumbnail.
        let cards: Vec<_> = texts
            .0
            .iter()
            .filter(|(text, _)| text.starts_with("Kyoto trip files · "))
            .map(|(_, bounds)| *bounds)
            .collect();
        assert_eq!(cards.len(), 4, "one card per seeded image");
        for bounds in cards {
            assert!(
                bounds.height > 0.0
                    && bounds.width > 0.0
                    && bounds.y > 0.0
                    && bounds.y + bounds.height < size.height,
                "card label off the page: {bounds:?}"
            );
        }
    });
}

#[test]
fn releasing_a_pinned_drag_off_any_row_keeps_the_order_and_ends_the_drag() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let library = app.library.as_ref().unwrap();
        let ids: Vec<String> = ["A", "B", "C"]
            .iter()
            .map(|title| {
                let session = library.create_session(None, Some(title)).unwrap();
                library.set_pinned(&session.id, true).unwrap();
                session.id
            })
            .collect();
        let order = |app: &Mercury| {
            app.library
                .as_ref()
                .unwrap()
                .list_sessions(&SessionQuery {
                    pinned: Some(true),
                    ..Default::default()
                })
                .unwrap()
                .into_iter()
                .map(|s| s.id)
                .collect::<Vec<_>>()
        };
        let before = order(&app);
        let own_slot = PinSlot::Before(ids[1].clone());
        for action in [
            PinDrag::Leave(PinSlot::End),
            PinDrag::Over(own_slot.clone()),
        ] {
            let _ = app.update(Message::PinDrag(PinDrag::Start(ids[1].clone())));
            let _ = app.update(Message::PinDrag(PinDrag::Over(PinSlot::End)));
            let _ = app.update(Message::PinDrag(PinDrag::Leave(own_slot.clone())));
            assert_eq!(app.pin_drag.as_ref().unwrap().target, Some(PinSlot::End));
            let _ = app.update(Message::PinDrag(action));
            assert!(app.pin_drag.is_some());
            let _ = app.update(Message::PinDrag(PinDrag::Drop));
            assert!(app.pin_drag.is_none());
            assert!(app.banner.is_none());
            assert_eq!(order(&app), before);
        }
        let _ = app.update(Message::PinDrag(PinDrag::Start(ids[1].clone())));
        let _ = app.update(Message::PinDrag(PinDrag::Over(PinSlot::End)));
        let old_epoch = app.run_id;
        app.run_id += 1;
        let _ = app.update(Message::PinDrag(PinDrag::Drop));
        let _ = app.update(Message::PinMoved(
            old_epoch,
            Err("previous gateway replied".into()),
        ));
        assert_eq!(order(&app), before);
        // A stray release with no drag in flight is ignored.
        let _ = app.update(Message::PinDrag(PinDrag::Drop));
        assert!(app.pin_drag.is_none() && app.banner.is_none());
    });
}

#[test]
fn selecting_a_sidebar_chat_keeps_an_in_flight_attachment_with_its_owner() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let library = app.library.as_ref().unwrap();
        let a = library.create_session(None, Some("A")).unwrap();
        let b = library.create_session(None, Some("B")).unwrap();
        app.current = Some(a.clone());
        app.sessions = vec![a.clone(), b.clone()];
        app.draft_files.pending = 1;
        let _task = app.update(Message::SelectChat(b.id));
        assert_eq!(app.current.as_ref().unwrap().id, a.id);
        assert_eq!(app.draft_files.pending, 1);
    });
}

/// Every text the window draws at 1220×800.
fn texts(app: &Mercury) -> Vec<String> {
    element_texts(app.view())
}

/// Every text `element` draws at 1220×800.
pub(super) fn element_texts(element: Element<'_, Message>) -> Vec<String> {
    element_text_layout(element)
        .into_iter()
        .map(|(text, _)| text)
        .collect()
}

/// Text and its laid-out bounds at the test window size.
pub(super) fn element_text_layout(element: Element<'_, Message>) -> Vec<(String, iced::Rectangle)> {
    use iced_core::{
        Rectangle,
        renderer::Headless,
        widget::{Id, Operation},
    };
    struct Texts(Vec<(String, Rectangle)>);
    impl Operation for Texts {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<()>)) {
            operate(self)
        }
        fn text(&mut self, _id: Option<&Id>, bounds: Rectangle, text: &str) {
            self.0.push((text.to_owned(), bounds));
        }
    }
    let mut renderer = iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
        appearance::UI_FONT,
        16.into(),
        None,
    ))
    .unwrap();
    let mut ui = iced_runtime::UserInterface::build(
        element,
        iced::Size::new(1220.0, 800.0),
        iced_runtime::user_interface::Cache::new(),
        &mut renderer,
    );
    let mut found = Texts(Vec::new());
    ui.operate(&renderer, &mut found);
    found.0
}

#[test]
fn agents_overview_is_drawn_once_in_both_shells() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.current = None;
        app.screen = Screen::Agents;
        for artwork in [None, Some(shell_art::Artwork::Ascend)] {
            app.artwork = artwork;
            let labels = texts(&app);
            assert_eq!(
                labels
                    .iter()
                    .filter(|label| *label == "No session selected.")
                    .count(),
                1
            );
        }
    });
}

/// Click the visible control with this label and return its Iced messages.
pub(super) fn click_label(element: Element<'_, Message>, label: &str) -> Vec<Message> {
    use iced_core::{
        Event, Rectangle, clipboard, mouse,
        renderer::Headless,
        widget::{Id, Operation},
    };

    struct Target<'a> {
        label: &'a str,
        bounds: Option<Rectangle>,
    }
    impl Operation for Target<'_> {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<()>)) {
            operate(self)
        }
        fn text(&mut self, _id: Option<&Id>, bounds: Rectangle, text: &str) {
            if text == self.label && self.bounds.is_none() {
                self.bounds = Some(bounds);
            }
        }
    }
    let mut renderer = iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
        crate::appearance::UI_FONT,
        16.into(),
        None,
    ))
    .unwrap();
    let events = [
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
    ];
    let mut messages = Vec::new();
    {
        let mut ui = iced_runtime::UserInterface::build(
            element,
            iced::Size::new(1220.0, 800.0),
            iced_runtime::user_interface::Cache::new(),
            &mut renderer,
        );
        let mut target = Target {
            label,
            bounds: None,
        };
        ui.operate(&renderer, &mut target);
        let bounds = target
            .bounds
            .unwrap_or_else(|| panic!("missing control: {label}"));
        assert!(
            bounds.width > 0.0
                && bounds.height > 0.0
                && bounds.x >= 0.0
                && bounds.y >= 0.0
                && bounds.x + bounds.width <= 1220.0
                && bounds.y + bounds.height <= 800.0,
            "control is outside the window: {label} {bounds:?}"
        );
        let at = bounds.center();
        let _ = ui.update(
            &events,
            mouse::Cursor::Available(at),
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
    }
    messages
}

/// A profile as the desktop's list describes it, for the lifecycle decision.
fn stated(
    name: &str,
    is_default: bool,
    is_bot: bool,
    delete_incomplete: bool,
) -> mercury_library::profiles::Profile {
    mercury_library::profiles::Profile {
        name: name.into(),
        path: std::path::PathBuf::new(),
        is_default,
        is_bot,
        delete_incomplete,
        model: String::new(),
        skill_count: 0,
        sessions: 0,
    }
}

#[test]
fn a_running_app_hears_once_about_each_merged_release_when_checking_automatically() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let found = |version: &str| {
            Message::Updates(updates::Action::Checked(
                false,
                Ok(Some(updates::Update::for_test(version))),
            ))
        };
        app.updates.at_startup = false;
        let _ = app.update(Message::Updates(updates::Action::Recheck));
        assert!(
            !app.updates.busy && app.updates.update.is_none(),
            "no look while checking automatically is off"
        );

        app.updates.at_startup = true;
        let _ = app.update(found("0.2.0-main.70"));
        assert!(
            app.banner
                .as_ref()
                .is_some_and(|b| b.text.contains("0.2.0-main.70")),
            "a merged release is announced"
        );
        app.banner = None;
        let _ = app.update(found("0.2.0-main.70"));
        assert!(
            app.banner.is_none(),
            "the same release found again stays quiet"
        );
        let _ = app.update(found("0.2.0-main.71"));
        assert!(
            app.banner
                .as_ref()
                .is_some_and(|b| b.text.contains("0.2.0-main.71")),
            "the next merge is announced"
        );
    });
}

#[test]
fn another_agents_model_voice_and_providers_are_edited_on_its_page_and_saved_to_its_folder_only() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        let _ = app.update(Message::Navigate(Screen::Profiles));
        for step in [
            profiles::Action::New,
            profiles::Action::NewName("work".into()),
            profiles::Action::Create,
        ] {
            let _ = app.update(Message::Profile(step));
        }
        let own = app.library.as_ref().unwrap().root().to_owned();
        let work = app
            .library
            .as_ref()
            .unwrap()
            .registry()
            .unwrap()
            .root()
            .join("profiles/work");
        let prefs = |action| Message::Profile(profiles::Action::Prefs(action));
        let read = |path: std::path::PathBuf| {
            std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        };
        let own_model = read(own.join("desktop-preferences.json"));

        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::Providers,
        ))));
        assert!(
            texts(&app).iter().any(|t| t == "No custom endpoints yet."),
            "{:?}",
            texts(&app)
        );
        for step in [
            agent_prefs::Action::FormName("Local".into()),
            agent_prefs::Action::FormUrl("http://127.0.0.1:8080/v1".into()),
            agent_prefs::Action::FormModel("llama".into()),
            agent_prefs::Action::Add,
        ] {
            let _ = app.update(prefs(step));
        }
        let saved = mercury_engine::credentials::EndpointStore::open(&work.join("providers"))
            .unwrap()
            .list()
            .unwrap();
        assert_eq!(
            saved.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["Local"],
            "saved to work's providers"
        );
        assert!(
            mercury_engine::credentials::EndpointStore::open(&own.join("providers"))
                .unwrap()
                .list()
                .unwrap()
                .iter()
                .all(|e| e.name != "Local"),
            "not this window's"
        );

        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::Model,
        ))));
        assert!(
            texts(&app).iter().any(|t| t == "Nous Portal")
                && texts(&app).iter().any(|t| t == "Local")
        );
        let _ = app.update(prefs(agent_prefs::Action::Route(Some(saved[0].id.clone()))));
        let _ = app.update(prefs(agent_prefs::Action::ModelId("llama-3".into())));
        let _ = app.update(prefs(agent_prefs::Action::SaveModel));
        assert_eq!(
            read(work.join("desktop-preferences.json")),
            Some(
                json!({"base_url": "http://127.0.0.1:8080/v1", "model": "llama-3", "endpoint": saved[0].id})
            )
        );
        assert_eq!(
            read(own.join("desktop-preferences.json")),
            own_model,
            "this window's model is untouched"
        );

        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::Voice,
        ))));
        let _ = app.update(prefs(agent_prefs::Action::AutoRead(true)));
        credential_files::update_json(
            &work.join("voice-settings.json"),
            |saved: &mut voice::Preferences| {
                saved.voice_id = "selected-in-agent-window".into();
            },
        )
        .unwrap();
        let _ = app.update(prefs(agent_prefs::Action::Speed(1.5)));
        let voice = read(work.join("voice-settings.json")).unwrap();
        assert_eq!(
            (voice["auto_read"].as_bool(), voice["speed"].as_f64()),
            (Some(true), Some(1.5))
        );
        assert_eq!(voice["voice_id"], "selected-in-agent-window");
        assert!(
            !app.voice.preferences.auto_read,
            "this window's voice is untouched"
        );

        let endpoint_store =
            mercury_engine::credentials::EndpointStore::open(&work.join("providers")).unwrap();
        let proxy = endpoint_store
            .save(
                None,
                "Proxy",
                &Config {
                    base_url: "http://127.0.0.1:8317/v1".into(),
                    model: "initial-proxy-model".into(),
                    kind: ProviderKind::CliProxyApi,
                    commandcode_env_zdr: None,
                    cliproxyapi: None,
                    api_key: "proxy-fixture-key".into(),
                },
            )
            .unwrap();
        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::Model,
        ))));
        let _ = app.update(prefs(agent_prefs::Action::Route(Some(proxy.id.clone()))));
        let path = work.join("desktop-preferences.json");
        Preferences::update_at(&path, |saved| {
            saved.extra.insert("future_setting".into(), json!(true));
        })
        .unwrap();
        let _ = app.update(prefs(agent_prefs::Action::ModelId(
            "replacement-proxy-model".into(),
        )));
        let _ = app.update(prefs(agent_prefs::Action::SaveModel));
        let model = read(path).unwrap();
        assert_eq!(model["model"], "replacement-proxy-model");
        assert_eq!(model["kind"], "cliproxyapi");
        assert_eq!(model["endpoint"], proxy.id);
        assert_eq!(model["future_setting"], true);
        assert!(model.get("api_key").is_none());

        let _ = app.update(prefs(agent_prefs::Action::Route(Some(saved[0].id.clone()))));
        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::Providers,
        ))));
        let _ = app.update(prefs(agent_prefs::Action::Remove(saved[0].id.clone())));
        let model = read(work.join("desktop-preferences.json")).unwrap();
        assert_eq!(
            model["base_url"],
            mercury_engine::portal::INFERENCE,
            "removing the endpoint it used returns it to Nous Portal"
        );

        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::Browser,
        ))));
        assert!(
            profiles::owner_active(&app)
                && !texts(&app)
                    .iter()
                    .any(|t| t.contains("changed in its own window"))
        );
        assert_eq!(
            app.library.as_ref().unwrap().root(),
            own,
            "the window keeps its own library"
        );
    });
}

#[test]
fn a_bots_screen_card_opens_the_live_pane_and_only_the_viewer_in_control_drives_it() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        for step in [
            bots::Action::New,
            bots::Action::Name("Ada".into()),
            bots::Action::Save,
        ] {
            let _ = app.update(Message::Bot(step));
        }
        let _ = app.update(Message::Navigate(Screen::Profiles));
        let _ = app.update(Message::Profile(profiles::Action::Select("ada".into())));
        let (name, home) = bot_screen::target(&app).expect("a bot's page shows its screen");
        assert_eq!(name, "ada");
        let shown = texts(&app);
        assert!(shown.iter().any(|t| t == "Screen"), "{shown:?}");
        if !mercury_engine::bot_desktop::supported_host() {
            assert!(
                shown.iter().any(|t| t == "Not available on this host"),
                "{shown:?}"
            );
        }

        // As a Linux host with the screen running reports it.
        let running = mercury_engine::bot_desktop::Status {
            profile: name.clone(),
            supported: true,
            installed: true,
            running: true,
            ..Default::default()
        };
        app.bot_screen.seen(
            home.clone(),
            running,
            mercury_engine::bot_desktop::lease::Lease::default(),
        );
        assert!(
            texts(&app).iter().any(|t| t == "Live · agent in control")
                && texts(&app).iter().any(|t| t == "Open live")
        );
        let _ = app.update(Message::BotScreen(bot_screen::Action::OpenLive(
            name.clone(),
            home.clone(),
        )));
        assert!(app.bot_screen.live_open());
        let (input, sent) = std::sync::mpsc::channel();
        let _ = app.update(Message::BotScreen(bot_screen::Action::Stream(
            0,
            bot_screen::Event::Attached(bot_screen::Input(input)),
        )));
        assert!(texts(&app).iter().any(|t| t == "Take over"));

        let _ = app.update(Message::BotScreen(bot_screen::Action::Pointer(10, 20)));
        let _ = app.update(Message::BotScreen(bot_screen::Action::Key(true, 0x61)));
        assert!(
            sent.try_recv().is_err(),
            "nothing reaches the screen while the agent is in control"
        );

        let viewer = app.bot_screen.viewer().to_owned();
        let held =
            mercury_engine::bot_desktop::lease::acquire(&home, &viewer, "take over").unwrap();
        let epoch = held.epoch;
        let _ = app.update(Message::BotScreen(bot_screen::Action::Leased(
            home.clone(),
            viewer.clone(),
            Ok(held.clone()),
        )));
        let shown = texts(&app);
        assert!(
            shown.iter().any(|t| t == "You are in control")
                && shown.iter().any(|t| t == "Hand back"),
            "{shown:?}"
        );
        let _ = app.update(Message::BotScreen(bot_screen::Action::Pointer(10, 20)));
        assert_eq!(
            sent.try_recv().unwrap(),
            bot_screen::ScreenWrite::Input {
                epoch,
                bytes: vec![5, 0, 0, 10, 0, 20]
            }
        );
        let _ = app.update(Message::BotScreen(bot_screen::Action::Key(true, 0x61)));
        assert_eq!(
            sent.try_recv().unwrap(),
            bot_screen::ScreenWrite::Input {
                epoch,
                bytes: vec![4, 1, 0, 0, 0, 0, 0, 0x61]
            }
        );

        let other = mercury_engine::bot_desktop::lease::release(&home, "", true)
            .and_then(|_| mercury_engine::bot_desktop::lease::acquire(&home, "someone-else", ""))
            .unwrap();
        let _ = app.update(Message::BotScreen(bot_screen::Action::Leased(
            home.clone(),
            viewer.clone(),
            Ok(other),
        )));
        assert!(texts(&app).iter().any(|t| t == "Hand back (force)"));
        let _ = app.update(Message::BotScreen(bot_screen::Action::Pointer(1, 1)));
        assert!(
            sent.try_recv().is_err(),
            "another viewer's control is not ours"
        );
        let _ = app.update(Message::BotScreen(bot_screen::Action::Leased(
            home.clone(),
            viewer.clone(),
            Ok(held.clone()),
        )));
        let _ = app.update(Message::BotScreen(bot_screen::Action::Key(true, 0xff0d)));
        assert!(
            sent.try_recv().is_err(),
            "a stale lease reply cannot restore input"
        );
        let _ = app.update(Message::BotScreen(bot_screen::Action::CloseLive));
        assert!(!app.bot_screen.live_open());
        let _ = app.update(Message::BotScreen(bot_screen::Action::OpenLive(
            name,
            home.clone(),
        )));
        assert_ne!(app.bot_screen.viewer(), viewer);
        let _ = app.update(Message::BotScreen(bot_screen::Action::Leased(
            home,
            viewer,
            Ok(held),
        )));
        assert!(app.bot_screen.live_open());
    });
}
