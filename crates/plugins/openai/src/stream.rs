//! The owner keeps executing if a client drops the response. Reconnecting
//! with the same idempotency key starts a fresh observer of the same ticket.
use crate::{input::Protocol, wire};
use axum::http::HeaderValue;
use axum::response::{
    IntoResponse, Response, Sse,
    sse::{Event, KeepAlive},
};
use mercury_gateway_core::RunTicket;
use serde_json::{Value, json};
use std::{collections::VecDeque, convert::Infallible, time::Duration};

pub(super) async fn serve(protocol: Protocol, ticket: RunTicket) -> Result<Response, Response> {
    let first = ticket.snapshot(0, None).await?;
    let mut stream = Observer {
        ticket,
        protocol,
        cursor: 0,
        epoch: None,
        pending: Value::Null,
        queue: VecDeque::new(),
        sequence: 0,
        sent: String::new(),
        started: false,
        done: false,
        gap: false,
    };
    stream.update(first);
    let events = futures_util::stream::unfold(stream, |mut stream| async move {
        let event = stream.next().await?;
        Some((Ok::<_, Infallible>(event), stream))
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
    ticket: RunTicket,
    protocol: Protocol,
    cursor: u64,
    epoch: Option<String>,
    pending: Value,
    queue: VecDeque<Event>,
    sequence: u64,
    sent: String,
    started: bool,
    done: bool,
    gap: bool,
}

impl Observer {
    async fn next(&mut self) -> Option<Event> {
        loop {
            if let Some(event) = self.queue.pop_front() {
                return Some(event);
            }
            if self.done {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
            match self
                .ticket
                .snapshot(self.cursor, self.epoch.as_deref())
                .await
            {
                Ok(snapshot) => self.update(snapshot),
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
        self.started = true;
    }

    fn begin_message(&mut self) {
        let run = self.ticket.id();
        self.event(
            "response.output_item.added",
            json!({"output_index":0,"item":wire::message(&run,None)}),
        );
        self.event(
            "response.content_part.added",
            json!({"output_index":0,"content_index":0,
            "item_id":wire::message_id(&run),"part":wire::part("")}),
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
                    "content_index":0,"item_id":wire::message_id(&self.ticket.id()),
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
            let delta = text.strip_prefix(&self.sent).unwrap_or(text);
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

    fn update(&mut self, state: Value) {
        self.cursor = state["sequence"].as_u64().unwrap_or_default();
        self.epoch = state["epoch"].as_str().map(str::to_owned);
        let receipt = wire::metadata(&self.ticket, &state);
        if !self.started {
            self.open(&receipt, &state);
        }
        if wire::terminal(&state) {
            self.finish(&receipt, &state);
            return;
        }
        self.gap |= state["gap"] == true;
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
