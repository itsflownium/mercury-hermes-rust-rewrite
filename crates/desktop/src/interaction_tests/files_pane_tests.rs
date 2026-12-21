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
