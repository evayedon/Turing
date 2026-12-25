//! The Anthropic Messages API: request body and streamed reply for Ask, drafts and the Agent.
use super::{cloud::CloudModel, read_sse, Error, Usage};
use serde_json::{json, Value};

const MAX_CONTENT_BYTES: usize = 1024 * 1024;

pub(crate) struct Turn {
    pub content: Vec<Value>,
    /// Per content block: the tool_use input exactly as streamed, empty for other blocks.
    pub inputs: Vec<String>,
    pub stop_reason: String,
    pub usage: Usage,
}

fn tools(tools: &Value) -> Result<Value, Error> {
    tools
        .as_array()
        .ok_or(Error::InferenceFailed)?
        .iter()
        .map(|tool| {
            let function = &tool["function"];
            Ok(json!({
                "name": function["name"].as_str().ok_or(Error::InferenceFailed)?,
                "description": function["description"],
                "input_schema": function["parameters"],
            }))
        })
        .collect()
}

/// The `tools` JSON exactly as sent; a replayed turn's thinking is valid only under the same one.
pub(crate) fn fingerprint(openai_tools: &Value) -> Result<String, Error> {
    Ok(tools(openai_tools)?.to_string())
}

/// OpenAI-format messages → Anthropic body. System messages join (with "\n\n") into top-level `system`.
pub(crate) fn body(
    model: &CloudModel,
    messages: &[Value],
    openai_tools: Option<&Value>,
    max_tokens: u32,
    agent: bool,
) -> Result<Value, Error> {
    let fingerprint = openai_tools.map(fingerprint).transpose()?;
    let mut system = Vec::new();
    let mut turns: Vec<Value> = Vec::new();
    for message in messages {
        let role = message["role"].as_str();
        // Tool results and the user text after them share one user message.
        let open_results = turns
            .last_mut()
            .filter(|turn| turn["role"] == "user")
            .and_then(|turn| turn["content"].as_array_mut());
        match role {
            Some("system") => {
                system.push(message["content"].as_str().ok_or(Error::InferenceFailed)?)
            }
            Some("tool") => {
                let result = json!({
                    "type": "tool_result",
                    "tool_use_id": message["tool_call_id"].as_str().ok_or(Error::InferenceFailed)?,
                    "content": message["content"].as_str().ok_or(Error::InferenceFailed)?,
                });
                match open_results {
                    Some(blocks) => blocks.push(result),
                    None => turns.push(json!({"role": "user", "content": [result]})),
                }
            }
            Some("user") => {
                let text = message["content"].as_str().ok_or(Error::InferenceFailed)?;
                match open_results {
                    Some(blocks) => blocks.push(json!({"type": "text", "text": text})),
                    None => turns.push(json!({"role": "user", "content": text})),
                }
            }
            Some("assistant") => {
                let content = assistant(message, fingerprint.as_deref())?;
                // A thinking-only turn whose thinking was dropped has nothing left to send.
                if content.as_array().is_some_and(Vec::is_empty) {
                    continue;
                }
                turns.push(json!({"role": "assistant", "content": content}));
            }
            _ => return Err(Error::InferenceFailed),
        }
    }
    let mut body = json!({
        "model": model.api_model,
        "max_tokens": max_tokens,
        "stream": true,
        "messages": turns,
    });
    if !system.is_empty() {
        body["system"] = json!(system.join("\n\n"));
    }
    if let Some(effort) = model.effort(agent) {
        body["output_config"] = json!({"effort": effort});
    }
    if let Some(tools) = openai_tools {
        body["tools"] = self::tools(tools)?;
    }
    if agent {
        body["cache_control"] = json!({"type": "ephemeral"});
    }
    Ok(body)
}

