use super::*;

fn turn(arguments: &str) -> mercury_engine::Turn {
    mercury_engine::Turn {
        message_times: vec![],
        attachments: vec![],
        prompt: String::new(),
        context: String::new(),
        model: String::new(),
        entries: vec![mercury_engine::Entry::Assistant {
            continuation: None,
            text: String::new(),
            calls: vec![mercury_engine::ToolCall {
                id: "call-1".into(),
                name: "terminal".into(),
                arguments: arguments.into(),
            }],
        }],
        status: Status::Complete,
    }
}

#[test]
fn open_terminal_is_only_offered_for_returned_agent_pty() {
    let id = "A".repeat(43);
    let result = serde_json::json!({"session_id":id}).to_string();
    assert_eq!(
        agent_pty_session_id(
            &turn(r#"{"background":true,"pty":true}"#),
            "call-1",
            "terminal",
            &result
        ),
        Some("A".repeat(43))
    );
    assert_eq!(
        agent_pty_session_id(
            &turn(r#"{"background":true,"pty":false}"#),
            "call-1",
            "terminal",
            &result
        ),
        None
    );
    assert_eq!(
        agent_pty_session_id(
            &turn(r#"{"background":true,"pty":true}"#),
            "call-1",
            "process_manage",
            &result
        ),
        None
    );
    assert_eq!(
        agent_pty_session_id(
            &turn(r#"{"background":true,"pty":true}"#),
            "call-1",
            "terminal",
            r#"{"session_id":"proc_abc"}"#
        ),
        None
    );
}
