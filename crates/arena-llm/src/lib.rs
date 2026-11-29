//! Our own small client for OpenAI-compatible chat endpoints.

mod backend;
mod config;
mod openai;
mod stream;
mod structured;

pub use backend::{
    Capabilities, ChatRequest, ChatResponse, LlmBackend, LlmError, Message, MockBackend, Speaker,
    Timing, Usage,
};
pub use config::{BudgetConfig, Config, ConfigError, ModelConfig, SchedulerConfig};
pub use openai::OpenAiCompatible;
pub use structured::{Attempts, MAX_RETRIES, structured};
