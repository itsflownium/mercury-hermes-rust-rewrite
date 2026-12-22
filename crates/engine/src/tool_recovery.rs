//! Detect a trailing streak without retaining extra copies of tool arguments.
//! Advice belongs only to the next request, never the saved prompt or receipts.
use super::Entry;
use serde_json::Value;

const ADVICE: &str = "\n\nThe last three calls repeated the same failed tool request. Choose a different approach or ask the user for clarification. Respect all existing tool permissions and refusals.";

#[derive(PartialEq)]
struct Attempt<'a> {
    name: &'a str,
    arguments: &'a str,
    result: &'a str,
    approved: bool,
}

fn previous<'a>(entries: &'a [Entry], cursor: &mut usize) -> Option<Attempt<'a>> {
    let (id, name, approved, result) = loop {
        *cursor = cursor.checked_sub(1)?;
        match &entries[*cursor] {
            Entry::Tool {
                id,
                name,
                approved,
                result,
                content: None,
            } => break (id, name, *approved, result),
            Entry::Assistant { calls, .. } if !calls.is_empty() => continue,
            _ => return None,
        }
    };
    let declaration = entries[..*cursor]
        .iter()
        .rev()
        .find(|e| !matches!(e, Entry::Tool { .. }))?;
    let Entry::Assistant { calls, .. } = declaration else {
        return None;
    };
    let call = calls
        .iter()
        .find(|call| call.id == *id && call.name == *name)?;
    Some(Attempt {
        name,
        arguments: &call.arguments,
        result,
        approved,
    })
}

fn failed(attempt: &Attempt<'_>) -> bool {
    if !attempt.approved {
        return true;
    }
    let Ok(value) = serde_json::from_str::<Value>(attempt.result) else {
        return false;
    };
    let error = &value["error"];
    (!error.is_null() && error != false && error != "")
        || (attempt.name.starts_with("mcp_")
            && attempt.name.contains("__")
            && value["content"].is_array()
            && value["isError"] == true)
}

pub(super) fn advice(entries: &[Entry]) -> &'static str {
    let mut cursor = entries.len();
    let Some(last) = previous(entries, &mut cursor) else {
        return "";
    };
    if (0..2).all(|_| previous(entries, &mut cursor).as_ref() == Some(&last)) && failed(&last) {
        ADVICE
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolCall;

    fn push(entries: &mut Vec<Entry>, name: &str, args: &str, approved: bool, result: &str) {
        let id = format!("call-{}", entries.len());
        entries.push(Entry::Assistant {
            text: String::new(),
            continuation: None,
            calls: vec![ToolCall {
                id: id.clone(),
                name: name.into(),
                arguments: args.into(),
            }],
        });
        entries.push(Entry::Tool {
            id,
            name: name.into(),
            approved,
            result: result.into(),
            content: None,
        });
    }

    #[test]
    fn only_three_consecutive_equivalent_failures_trigger_advice() {
        let mut entries = vec![];
        let error = r#"{"error":"private path"}"#;
        for _ in 0..2 {
            push(&mut entries, "read_file", "private args", true, error);
            assert_eq!(advice(&entries), "");
        }
        for (name, args, result) in [
            ("other", "private args", error),
            ("read_file", "changed", error),
            ("read_file", "private args", r#"{"error":"different"}"#),
        ] {
            let mut changed = entries.clone();
            push(&mut changed, name, args, true, result);
            assert_eq!(advice(&changed), "");
        }
        push(&mut entries, "read_file", "private args", true, error);
        assert_eq!(advice(&entries), ADVICE);
        assert!(!advice(&entries).contains("private"));
        entries.push(Entry::User {
            text: "Try the new path".into(),
        });
        push(&mut entries, "read_file", "private args", true, error);
        assert!(advice(&entries).is_empty());
    }

    #[test]
    fn successful_polls_are_allowed_and_refusals_are_respected() {
        for (name, approved, result, expected) in [
            ("read_file", true, r#"{"error":null}"#, ""),
            ("read_file", true, r#"{"content":[],"isError":true}"#, ""),
            (
                "mcp_demo__lookup",
                true,
                r#"{"content":[],"isError":true}"#,
                ADVICE,
            ),
            ("write_file", false, "declined", ADVICE),
        ] {
            let mut entries = vec![];
            for _ in 0..3 {
                push(&mut entries, name, "{}", approved, result);
            }
            assert_eq!(advice(&entries), expected);
        }
    }
}
