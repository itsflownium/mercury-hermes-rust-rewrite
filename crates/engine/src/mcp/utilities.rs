//! Tools Mercury adds for a server's resources and prompts, only when the server's `initialize`
//! answer advertises them, so a tools-only server never offers calls that cannot work. A tool the
//! server itself lists under the same name wins.
use serde_json::{Value, json};

/// Field of a stored definition naming the MCP method a generated tool calls. Never sent to the
/// model: the model sees only a tool's name, description and input schema.
pub(super) const METHOD: &str = "x-mercury-method";

const CURSOR: (&str, &str) = (
    "cursor",
    "The nextCursor from an earlier page, to list the next one",
);

/// Name, capability, MCP method, description, required argument and its description.
const UTILITIES: [(&str, &str, &str, &str, Option<(&str, &str)>); 4] = [
    (
        "list_resources",
        "resources",
        "resources/list",
        "List the resources this MCP server offers",
        None,
    ),
    (
        "read_resource",
        "resources",
        "resources/read",
        "Read a resource from this MCP server by URI",
        Some(("uri", "URI of the resource to read")),
    ),
    (
        "list_prompts",
        "prompts",
        "prompts/list",
        "List the prompts this MCP server offers",
        None,
    ),
    (
        "get_prompt",
        "prompts",
        "prompts/get",
        "Get a prompt from this MCP server by name",
        Some(("name", "Name of the prompt to get")),
    ),
];

/// Definitions for the generated tools `capabilities` allows, in the shape of a listed tool.
pub(super) fn definitions(capabilities: &Value) -> Vec<Value> {
    UTILITIES
        .iter()
        .filter(|(_, capability, ..)| capabilities.get(*capability).is_some_and(Value::is_object))
        .map(|(name, _, method, description, required)| {
            let schema = match required {
                Some((argument, about)) => {
                    let mut properties = json!({ *argument: {"type":"string","description":about} });
                    if *name == "get_prompt" {
                        properties["arguments"] = json!({"type":"object","description":"Arguments for the prompt","additionalProperties":{"type":"string"}});
                    }
                    json!({"type":"object","properties":properties,"required":[argument]})
                }
                None => json!({"type":"object","properties":{CURSOR.0:{"type":"string","description":CURSOR.1}}}),
            };
            json!({"name":name,"description":description,"inputSchema":schema,METHOD:method})
        })
        .collect()
}

/// The MCP method and parameters that call `tool` with the model's `args`.
pub(super) fn request(tool: &Value, args: &Value) -> (String, Value) {
    match tool[METHOD].as_str() {
        Some(method) => (method.to_owned(), args.clone()),
        None => (
            "tools/call".to_owned(),
            json!({"name":tool["name"],"arguments":args}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::super::Mcp;
    use axum::{Json, Router, extract::Path, response::IntoResponse, routing::post};
    use serde_json::{Value, json};

    /// `/full` advertises resources and prompts and lists its own `get_prompt` tool; `/tools`
    /// advertises tools only.
    async fn server() -> String {
        let route = post(
            |Path(kind): Path<String>, Json(msg): Json<Value>| async move {
                let reply = |result: Value| {
                    Json(json!({"jsonrpc":"2.0","id":msg["id"],"result":result})).into_response()
                };
                let params = &msg["params"];
                match msg["method"].as_str().unwrap_or_default() {
                    "initialize" => {
                        let capabilities = if kind == "full" {
                            json!({"tools":{},"resources":{},"prompts":{}})
                        } else {
                            json!({"tools":{}})
                        };
                        reply(json!({"protocolVersion":"2025-06-18","capabilities":capabilities}))
                    }
                    "tools/list" => reply(
                        json!({"tools":[{"name":"get_prompt","description":"The server's own","inputSchema":{"type":"object"}}]}),
                    ),
                    "tools/call" => reply(
                        json!({"content":[{"type":"text","text":format!("tool {}", params["name"])}]}),
                    ),
                    "resources/list" => reply(
                        json!({"resources":[{"uri":"file:///notes.md","name":"notes"}],"seen":params}),
                    ),
                    "resources/read" => {
                        reply(json!({"contents":[{"uri":params["uri"],"text":"# Notes"}]}))
                    }
                    "prompts/list" => reply(json!({"prompts":[{"name":"review"}]})),
                    _ => axum::http::StatusCode::ACCEPTED.into_response(),
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/{kind}", route))
                .await
                .unwrap()
        });
        url
    }

    #[tokio::test]
    async fn advertised_resources_and_prompts_become_tools_and_the_servers_own_tool_wins() {
        let url = server().await;
        let mut full = Mcp::connect_http(&format!("{url}/full"), None, vec![], "mcp")
            .await
            .unwrap();
        let mut names: Vec<String> = full
            .specs()
            .iter()
            .map(|spec| spec["function"]["name"].as_str().unwrap().to_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "mcp__get_prompt",
                "mcp__list_prompts",
                "mcp__list_resources",
                "mcp__read_resource"
            ]
        );
        assert!(
            full.specs()
                .iter()
                .all(|spec| !spec.to_string().contains(super::METHOD))
        );

        let read = full
            .call("mcp__read_resource", &json!({"uri":"file:///notes.md"}))
            .await
            .unwrap();
        assert_eq!(
            read["contents"][0],
            json!({"uri":"file:///notes.md","text":"# Notes"})
        );
        let listed = full
            .call("mcp__list_resources", &json!({"cursor":"page-2"}))
            .await
            .unwrap();
        assert_eq!(listed["resources"][0]["name"], "notes");
        assert_eq!(listed["seen"], json!({"cursor":"page-2"}));
        assert_eq!(
            full.call("mcp__list_prompts", &json!({})).await.unwrap()["prompts"][0]["name"],
            "review"
        );
        assert_eq!(
            full.call("mcp__get_prompt", &json!({"name":"review"}))
                .await
                .unwrap()["content"][0]["text"],
            "tool \"get_prompt\""
        );

        // Still there after the list is refreshed, and a filter can drop them like any tool.
        full.refresh_tools().await.unwrap();
        assert!(full.contains("mcp__read_resource"));
        full.filter_tools(crate::settings::McpToolFilter {
            include: None,
            exclude: vec!["list_*".into()],
        });
        full.refresh_tools().await.unwrap();
        assert!(!full.contains("mcp__list_resources") && full.contains("mcp__read_resource"));

        let tools_only = Mcp::connect_http(&format!("{url}/tools"), None, vec![], "mcp")
            .await
            .unwrap();
        assert_eq!(tools_only.specs().len(), 1);
        assert!(!tools_only.contains("mcp__read_resource"));
    }
}
