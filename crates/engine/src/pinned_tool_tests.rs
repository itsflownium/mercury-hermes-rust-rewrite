use super::*;

#[test]
fn refresh_pinned_terminal_migrates_only_recognized_processes_definitions() {
    let [disabled, _] = processes::specs(false);
    let [enabled, _] = processes::specs(true);
    let mut legacy = enabled.clone();
    let paths = &mut legacy["function"]["parameters"]["properties"]["checkpoint_paths"];
    paths["minItems"] = json!(1);
    paths["description"] = json!(
        "With workspace checkpoints enabled, select workspace-relative UTF-8 files for a foreground command's rollback."
    );

    let make = |owner: Option<&str>, spec: Value| {
        let mut owners = std::collections::BTreeMap::new();
        if let Some(owner) = owner {
            owners.insert("terminal".into(), owner.into());
        }
        history::PromptSnapshot {
            system: String::new(),
            host_system: None,
            plugin_prompt: String::new(),
            plugin_references: Vec::new(),
            tools: vec![spec],
            owners,
        }
    };

    // Legacy -> disabled refreshes cleanly.
    let refreshed = refresh_pinned_terminal(
        make(Some("processes"), legacy.clone()),
        &make(Some("processes"), disabled.clone()),
    );
    assert_eq!(refreshed.tools[0], disabled);

    // Different owner in snapshot or live is left untouched.
    let foreign_pinned = refresh_pinned_terminal(
        make(Some("plugin"), legacy.clone()),
        &make(Some("processes"), disabled.clone()),
    );
    assert_eq!(foreign_pinned.tools[0], legacy);
    let foreign_live = refresh_pinned_terminal(
        make(Some("processes"), legacy.clone()),
        &make(Some("plugin"), disabled.clone()),
    );
    assert_eq!(foreign_live.tools[0], legacy);

    // Unrecognized schema is left untouched.
    let mut tampered = enabled.clone();
    tampered["function"]["description"] = json!("tampered");
    let kept = refresh_pinned_terminal(
        make(Some("processes"), tampered.clone()),
        &make(Some("processes"), disabled.clone()),
    );
    assert_eq!(kept.tools[0], tampered);
}

#[test]
fn a_tool_with_a_pinned_schema_requires_its_live_owner_and_supported_definition() {
    let pinned = json!({"definition":"pinned"});
    let updated = json!({"definition":"refreshed"});
    assert!(pinned_tool_is_current(
        Some("stock"),
        Some(&pinned),
        Some("stock"),
        Some(&pinned)
    ));
    assert!(!pinned_tool_is_current(
        Some("stock"),
        Some(&pinned),
        Some("stock"),
        Some(&updated)
    ));
    assert!(!pinned_tool_is_current(
        Some("stock"),
        Some(&pinned),
        Some("other"),
        Some(&pinned)
    ));
    assert!(!pinned_tool_is_current(
        Some("stock"),
        None,
        Some("stock"),
        Some(&pinned)
    ));
    assert!(pinned_tool_is_current(
        Some("notes"),
        Some(&pinned),
        Some("notes"),
        Some(&updated)
    ));
    assert!(pinned_tool_is_current(
        Some("delegate"),
        Some(&pinned),
        Some("delegate"),
        Some(&updated)
    ));
    assert!(!pinned_tool_is_current(
        Some("delegate"),
        Some(&pinned),
        Some("delegate"),
        None
    ));
}

#[test]
fn pinned_search_upgrade_requires_the_original_owner_schema_and_safe_live_definition() {
    let current = json!({"type":"function","function":tools::tool_spec("search_files").unwrap()});
    let mut original = current.clone();
    original["function"]["description"] = Value::from(
        "Search workspace UTF-8 file contents for a literal string, or find filenames using '*' and '?' wildcards. This native subset uses literal content matching, not regular expressions. Traversal, scanned bytes and results are bounded; generated/dependency directories and symlinks are skipped.",
    );
    let fields = original["function"]["parameters"]["properties"]
        .as_object_mut()
        .unwrap();
    fields.remove("regex");
    fields.remove("respect_gitignore");
    let make = |owner: &str, spec: &Value| history::PromptSnapshot {
        system: String::new(),
        host_system: None,
        plugin_prompt: String::new(),
        plugin_references: Vec::new(),
        tools: vec![spec.clone()],
        owners: [("search_files".to_owned(), owner.to_owned())].into(),
    };
    let live = make("stock", &current);
    let old = make("stock", &original);
    assert_eq!(
        refresh_pinned_search(old.clone(), &live, &[]).tools[0],
        current
    );
    assert_eq!(
        refresh_pinned_search(old.clone(), &live, &["respect_gitignore".into()]).tools[0],
        original
    );
    assert_eq!(
        refresh_pinned_search(make("plugin", &original), &live, &[]).tools[0],
        original
    );
    assert_eq!(
        refresh_pinned_search(old.clone(), &make("plugin", &current), &[]).tools[0],
        original
    );
    let mut other = original.clone();
    other["function"]["parameters"]["required"] = json!([]);
    assert_eq!(
        refresh_pinned_search(make("stock", &other), &live, &[]).tools[0],
        other
    );
    let mut unsafe_current = current.clone();
    unsafe_current["function"]["description"] = json!("other");
    assert_eq!(
        refresh_pinned_search(old, &make("stock", &unsafe_current), &[]).tools[0],
        original
    );
}
