use std::{collections::VecDeque, sync::Mutex, time::Duration};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Speaker {
    System,
    User,
    Assistant,
}

#[derive(Clone, Debug, Serialize)]
pub struct Message {
    pub role: Speaker,
    pub content: String,
}

impl Message {
    pub fn new(role: Speaker, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
        }
    }
}

/// What a caller wants said. Model, temperature and the like belong to the backend's config.
#[derive(Clone, Debug, Default)]
pub struct ChatRequest {
    pub messages: Vec<Message>,
    /// `(name, JSON Schema)` the reply must follow.
    pub schema: Option<(String, serde_json::Value)>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u64,
    /// Includes thinking tokens.
    pub completion_tokens: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ChatResponse {
    pub content: String,
    pub usage: Usage,
    /// The reply was cut off at the token limit.
    pub truncated: bool,
    /// Only streaming backends can measure this.
    pub timing: Option<Timing>,
}

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// Request sent until the first answer or thinking text: model load plus prompt processing.
    pub first_token: Duration,
    /// First text until the end of the stream.
    pub generation: Duration,
}

#[derive(Clone, Copy, Debug)]
pub struct Capabilities {
    pub json_schema: bool,
    pub tool_calls: bool,
    pub max_context: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("backend returned {status}: {body}")]
    Status { status: u16, body: String },
    #[error("stream failed: {0}")]
    Stream(String),
    #[error("stream sent nothing for {0} seconds")]
    Stalled(u64),
    #[error("backend reply had no choices")]
    NoChoices,
    #[error("budget exhausted: {0}")]
    BudgetExhausted(String),
    #[error("could not record the call: {0}")]
    Recording(String),
    #[error("mock backend has no scripted reply left")]
    ScriptExhausted,
    #[error("no valid reply after {attempts} attempts; last error: {last_error}")]
    Unparseable { attempts: u32, last_error: String },
}

#[async_trait]
pub trait LlmBackend: Send + Sync {
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, LlmError>;
    fn capabilities(&self) -> &Capabilities;
}

/// Replies from a script and remembers what it was asked, so tests need no model.
pub struct MockBackend {
    replies: Mutex<VecDeque<ChatResponse>>,
    requests: Mutex<Vec<ChatRequest>>,
    capabilities: Capabilities,
}

impl MockBackend {
    pub fn new(replies: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let replies = replies.into_iter().map(|content| ChatResponse {
            content: content.into(),
            ..ChatResponse::default()
        });
        Self {
            replies: Mutex::new(replies.collect()),
            requests: Mutex::default(),
            capabilities: Capabilities {
                json_schema: true,
                tool_calls: false,
                max_context: 32_768,
            },
        }
    }

    pub fn requests(&self) -> Vec<ChatRequest> {
        self.requests.lock().expect("mock lock").clone()
    }
}

#[async_trait]
impl LlmBackend for MockBackend {
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, LlmError> {
        self.requests.lock().expect("mock lock").push(req);
        self.replies
            .lock()
            .expect("mock lock")
            .pop_front()
            .ok_or(LlmError::ScriptExhausted)
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }
}
