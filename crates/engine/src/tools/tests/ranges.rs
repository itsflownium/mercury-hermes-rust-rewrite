use super::*;

fn patch(revision: &Value, line: usize) -> Value {
    json!({"files":[{"path":"note","revision":revision,"hunks":[{"line":line,"remove":["雪"],"insert":["sun"]}]}]})
}

#[test]
fn partial_read_only_authorizes_observed_hunks_of_that_file_revision() -> Result<()> {
    let (dir, ctx) = workspace();
    let path = dir.path().join("note");
    let original = "雪\r\n雪\r\nend";
    std::fs::write(&path, original)?;
    let args = json!({"path":"note","limit":1,"offset":2});
    let read = invoke("read_file", &args, &ctx)?;
    let revision = &read["revision"];
    let approved = ctx.with_write_approval(true);
    assert!(invoke("patch", &patch(revision, 1), &approved).is_err());
    let mut unseen = patch(revision, 2);
    unseen["files"][0]["hunks"][0]["before"] = json!(["雪"]);
    assert!(invoke("patch", &unseen, &approved).is_err());
    assert!(invoke("patch", &patch(revision, 2), &ctx).is_err());
    assert!(
        invoke(
            "write_file",
            &json!({"path":"note","content":"new"}),
            &approved
        )
        .is_err()
    );
    assert!(invoke("patch", &patch(&json!("0".repeat(64)), 2), &approved).is_err());
    std::fs::write(&path, "雪\r\n雪\r\nchanged elsewhere")?;
    assert!(invoke("patch", &patch(revision, 2), &approved).is_err());
    let current = invoke("read_file", &args, &ctx)?;
    assert!(invoke("patch", &patch(revision, 2), &approved).is_err());
    invoke("patch", &patch(&current["revision"], 2), &approved)?;
    assert_eq!(
        std::fs::read_to_string(path)?,
        "雪\r\nsun\r\nchanged elsewhere"
    );
    Ok(())
}

#[test]
fn large_anchored_edit_preserves_unread_rows_and_does_not_cross_sessions() -> Result<()> {
    let (dir, ctx) = workspace();
    let path = dir.path().join("note");
    let prefix = "keep\n".repeat(16000);
    std::fs::write(&path, format!("{prefix}雪"))?;
    let read = invoke(
        "read_file",
        &json!({"path":"note","offset":16001,"limit":1}),
        &ctx,
    )?;
    let spec = patch(&read["revision"], 16001);
    let other = Context::new(dir.path())?.with_write_approval(true);
    assert!(invoke("patch", &spec, &other).is_err());
    invoke("patch", &spec, &ctx.with_write_approval(true))?;
    assert_eq!(std::fs::read_to_string(path)?, format!("{prefix}sun"));
    Ok(())
}

#[test]
fn approval_diff_does_not_write_or_expose_unobserved_rows() -> Result<()> {
    let (dir, ctx) = workspace();
    let file = dir.path().join("note");
    std::fs::write(&file, "hidden first\n雪\nprivate last")?;
    let read = invoke(
        "read_file",
        &json!({"path":"note","limit":1,"offset":2}),
        &ctx,
    )?;
    let args = patch(&read["revision"], 2);
    let diff = super::super::preview("patch", &args, &ctx)?;
    assert!(diff.contains("-雪") && diff.contains("+sun"), "{diff}");
    assert!(!diff.contains("hidden") && !diff.contains("private"));
    assert_eq!(
        std::fs::read_to_string(&file)?,
        "hidden first\n雪\nprivate last"
    );
    std::fs::write(&file, "changed\n雪\nprivate last")?;
    assert!(super::super::preview("patch", &args, &ctx).is_err());
    let new = super::super::preview(
        "write_file",
        &json!({"path":"new","content":"new row\n"}),
        &ctx,
    )?;
    assert!(new.contains("+new row") && !dir.path().join("new").exists());
    Ok(())
}

#[test]
fn invalid_paths_never_supply_read_evidence() {
    for depth in 0..12 {
        let prefix = "dir/".repeat(depth);
        for invalid in ["../hidden", "./../hidden", "hidden\n", "file\0name"] {
            assert!(super::super::local_path(&format!("{prefix}{invalid}")).is_err());
        }
        let relative = format!("{prefix}./note");
        assert_eq!(
            super::super::local_path(&relative).unwrap(),
            std::path::PathBuf::from(format!("{prefix}note"))
        );
    }
}
