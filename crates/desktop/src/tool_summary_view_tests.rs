//! The tool summary through the real transcript: a call starting, finishing while the model's next
//! message is still pending, and failing, each as the desktop draws it.
use crate::interaction_tests::{click_label, element_texts, isolated_ui_test};
use crate::{Mercury, Message};
use mercury_engine::{Entry, Status, ToolCall, Turn};

const CLOCK: &str = r#"{"local":"2026-12-09T07:58:00-07:00"}"#;
const MCP_FAILURE: &str = r#"{"content":[{"type":"text","text":"server refused the read"}],"isError":true}"#;

fn asks(name: &str) -> Entry {
    Entry::Assistant { text: String::new(), calls: vec![ToolCall { id: "call-1".into(), name: name.into(), arguments: "{}".into() }], continuation: None }
}

fn result(name: &str, body: &str) -> Entry {
    Entry::Tool { id: "call-1".into(), name: name.into(), approved: true, result: body.into(), content: None }
}

fn turn(entries: Vec<Entry>, status: Status) -> Turn {
    Turn { attachments: vec![], message_times: vec![], prompt: "What time is it?".into(), context: String::new(), model: "m".into(), entries, status }
}

fn texts(app: &Mercury) -> Vec<String> { element_texts(app.transcript(false)) }

fn click_summary(app: &mut Mercury, label: &str) {
    let messages = click_label(app.transcript(false), label);
    assert!(messages.iter().any(|message| matches!(message, Message::ToggleToolRun(..))), "summary did not respond to a click: {label}");
    for message in messages { let _ = app.update(message); }
}

#[test]
fn the_transcript_shows_a_tool_starting_finishing_and_failing() {
    isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();

        // Started: the model asked for the call and no result has come back.
        app.history.turns = vec![turn(vec![asks("get_current_time")], Status::Running)];
        let shown = texts(&app);
        assert!(shown.iter().any(|text| text == "Read system clock"), "the requested call is listed: {shown:?}");
        assert!(!shown.iter().any(|text| text.starts_with("Waiting")), "no result row yet, so no summary");

        // Finished, while the turn waits for the model's next message: completed, folded.
        app.history.turns = vec![turn(vec![asks("get_current_time"), result("get_current_time", CLOCK)], Status::Running)];
        let shown = texts(&app);
        assert_eq!(shown.iter().filter(|text| *text == "Read system clock").count(), 1, "the fold replaces the completed declaration");
        assert!(!shown.iter().any(|text| text.starts_with("Waiting")), "a call with its result is not running: {shown:?}");
        assert!(!shown.iter().any(|text| text.contains("07:58:00")), "a successful run starts folded");
        click_summary(&mut app, "Read system clock");
        assert!(texts(&app).iter().any(|text| text.contains("2026-12-09T07:58:00-07:00")),
            "opening the run shows the result's own value, not its JSON");

        // A failure joins the opened live run: it stays open, with the error showing.
        app.history.turns[0].entries.push(Entry::Tool { id: "call-2".into(), name: "mcp_fixture__read".into(), approved: true, result: MCP_FAILURE.into(), content: None });
        let shown = texts(&app);
        assert!(shown.iter().any(|text| text.contains("server refused the read")), "the user's open choice holds when a failure arrives: {shown:?}");

        // The first call finished and the second awaits approval: the run waits on the second.
        app.tool_runs_open.clear();
        let two = Entry::Assistant { text: String::new(), continuation: None, calls: vec![
            ToolCall { id: "call-1".into(), name: "get_current_time".into(), arguments: "{}".into() },
            ToolCall { id: "call-2".into(), name: "read_file".into(), arguments: "{}".into() }] };
        app.history.turns = vec![turn(vec![two, result("get_current_time", CLOCK)], Status::Running)];
        let shown = texts(&app);
        assert!(shown.iter().any(|text| text == "Waiting on Read file…"), "{shown:?}");
        assert!(!shown.iter().any(|text| text.starts_with("Running")), "an approval wait is not shown as running");

        // Failed through MCP: named in the summary, open, and its chevron still folds it.
        app.tool_runs_open.clear();
        app.history.turns = vec![turn(vec![asks("mcp_fixture__read"), result("mcp_fixture__read", MCP_FAILURE)], Status::Complete)];
        let shown = texts(&app);
        assert!(shown.iter().any(|text| text == "mcp_fixture__read · 1 failed"), "{shown:?}");
        assert!(shown.iter().any(|text| text.contains("server refused the read")), "a failed run starts open with its result text");
        assert!(shown.iter().any(|text| text == "Failed"), "the row is marked failed too");
        click_summary(&mut app, "mcp_fixture__read · 1 failed");
        assert!(!texts(&app).iter().any(|text| text.contains("server refused the read")), "the chevron folds a failed run");
        click_summary(&mut app, "mcp_fixture__read · 1 failed");
        assert!(texts(&app).iter().any(|text| text.contains("server refused the read")));
    });
}


