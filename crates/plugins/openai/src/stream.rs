//! The owner keeps executing if a client drops the response. Reconnecting
//! with the same idempotency key starts a fresh observer of the same ticket.
use crate::{Reply, input::Protocol, wire};
use axum::http::HeaderValue;
use axum::response::{
    IntoResponse, Sse,
    sse::{Event, KeepAlive},
};
use mercury_gateway_core::RunTicket;
use serde_json::{Value, json};
use std::{collections::VecDeque, convert::Infallible};

pub(super) async fn serve(protocol: Protocol, mut ticket: RunTicket) -> Reply {
    let first = ticket.next_snapshot().await?;
    let mut stream = Observer::new(protocol, ticket.id());
    stream.update(wire::metadata(&ticket, &first), first);
    let events =
        futures_util::stream::unfold((ticket, stream), |(mut ticket, mut stream)| async move {
            let event = stream.next(&mut ticket).await?;
            Some((Ok::<_, Infallible>(event), (ticket, stream)))
        });
    let mut response = Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

struct Observer {
    run: String,
    protocol: Protocol,
    pending: Value,
    queue: VecDeque<Event>,
    sequence: u64,
    sent: String,
    reply_start: usize,
    started: bool,
    done: bool,
    gap: bool,
}

impl Observer {
    fn new(protocol: Protocol, run: String) -> Self {
        Self {
            run,
            protocol,
            pending: Value::Null,
            queue: VecDeque::new(),
            sequence: 0,
            sent: String::new(),
            reply_start: 0,
            started: false,
            done: false,
            gap: false,
        }
    }

    async fn next(&mut self, ticket: &mut RunTicket) -> Option<Event> {
        loop {
            if let Some(event) = self.queue.pop_front() {
                return Some(event);
            }
            if self.done {
                return None;
            }
            match ticket.next_snapshot().await {
                Ok(snapshot) => self.update(wire::metadata(ticket, &snapshot), snapshot),
                Err(_) => {
                    self.done = true;
                    self.error("Run access ended");
                }
            }
        }
    }

    fn data(&mut self, value: Value) {
        self.queue
            .push_back(Event::default().data(value.to_string()));
    }

    fn event(&mut self, kind: &str, mut value: Value) {
        value["type"] = json!(kind);
        value["sequence_number"] = json!(self.sequence);
        self.sequence += 1;
        self.queue
            .push_back(Event::default().event(kind).data(value.to_string()));
    }

    fn error(&mut self, message: &str) {
        match self.protocol {
            Protocol::Chat => self.data(
                json!({"error":{"message":message,"type":"server_error","code":"server_error"}}),
            ),
            Protocol::Responses => self.event(
                "error",
                json!({"code":"server_error","param":null,"message":message}),
            ),
        }
    }

    fn open(&mut self, receipt: &Value, state: &Value) {
        match self.protocol {
            Protocol::Chat => self.data(wire::chat(
                receipt,
                state,
                json!({"role":"assistant","content":""}),
                true,
                false,
            )),
            Protocol::Responses => {
                let response = wire::response(receipt, state, true);
                self.event("response.created", json!({"response":response}));
                self.event("response.in_progress", json!({"response":response}));
            }
        }
        self.pending = state["pending"].clone();
        self.started = true;
    }

    fn begin_message(&mut self) {
        self.event(
            "response.output_item.added",
            json!({"output_index":0,"item":wire::message(&self.run,None)}),
        );
        self.event(
            "response.content_part.added",
            json!({"output_index":0,"content_index":0,
            "item_id":wire::message_id(&self.run),"part":wire::part("")}),
        );
    }

    fn text(&mut self, receipt: &Value, state: &Value, delta: &str) {
        if delta.is_empty() {
            return;
        }
        match self.protocol {
            Protocol::Chat => self.data(wire::chat(
                receipt,
                state,
                json!({"content":delta}),
                true,
                false,
            )),
            Protocol::Responses => {
                if self.sent.is_empty() {
                    self.begin_message();
                }
                self.event(
                    "response.output_text.delta",
                    json!({"output_index":0,
                    "content_index":0,"item_id":wire::message_id(&self.run),
                    "delta":delta,"logprobs":[]}),
                );
            }
        }
        self.sent.push_str(delta);
    }

    fn finish_response(&mut self, response: Value) {
        if response["status"] == "completed" {
            if self.sent.is_empty() {
                self.begin_message();
            }
            let message = &response["output"][0];
            let part = &message["content"][0];
            self.event(
                "response.output_text.done",
                json!({"output_index":0,"content_index":0,
                "item_id":message["id"],"text":part["text"],"logprobs":[]}),
            );
            self.event(
                "response.content_part.done",
                json!({"output_index":0,"content_index":0,
                "item_id":message["id"],"part":part}),
            );
            self.event(
                "response.output_item.done",
                json!({"output_index":0,"item":message}),
            );
            for (index, item) in response["output"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .skip(1)
            {
                let payload = json!({"output_index":index,"item":item});
                self.event("response.output_item.added", payload.clone());
                self.event("response.output_item.done", payload);
            }
            self.event("response.completed", json!({"response":response}));
        } else if response["status"] == "cancelled" {
            self.event("response.incomplete", json!({"response":response}));
        } else {
            self.event("response.failed", json!({"response":response}));
        }
    }

    fn finish(&mut self, receipt: &Value, state: &Value) {
        self.done = true;
        if state["status"] == "completed" {
            // A completed replay can have no deltas, or a ring-buffer gap.
            // Send only the unseen suffix of the authoritative result.
            let text = state["text"].as_str().unwrap_or_default();
            // SSE is append-only. If the owner rewrote this segment, replaying
            // the whole answer would silently corrupt the client's transcript.
            let Some(delta) = self
                .sent
                .get(self.reply_start..)
                .and_then(|sent| text.strip_prefix(sent))
            else {
                self.error(
                    "The final reply changed during streaming. Retrieve the native run receipt",
                );
                return;
            };
            self.text(receipt, state, delta);
        }
        match self.protocol {
            Protocol::Responses => self.finish_response(wire::response(receipt, state, false)),
            Protocol::Chat if state["status"] == "completed" => {
                self.data(wire::chat(receipt, state, json!({}), true, true));
                self.queue.push_back(Event::default().data("[DONE]"));
            }
            Protocol::Chat => self.error("The run did not complete. Check the native receipt"),
        }
    }

    fn update(&mut self, receipt: Value, state: Value) {
        if !self.started {
            self.open(&receipt, &state);
        }
        self.gap |= state["gap"] == true;
        if !self.gap
            && let Some(offset) = state["reply_start"].as_u64()
        {
            self.reply_start = self.sent.len().saturating_add(offset as usize);
        }
        if wire::terminal(&state) {
            self.finish(&receipt, &state);
            return;
        }
        if !self.gap {
            self.text(
                &receipt,
                &state,
                state["delta"].as_str().unwrap_or_default(),
            );
        }
        if self.pending != state["pending"] {
            self.pending = state["pending"].clone();
            match self.protocol {
                Protocol::Chat => self.data(wire::chat(&receipt, &state, json!({}), true, false)),
                Protocol::Responses => self.event(
                    "response.in_progress",
                    json!({"response":wire::response(&receipt,&state,true)}),
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests;