fn assistant(message: &Value, fingerprint: Option<&str>) -> Result<Value, Error> {
    if let Some(Value::Array(native)) = message.get("anthropic") {
        if message["anthropicTools"].as_str() == fingerprint {
            return Ok(Value::Array(native.clone()));
        }
        // A changed tool list invalidates earlier thinking signatures; they lead the turn.
        return Ok(native
            .iter()
            .filter(|b| !matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking")))
            .cloned()
            .collect());
    }
    let text = message["content"].as_str().unwrap_or_default();
    let Some(calls) = message.get("tool_calls") else {
        return Ok(json!(text));
    };
    let mut blocks = Vec::new();
    if !text.is_empty() {
        blocks.push(json!({"type": "text", "text": text}));
    }
    for call in calls.as_array().ok_or(Error::InferenceFailed)? {
        let arguments = call["function"]["arguments"]
            .as_str()
            .ok_or(Error::InferenceFailed)?;
        let input: Value = serde_json::from_str(arguments).map_err(|_| Error::InferenceFailed)?;
        blocks.push(json!({
            "type": "tool_use",
            "id": call["id"],
            "name": call["function"]["name"],
            "input": input,
        }));
    }
    Ok(Value::Array(blocks))
}

/// Reads an SSE response; hands each text delta to `on_text`; returns the parsed turn.
pub(crate) async fn read_stream(
    response: reqwest::Response,
    mut on_text: impl FnMut(String) -> Result<(), Error>,
) -> Result<Turn, Error> {
    let mut content: Vec<Value> = Vec::new();
    let mut inputs: Vec<String> = Vec::new();
    let mut stop_reason = String::new();
    let (mut prompt, mut completion) = (0, 0);
    let mut received = 0usize;
    // SSE framing on a full agent turn can pass 1 MiB; the content itself may not.
    let finished = read_sse(response, 8 * 1024 * 1024, |data| {
        let event: Value = serde_json::from_slice(data).map_err(|_| Error::InferenceFailed)?;
        match event["type"].as_str() {
            Some("message_start") => {
                let usage = &event["message"]["usage"];
                prompt = [
                    "input_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                ]
                .iter()
                .map(|k| usage[k].as_u64().unwrap_or(0))
                .sum();
            }
            Some("content_block_start") => {
                let block = &event["content_block"];
                if !block.is_object() || event["index"].as_u64() != Some(content.len() as u64) {
                    return Err(Error::InferenceFailed);
                }
                content.push(block.clone());
                inputs.push(String::new());
            }
            Some("content_block_delta") => {
                let i = event["index"]
                    .as_u64()
                    .map(|i| i as usize)
                    .filter(|&i| i < content.len())
                    .ok_or(Error::InferenceFailed)?;
                let delta = &event["delta"];
                let (key, piece) = match delta["type"].as_str() {
                    Some("text_delta") => ("text", &delta["text"]),
                    Some("thinking_delta") => ("thinking", &delta["thinking"]),
                    Some("signature_delta") => ("signature", &delta["signature"]),
                    Some("input_json_delta") => ("input", &delta["partial_json"]),
                    _ => return Ok(false),
                };
                let piece = piece.as_str().unwrap_or_default();
                received += piece.len();
                if received > MAX_CONTENT_BYTES {
                    return Err(Error::InferenceFailed);
                }
                if key == "input" {
                    inputs[i].push_str(piece);
                    return Ok(false);
                }
                match content[i].get_mut(key) {
                    Some(Value::String(joined)) => joined.push_str(piece),
                    _ => content[i][key] = json!(piece),
                }
                if key == "text" && !piece.is_empty() {
                    on_text(piece.to_string())?;
                }
            }
            Some("message_delta") => {
                stop_reason = event["delta"]["stop_reason"]
                    .as_str()
                    .unwrap_or_default()
                    .into();
                completion = event["usage"]["output_tokens"].as_u64().unwrap_or(0);
                if stop_reason == "refusal" {
                    return Err(Error::ProviderRefused);
                }
            }
            Some("message_stop") => return Ok(true),
            Some("error") => {
                return Err(if event["error"]["type"] == "overloaded_error" {
                    Error::ProviderUnavailable
                } else {
                    Error::InferenceFailed
                })
            }
            _ => {}
        }
        Ok(false)
    })
    .await?;
    if !finished {
        return Err(Error::InferenceFailed);
    }
    // A partial (eagerly streamed) input never reaches tool execution.
    for (block, input) in content.iter_mut().zip(&mut inputs) {
        if block["type"] == "tool_use" {
            if input.is_empty() {
                *input = "{}".into();
            }
            let parsed: Value = serde_json::from_str(input).map_err(|_| Error::InferenceFailed)?;
            if !parsed.is_object() {
                return Err(Error::InferenceFailed);
            }
            block["input"] = parsed;
        }
    }
    Ok(Turn {
        content,
        inputs,
        stop_reason,
        usage: Usage {
            input_tokens: prompt,
            output_tokens: completion,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        model::{Completion, Endpoint},
        tools::planning_tools,
        AgentError,
    };
    use crate::ask::{
        cloud::model,
        fake_server::{respond, serve},
        infer_messages, Target,
    };
    use serde_json::json;

    const STREAM: &str = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":5,\"output_tokens\":1}}}\n\n",
        "event: ping\n",
        "data: {\"type\":\"ping\"}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":7}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );

    fn run(frames: &'static str) -> (Result<Option<Usage>, Error>, String, String) {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (url, server) = serve(frames);
        let mut text = String::new();
        let result = tauri::async_runtime::block_on(infer_messages(
            client.post(url),
            Target::Cloud(model("anthropic-claude-opus-5-5").unwrap()),
            vec![
                json!({"role": "system", "content": "Policy."}),
                json!({"role": "system", "content": "Memory."}),
                json!({"role": "user", "content": "Question"}),
            ],
            512,
            |t| {
                text.push_str(&t);
                Ok(())
            },
        ));
        (result, text, server.join().unwrap())
    }

    #[test]
    fn streams_text_and_usage() {
        let (result, text, _) = run(STREAM);
        assert_eq!(text, "Hello");
        assert_eq!(
            result.unwrap().unwrap(),
            Usage {
                input_tokens: 15,
                output_tokens: 7
            }
        );
    }

    #[test]
    fn request_body_and_headers() {
        let (_, _, body) = run(STREAM);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["model"], "claude-opus-5-5");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], 8192);
        assert_eq!(body["output_config"]["effort"], "medium");
        assert_eq!(body["system"], "Policy.\n\nMemory.");
        assert_eq!(
            body["messages"],
            json!([{"role": "user", "content": "Question"}])
        );
        for absent in [
            "thinking",
            "temperature",
            "top_p",
            "top_k",
            "tool_choice",
            "fallbacks",
            "cache_control",
            "tools",
            "stream_options",
            "store",
        ] {
            assert!(body.get(absent).is_none(), "{absent}");
        }
        let no_system = super::body(
            model("anthropic-claude-opus-5-5").unwrap(),
            &[json!({"role": "user", "content": "Hi"})],
            None,
            8192,
            false,
        )
        .unwrap();
        assert!(no_system.get("system").is_none());
    }

    #[test]
    fn refusal_is_provider_refused() {
        let frames = concat!(
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"},\"usage\":{\"output_tokens\":0}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        assert_eq!(run(frames).0, Err(Error::ProviderRefused));
    }

    #[test]
    fn overloaded_event_is_unavailable_and_missing_stop_fails() {
        let overloaded = "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"x\"}}\n\n";
        assert_eq!(run(overloaded).0, Err(Error::ProviderUnavailable));
        let other =
            "data: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"x\"}}\n\n";
        assert_eq!(run(other).0, Err(Error::InferenceFailed));
        let truncated =
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n";
        assert_eq!(run(truncated).0, Err(Error::InferenceFailed));
    }

    const TOOL_STREAM: &str = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100}}}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_a\",\"name\":\"read_file\",\"input\":{}}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\" \\\"a.rs\\\"}\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_b\",\"name\":\"search_text\",\"input\":{}}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"query\\\"\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\":\\\"fn\\\"}\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":40}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );

    fn agent_exchange(
        frames: &'static str,
        messages: &[Value],
    ) -> (Result<Completion, AgentError>, Value) {
        let (url, server) = serve(frames);
        let endpoint = Endpoint::test_with(&url, model("anthropic-claude-opus-5-5").unwrap());
        let result = tauri::async_runtime::block_on(crate::agent::model::complete(
            &reqwest::Client::builder().no_proxy().build().unwrap(),
            &endpoint,
            messages,
            &planning_tools(),
        ));
        (
            result,
            serde_json::from_str(&server.join().unwrap()).unwrap(),
        )
    }

    #[test]
    fn tool_turn_parses_thinking_and_two_tool_uses() {
        let (result, _) = agent_exchange(TOOL_STREAM, &[json!({"role":"user","content":"Go"})]);
        let completion = result.unwrap();
        assert_eq!(completion.content, None);
        let calls: Vec<_> = completion
            .tool_calls
            .iter()
            .map(|c| (c.id.as_str(), c.name.as_str(), c.arguments.as_str()))
            .collect();
        assert_eq!(
            calls,
            [
                ("toolu_a", "read_file", r#"{"path": "a.rs"}"#),
                ("toolu_b", "search_text", r#"{"query":"fn"}"#),
            ]
        );
        let native = completion.native.unwrap();
        assert_eq!(
            native[0],
            json!({"type":"thinking","thinking":"","signature":"sig"})
        );
        assert_eq!(native[1]["input"], json!({"path": "a.rs"}));
        let usage = completion.usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (100, 40));
    }

    #[test]
    fn unfinished_or_invalid_tool_input_never_reaches_tools() {
        let cut = concat!(
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"list_files\",\"input\":{}}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let messages = [json!({"role":"user","content":"Go"})];
        assert_eq!(
            agent_exchange(cut, &messages).0.unwrap_err(),
            AgentError::InferenceFailed
        );
        let partial = concat!(
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"list_files\",\"input\":{}}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"pa\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        assert_eq!(
            agent_exchange(partial, &messages).0.unwrap_err(),
            AgentError::InferenceFailed
        );
        let refused = "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"},\"usage\":{\"output_tokens\":0}}\n\n";
        assert_eq!(
            agent_exchange(refused, &messages).0.unwrap_err(),
            AgentError::ProviderRefused
        );
    }

    fn native() -> Value {
        json!([
            {"type":"thinking","thinking":"Plan it.","signature":"sig"},
            {"type":"tool_use","id":"toolu_a","name":"read_file","input":{"path":"a.rs"}},
            {"type":"tool_use","id":"toolu_b","name":"list_files","input":{}},
        ])
    }

    fn history(fingerprint: &str) -> Vec<Value> {
        vec![
            json!({"role":"system","content":"Policy."}),
            json!({"role":"user","content":"Fix it"}),
            json!({"role":"assistant","content":null,"tool_calls":[
                {"id":"toolu_a","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a.rs\"}"}},
                {"id":"toolu_b","type":"function","function":{"name":"list_files","arguments":"{}"}},
            ],"anthropic":native(),"anthropicTools":fingerprint}),
            json!({"role":"tool","tool_call_id":"toolu_a","content":"{\"text\":\"x\"}"}),
            json!({"role":"tool","tool_call_id":"toolu_b","content":"[]"}),
            json!({"role":"user","content":"Continue."}),
        ]
    }

    fn agent_body(messages: &[Value]) -> Value {
        let m = model("anthropic-claude-opus-5-5").unwrap();
        super::body(
            m,
            messages,
            Some(&planning_tools()),
            m.agent_output_tokens(),
            true,
        )
        .unwrap()
    }

    #[test]
    fn replays_native_content_and_groups_tool_results() {
        let tools = planning_tools();
        let body = agent_body(&history(&fingerprint(&tools).unwrap()));
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(body["system"], "Policy.");
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(
            messages[1]["content"].to_string(),
            native().to_string(),
            "replayed byte-equal"
        );
        assert_eq!(
            messages[2],
            json!({"role":"user","content":[
                {"type":"tool_result","tool_use_id":"toolu_a","content":"{\"text\":\"x\"}"},
                {"type":"tool_result","tool_use_id":"toolu_b","content":"[]"},
                {"type":"text","text":"Continue."},
            ]})
        );
        assert_eq!(
            body["tools"][0]["input_schema"],
            tools[0]["function"]["parameters"]
        );
        assert_eq!(body["tools"][0]["name"], tools[0]["function"]["name"]);
        assert_eq!(
            body["tools"].as_array().unwrap().len(),
            tools.as_array().unwrap().len()
        );
        assert!(messages[1].get("anthropicTools").is_none());
    }

    #[test]
    fn tool_change_drops_earlier_thinking_blocks() {
        let body = agent_body(&history("[\"other tools\"]"));
        let content = body["messages"][1]["content"].as_array().unwrap();
        assert!(content.iter().all(|b| b["type"] != "thinking"));
        assert_eq!(content.len(), 2);
        assert!(content.iter().all(|b| b["type"] == "tool_use"));
    }

    #[test]
    fn history_without_native_content_becomes_tool_use_blocks() {
        let mut messages = history("");
        let assistant = messages[2].as_object_mut().unwrap();
        assistant.remove("anthropic");
        assistant.remove("anthropicTools");
        assistant.insert("content".into(), json!("Reading."));
        let body = agent_body(&messages);
        assert_eq!(
            body["messages"][1]["content"],
            json!([
                {"type":"text","text":"Reading."},
                {"type":"tool_use","id":"toolu_a","name":"read_file","input":{"path":"a.rs"}},
                {"type":"tool_use","id":"toolu_b","name":"list_files","input":{}},
            ])
        );
        messages[2]["tool_calls"][0]["function"]["arguments"] = json!("{not json");
        let m = model("anthropic-claude-opus-5-5").unwrap();
        assert_eq!(
            super::body(m, &messages, Some(&planning_tools()), 1, true),
            Err(Error::InferenceFailed)
        );
    }

    #[test]
    fn agent_body_caches_and_uses_high_effort() {
        let (_, body) = agent_exchange(TOOL_STREAM, &[json!({"role":"user","content":"Go"})]);
        assert_eq!(body["cache_control"]["type"], "ephemeral");
        assert_eq!(body["max_tokens"], 32000);
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["stream"], true);
        assert!(body.get("tool_choice").is_none());
        assert!(body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "submit_plan"));
    }

    fn text_stream(deltas: usize, piece: &str) -> &'static str {
        let mut frames = String::from(
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n\
             data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        );
        for _ in 0..deltas {
            frames += &format!("data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{piece}\"}}}}\n\n");
        }
        frames += "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n\
                   data: {\"type\":\"message_stop\"}\n\n";
        Box::leak(frames.into_boxed_str())
    }

    #[test]
    fn framing_may_pass_one_mebibyte_but_content_may_not() {
        // ~1.2 MiB of framing carrying 12 KB of text.
        let framed = text_stream(12_000, "a");
        assert!(framed.len() > 1024 * 1024);
        let (result, text, _) = run(framed);
        assert!(result.is_ok());
        assert_eq!(text.len(), 12_000);
        // 1.2 MB of text in 60 KB deltas, under the 64 KiB line cap.
        let (result, _, _) = run(text_stream(20, &"b".repeat(60_000)));
        assert_eq!(result, Err(Error::InferenceFailed));
    }

    #[test]
    fn http_errors_use_the_anthropic_status_mapping() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (url, server) = respond("429 Too Many Requests", "");
        let result = tauri::async_runtime::block_on(infer_messages(
            client.post(url),
            Target::Cloud(model("anthropic-claude-fable-5-2").unwrap()),
            vec![json!({"role": "user", "content": "Q"})],
            512,
            |_| Ok(()),
        ));
        server.join().unwrap();
        assert_eq!(result, Err(Error::ProviderRateLimited));
    }
}