#[test]
fn the_transcript_uses_readable_tool_labels_and_keeps_exact_length_text() {
    for (name, label) in [
        ("get_current_time", "Read system clock"), ("read_file", "Read file"),
        ("list_directory", "List directory"), ("search_files", "Search files"),
        ("write_file", "Write file"), ("skills_list", "Skills"), ("skill_view", "Read skill"),
        ("mcp_fixture__read", "mcp_fixture__read"),
    ] {
        assert_eq!(super::tool_label(name), label);
    }
    assert_eq!(super::short("éa", 3), "éa");
    assert_eq!(super::short("éab", 3), "éab");
    assert_eq!(super::short("éabc", 3), "éa…");
}

fn history(bodies: &[&str], status: Status) -> mercury_engine::History {
    let mut history = mercury_engine::History::default();
    history.turns = vec![turn(bodies.iter().map(|body| result("read_file", body)).collect(), status)];
    history
}

#[test]
fn a_mounted_result_is_parsed_once_and_again_only_when_it_is_replaced() {
    use std::borrow::Cow;
    let (found, missing, broken) = (r#"{"output":"found"}"#, r#"{"output":"other"}"#, r#"{"error":"broken"}"#);
    assert!(found.len() == missing.len() && found.len() == broken.len(), "a replacement of the same length");
    let first = history(&[found, found], Status::Running);
    let mut tools = crate::tool_summary::Mounted::default();
    tools.mount(0, &first, 0..1, &first);
    let shown = |tools: &crate::tool_summary::Mounted, at, body| {
        let Cow::Borrowed(text) = tools.text((0, at), body) else { panic!("parsed again") };
        (text.as_ptr(), text.to_owned(), tools.failed((0, at), "read_file", body))
    };
    let before = shown(&tools, 0, found);
    assert_eq!(before.1, "found");
    assert_eq!(shown(&tools, 0, found), before, "a redraw reuses the text");

    // Another call finishes, and the second result is replaced by one of the same length.
    let next = history(&[found, broken, missing], Status::Running);
    tools.mount(0, &first, 0..1, &next);
    assert_eq!(shown(&tools, 0, found), before, "an unchanged result keeps its text");
    let (_, text, failed) = shown(&tools, 1, broken);
    assert!(failed && text.contains("broken"), "{text}");
    assert_eq!(shown(&tools, 2, missing).1, "other");

    // A result nobody mounted is read where it stands.
    assert!(matches!(tools.text((0, 0), "longer than before"), Cow::Owned(text) if text == "longer than before"));
    assert!(tools.failed((7, 0), "read_file", broken) && !tools.failed((7, 0), "read_file", found));
    assert!(matches!(tools.text((7, 0), found), Cow::Owned(text) if text == "found"));
}

#[test]
fn paging_keeps_each_result_with_its_own_call() {
    isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let mut history = mercury_engine::History::default();
        history.turns = (0..25).map(|index| turn(vec![result("mcp_fixture__read",
            &format!(r#"{{"content":["server says {index}."],"isError":{}}}"#, index % 2 == 0))], Status::Complete)).collect();
        app.accept_snapshot(history);
        let check = |app: &Mercury| {
            let shown = texts(app);
            for index in 0..25 {
                let listed = shown.iter().any(|text| text.contains(&format!("server says {index}.")));
                assert_eq!(listed, index % 2 == 0 && app.visible_turns().contains(&index), "{index}: {shown:?}");
            }
        };
        check(&app);
        for direction in [crate::chat_scroll::Direction::Earlier, crate::chat_scroll::Direction::Earlier, crate::chat_scroll::Direction::Newer] {
            let _ = app.show_page(app.run_id, direction);
            check(&app);
        }

        // The last turn's call succeeds after all, in the same place and with the same length.
        let _ = app.jump_to_latest();
        let mut corrected = app.history.clone();
        corrected.turns[24].entries = vec![result("mcp_fixture__read", r#"{"content":["server says 24."],"isError":null}"#)];
        app.accept_snapshot(corrected);
        assert!(!texts(&app).iter().any(|text| text.contains("server says 24.")), "the failure is gone, so the run folds");
    });
}

#[test]
fn only_the_start_of_a_long_result_is_kept() {
    let long = "a".repeat(5000);
    let history = history(&[&long], Status::Complete);
    let mut tools = crate::tool_summary::Mounted::default();
    tools.mount(0, &history, 0..1, &history);
    assert_eq!(tools.text((0, 0), &long), super::short(&long, 1600));
}
