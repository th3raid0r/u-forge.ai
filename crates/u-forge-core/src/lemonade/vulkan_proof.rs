//! Test-only evidence for one exact cached native Vulkan chat profile (#114).
//! None of these observations can activate a provider or routing policy.

use anyhow::{Context, Result, ensure};
use serde_json::Value;

mod live;

const PCI: &str = "0000:c3:00.0";
const DEVICE: &str = "Vulkan0";
const CONTEXT: u64 = 2048;
const MAX_TOKENS: u64 = 96;
const FINGERPRINT: &str = "b12973-59b716523";

#[derive(Clone, Copy, Debug)]
struct ComputeSample {
    client: u64,
    ns: u64,
}

impl ComputeSample {
    // Call only on fdinfo for the executing child's independently verified
    // render node. Neither BDF nor host-wide GPU telemetry is a work witness.
    fn parse(fdinfo: &str) -> Result<Self> {
        let field = |name: &str| -> Result<&str> {
            let mut values = fdinfo.lines().filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                (key == name).then(|| value.trim())
            });
            let value = values.next().with_context(|| format!("missing {name}"))?;
            ensure!(values.next().is_none(), "duplicate {name}");
            Ok(value)
        };
        ensure!(field("drm-driver")? == "amdgpu" && field("drm-pdev")? == PCI);
        let client = field("drm-client-id")?.parse()?;
        let ns = field("drm-engine-compute")?
            .strip_suffix(" ns")
            .context("unrecognized amdgpu compute unit")?
            .parse()?;
        Ok(Self { client, ns })
    }

    fn work_since(self, previous: Self) -> Result<u64> {
        ensure!(self.client == previous.client, "render client changed");
        self.ns
            .checked_sub(previous.ns)
            .filter(|&n| n > 0)
            .context("no positive compute delta for the bound rendering client")
    }
}

fn loaded_offload(log: &[String]) -> Result<()> {
    // The private test launches only one cold load in this router. A stamped
    // executable and even a Vulkan mapping alone do not imply offload.
    for (signature, expected) in [
        (
            "llama_prepare_model_devices: using device ",
            "Vulkan0 (AMD Radeon 8060S Graphics (RADV STRIX_HALO)) (0000:c3:00.0) - ",
        ),
        ("load_tensors: offloaded ", "43/43 layers to GPU"),
        ("new slot, n_ctx = ", "2048"),
    ] {
        let mut entries = log.iter().filter_map(|line| {
            let (prefix, detail) = line.split_once(signature)?;
            prefix.contains("(Process)").then_some(detail)
        });
        let actual = entries.next().context("missing child load evidence")?;
        let matches = if expected.ends_with(" - ") {
            actual.starts_with(expected)
        } else {
            actual == expected
        };
        ensure!(
            matches && entries.next().is_none(),
            "ambiguous or wrong child load evidence: {signature}"
        );
    }
    Ok(())
}

#[derive(Default)]
struct ChatFrames {
    buffer: Vec<u8>,
    id: Option<String>,
    text_frames: u64,
    finish: bool,
    usage: Option<(u64, u64)>,
    done: bool,
}

impl ChatFrames {
    fn push(&mut self, bytes: &[u8], checkpoint: &str) -> Result<()> {
        ensure!(
            self.buffer.len() + bytes.len() <= 128 * 1024,
            "oversized SSE response frame"
        );
        self.buffer.extend_from_slice(bytes);
        while let Some(end) = self.buffer.windows(2).position(|p| p == b"\n\n") {
            let rest = self.buffer.split_off(end + 2);
            let frame = std::mem::replace(&mut self.buffer, rest);
            let data = frame[..end]
                .strip_prefix(b"data: ")
                .context("not a data frame")?;
            self.frame(data, checkpoint)?;
        }
        ensure!(!self.done || self.buffer.is_empty(), "bytes after terminal");
        Ok(())
    }

    fn frame(&mut self, data: &[u8], checkpoint: &str) -> Result<()> {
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
                if let Some(content) = delta.get("content").filter(|v| !v.is_null())
                    && !content
                        .as_str()
                        .context("invalid text delta")?
                        .trim()
                        .is_empty()
                {
                    self.text_frames += 1;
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

    // Called only after a successful, explicitly chunk-framed HTTP body end.
    fn complete(self) -> Result<(u64, u64)> {
        ensure!(
            self.done && self.buffer.is_empty(),
            "no complete SSE terminal"
        );
        self.usage.context("no usage on complete SSE stream")
    }
}

#[test]
fn positive_compute_requires_same_amdgpu_client_and_engine() {
    let before = format!(
        "drm-driver:\tamdgpu\ndrm-client-id:\t5\ndrm-pdev:\t{PCI}\ndrm-engine-compute:\t42 ns\n"
    );
    let sample = ComputeSample::parse(&before).unwrap();
    let after = before.replace("42 ns", "56 ns");
    assert_eq!(
        ComputeSample::parse(&after)
            .unwrap()
            .work_since(sample)
            .unwrap(),
        14
    );
    for unbound in [
        after.replace(PCI, "0000:c4:00.0"),
        after.replace("compute", "gfx"),
        after.replace("56 ns", "56 us"),
        format!("{after}drm-engine-compute: 99 ns\n"),
    ] {
        assert!(ComputeSample::parse(&unbound).is_err());
    }
    for no_delta in [
        before.clone(),
        before.replace("42 ns", "41 ns"),
        after.replace("id:\t5", "id:\t6"),
    ] {
        assert!(
            ComputeSample::parse(&no_delta)
                .unwrap()
                .work_since(sample)
                .is_err()
        );
    }
}

#[test]
fn offload_needs_explicit_device_positive_layers_and_exact_context() {
    let good = [
        format!(
            "[Info] (Process) llama_prepare_model_devices: using device {DEVICE} (AMD Radeon 8060S Graphics (RADV STRIX_HALO)) ({PCI}) - 120000 MiB free"
        ),
        "[Info] (Process) load_tensors: offloaded 43/43 layers to GPU".into(),
        format!("[Info] (Process) slot load_model: new slot, n_ctx = {CONTEXT}"),
    ];
    loaded_offload(&good).unwrap();
    assert!(loaded_offload(&good[..1]).is_err());
    for (i, from, to) in [
        (0, DEVICE, "Vulkan1"),
        (1, "43/43", "0/43"),
        (2, "2048", "1024"),
    ] {
        let mut drift = good.clone();
        drift[i] = drift[i].replace(from, to);
        assert!(loaded_offload(&drift).is_err());
    }
    let mut ambiguous = good.to_vec();
    ambiguous.push(good[0].clone());
    assert!(loaded_offload(&ambiguous).is_err());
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
            stream.push(chunk, "/fixture.gguf")?;
        }
        stream.complete()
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
