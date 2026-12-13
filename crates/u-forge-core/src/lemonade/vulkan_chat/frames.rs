//! Strict SSE envelope for the pinned, single-choice native text exchange.

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{super::vulkan_trust::CONTEXT, MAX_TOKENS};

pub(super) const FINGERPRINT: &str = "b12973-59b716523";
const MAX_WIRE_BYTES: usize = 128 * 1024;

#[derive(Default)]
pub(super) struct ChatFrames {
    buffer: Vec<u8>,
    remaining: Option<usize>,
    id: Option<String>,
    pub(super) text_frames: u64,
    pub(super) finish: bool,
    text: String,
    usage: Option<(u64, u64)>,
    done: bool,
}

impl ChatFrames {
    pub(super) fn push(&mut self, bytes: &[u8], checkpoint: &str, discard: bool) -> Result<()> {
        let remaining = self.remaining.get_or_insert(MAX_WIRE_BYTES);
        *remaining = remaining
            .checked_sub(bytes.len())
            .context("oversized SSE body")?;
        if discard {
            self.discard();
        }
        self.buffer.extend_from_slice(bytes);
        while let Some(end) = self.buffer.windows(2).position(|p| p == b"\n\n") {
            let rest = self.buffer.split_off(end + 2);
            let frame = std::mem::replace(&mut self.buffer, rest);
            let data = frame[..end]
                .strip_prefix(b"data: ")
                .context("not a data frame")?;
            self.frame(data, checkpoint, discard)?;
        }
        ensure!(!self.done || self.buffer.is_empty(), "bytes after terminal");
        Ok(())
    }

    fn frame(&mut self, data: &[u8], checkpoint: &str, discard: bool) -> Result<()> {
        ensure!(!self.done, "duplicate or trailing SSE frame");
        if data == b"[DONE]" {
            ensure!(
                self.finish && self.usage.is_some(),
                "[DONE] without finish and usage"
            );
            self.done = true;
            return Ok(());
        }
        let frame: Value = serde_json::from_slice(data)?;
        ensure!(
            frame["object"] == "chat.completion.chunk"
                && frame["model"] == checkpoint
                && frame["system_fingerprint"] == FINGERPRINT
                && frame.get("error").is_none(),
            "SSE model, build or response kind changed"
        );
        let id = frame["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing response id")?;
        let expected = self.id.get_or_insert_with(|| id.to_owned());
        ensure!(expected == id, "SSE response id changed");
        let choices = frame["choices"].as_array().context("missing SSE choices")?;
        match choices.as_slice() {
            [] => {
                ensure!(
                    self.finish && self.usage.is_none(),
                    "unexpected or duplicate usage"
                );
                let usage = &frame["usage"];
                let prompt = usage["prompt_tokens"]
                    .as_u64()
                    .context("missing prompt count")?;
                let generated = usage["completion_tokens"]
                    .as_u64()
                    .context("missing completion count")?;
                ensure!(
                    prompt > 0
                        && (1..=MAX_TOKENS).contains(&generated)
                        && prompt.checked_add(generated).is_some_and(|total| {
                            total <= CONTEXT && usage["total_tokens"].as_u64() == Some(total)
                        }),
                    "chat did not fit the fixed context/token budget"
                );
                self.usage = Some((prompt, generated));
            }
            [choice] => {
                ensure!(!self.finish && frame.get("usage").is_none() && choice["index"] == 0);
                let delta = choice["delta"]
                    .as_object()
                    .context("missing choice delta")?;
                ensure!(
                    delta
                        .keys()
                        .all(|key| matches!(key.as_str(), "role" | "content"))
                );
                if let Some(role) = delta.get("role") {
                    ensure!(role == "assistant", "unexpected role in text stream");
                }
                if let Some(content) = delta.get("content").filter(|v| !v.is_null()) {
                    let content = content.as_str().context("invalid text delta")?;
                    if !content.trim().is_empty() {
                        self.text_frames += 1;
                    }
                    if !discard {
                        self.text.push_str(content);
                    }
                }
                match choice.get("finish_reason") {
                    Some(Value::Null) => {}
                    Some(Value::String(reason)) if matches!(reason.as_str(), "stop" | "length") => {
                        ensure!(delta.is_empty() && self.text_frames > 0);
                        self.finish = true;
                    }
                    _ => anyhow::bail!("unsupported finish reason"),
                }
            }
            _ => anyhow::bail!("not a single-choice chat stream"),
        }
        Ok(())
    }

    pub(super) fn discard(&mut self) {
        self.text = String::new();
    }

    // Called only after a successful, explicitly chunk-framed HTTP body end.
    pub(super) fn complete(self) -> Result<(String, (u64, u64))> {
        ensure!(
            self.done && self.buffer.is_empty(),
            "no complete SSE terminal"
        );
        Ok((
            self.text,
            self.usage.context("no usage on complete SSE stream")?,
        ))
    }
}

#[test]
fn chat_bounds_total_sse_bytes_even_when_each_frame_fits() {
    let frame = format!(
        "data: {{\"model\":\"/fixture.gguf\",\"id\":\"valid\",\"object\":\"chat.completion.chunk\",\"system_fingerprint\":\"{FINGERPRINT}\",\"choices\":[{{\"index\":0,\"finish_reason\":null,\"delta\":{{\"content\":\"{}\"}}}}]}}\n\n",
        "a".repeat(65536)
    );
    let mut stream = ChatFrames::default();
    stream
        .push(frame.as_bytes(), "/fixture.gguf", false)
        .unwrap();
    assert!(
        stream
            .push(frame.as_bytes(), "/fixture.gguf", false)
            .is_err()
    );
}

#[test]
fn chat_rejects_wrong_model_wrong_generation_and_incomplete_terminal() {
    let frame = |tail: &str| {
        format!(
            "data: {{\"model\":\"/fixture.gguf\",\"id\":\"valid\",\"object\":\"chat.completion.chunk\",\"system_fingerprint\":\"{FINGERPRINT}\",{tail}}}\n\n"
        )
    };
    let text =
        frame(r#""choices":[{"index":0,"finish_reason":null,"delta":{"content":"answer"}}]"#);
    let finish = frame(r#""choices":[{"index":0,"finish_reason":"stop","delta":{}}]"#);
    let usage = frame(
        r#""choices":[],"usage":{"prompt_tokens":37,"completion_tokens":1,"total_tokens":38}"#,
    );
    let terminal = "data: [DONE]\n\n";
    let good = format!("{text}{finish}{usage}{terminal}");
    let check = |wire: &str| -> Result<(u64, u64)> {
        let mut stream = ChatFrames::default();
        for chunk in wire.as_bytes().chunks(31) {
            stream.push(chunk, "/fixture.gguf", false)?;
        }
        stream.complete().map(|(_, usage)| usage)
    };
    assert_eq!(check(&good).unwrap(), (37, 1));
    for rejected in [
        good.replace("/fixture.gguf", "/wrong.gguf"),
        format!(
            "{text}{}{}{}",
            finish.replace("valid", "other"),
            usage,
            terminal
        ),
        format!("{text}{terminal}"),
        format!("{text}{finish}{terminal}"),
        format!("{text}{finish}{usage}data: [DONE]\n"),
        format!("{good}{terminal}"),
        good.replace("37,", "2085,").replace(":38}", ":2086}"),
        good.replace(FINGERPRINT, "other-build"),
    ] {
        assert!(
            check(&rejected).is_err(),
            "invalid witness accepted: {rejected}"
        );
    }
}
