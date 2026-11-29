//! Non-streaming `/chat/completions`.

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Capabilities, ChatRequest, ChatResponse, LlmBackend, LlmError, Message, ModelConfig, Usage,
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
            stream: false,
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
        let response = self.http.post(url).json(&self.body(&req)).send().await?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(LlmError::Status {
                status: status.as_u16(),
                body: body.chars().take(500).collect(),
            });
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
        })
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }
}

#[cfg(test)]
mod tests {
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
    fn thinking_off_sends_reasoning_effort_none() {
        assert_eq!(body(BASE)["reasoning_effort"], "none");
        assert_eq!(
            body(&format!("{BASE}thinking=true")).get("reasoning_effort"),
            None
        );
    }
}
