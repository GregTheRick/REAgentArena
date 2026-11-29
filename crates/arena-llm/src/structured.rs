//! Typed model output: schema from the Rust type, parse, validate, retry with the error.
//!
//! The schema goes in twice. `response_format` constrains decoding, but the model never reads
//! it, so the same schema is put in the prompt to tell it what the fields mean.

use std::time::Duration;

use schemars::{JsonSchema, generate::SchemaSettings};
use serde::de::DeserializeOwned;

use crate::{ChatRequest, LlmBackend, LlmError, Message, Speaker, Usage};

pub const MAX_RETRIES: u32 = 2;

/// What it cost to get (or fail to get) a valid value.
#[derive(Clone, Copy, Debug, Default)]
pub struct Attempts {
    pub calls: u32,
    pub usage: Usage,
    /// Time to first token of the first call, if the backend streams.
    pub first_token: Option<Duration>,
    /// Time spent generating, summed over the calls that reported it.
    pub generation: Duration,
}

/// Asks for a `T`. `validate` holds checks the schema cannot express; its errors are retried
/// exactly like parse errors. Transport errors are returned at once.
pub async fn structured<T: DeserializeOwned + JsonSchema>(
    backend: &dyn LlmBackend,
    mut messages: Vec<Message>,
    validate: impl Fn(&T) -> Result<(), String>,
) -> (Result<T, LlmError>, Attempts) {
    // Inlined, because small models and grammar converters cope badly with `$ref`.
    let schema = SchemaSettings::draft2020_12()
        .with(|s| s.inline_subschemas = true)
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value();
    let name = T::schema_name().into_owned();
    let instruction = format!("Reply with only a JSON value matching this JSON Schema:\n{schema}");
    messages.insert(0, Message::new(Speaker::System, instruction));

    let mut attempts = Attempts::default();
    loop {
        let request = ChatRequest {
            messages: messages.clone(),
            schema: Some((name.clone(), schema.clone())),
        };
        attempts.calls += 1;
        let response = match backend.chat(request).await {
            Ok(response) => response,
            Err(error) => return (Err(error), attempts),
        };
        attempts.usage.prompt_tokens += response.usage.prompt_tokens;
        attempts.usage.completion_tokens += response.usage.completion_tokens;
        if let Some(timing) = response.timing {
            if attempts.calls == 1 {
                attempts.first_token = Some(timing.first_token);
            }
            attempts.generation += timing.generation;
        }

        let parsed = if response.truncated {
            Err("the reply was cut off at the token limit; be more concise".to_owned())
        } else {
            serde_json::from_str::<T>(strip_fence(&response.content))
                .map_err(|e| e.to_string())
                .and_then(|value| validate(&value).map(|()| value))
        };
        match parsed {
            Ok(value) => return (Ok(value), attempts),
            Err(error) if attempts.calls > MAX_RETRIES => {
                let failure = LlmError::Unparseable {
                    attempts: attempts.calls,
                    last_error: error,
                };
                return (Err(failure), attempts);
            }
            Err(error) => {
                tracing::warn!(attempt = attempts.calls, %error, "invalid reply, retrying");
                messages.push(Message::new(Speaker::Assistant, response.content));
                messages.push(Message::new(
                    Speaker::User,
                    format!("That reply was rejected: {error}\nSend the corrected JSON only."),
                ));
            }
        }
    }
}

/// Models without constrained decoding like to wrap JSON in a Markdown fence.
fn strip_fence(text: &str) -> &str {
    let text = text.trim();
    text.strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .and_then(|rest| rest.strip_suffix("```"))
        .map_or(text, str::trim)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;
    use crate::MockBackend;

    #[derive(Debug, Deserialize, JsonSchema)]
    struct Answer {
        n: u32,
    }

    async fn ask(mock: &MockBackend) -> (Result<Answer, LlmError>, Attempts) {
        let positive = |a: &Answer| (a.n > 0).then_some(()).ok_or("n must be positive".into());
        structured(mock, vec![Message::new(Speaker::User, "n?")], positive).await
    }

    #[tokio::test]
    async fn retries_with_the_parse_and_validation_errors() {
        let mock = MockBackend::new(["not json", r#"{"n":0}"#, "```json\n{\"n\":3}\n```"]);
        let (result, attempts) = ask(&mock).await;
        assert_eq!(result.unwrap().n, 3);
        assert_eq!(attempts.calls, 3);
        let last = mock.requests().pop().unwrap();
        assert!(
            last.messages
                .last()
                .unwrap()
                .content
                .contains("n must be positive")
        );
        assert!(last.schema.is_some());
    }

    #[tokio::test]
    async fn gives_up_after_two_retries() {
        let mock = MockBackend::new(["a", "b", "c", r#"{"n":1}"#]);
        let (result, attempts) = ask(&mock).await;
        assert!(matches!(
            result,
            Err(LlmError::Unparseable { attempts: 3, .. })
        ));
        assert_eq!(attempts.calls, 3);
        assert_eq!(mock.requests().len(), 3);
    }
}
