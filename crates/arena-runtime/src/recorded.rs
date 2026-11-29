//! Every backend call goes through here: budget first, then the call, then the record of it.

use arena_core::Event;
use arena_llm::{Capabilities, ChatRequest, ChatResponse, LlmBackend, LlmError};
use arena_store::{Journal, StoreError};
use async_trait::async_trait;
use tokio::sync::Mutex;

pub(crate) struct Recorded<'a> {
    backend: &'a dyn LlmBackend,
    journal: Mutex<&'a mut Journal>,
}

impl<'a> Recorded<'a> {
    pub(crate) fn new(backend: &'a dyn LlmBackend, journal: &'a mut Journal) -> Self {
        Self {
            backend,
            journal: Mutex::new(journal),
        }
    }
}

fn recording(error: StoreError) -> LlmError {
    LlmError::Recording(error.to_string())
}

#[async_trait]
impl LlmBackend for Recorded<'_> {
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, LlmError> {
        let mut journal = self.journal.lock().await;
        if let Some(limit) = journal.state().exhausted() {
            journal
                .record(Event::BudgetExceeded { limit })
                .await
                .map_err(recording)?;
            return Err(LlmError::BudgetExhausted(format!("{limit:?}")));
        }
        let prompt = serde_json::json!({ "messages": req.messages, "schema": req.schema });
        let prompt = journal
            .store()
            .put_artifact(prompt.to_string().as_bytes())
            .await
            .map_err(recording)?;

        let result = self.backend.chat(req).await;
        let (response, usage) = match &result {
            Ok(reply) => {
                let id = journal.store().put_artifact(reply.content.as_bytes()).await;
                (Some(id.map_err(recording)?), reply.usage)
            }
            Err(_) => (None, Default::default()),
        };
        journal
            .record(Event::LlmCalled {
                prompt,
                response,
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
            })
            .await
            .map_err(recording)?;
        result
    }

    fn capabilities(&self) -> &Capabilities {
        self.backend.capabilities()
    }
}
