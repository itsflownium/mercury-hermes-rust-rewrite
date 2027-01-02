use super::{ApiError, Connection, intake, lock, store};
use mercury_gateway_core::messaging::{
    DeliveryBody, DeliveryIntent, DeliveryPart, DeliveryResult, Effect, Ingress, Message,
    ModelMenuButton, PreparationFailure, Prompt, RetryScope, SendAttempt,
};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) fn prepare(intent: &DeliveryIntent) -> Result<Vec<DeliveryPart>, PreparationFailure> {
    if intent.room.chat.trim().is_empty() {
        return Err(PreparationFailure::Rejected);
    }
    let make = |body| DeliveryPart {
        room: intent.room.clone(),
        body,
        effect: Effect::default(),
        edit_target: None,
    };
    match &intent.body {
        DeliveryBody::Reply(message) => {
            if !message.attachments.is_empty() {
                return Err(PreparationFailure::Unsupported);
            }
            text_parts(&make, &message.text)
        }
        DeliveryBody::Prompt { prompt, .. } => text_parts(&make, &render_prompt(prompt)),
        DeliveryBody::ModelMenu { text, buttons } => {
            text_parts(&make, &render_model_menu(text, buttons))
        }
        DeliveryBody::Progress { text, .. } => text_parts(&make, text),
        DeliveryBody::Retire { .. } => Ok(vec![make(intent.body.clone())]),
    }
}

fn text_parts(
    make: &impl Fn(DeliveryBody) -> DeliveryPart,
    text: &str,
) -> Result<Vec<DeliveryPart>, PreparationFailure> {
    let parts = split_segments(text);
    if parts.is_empty() || parts.len() > 128 {
        return Err(PreparationFailure::Rejected);
    }
    Ok(parts
        .into_iter()
        .map(|text| make(DeliveryBody::Reply(Message::text(text))))
        .collect())
}

