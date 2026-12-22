use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn an_open_files_pane_follows_a_switch_to_another_chat() {
    if !in_isolated_profile() {
        return;
    }
    let mut window = Window::new();
    let library = window.app.library.as_ref().unwrap();
    let chat = |name: &str| {
        let workspace = library.root().join(name);
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join(format!("{name}.txt")), "fixture").unwrap();
        let project = library.add_project(&workspace).unwrap();
        library
            .create_session(Some(&project.id), Some(name))
            .unwrap()
    };
    let (a, b) = (chat("first"), chat("second"));
    window.app.sessions = vec![a.clone(), b.clone()];
    window.dispatch(Message::SelectChat(a.id));
    window.dispatch(Message::Navigate(Screen::Files));
    // Wait for the asynchronous listing, then lay out the whole window once.
    // Rendering on every unrelated startup message can starve the test runtime.
    window.until(|app| app.files.root_lists("first.txt")).await;
    assert!(texts(&window.app).iter().any(|text| text == "first.txt"));
    window.dispatch(Message::SelectChat(b.id.clone()));
    assert_eq!(window.app.current.as_ref().unwrap().id, b.id);
    window.until(|app| app.files.root_lists("second.txt")).await;
    let visible = texts(&window.app);
    assert!(visible.iter().any(|text| text == "second.txt"));
    assert!(!visible.iter().any(|text| text == "first.txt"));
}

#[tokio::test(flavor = "multi_thread")]
async fn mentioning_a_file_appends_one_quoted_reference_without_sending() {
    if !in_isolated_profile() {
        return;
    }
    let mut window = Window::new();
    let library = window.app.library.as_ref().unwrap();
    let root = library.root().join("mention");
    std::fs::create_dir_all(&root).unwrap();
    let name = "review notes.md";
    std::fs::write(root.join(name), "contents stay out of the draft").unwrap();
    let project = library.add_project(&root).unwrap();
    let session = library
        .create_session(Some(&project.id), Some("mention"))
        .unwrap();
    window.app.sessions = vec![session.clone()];
    window.dispatch(Message::SelectChat(session.id));
    window.dispatch(Message::Navigate(Screen::Files));
    window.until(|app| app.files.root_lists(name)).await;
    window.app.composer = text_editor::Content::with_text("Review");
    window.dispatch(Message::Files(files::Action::Hover(Some(name.into()))));
    let view = window.app.files.view(window.app.run_id).map(Message::Files);
    let mention = click_label(view, "+ Mention")
        .into_iter()
        .find(|msg| matches!(msg, Message::Files(files::Action::Mention { .. })))
        .expect("file hover exposes a mention button");
    window.dispatch(mention.clone());
    let draft = window.app.composer.text();
    assert_eq!(
        draft.trim_end_matches('\n'),
        "Review @file:\"./review notes.md\" "
    );
    assert!(window.app.history.turns.is_empty());
    let expanded = mercury_engine::references::expand(
        &draft,
        &root,
        window.app.library.as_ref().unwrap().root(),
    )
    .await;
    assert!(expanded.contains("contents stay out of the draft"));
    window.dispatch(Message::Files(files::Action::Refresh));
    window.dispatch(mention.clone());
    assert_eq!(window.app.composer.text(), draft);
    window.app.run_id = window.app.run_id.wrapping_add(1);
    window.dispatch(mention);
    assert_eq!(window.app.composer.text(), draft);
}
