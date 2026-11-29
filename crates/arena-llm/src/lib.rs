//! Our own small client for OpenAI-compatible chat endpoints.

mod backend;
mod config;
mod openai;
mod structured;

pub use backend::{
    Capabilities, ChatRequest, ChatResponse, LlmBackend, LlmError, Message, MockBackend, Speaker,
    Usage,
};
pub use config::{Config, ConfigError, ModelConfig, SchedulerConfig};
pub use openai::OpenAiCompatible;
pub use structured::{Attempts, MAX_RETRIES, structured};
