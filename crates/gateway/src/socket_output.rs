use super::*;

pub(super) fn visible_replay_event(event: &Value, can_view_requests: bool) -> Value {
    if can_view_requests || !teams::is_approval_event(event) {
        return event.clone();
    }
    json!({
        "type":"session.event_redacted",
        "seq":event["seq"],
        "session_id":event["session_id"],
        "replay_epoch":event["replay_epoch"],
        "authority_epoch":event["authority_epoch"],
    })
}

pub(super) struct SocketReply {
    pub(super) frame: OutgoingFrame,
    pub(super) resume: Option<(String, u64)>,
}

pub(super) async fn publish_socket_event<S>(
    shared: &Shared,
    sink: &mut S,
    peer: &Peer,
    event: &str,
    revoked: &CancellationToken,
) -> Result<(), ()>
where
    S: Sink<Message> + Unpin,
{
    if peer.member.is_some() {
        let value: Value = serde_json::from_str(event).map_err(|_| ())?;
        return publish_socket_frame(shared, sink, peer, value.into(), revoked)
            .await
            .map(|_| ());
    }
    // Native and verified-owner sessions can send the shared, already encoded event.
    tokio::select! {
        biased;
        _ = revoked.cancelled() => Err(()),
        _ = peer.stop.cancelled() => Err(()),
        result = tokio::time::timeout(Duration::from_secs(10), sink.send(Message::Text(event.into()))) => {
            result.map_err(|_| ())?.map_err(|_| ())
        }
    }
}

pub(super) async fn publish_socket_frame<S>(
    shared: &Shared,
    sink: &mut S,
    peer: &Peer,
    frame: OutgoingFrame,
    revoked: &CancellationToken,
) -> Result<bool, ()>
where
    S: Sink<Message> + Unpin,
{
    let publish = async {
        futures_util::future::poll_fn(|cx| std::pin::Pin::new(&mut *sink).poll_ready(cx))
            .await
            .map_err(|_| ())?;
        let send = |sink: &mut S, value: &Value| {
            std::pin::Pin::new(sink)
                .start_send(Message::Text(value.to_string().into()))
                .map_err(|_| ())
        };
        let delivered = if let Some(actor) = peer.member {
            let scope = match frame.value["params"]["session_id"].as_str() {
                Some(id) => {
                    let Ok(summary) = shared.library.session(id) else {
                        return Ok(false);
                    };
                    let Ok(scope) = shared.member_session_scope(actor.profile(), &summary) else {
                        return Ok(false);
                    };
                    Some(scope)
                }
                None => None,
            };
            shared.publish_member_frame(&actor, scope, frame, |value| send(sink, value))?
        } else {
            #[cfg(feature = "reliquary")]
            let delivered = if frame.revision.is_some() {
                let actor = peer
                    .verified_identity
                    .as_ref()
                    .and_then(|login| shared.protected_reply_actor(login))
                    .ok_or(())?;
                shared.publish_member_frame(&actor, None, frame, |value| send(sink, value))?
            } else {
                send(sink, &frame.value)?;
                true
            };
            #[cfg(not(feature = "reliquary"))]
            let delivered = {
                send(sink, &frame.value)?;
                true
            };
            delivered
        };
        sink.flush().await.map_err(|_| ())?;
        Ok(delivered)
    };
    tokio::select! {
        biased;
        _ = revoked.cancelled() => Err(()),
        _ = peer.stop.cancelled() => Err(()),
        result = tokio::time::timeout(Duration::from_secs(10), publish) => result.unwrap_or(Err(())),
    }
}

pub(super) async fn socket_reply(
    shared: &Arc<Shared>,
    peer: &Peer,
    parsed: serde_json::Result<Value>,
) -> Option<SocketReply> {
    let mut revision = None;
    let (id, result, resume) = match parsed {
        Err(_) => (
            Value::Null,
            Err(RpcError::new(-32700, "parse_error", "Invalid JSON")),
            None,
        ),
        Ok(frame) => {
            let id = frame.get("id").cloned().unwrap_or(Value::Null);
            if peer.events.consume_client_reply(&frame) {
                return None;
            }
            if frame["jsonrpc"] != "2.0"
                || !frame["method"].is_string()
                || !(id.is_null() || id.is_string() || id.is_number())
            {
                (
                    id,
                    Err(RpcError::new(
                        -32600,
                        "invalid_request",
                        "Expected a JSON-RPC 2.0 method request",
                    )),
                    None,
                )
            } else {
                let method = frame["method"].as_str().unwrap_or("");
                if frame.get("id").is_none()
                    && matches!(
                        method,
                        "session.resume" | "session.activate" | "session.events.since"
                    )
                {
                    return None;
                }
                let params = frame.get("params").cloned().unwrap_or_else(|| json!({}));
                let protected_read = governed_memory::METHODS.contains(&method)
                    || (method == "plugins.memory.archive_search"
                        && shared.requires_governed_memory().unwrap_or(true));
                let before = peer
                    .member
                    .and_then(|actor| shared.auth.teams.current(&actor).ok());
                #[cfg(feature = "reliquary")]
                let before = if protected_read && peer.member.is_none() {
                    peer.verified_identity
                        .as_ref()
                        .and_then(|login| shared.protected_reply_actor(login))
                        .and_then(|actor| shared.auth.teams.current(&actor).ok())
                } else {
                    before
                };
                let result = if (peer.member.is_some() || protected_read) && before.is_none() {
                    Err(teams::denied())
                } else {
                    shared
                        .dispatch(method, &params, peer)
                        .await
                        .map_err(|error| {
                            if peer.member.is_some() && error.code == -32603 {
                                RpcError::internal("The gateway could not complete this operation")
                            } else {
                                error
                            }
                        })
                };
                if result.is_ok() {
                    revision = if method == "teams.apply" {
                        peer.member.and_then(|_| {
                            serde_json::from_value(result.as_ref().ok()?["revision"].clone()).ok()
                        })
                    } else {
                        before
                    };
                }
                let resume =
                    if result.is_ok() && matches!(method, "session.resume" | "session.activate") {
                        params["session_id"].as_str().and_then(|sid| {
                            peer.events
                                .paused_generation(sid)
                                .map(|generation| (sid.to_owned(), generation))
                        })
                    } else {
                        None
                    };
                frame.get("id")?;
                (id, result, resume)
            }
        }
    };
    let value = match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(error) => json!({"jsonrpc":"2.0","id":id,"error":error.value()}),
    };
    Some(SocketReply {
        frame: OutgoingFrame { value, revision },
        resume,
    })
}
