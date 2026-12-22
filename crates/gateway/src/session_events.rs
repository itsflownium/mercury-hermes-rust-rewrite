use super::*;

impl Shared {
    pub(super) fn emit(&self, session: &LiveSession, kind: &str, payload: Value) {
        let id = lock(&session.summary).id.clone();
        let mut view = lock(&session.view);
        self.emit_locked(session, &id, &mut view, kind, payload);
    }

    pub(super) fn emit_locked(
        &self,
        session: &LiveSession,
        id: &str,
        view: &mut View,
        kind: &str,
        payload: Value,
    ) {
        self.emit_scoped_locked(
            session,
            id,
            view,
            kind,
            payload,
            EventScope::ActiveAdmission,
        );
    }

    pub(super) fn emit_group_round_settlement_locked(
        &self,
        session: &LiveSession,
        id: &str,
        view: &mut View,
        round: Option<OpenGroupRound<'_>>,
    ) {
        if let Some(OpenGroupRound(round)) = round
            && let Some(outcome) = view.authority.group_round(round, view.running)
            && outcome.settled()
        {
            self.emit_scoped_locked(
                session,
                id,
                view,
                "group.round.settled",
                outcome.value(round),
                EventScope::Session,
            );
        }
    }

    pub(super) fn emit_scoped_locked(
        &self,
        session: &LiveSession,
        id: &str,
        view: &mut View,
        kind: &str,
        payload: Value,
        scope: EventScope,
    ) {
        // Every way a native request ends is announced here; a remote prompt for it must end too.
        let ended: Vec<String> = match kind {
            "approval.settled" | "clarify.settled" => payload["request_id"]
                .as_str()
                .map(str::to_owned)
                .into_iter()
                .collect(),
            "approval.cancelled" => payload["request_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        };
        self.messaging.close_requests(id, &ended);
        view.sequence += 1;
        let mut params = json!({"type":kind,"session_id":id,"payload":payload,
        "seq":view.sequence,"replay_epoch":view.replay_epoch,"authority_epoch":self.authority_epoch,"execution_generation":view.generation});
        if matches!(scope, EventScope::ActiveAdmission)
            && let Some(admission) = &view.current_admission
        {
            params["admission_id"] = json!(admission);
            if let Some(member) = view
                .authority
                .receipts
                .iter()
                .rev()
                .find(|receipt| &receipt.id == admission)
                .and_then(|receipt| receipt.group.as_ref())
            {
                member.attribute(&mut params);
            }
        }
        let size = params.to_string().len();
        if size <= MAX_REPLAY_BYTES {
            view.replay_bytes += size;
            view.replay.push_back(params.clone());
        } else {
            view.evicted_through = view.sequence;
        }
        while view.replay.len() > MAX_REPLAY_EVENTS || view.replay_bytes > MAX_REPLAY_BYTES {
            if let Some(event) = view.replay.pop_front() {
                view.replay_bytes -= event.to_string().len();
                view.evicted_through = view.evicted_through.max(event["seq"].as_u64().unwrap_or(0));
            }
        }
        if let Some(updates) = &view.run_updates {
            let _ = updates.send(());
        }
        let frame: Arc<str> = json!({"jsonrpc":"2.0","method":"event","params":params})
            .to_string()
            .into();
        // Queueing is synchronous and ordered with the view.  A lagging subscription
        // is isolated by SocketEvents; it must not close the whole peer connection.
        for peer in lock(&session.peers).values() {
            let frame = if peer.scoped() {
                json!({"jsonrpc":"2.0","method":"event","params":project_event(&params, true)})
                    .to_string()
                    .into()
            } else {
                frame.clone()
            };
            peer.events.publish(id, frame, || {
                json!({"jsonrpc":"2.0","method":"event","params":{
                    "type":"session.replay_gap","session_id":id,
                    "payload":{"latest_seq":view.sequence,"replay_epoch":view.replay_epoch,
                        "snapshot_required":true,"reason":"backpressure"}
                }})
                .to_string()
                .into()
            });
        }
    }

    /// One streamed chunk: the durable transcript takes it at once, the viewer only
    /// after the silence hold releases it.
    pub(super) fn stream_text(&self, session: &LiveSession, stream: &mut TurnStream, text: String) {
        let id = lock(&session.summary).id.clone();
        let mut view = lock(&session.view);
        // A resume at this sequence must include the text that the peer will skip on replay.
        if let Some(Entry::Assistant { text: partial, .. }) = view
            .history
            .turns
            .last_mut()
            .and_then(|turn| turn.entries.last_mut())
        {
            partial.push_str(&text);
        }
        if let Some(text) = stream.hold.chunk(&text) {
            self.emit_locked(session, &id, &mut view, "message.delta", json!({"text":text,"turn_id":stream.id,"segment":stream.segment,"offset":stream.offset}));
            stream.offset += text.encode_utf16().count();
        }
    }

    /// Publish held text as one unstreamed delta, keeping the segment offset consistent.
    pub(super) fn publish_held(
        &self,
        session: &LiveSession,
        stream: &mut TurnStream,
        text: String,
    ) {
        self.emit(
            session,
            "message.delta",
            json!({"text":text,"turn_id":stream.id,
        "segment":stream.segment,"offset":stream.offset,"unstreamed":true}),
        );
        stream.offset += text.encode_utf16().count();
    }

    /// The turn ended: publish what the hold still owns unless it was silence.
    pub(super) fn settle_finish(
        &self,
        session: &LiveSession,
        stream: &mut TurnStream,
        restricted: bool,
    ) {
        // A restricted turn's reply is never broadcast, and a sent delta cannot be withdrawn.
        if restricted {
            return;
        }
        if let Some(held) = stream.hold.finish() {
            self.publish_held(session, stream, held);
        }
    }

    /// A steer closed the held reply: publish a real answer once, keep a marker quiet.
    pub(super) fn settle_boundary(&self, session: &LiveSession, stream: &mut TurnStream) {
        if let Some(held) = stream.hold.boundary() {
            self.publish_held(session, stream, held);
        }
    }

    /// A snapshot is the authoritative text of the turn, including replies a non-streaming
    /// provider never sent as chunks. A tool call ends the reply: publish its narration now
    /// and keep holding the next one.
    pub(super) fn settle_snapshot(
        &self,
        session: &LiveSession,
        stream: &mut TurnStream,
        turn: Option<&mercury_engine::Turn>,
    ) {
        if !stream.hold.holding() {
            return;
        }
        let Some(last) = turn.and_then(|turn| turn.entries.last()) else {
            return;
        };
        match last {
            Entry::Tool { .. } => {
                if let Some(held) = stream.hold.before_tool() {
                    self.publish_held(session, stream, held);
                }
            }
            Entry::Assistant { text, .. } => stream.hold.reconcile(text),
            Entry::User { .. } => {}
        }
    }

    pub(super) fn handle_worker_event(
        self: &Arc<Self>,
        session: &Arc<LiveSession>,
        event: Event,
        stream: &mut TurnStream,
        cancel: &CancellationToken,
        hosted: bool,
    ) {
        // A hosted result becomes visible when the current lease commits it.
        // Hosted work runs unattended, so tool approval is still declined.
        if hosted {
            if let Event::Approval { answer, .. } = event {
                let _ = answer.try_send(false);
            }
        } else {
            self.handle_event(session, event, stream, cancel);
        }
    }

    pub(super) fn handle_event(
        self: &Arc<Self>,
        session: &Arc<LiveSession>,
        event: Event,
        stream: &mut TurnStream,
        cancel: &CancellationToken,
    ) {
        match event {
            Event::Subagent(progress) => self.emit(
                session,
                "subagent.progress",
                serde_json::to_value(&progress).unwrap_or_default(),
            ),
            Event::MemoryRecall(status) => self.emit(
                session,
                "memory.recall",
                serde_json::to_value(status).unwrap_or_default(),
            ),
            // The stock gateway sends `session.usage` with a `usage` object; this one describes the latest request.
            Event::Usage(record) => {
                let mut usage = usage_fields(&record.model, &record.usage);
                if let Some(tier) = record.cache_ttl {
                    usage["cache_ttl"] = json!(tier);
                }
                self.emit(
                    session,
                    "session.usage",
                    json!({"usage": usage, "latest": true}),
                )
            }
            Event::Warning(message) => {
                self.emit(session, "message.warning", json!({"message":message}))
            }
            Event::Clarification {
                question,
                choices,
                answer,
                deadline,
            } => {
                self.ask_clarification(
                    session, stream, cancel, question, choices, answer, deadline,
                );
            }
            Event::Correction { text } => {
                self.settle_boundary(session, stream);
                self.emit(
                    session,
                    "message.correction",
                    json!({"text":text,"turn_id":stream.id,"segment":stream.segment}),
                );
                stream.segment += 1;
                stream.offset = 0;
            }
            Event::ToolOutput { id, stderr, text } => {
                self.emit(session,"tool.output",json!({"tool_id":id,"stream":if stderr{"stderr"}else{"stdout"},"text":text,"turn_id":stream.id}));
            }
            Event::Text(text) => self.stream_text(session, stream, text),
            Event::Snapshot(history) => {
                if let Some(turn) = history.turns.last() {
                    for (index, entry) in turn.entries.iter().enumerate() {
                        match entry {
                            Entry::User { .. } => {}
                            Entry::Assistant { text, calls, .. } => {
                                if !stream.hold.holding()
                                    && !calls.is_empty()
                                    && !text.is_empty()
                                    && stream.sealed.insert(index)
                                {
                                    self.emit(session,"message.interim",json!({"text":text,"already_streamed":true,"turn_id":stream.id,"segment":stream.segment}));
                                    stream.segment += 1;
                                    stream.offset = 0;
                                }
                                for call in calls {
                                    if stream.tools.insert(call.id.clone()) {
                                        if let Some((feedback, stop)) =
                                            stream.first_tool_feedback.take()
                                            && !stop.is_cancelled()
                                        {
                                            feedback(stop);
                                        }
                                        self.emit(session,"tool.start",json!({"tool_id":call.id,"name":call.name,"args":serde_json::from_str::<Value>(&call.arguments).unwrap_or(Value::Null),"args_text":call.arguments}));
                                    }
                                }
                            }
                            Entry::Tool {
                                id,
                                name,
                                result,
                                approved,
                                ..
                            } => {
                                if stream.results.insert(id.clone()) {
                                    self.emit(session,"tool.complete",json!({"tool_id":id,"name":name,"approved":approved,"result":serde_json::from_str::<Value>(result).unwrap_or_else(|_|json!(result)),"result_text":result}));
                                }
                            }
                        }
                    }
                }
                self.settle_snapshot(session, stream, history.turns.last());
                lock(&session.view).history = history;
            }
            Event::Approval {
                call,
                preview,
                answer,
                deadline,
                expires_ms,
            } => {
                self.ask_approval(
                    session,
                    stream,
                    cancel,
                    (call, preview),
                    answer,
                    PromptDeadline {
                        until: deadline,
                        expires_ms,
                    },
                );
            }
        }
    }
}
