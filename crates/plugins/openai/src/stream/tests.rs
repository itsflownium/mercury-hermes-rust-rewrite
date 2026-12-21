use super::*;

const BOTH: [Protocol; 2] = [Protocol::Chat, Protocol::Responses];

async fn frames(protocol: Protocol, states: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut stream = Observer::new(protocol, "run_test".into());
    for state in states {
        assert!(!stream.done);
        let receipt = json!({"run_id":"run_test","pending":state["pending"]});
        stream.update(receipt, state);
    }
    assert!(stream.done);
    let events = futures_util::stream::iter(stream.queue.into_iter().map(Ok::<_, Infallible>));
    let body = Sse::new(events).into_response().into_body();
    let bytes = axum::body::to_bytes(body, 64 * 1024).await.unwrap();
    std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|s| s.strip_prefix("data: "))
        .map(|s| {
            if s == "[DONE]" {
                json!(s)
            } else {
                serde_json::from_str(s).unwrap()
            }
        })
        .collect()
}

fn chunks(frames: &[Value]) -> Vec<&str> {
    frames
        .iter()
        .filter_map(|frame| {
            frame["choices"][0]["delta"]["content"]
                .as_str()
                .or_else(|| frame["delta"].as_str())
        })
        .filter(|s| !s.is_empty())
        .collect()
}

fn completed(frames: &[Value]) -> bool {
    frames
        .iter()
        .any(|v| v == "[DONE]" || v["type"] == "response.completed")
}

#[tokio::test]
async fn fresh_replays_equal_text_and_utf8_suffixes_are_emitted_once() {
    for protocol in BOTH {
        let final_state = json!({"status":"completed","text":"🌍世界"});
        let replay = frames(protocol, [final_state.clone()]).await;
        assert_eq!(chunks(&replay), ["🌍世界"]);
        assert!(completed(&replay));
        for (prefix, want) in [("🌍世界", vec!["🌍世界"]), ("🌍", vec!["🌍", "世界"])]
        {
            let output = frames(protocol, [json!({"delta":prefix}), final_state.clone()]).await;
            assert_eq!(chunks(&output), want);
            assert!(completed(&output));
        }
    }
}

#[tokio::test]
async fn rewrites_and_truncations_end_with_an_explicit_error_without_appending_text() {
    for protocol in BOTH {
        for final_text in ["A revised reply", "A ", "A\nreply", ""] {
            let output = frames(
                protocol,
                [
                    json!({"delta":"A reply"}),
                    json!({"status":"completed","text":final_text}),
                ],
            )
            .await;
            assert_eq!(chunks(&output), ["A reply"]);
            assert!(!completed(&output));
            let last = output.last().unwrap();
            assert!(last["type"] == "error" || last["error"]["type"] == "server_error");
        }
    }
}

#[tokio::test]
async fn replay_gaps_ignore_partial_events_until_the_committed_suffix() {
    for protocol in BOTH {
        let output = frames(
            protocol,
            [
                json!({"delta":"first"}),
                json!({"gap":true,"delta":"incomplete"}),
                json!({"delta":"unsafe","reply_start":0}),
                json!({"status":"completed","text":"first second"}),
            ],
        )
        .await;
        assert_eq!(chunks(&output), ["first", " second"]);
        assert!(completed(&output));
    }
}

#[tokio::test]
async fn tool_narration_is_separate_from_the_final_assistant_segment() {
    for protocol in BOTH {
        let output = frames(
            protocol,
            [
                json!({"delta":"One "}),
                json!({"delta":"🔎Answer","reply_start":"🔎".len()}),
                json!({"status":"completed","text":"Answer."}),
            ],
        )
        .await;
        assert_eq!(chunks(&output), ["One ", "🔎Answer", "."]);
        assert!(completed(&output));
        let settled = frames(
            protocol,
            [
                json!({"delta":"checking..."}),
                json!({"status":"completed","reply_start":0,"text":"ready"}),
            ],
        )
        .await;
        assert_eq!(chunks(&settled), ["checking...", "ready"]);
        assert!(completed(&settled));
    }
}

#[tokio::test]
async fn an_approval_is_reported_once_even_across_idle_heartbeats() {
    for protocol in BOTH {
        let pending = json!({"pending":{"request_id":"approval"}});
        let output = frames(
            protocol,
            [
                json!({"status":"running"}),
                pending.clone(),
                pending.clone(),
                pending,
                json!({"status":"running","pending":null}),
                json!({"status":"completed","text":"ok"}),
            ],
        )
        .await;
        let notices = output
            .iter()
            .filter(|v| {
                v["mercury"]["pending"]["request_id"] == "approval"
                    || v["response"]["mercury"]["pending"]["request_id"] == "approval"
            })
            .count();
        assert_eq!(notices, 1);
        assert!(completed(&output));
    }
}
