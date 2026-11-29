//! Assembles a server-sent-events chat stream into one reply. Pure, so it is tested without IO.

use serde::Deserialize;

use crate::{LlmError, Usage};

/// Bounds what a broken or hostile endpoint can make us buffer.
const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Assembler {
    /// Bytes of a line not yet terminated. Kept as bytes: a chunk may split a UTF-8 character.
    pending: Vec<u8>,
    content: String,
    usage: Usage,
    finish_reason: Option<String>,
    received: usize,
    /// Some answer or thinking text has arrived.
    pub(crate) started: bool,
    /// The terminating `[DONE]` has arrived.
    pub(crate) done: bool,
}

#[derive(Debug)]
pub(crate) struct Assembled {
    pub(crate) content: String,
    pub(crate) usage: Usage,
    pub(crate) truncated: bool,
}

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<Usage>,
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    /// Ollama streams thinking text separately from the answer.
    reasoning: Option<String>,
}

impl Assembler {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<(), LlmError> {
        self.received += bytes.len();
        if self.received > MAX_BYTES {
            return Err(LlmError::Stream("reply exceeded the size limit".into()));
        }
        self.pending.extend_from_slice(bytes);
        while let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            self.line(line.trim_ascii())?;
        }
        Ok(())
    }

    fn line(&mut self, line: &[u8]) -> Result<(), LlmError> {
        // Blank lines, comments and other SSE fields carry nothing we need.
        let Some(data) = line.strip_prefix(b"data:") else {
            return Ok(());
        };
        let data = data.trim_ascii();
        if data == b"[DONE]" {
            self.done = true;
            return Ok(());
        }
        let chunk: Chunk = serde_json::from_slice(data)
            .map_err(|e| LlmError::Stream(format!("bad chunk: {e}")))?;
        if let Some(error) = chunk.error {
            return Err(LlmError::Stream(
                error.to_string().chars().take(500).collect(),
            ));
        }
        if let Some(usage) = chunk.usage {
            self.usage = usage;
        }
        if let Some(choice) = chunk.choices.into_iter().next() {
            let Delta { content, reasoning } = choice.delta;
            self.started |= reasoning.is_some_and(|r| !r.is_empty());
            if let Some(text) = content.filter(|c| !c.is_empty()) {
                self.started = true;
                self.content.push_str(&text);
            }
            if choice.finish_reason.is_some() {
                self.finish_reason = choice.finish_reason;
            }
        }
        Ok(())
    }

    /// A stream that stops early is an error, never a short reply.
    pub(crate) fn finish(self) -> Result<Assembled, LlmError> {
        match self.finish_reason {
            Some(reason) if self.done => Ok(Assembled {
                content: self.content,
                usage: self.usage,
                truncated: reason == "length",
            }),
            _ => Err(LlmError::Stream(
                "ended before the reply was complete".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = concat!(
        ": keep-alive\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning\":\"hmm\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"bl\u{e5}\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"b\u{e6}r\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5}}\n\n",
        "data: [DONE]\n\n",
    );

    fn assemble(chunks: impl IntoIterator<Item = Vec<u8>>) -> Result<Assembled, LlmError> {
        let mut assembler = Assembler::default();
        for chunk in chunks {
            assembler.push(&chunk)?;
        }
        assembler.finish()
    }

    #[test]
    fn survives_any_chunking_including_split_characters() {
        for size in [1, 2, 7, STREAM.len()] {
            let reply = assemble(STREAM.as_bytes().chunks(size).map(<[u8]>::to_vec)).unwrap();
            assert_eq!(reply.content, "bl\u{e5}b\u{e6}r", "chunk size {size}");
            assert_eq!(
                (reply.usage.prompt_tokens, reply.usage.completion_tokens),
                (3, 5)
            );
            assert!(!reply.truncated);
        }
    }

    #[test]
    fn an_incomplete_stream_is_an_error() {
        let cut = STREAM.split("data: [DONE]").next().unwrap();
        assert!(matches!(assemble([cut.into()]), Err(LlmError::Stream(_))));
        assert!(matches!(
            assemble([b"data: [DONE]\n".to_vec()]),
            Err(LlmError::Stream(_))
        ));
    }

    #[test]
    fn error_events_and_oversized_replies_fail() {
        let error = b"data: {\"error\":{\"message\":\"boom\"}}\n".to_vec();
        assert!(matches!(assemble([error]), Err(LlmError::Stream(m)) if m.contains("boom")));
        assert!(assemble([vec![b'x'; MAX_BYTES + 1]]).is_err());
    }
}
