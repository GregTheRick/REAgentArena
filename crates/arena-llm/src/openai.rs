//! `/chat/completions`, streaming or not. Either way the caller gets one complete reply.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Capabilities, ChatRequest, ChatResponse, LlmBackend, LlmError, Message, ModelConfig, Timing,
    Usage, stream::Assembler,
};

pub struct OpenAiCompatible {
    http: reqwest::Client,
    config: ModelConfig,
    capabilities: Capabilities,
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    messages: &'a [Message],
    stream: bool,
    /// Without this a stream reports no token counts, and budgets would have nothing to count.
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<Value>,
    temperature: f32,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    /// Ollama turns thinking off with `"none"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<Value>,
}

#[derive(Deserialize)]
struct Reply {
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Usage,
}

#[derive(Deserialize)]
struct Choice {
    message: ReplyMessage,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ReplyMessage {
    #[serde(default)]
    content: Option<String>,
}

impl OpenAiCompatible {
    pub fn new(config: ModelConfig) -> Result<Self, LlmError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(config.timeout_secs))
            // Prompts must not follow a redirect to some other host.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let capabilities = Capabilities {
            json_schema: config.json_schema,
            tool_calls: config.tool_calls,
            max_context: config.max_context,
        };
        Ok(Self {
            http,
            config,
            capabilities,
        })
    }

    async fn read_stream(
        &self,
        mut response: reqwest::Response,
        sent: Instant,
    ) -> Result<ChatResponse, LlmError> {
        let idle = Duration::from_secs(self.config.idle_timeout_secs);
        let mut assembler = Assembler::default();
        let mut first_token = None;
        while !assembler.done {
            // Before the first token the model may still be loading, so only the overall
            // timeout applies; after it, silence means the backend is stuck.
            let chunk = match first_token {
                None => response.chunk().await?,
                Some(_) => tokio::time::timeout(idle, response.chunk())
                    .await
                    .map_err(|_| LlmError::Stalled(idle.as_secs()))??,
            };
            let Some(chunk) = chunk else { break };
            assembler.push(&chunk)?;
            if assembler.started {
                first_token.get_or_insert_with(|| sent.elapsed());
            }
        }
        let timing = first_token.map(|first_token| Timing {
            first_token,
            generation: sent.elapsed().saturating_sub(first_token),
        });
        let reply = assembler.finish()?;
        Ok(ChatResponse {
            content: reply.content,
            usage: reply.usage,
            truncated: reply.truncated,
            timing,
        })
    }

    fn body<'a>(&'a self, req: &'a ChatRequest) -> Body<'a> {
        let response_format =
            req.schema
                .as_ref()
                .filter(|_| self.config.json_schema)
                .map(|(name, schema)| {
                    json!({
                        "type": "json_schema",
                        "json_schema": { "name": name, "strict": true, "schema": schema },
                    })
                });
        Body {
            model: &self.config.model,
            messages: &req.messages,
            stream: self.config.stream,
            stream_options: self.config.stream.then(|| json!({ "include_usage": true })),
            temperature: self.config.temperature,
            max_tokens: self.config.max_tokens,
            seed: self.config.seed,
            reasoning_effort: (!self.config.thinking).then_some("none"),
            response_format,
        }
    }
}

#[async_trait]
impl LlmBackend for OpenAiCompatible {
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, LlmError> {
        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let sent = Instant::now();
        let response = self.http.post(url).json(&self.body(&req)).send().await?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(LlmError::Status {
                status: status.as_u16(),
                body: body.chars().take(500).collect(),
            });
        }
        if self.config.stream {
            return self.read_stream(response, sent).await;
        }
        let reply: Reply = response.json().await?;
        let choice = reply
            .choices
            .into_iter()
            .next()
            .ok_or(LlmError::NoChoices)?;
        Ok(ChatResponse {
            content: choice.message.content.unwrap_or_default(),
            usage: reply.usage,
            truncated: choice.finish_reason.as_deref() == Some("length"),
            timing: None,
        })
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;
    use crate::Config;

    fn body(toml: &str) -> Value {
        let model = Config::parse(toml, None).unwrap().model("default").unwrap();
        let backend = OpenAiCompatible::new(model).unwrap();
        let req = ChatRequest {
            messages: vec![],
            schema: Some(("plan".into(), json!({"type": "object"}))),
        };
        serde_json::to_value(backend.body(&req)).unwrap()
    }

    const BASE: &str =
        "[models.default]\nbackend='openai_compatible'\nbase_url='http://x/v1'\nmodel='m'\n";

    #[test]
    fn schema_is_sent_only_to_models_that_enforce_it() {
        let with = body(&format!("{BASE}json_schema=true"));
        assert_eq!(with["response_format"]["json_schema"]["name"], "plan");
        assert_eq!(body(BASE).get("response_format"), None);
    }

    #[test]
    fn streaming_asks_for_token_counts() {
        let on = body(&format!("{BASE}stream=true"));
        assert_eq!(on["stream"], true);
        assert_eq!(on["stream_options"]["include_usage"], true);
        assert_eq!(body(BASE).get("stream_options"), None);
    }

    /// Serves one canned SSE response, then holds the connection open without sending more.
    async fn stalling_server(events: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(events.as_bytes()).await.unwrap();
            std::future::pending::<()>().await;
        });
        url
    }

    async fn chat_against(events: &'static str) -> Result<ChatResponse, LlmError> {
        let url = stalling_server(events).await;
        let toml = format!("{BASE}stream=true\nidle_timeout_secs=1");
        let model = Config::parse(&toml, Some(url))
            .unwrap()
            .model("default")
            .unwrap();
        let backend = OpenAiCompatible::new(model).unwrap();
        backend.chat(ChatRequest::default()).await
    }

    #[tokio::test]
    async fn a_silent_stream_is_cut_off() {
        let result =
            chat_against("data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n").await;
        assert!(matches!(result, Err(LlmError::Stalled(1))), "{result:?}");
    }

    #[tokio::test]
    async fn done_ends_the_call_and_records_timing() {
        let reply = chat_against(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"a\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ))
        .await
        .unwrap();
        assert_eq!(reply.content, "a");
        assert!(reply.timing.is_some());
    }

    #[test]
    fn thinking_off_sends_reasoning_effort_none() {
        assert_eq!(body(BASE)["reasoning_effort"], "none");
        assert_eq!(
            body(&format!("{BASE}thinking=true")).get("reasoning_effort"),
            None
        );
    }
}
