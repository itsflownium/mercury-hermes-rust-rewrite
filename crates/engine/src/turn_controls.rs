use super::{
    ChannelAttachments, ChannelContextSource, History, RecallStatus, Sender, ToolCall, connector,
    subagents, usage,
};
use anyhow::{Context, Result};
use async_channel::Receiver;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum Event {
    Snapshot(History),
    Text(String),
    ToolOutput {
        id: String,
        stderr: bool,
        text: String,
    },
    Warning(String),
    /// Both clocks follow the request through queues and delegated agents.
    /// The monotonic deadline controls delivery. Clients display expires_ms.
    Approval {
        call: ToolCall,
        preview: Option<String>,
        answer: Sender<bool>,
        deadline: tokio::time::Instant,
        expires_ms: i64,
    },
    Clarification {
        question: String,
        choices: Vec<String>,
        answer: Sender<String>,
        deadline: tokio::time::Instant,
    },
    Correction {
        text: String,
    },
    /// A delegated child agent changed state (Agents page spawn tree).
    Subagent(subagents::Progress),
    /// The selected provider contributed recall context to the current turn.
    MemoryRecall(RecallStatus),
    /// A provider request finished and reported the tokens it used.
    Usage(usage::Record),
}

#[derive(Clone, Debug)]
pub enum TurnCorrection {
    Steer(String),
    Redirect(String),
}

#[derive(Default)]
pub struct TurnControls {
    /// Connections offered by the submitting local client for this turn only.
    pub client_mcp: Vec<connector::ClientMcp>,
    pub corrections: Option<async_channel::Receiver<TurnCorrection>>,
    pub clarify: bool,
    pub channel_tools: bool,
    /// The caller cannot present a durable operator review. Managed skill
    /// proposals are deliberately unavailable on these executions.
    pub unattended: bool,
    /// Keep intermediate snapshots in memory until the caller commits the turn.
    pub volatile_history: bool,
    /// Absolute hosted-room deadline, if the gateway owns this turn under a lease.
    pub hosted_lease_expires_at_ms: Option<i64>,
    /// Receives the mode selected for the turn before the first tool can run.
    pub on_approval_mode: Option<Box<dyn FnOnce(&str) + Send + Sync>>,
    pub channel_policy: ChannelTurnPolicy,
    /// Text-only execution whose durable publication belongs to a host authorization fence.
    pub restricted: bool,
    pub model_route_pinned: bool,
    pub delegate_wire: Option<crate::cliproxyapi::Wire>,
}

impl TurnControls {
    pub(super) fn defer_history(&self) -> bool {
        self.restricted || self.volatile_history
    }
}

/// Owner-supplied controls that apply to just one channel execution.
#[derive(Default, Clone)]
pub struct ChannelTurnPolicy {
    pub prompt: Option<String>,
    pub approval_mode: Option<String>,
    pub skills: Option<std::collections::BTreeSet<String>>,
    pub selected_skill: Option<String>,
    pub context: Option<ChannelContextSource>,
    pub attachments: Option<ChannelAttachments>,
}

pub(super) async fn receive(receiver: Option<&Receiver<TurnCorrection>>) -> TurnCorrection {
    if let Some(receiver) = receiver
        && let Ok(input) = receiver.recv().await
    {
        return input;
    }
    std::future::pending().await
}

pub(super) fn clarification_spec() -> Value {
    json!({"type":"function","function":{
        "name":"clarify","description":"Ask the user a question before continuing this turn.",
        "parameters":{"type":"object","properties":{
            "question":{"type":"string"},
            "choices":{"type":"array","items":{"type":"string"}}
        },"required":["question"]}
    }})
}

#[derive(Deserialize)]
struct Question {
    question: String,
    #[serde(default)]
    choices: Vec<String>,
}

pub(super) async fn clarify(
    call: &ToolCall,
    events: &Sender<Event>,
    timeout: u64,
) -> Result<(bool, String)> {
    let Ok(question) = serde_json::from_str::<Question>(&call.arguments) else {
        return Ok((
            false,
            json!({"error":"Expected a question and optional choices"}).to_string(),
        ));
    };
    if question.question.trim().is_empty()
        || question.question.len() > 8192
        || question.choices.len() > 12
        || question
            .choices
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 1024)
    {
        return Ok((
            false,
            json!({"error":"The clarification is too large or empty"}).to_string(),
        ));
    }
    let (answer, response) = async_channel::bounded(1);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
    events
        .send(Event::Clarification {
            question: question.question,
            choices: question.choices,
            answer,
            deadline,
        })
        .await
        .context("Conversation window closed")?;
    match tokio::time::timeout_at(deadline, response.recv()).await {
        Ok(Ok(answer)) => Ok((true, json!({"answer":answer}).to_string())),
        _ => Ok((false, json!({"error":"Clarification expired"}).to_string())),
    }
}