pub(super) async fn send(
    connection: &Connection,
    attempt: SendAttempt,
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> DeliveryResult {
    if matches!(attempt.payload.body, DeliveryBody::Retire { .. }) {
        return DeliveryResult::Confirmed {
            receipt: "retired".into(),
            editable_message: None,
        };
    }
    let peer = attempt.payload.room.chat.clone();
    if peer.trim().is_empty() {
        return DeliveryResult::Rejected;
    }
    let text = match &attempt.payload.body {
        DeliveryBody::Reply(message) => {
            if !message.attachments.is_empty() {
                return DeliveryResult::Rejected;
            }
            message.text.clone()
        }
        DeliveryBody::Prompt { prompt, .. } => render_prompt(prompt),
        DeliveryBody::ModelMenu { text, buttons } => render_model_menu(text, buttons),
        DeliveryBody::Progress { text, .. } => text.clone(),
        DeliveryBody::Retire { .. } => unreachable!(),
    };
    if text.trim().is_empty() {
        return DeliveryResult::Rejected;
    }
    match store::read_opted_out(ingress, &peer) {
        Ok(true) => return DeliveryResult::Rejected,
        Ok(false) => {}
        Err(_) => return DeliveryResult::Uncertain,
    }
    let port = lock(&connection.status)["webhook_port"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
        .unwrap_or(connection.settings.webhook_port);
    let status_callback = intake::status_url(&connection.settings, port);
    match connection
        .api
        .send_message(
            &connection.settings.from_number,
            &peer,
            &text,
            &status_callback,
            cancel,
        )
        .await
    {
        Ok(message) => {
            let _ = store::record_message(
                ingress,
                &message.sid,
                &peer,
                &attempt.delivery_id,
                attempt.part,
                attempt.attempt,
                &message.status,
            );
            DeliveryResult::Confirmed {
                receipt: message.sid,
                editable_message: None,
            }
        }
        Err(error) => delivery_failure(error),
    }
}

fn delivery_failure(error: ApiError) -> DeliveryResult {
    match error {
        ApiError::Cancelled | ApiError::Network | ApiError::Uncertain => DeliveryResult::Uncertain,
        ApiError::Credentials | ApiError::Configuration | ApiError::Rejected { .. } => {
            DeliveryResult::Rejected
        }
        ApiError::RateLimited { retry_after } => DeliveryResult::Retryable {
            after: retry_after,
            scope: RetryScope::Account,
        },
        ApiError::Retryable => DeliveryResult::Retryable {
            after: Duration::from_secs(1),
            scope: RetryScope::Part,
        },
    }
}

fn split_segments(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let (limit, cost): (usize, fn(char) -> usize) =
        match text.chars().map(gsm7_len).sum::<Option<usize>>() {
            Some(0..=160) => return vec![text.to_owned()],
            Some(_) => (153, |c| gsm7_len(c).expect("verified GSM-7 character")),
            None if text.encode_utf16().count() <= 70 => return vec![text.to_owned()],
            None => (67, char::len_utf16),
        };
    let mut parts = Vec::new();
    let mut start = 0;
    let mut used = 0;
    for (offset, c) in text.char_indices() {
        let units = cost(c);
        if used + units > limit {
            parts.push(text[start..offset].to_owned());
            start = offset;
            used = 0;
        }
        used += units;
    }
    parts.push(text[start..].to_owned());
    parts
}

fn gsm7_len(c: char) -> Option<usize> {
    const BASIC: &str = "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞÆæßÉ !\"#¤%&'()*+,-./:;<=>?¡ÄÖÑÜ§¿äöñüà";
    const EXTENDED: &str = "\x0c^{}\\[~]|€";
    if c.is_ascii_alphanumeric() || BASIC.contains(c) {
        Some(1)
    } else if EXTENDED.contains(c) {
        Some(2)
    } else {
        None
    }
}

#[test]
fn segments_count_septets_and_utf16_without_splitting_characters() {
    assert!(split_segments(" \t").is_empty());
    for (text, sizes) in [
        ("é".repeat(160), vec![160]),
        ("A".repeat(161), vec![153, 8]),
        ("€".repeat(80), vec![80]),
        ("^".repeat(81), vec![76, 5]),
        ("甲".repeat(70), vec![70]),
        ("甲".repeat(71), vec![67, 4]),
        ("🙂".repeat(35), vec![35]),
        ("🙂".repeat(36), vec![33, 3]),
        ("a".repeat(65) + "🙂🙂🙂", vec![66, 2]),
        ("a".repeat(152) + "{1234567", vec![152, 8]),
        ("a".repeat(70) + "\x60", vec![67, 4]),
    ] {
        let parts = split_segments(&text);
        assert_eq!(parts.concat(), text);
        assert_eq!(
            parts.iter().map(|p| p.chars().count()).collect::<Vec<_>>(),
            sizes
        );
    }
}

#[test]
fn prompts_and_replies_are_bounded_by_the_same_segment_limit() {
    use mercury_gateway_core::messaging::{Room, RoomKind};
    let mut intent = DeliveryIntent {
        id: "id".to_owned(),
        room: Room {
            kind: RoomKind::Direct,
            chat: "+15551234567".into(),
            thread: None,
        },
        reply_anchor: None,
        edit_target: None,
        body: DeliveryBody::Progress {
            text: "a".repeat(128 * 153),
            reply_id: "reply".into(),
        },
    };
    assert_eq!(prepare(&intent).unwrap().len(), 128);
    intent.body = DeliveryBody::Reply(Message::text("a".repeat(128 * 153 + 1)));
    assert!(prepare(&intent).is_err());
    intent.body = DeliveryBody::ModelMenu {
        text: "Select".into(),
        buttons: vec![ModelMenuButton {
            label: "First".into(),
            args: "m".into(),
        }],
    };
    let parts = prepare(&intent).unwrap();
    assert!(
        matches!(&parts[0].body, DeliveryBody::Reply(msg) if msg.text=="Select\nModels: First")
    );
    assert_eq!(render_model_menu("Select", &[]), "Select");
    assert_eq!(
        render_prompt(&Prompt::Approval {
            text: "command".into(),
            allow_session: true,
            allow_persistent: true,
            deny_only: false
        }),
        "Approval required:\ncommand\nReply with /approve, /approve-session, /approve-always or /deny"
    );
    assert_eq!(
        render_prompt(&Prompt::Clarification {
            question: "Which?".into(),
            choices: vec!["A".into(), "B".into()]
        }),
        "Which?\nChoices: A, B"
    );
}

#[test]
fn incomplete_commands_offer_only_denial() {
    let text = render_prompt(&Prompt::Approval {
        text: "Command shortened".into(),
        allow_session: false,
        allow_persistent: false,
        deny_only: true,
    });
    assert!(text.ends_with("Reply with /deny"));
    assert!(!text.contains("/approve"));
}

fn render_prompt(prompt: &Prompt) -> String {
    match prompt {
        Prompt::Approval {
            text,
            allow_session,
            allow_persistent,
            deny_only,
        } => {
            let mut reply = String::from("Approval required:\n");
            reply.push_str(text);
            if *deny_only {
                reply.push_str("\nReply with /deny");
                return reply;
            }
            reply.push_str("\nReply with /approve");
            if *allow_session {
                reply.push_str(", /approve-session");
            }
            if *allow_persistent {
                reply.push_str(", /approve-always");
            }
            reply.push_str(" or /deny");
            reply
        }
        Prompt::Clarification { question, choices } => {
            if choices.is_empty() {
                question.clone()
            } else {
                format!("{question}\nChoices: {}", choices.join(", "))
            }
        }
    }
}

fn render_model_menu(text: &str, buttons: &[ModelMenuButton]) -> String {
    if buttons.is_empty() {
        return text.to_owned();
    }
    let labels = buttons
        .iter()
        .map(|button| button.label.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!("{text}\nModels: {labels}")
}

#[test]
fn menu_exposes_only_button_labels() {
    assert_eq!(render_model_menu("Pick", &[]), "Pick");
    let buttons = ["One", "Two"].map(|label| ModelMenuButton {
        label: label.into(),
        args: "secret".into(),
    });
    assert_eq!(
        render_model_menu("Pick", &buttons),
        "Pick\nModels: One, Two"
    );
}
