use super::public::{get, post, send, wait};
use super::*;
use reqwest::StatusCode;

fn profile() -> TempDir {
    let home = TempDir::new().unwrap();
    manual_approvals(home.path());
    std::fs::write(home.path().join("openai-api.json"), r#"{"enabled":true}"#).unwrap();
    home
}

#[tokio::test]
async fn opt_in_and_authentication_precede_any_provider_work() {
    let provider = Provider::start().await;
    let client = http();
    let disabled = TempDir::new().unwrap();
    let g = launch(disabled.path(), &provider).await;
    assert_eq!(
        get(&client, &g, "/v1/models")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let caps = send(get(&client, &g, "/v1/capabilities"), StatusCode::OK).await;
    assert!(caps.get("run_adapter").is_none());
    let native = send(
        post(&client, &g, "/v1/runs").json(&json!({"input":"sdk text"})),
        StatusCode::ACCEPTED,
    )
    .await;
    let run = format!("/v1/runs/{}", native["run_id"].as_str().unwrap());
    let done = wait(&client, &g, &run, "completed").await;
    assert_eq!(done["output"], "Hello from Mercury.");
    g.shutdown().await.unwrap();

    let home = profile();
    let g = launch(home.path(), &provider).await;
    let no_token = client
        .get(format!("{}/v1/models", g.http_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(no_token.status(), StatusCode::UNAUTHORIZED);
    let caps = send(get(&client, &g, "/v1/capabilities"), StatusCode::OK).await;
    assert_eq!(caps["run_adapter"]["client_tools"], false);
    let models = send(get(&client, &g, "/v1/models"), StatusCode::OK).await;
    assert_eq!(models["data"][1]["id"], "http-runs-fixture");
    send(
        get(&client, &g, "/v1/models?profile=another"),
        StatusCode::FORBIDDEN,
    )
    .await;
    for body in [
        json!({"input":"sdk text","tools":[{"type":"function"}]}),
        json!({"input":"sdk text","temperature":0.5}),
        json!({"input":"sdk text","store":false}),
        json!({"input":"sdk text","provider":"foreign"}),
    ] {
        send(
            post(&client, &g, "/v1/responses").json(&body),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    send(
        post(&client, &g, "/v1/responses").json(&json!({"model":"unknown","input":"sdk text"})),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(provider.requests.load(Ordering::Relaxed), 1);
    g.shutdown().await.unwrap();
}

#[tokio::test]
async fn sdk_errors_name_the_option_without_echoing_its_value() {
    let home = profile();
    let provider = Provider::start().await;
    let g = launch(home.path(), &provider).await;
    let client = http();
    for (path, body, param) in [
        (
            "responses",
            json!({"input":"sdk text","tools":[{"type":"function"}]}),
            "tools",
        ),
        (
            "responses",
            json!({"input":"sdk text","tool_choice":"none"}),
            "tool_choice",
        ),
        (
            "responses",
            json!({"input":"sdk text","store":false}),
            "store",
        ),
        (
            "responses",
            json!({"input":"sdk text","temperature":0.5}),
            "temperature",
        ),
        (
            "responses",
            json!({"input":"sdk text","metadata":{"secret":"private-value"}}),
            "metadata",
        ),
        (
            "responses",
            json!({"input":[{"role":"user","content":[{"type":"input_text","text":"sdk text","detail":"private-value"}]}]}),
            "input[0].content[0].detail",
        ),
        (
            "chat/completions",
            json!({"model":"mercury","messages":[{"role":"system","name":"private-value","content":"hello"},{"role":"user","content":"sdk text"}]}),
            "messages[0].name",
        ),
        (
            "chat/completions",
            json!({"model":"mercury","messages":[{"role":"user","content":"sdk text"}],"stream_options":{"include_usage":true}}),
            "stream_options",
        ),
    ] {
        let response = send(
            post(&client, &g, &format!("/v1/{path}")).json(&body),
            StatusCode::BAD_REQUEST,
        )
        .await;
        let error = &response["error"];
        assert_eq!(error["param"], param);
        assert_eq!(error["type"], "invalid_request_error");
        assert!(error["message"].as_str().unwrap().contains(param));
        assert!(!response.to_string().contains("private-value"));
    }
    assert_eq!(provider.requests.load(Ordering::Relaxed), 0);
    let body = json!({"model":"mercury","messages":[{"role":"user","name":null,"content":"sdk text"}],"temperature":null,"max_tokens":null});
    let chat = send(
        post(&client, &g, "/v1/chat/completions").json(&body),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        chat["choices"][0]["message"]["content"],
        "Hello from Mercury."
    );
    assert_eq!(provider.requests.load(Ordering::Relaxed), 1);
    g.shutdown().await.unwrap();
}

#[tokio::test]
async fn duplicate_session_headers_return_a_structured_error_before_admission() {
    let home = profile();
    let provider = Provider::start().await;
    let g = launch(home.path(), &provider).await;
    let response = post(&http(), &g, "/v1/responses")
        .header("x-mercury-session-id", "one")
        .header("x-mercury-session-id", "two")
        .json(&json!({"input":"sdk text"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response.headers()["cache-control"],
        "no-store, no-transform"
    );
    let error = response.json::<Value>().await.unwrap();
    assert_eq!(error["error"]["type"], "invalid_request_error");
    assert_eq!(error["error"]["code"], "unsupported_request");
    assert_eq!(
        error["error"]["message"],
        "Supply a single session identifier"
    );
    assert_eq!(provider.requests.load(Ordering::Relaxed), 0);
    g.shutdown().await.unwrap();
}

#[tokio::test]
async fn continuation_checks_model_latest_receipt_and_session_scope() {
    let home = profile();
    let provider = Provider::start().await;
    let g = launch(home.path(), &provider).await;
    let client = http();
    let start = |body| post(&client, &g, "/v1/responses").json(&body);
    let one = send(
        start(json!({"model":"http-runs-fixture","input":"sdk text first"})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(one["status"], "completed");
    assert_eq!(
        one["output"][0]["content"][0]["text"],
        "Hello from Mercury."
    );
    let path = format!("/v1/responses/{}", one["id"].as_str().unwrap());
    let other = profile();
    let second_owner = launch(other.path(), &provider).await;
    assert!(
        get(&client, &second_owner, &path)
            .send()
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
    second_owner.shutdown().await.unwrap();
    let follow = json!({"input":"sdk text next","previous_response_id":one["id"]});
    let two = send(
        start(follow.clone()).header("Idempotency-Key", "second"),
        StatusCode::OK,
    )
    .await;
    assert_ne!(one["id"], two["id"]);
    assert_eq!(one["mercury"]["session_id"], two["mercury"]["session_id"]);
    assert_eq!(
        send(
            start(follow.clone()).header("Idempotency-Key", "second"),
            StatusCode::OK
        )
        .await,
        two
    );
    send(start(follow), StatusCode::CONFLICT).await;
    let session = one["mercury"]["session_id"].as_str().unwrap();
    let chat = json!({"model":"mercury","messages":[{"role":"user","content":"sdk text again"}]});
    let next = send(
        post(&client, &g, "/v1/chat/completions")
            .header("x-mercury-session-id", session)
            .json(&chat),
        StatusCode::OK,
    )
    .await;
    assert_eq!(next["mercury"]["session_id"], session);
    assert_eq!(next["choices"][0]["finish_reason"], "stop");
    assert_eq!(send(get(&client, &g, &path), StatusCode::OK).await, one);
    assert_eq!(provider.requests.load(Ordering::Relaxed), 3);
    g.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_approval_remains_required_and_cancel_is_scoped() {
    let home = profile();
    let provider = Provider::start().await;
    let g = launch(home.path(), &provider).await;
    let client = http();
    let input = json!({"input":"wait for approval"});
    let pending = send(
        post(&client, &g, "/v1/responses").json(&input),
        StatusCode::OK,
    )
    .await;
    assert_eq!(pending["status"], "in_progress");
    assert_eq!(pending["mercury"]["pending"]["kind"], "approval");
    assert!(!pending.to_string().contains("http-run-fixture"));
    let path = format!("/v1/responses/{}", pending["id"].as_str().unwrap());
    let stopped = send(post(&client, &g, &format!("{path}/cancel")), StatusCode::OK).await;
    assert_eq!(stopped["status"], "cancelled", "{stopped}");
    let after = send(get(&client, &g, &path), StatusCode::OK).await;
    assert_eq!(after["status"], "cancelled");
    assert_eq!(provider.requests.load(Ordering::Relaxed), 1);
    g.shutdown().await.unwrap();
}

#[tokio::test]
async fn disconnect_during_tool_and_retry_after_restart_make_one_workspace_write() {
    let home = profile();
    let provider = Provider::start().await;
    let g = launch(home.path(), &provider).await;
    let client = http();
    let body = json!({"input":"tool write marker"});
    let stream = post(&client, &g, "/v1/responses")
        .header("Idempotency-Key", "tool-reconnect")
        .json(&json!({"input":"tool write marker","stream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    let run = stream.headers()["x-mercury-run-id"].to_str().unwrap();
    let session = stream.headers()["x-mercury-session-id"].to_str().unwrap();
    let workspace = Library::open(home.path())
        .unwrap()
        .session_dir(session)
        .unwrap()
        .join("workspace");
    let marker = workspace.join("sdk-executions.txt");
    let run = format!("/v1/runs/{run}");
    let pending = wait(&client, &g, &run, "waiting_for_approval").await;
    let control = &pending["pending_controls"][0];
    assert!(!marker.exists());
    let approval = json!({"request_id":control["prompt_id"],"execution_generation":control["execution_generation"],"choice":"once"});
    send(
        post(&client, &g, &format!("{run}/approval")).json(&approval),
        StatusCode::OK,
    )
    .await;
    timeout(Duration::from_secs(10), async {
        while !marker.exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    drop(stream);
    let response = send(
        post(&client, &g, "/v1/responses")
            .header("Idempotency-Key", "tool-reconnect")
            .json(&body),
        StatusCode::OK,
    )
    .await;
    assert_eq!(response["status"], "completed", "{response}");
    assert_eq!(response["output"][1]["type"], "function_call");
    assert_eq!(response["output"][2]["type"], "function_call_output");
    assert!(!response.to_string().contains("sdk-executions"));
    assert!(!response.to_string().contains("http-run-fixture"));
    let path = format!("/v1/responses/{}", response["id"].as_str().unwrap());
    g.shutdown().await.unwrap();

    let g = launch(home.path(), &provider).await;
    assert_eq!(
        send(get(&client, &g, &path), StatusCode::OK).await,
        response
    );
    let retry = post(&client, &g, "/v1/responses")
        .header("Idempotency-Key", "tool-reconnect")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(retry.headers()["idempotency-replayed"], "true");
    assert_eq!(retry.json::<Value>().await.unwrap(), response);
    send(
        post(&client, &g, "/v1/responses")
            .header("Idempotency-Key", "tool-reconnect")
            .json(&json!({"input":"different"})),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(provider.requests.load(Ordering::Relaxed), 2);
    assert_eq!(std::fs::read_to_string(marker).unwrap().lines().count(), 1);
    g.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "set MERCURY_OPENAI_PYTHON to a Python with the official openai package installed"]
async fn official_sdk_against_the_local_owner() {
    let home = profile();
    let provider = Provider::start().await;
    let g = launch(home.path(), &provider).await;
    // All requests target the in-process loopback fixture. A real SDK consumes
    // the wire data, including the high-level streaming event accumulator.
    let output = tokio::process::Command::new(std::env::var_os("MERCURY_OPENAI_PYTHON").unwrap())
        .env("FIXTURE_BASE", format!("{}/v1", g.http_url()))
        .env("FIXTURE_TOKEN", g.token())
        .env("NO_PROXY", "*")
        .args(["-I","-c",r#"
import os, openai, json, urllib.request
base, token = os.environ["FIXTURE_BASE"], os.environ["FIXTURE_TOKEN"]
client = openai.OpenAI(base_url=base, api_key=token, max_retries=0, timeout=15)
model = "http-runs-fixture"
assert {m.id for m in client.models.list()} == {"mercury", model}
messages = [{"role":"user", "content":"sdk text slowly"}]
chat = client.chat.completions.create(model=model, messages=messages)
assert chat.choices[0].message.content == "Hello from Mercury."
assert chat.choices[0].finish_reason == "stop"
chunks = list(client.chat.completions.create(model="mercury", messages=messages, stream=True))
parts = [chunk.choices[0].delta.content for chunk in chunks if chunk.choices[0].delta.content]
assert "".join(parts) == chat.choices[0].message.content and len(parts) > 1, parts
assert chunks[-1].choices[0].finish_reason == "stop"
headers = {"Idempotency-Key":"sdk-retry"}
first = client.responses.create(model=model, input="sdk text first", extra_headers=headers)
assert first.output_text == "Hello from Mercury."
assert client.responses.retrieve(first.id).output_text == first.output_text
assert client.responses.create(model=model, input="sdk text first", extra_headers=headers).id == first.id
try:
    client.responses.create(model=model, input="different", extra_headers=headers)
    raise AssertionError("A changed retry was accepted")
except openai.ConflictError:
    pass
with client.responses.stream(model=model, input="sdk text slowly", previous_response_id=first.id) as stream:
    parts = [event.delta for event in stream if event.type == "response.output_text.delta"]
    final = stream.get_final_response()
    assert len(parts) > 1 and "".join(parts) == final.output_text == first.output_text, parts
    assert final.status == "completed"
pending = client.responses.create(model=model, input="tool approval", extra_headers={"Idempotency-Key":"sdk-tool"})
assert pending.status == "in_progress"
def approve_fixture(receipt):
    control = receipt["pending"]
    answer = {"choice":"once", "request_id":control["request_id"], "execution_generation":control["execution_generation"]}
    request = urllib.request.Request(base+"/runs/"+receipt["run_id"]+"/approval", json.dumps(answer).encode(),
                headers={"Authorization":"Bearer "+token, "Content-Type":"application/json"})
    with urllib.request.urlopen(request, timeout=15) as result:
        assert result.status == 200

approve_fixture(pending.mercury)
with client.responses.stream(model=model, input="tool approval", extra_headers={"Idempotency-Key":"sdk-tool"}) as stream:
    stream.until_done()
    done = stream.get_final_response()
assert done.id == pending.id and done.output_text == "Approved command completed."
assert [item.type for item in done.output] == ["message","function_call","function_call_output"]
assert done.output[1].call_id == done.output[2].call_id
assert done.output[1].arguments == "{}" and "http-run-fixture" not in done.output[2].output
with client.responses.stream(model=model, input="narrate before approval") as stream:
    deltas, closed, approvals = {}, {}, 0
    for event in stream:
        if event.type == "response.output_text.delta":
            deltas[event.item_id] = deltas.get(event.item_id, "") + event.delta
        elif event.type == "response.output_text.done":
            assert deltas[event.item_id] == event.text
            closed[event.item_id] = event.text
        elif event.type in ("response.created", "response.in_progress") and event.response.mercury["pending"]:
            if not approvals:
                approve_fixture(event.response.mercury)
                approvals += 1
    final = stream.get_final_response()
    assert approvals == 1 and final.status == "completed"
    assert [item.type for item in final.output] == ["message","message","function_call","function_call_output"]
    assert [closed[item.id] for item in final.output[:2]] == ["Checking 🔎", "Approved command completed."]
    assert [item.content[0].text for item in final.output[:2]] == list(closed.values())
approval_messages = [{"role":"user","content":"wait for approval"}]
with client.chat.completions.create(model=model, messages=approval_messages, stream=True) as stream:
    approvals, parts = 0, []
    for chunk in stream:
        if chunk.mercury["pending"]:
            approvals += 1
            assert approvals == 1
            approve_fixture(chunk.mercury)
        if chunk.choices[0].delta.content:
            parts.append(chunk.choices[0].delta.content)
    assert approvals == 1 and "".join(parts) == "Approved command completed."
    assert chunk.choices[0].finish_reason == "stop"
try:
    client.responses.create(model=model, input="sdk text", temperature=0.5)
    raise AssertionError("A sampling override was silently accepted")
except openai.BadRequestError as error:
    assert error.param == "temperature"
cancel = client.responses.create(model=model, input="please cancel", background=True)
assert client.responses.cancel(cancel.id).status == "cancelled"
assert client.responses.retrieve(cancel.id).status == "cancelled"
try:
    client.responses.create(model=model, input="sdk text", tools=[{"type":"web_search"}])
    raise AssertionError("Unexpected client tool execution")
except openai.BadRequestError:
    pass
try:
    client.chat.completions.create(model=model,messages=[{"role":"user","content":"provider refusal fixture"}])
    raise AssertionError("Unexpected provider success")
except openai.APIStatusError as error:
    assert error.status_code == 502 and "fixture refusal" not in str(error)
client.close()
"#])
        .kill_on_drop(true).output().await.unwrap();
    g.shutdown().await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
