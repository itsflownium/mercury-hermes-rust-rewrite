//! Only reply text and safe native receipt metadata cross the adapter.
//! In particular, completed server tools must never ask a client to run them.
use crate::input::Protocol;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mercury_gateway_core::RunTicket;
use serde_json::{Value, json};

pub(super) fn terminal(state: &Value) -> bool {
    matches!(
        state["status"].as_str(),
        Some("completed" | "failed" | "interrupted" | "parked" | "cancelled")
    )
}

pub(super) fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let kind = if status.is_server_error() {
        "server_error"
    } else {
        "invalid_request_error"
    };
    (
        status,
        Json(json!({"error":{"type":kind,"message":message,"code":code}})),
    )
        .into_response()
}

pub(super) fn unsupported(param: &str, reason: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(
            json!({"error":{"type":"invalid_request_error","code":"unsupported_request",
            "param":param,"message":format!("Unsupported parameter '{param}'. {reason}")}}),
        ),
    )
        .into_response()
}

pub(super) fn metadata(ticket: &RunTicket, state: &Value) -> Value {
    json!({"run_id":ticket.id(),"session_id":ticket.session_id(),"status":state["status"],
        "pending":state["pending"],"tools":state["tools"]})
}

pub(super) fn reply(protocol: Protocol, ticket: &RunTicket, state: &Value) -> Response {
    let receipt = metadata(ticket, state);
    if protocol == Protocol::Responses {
        return Json(response(&receipt, state, false)).into_response();
    }
    if state["status"] == "completed" {
        let message = json!({"role":"assistant","content":state["text"]});
        return Json(chat(&receipt, state, message, false, true)).into_response();
    }
    let (status, code, message) = if !state["pending"].is_null() {
        (
            StatusCode::CONFLICT,
            "action_required",
            "Resolve the pending request through the native run API",
        )
    } else if state["status"] == "failed" {
        (
            StatusCode::BAD_GATEWAY,
            "server_error",
            "The provider could not complete this run",
        )
    } else {
        (
            StatusCode::CONFLICT,
            "run_stopped",
            "Check the native receipt before resuming this run",
        )
    };
    (
        status,
        Json(json!({"error":{"type":code,"code":code,"message":message},"mercury":receipt})),
    )
        .into_response()
}

pub(super) fn chat(
    receipt: &Value,
    state: &Value,
    content: Value,
    stream: bool,
    done: bool,
) -> Value {
    let (object, field) = if stream {
        ("chat.completion.chunk", "delta")
    } else {
        ("chat.completion", "message")
    };
    json!({"id":Protocol::Chat.external_id(receipt["run_id"].as_str().unwrap_or_default()),
        "object":object,"created":state["created"],"model":state["model"],
        "choices":[{"index":0,(field):content,"finish_reason":done.then_some("stop")}],
        "mercury":receipt})
}

pub(super) fn message_id(run: &str, index: usize) -> String {
    let id = run.strip_prefix("run_").unwrap_or(run);
    match index {
        0 => format!("msg_{id}"),
        _ => format!("msg_{id}_{index}"),
    }
}

pub(super) fn part(text: &str) -> Value {
    json!({"type":"output_text","text":text,"annotations":[],"logprobs":[]})
}

pub(super) fn message(run: &str, index: usize, text: Option<&str>) -> Value {
    let content: Vec<_> = text.into_iter().map(part).collect();
    json!({"id":message_id(run, index),"type":"message","role":"assistant","content":content,
        "status":if text.is_some(){"completed"}else{"in_progress"}})
}

fn append_tools(output: &mut Vec<Value>, run: &str, tools: &Value) {
    for (index, tool) in tools.as_array().into_iter().flatten().enumerate() {
        let key = format!("{run}_{index}");
        let call = format!("call_{key}");
        let summary = json!({"approved":tool["approved"],"redacted":true});
        output.push(
            json!({"id":format!("fc_{key}"),"type":"function_call","call_id":call,
            "name":tool["name"],"arguments":"{}","status":"completed"}),
        );
        output.push(
            json!({"id":format!("fco_{key}"),"type":"function_call_output","call_id":call,
            "output":summary.to_string(),"status":"completed"}),
        );
    }
}

pub(super) fn response(receipt: &Value, state: &Value, opening: bool) -> Value {
    let run = receipt["run_id"].as_str().unwrap_or_default();
    let mut output = Vec::new();
    let status = if opening {
        "in_progress"
    } else {
        match state["status"].as_str() {
            Some("completed") => {
                output.push(message(
                    run,
                    0,
                    Some(state["text"].as_str().unwrap_or_default()),
                ));
                append_tools(&mut output, run, &state["tools"]);
                "completed"
            }
            // Active stops settle as interrupted. A crash with an unknown
            // effect has no terminal receipt and must never appear cancelled.
            Some("interrupted") if state["settled"] == true => "cancelled",
            Some("cancelled") => "cancelled",
            Some("failed" | "interrupted" | "parked") => "failed",
            Some("queued") => "queued",
            _ => "in_progress",
        }
    };
    let failure = (status == "failed").then(||json!({
        "code":"server_error","message":"The run did not finish. Check its native receipt before retrying."
    }));
    json!({"id":Protocol::Responses.external_id(run),"object":"response","created_at":state["created"],
        "model":state["model"],"status":status,"output":output,"error":failure,"incomplete_details":null,
        "tool_choice":"auto","parallel_tool_calls":false,"tools":[],"usage":null,"mercury":receipt})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_effects_never_look_like_a_confirmed_cancellation() {
        let receipt = json!({"run_id":"run_abc"});
        let mut state = json!({"status":"interrupted","settled":false});
        assert_eq!(response(&receipt, &state, false)["status"], "failed");
        state["settled"] = json!(true);
        assert_eq!(response(&receipt, &state, false)["status"], "cancelled");
    }

    #[test]
    fn tool_receipts_are_completed_pairs_without_private_payloads() {
        let receipt = json!({"run_id":"run_abc"});
        let state = json!({"status":"completed","text":"answer",
            "tools":[{"name":"terminal","approved":true,"arguments":"sensitive","result":"private"}]});
        let response = response(&receipt, &state, false);
        assert_eq!(response["output"][0]["content"][0]["text"], "answer");
        assert_eq!(
            response["output"][1]["call_id"],
            response["output"][2]["call_id"]
        );
        assert_eq!(response["output"][1]["arguments"], "{}");
        assert_eq!(response["output"][2]["status"], "completed");
        assert!(!response.to_string().contains("sensitive"));
        assert!(!response.to_string().contains("private"));
    }
}
