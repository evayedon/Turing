//! The Anthropic Messages API: request body and streamed reply for Ask and drafts.
use super::{cloud::CloudModel, read_sse, Error, Usage};
use serde_json::{json, Value};

// content and stop_reason are read by the agent loop (next task).
#[allow(dead_code)]
pub(crate) struct Turn {
    pub content: Vec<Value>,
    pub stop_reason: String,
    pub usage: Usage,
}

/// OpenAI-format messages → Anthropic body. System messages join (with "\n\n") into top-level `system`.
pub(crate) fn body(
    model: &CloudModel,
    messages: &[Value],
    tools: Option<&Value>,
    max_tokens: u32,
    agent: bool,
) -> Result<Value, Error> {
    // Tool conversion arrives with the agent loop.
    if tools.is_some() {
        return Err(Error::InferenceFailed);
    }
    let mut system = Vec::new();
    let mut turns = Vec::new();
    for message in messages {
        let content = message["content"].as_str().ok_or(Error::InferenceFailed)?;
        match message["role"].as_str() {
            Some("system") => system.push(content),
            Some(role @ ("user" | "assistant")) => {
                turns.push(json!({"role": role, "content": content}))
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
    Ok(body)
}

/// Reads an SSE response; hands each text delta to `on_text`; returns the parsed turn.
pub(crate) async fn read_stream(
    response: reqwest::Response,
    mut on_text: impl FnMut(String) -> Result<(), Error>,
) -> Result<Turn, Error> {
    let mut content: Vec<Value> = Vec::new();
    let mut stop_reason = String::new();
    let (mut prompt, mut completion) = (0, 0);
    let finished = read_sse(response, |data| {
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
            Some("content_block_start") => content.push(event["content_block"].clone()),
            Some("content_block_delta") => {
                if event["delta"]["type"] == "text_delta" {
                    let text = event["delta"]["text"].as_str().unwrap_or_default();
                    let block = event["index"]
                        .as_u64()
                        .and_then(|i| content.get_mut(i as usize))
                        .ok_or(Error::InferenceFailed)?;
                    let joined = format!("{}{text}", block["text"].as_str().unwrap_or_default());
                    block["text"] = json!(joined);
                    if !text.is_empty() {
                        on_text(text.to_string())?;
                    }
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
    Ok(Turn {
        content,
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
