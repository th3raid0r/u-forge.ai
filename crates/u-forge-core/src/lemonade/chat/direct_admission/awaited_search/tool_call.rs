//! Pinned turn framing. No logical tool call leaves this reader until HTTP
//! framing and argument validation both succeed.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, de};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use super::super::{CANONICAL_DONE, open_chat_stream};
use super::{MAX_QUERY_BYTES, rig_bridge::NativeSearchPolicy};
use crate::lemonade::{
    chat::{ChatUsage, event_boundary, read_stream_chunk},
    client::LemonadeHttpClient,
};
#[cfg(test)]
use crate::search::{SearchResponse, SearchStageStatus};
use crate::{
    lemonade::serving_admission::transport::WireOutcome,
    queue::{InferenceError, TimeoutClass},
    search::HybridSearchConfig,
};

pub const SEARCH: &str = "search_hybrid";
const MAX_ID_BYTES: usize = 64;
const MAX_ARGS_BYTES: usize = 8 * 1024;
const MAX_SSE_BYTES: usize = 128 * 1024;
pub(super) const MAX_TOOL_RESULT_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Turn {
    #[cfg(test)]
    Search,
    RigSearch {
        policy: NativeSearchPolicy,
        keyword_only: bool,
    },
    Answer,
}

impl Turn {
    pub(super) fn permits_search(self) -> bool {
        !matches!(self, Self::Answer)
    }
}

#[cfg(test)]
pub(super) fn declare_search(body: &mut Value) {
    body["tools"] = json!([{"type":"function","function":{
        "name": SEARCH,
        "description":"Look up world lore by keywords and compatible resident semantic search.",
        "parameters":{"type":"object","properties":{"query":{"type":"string"}},
            "required":["query"],"additionalProperties":false}
    }}]);
    body["tool_choice"] = json!("required");
}

pub(super) struct SearchCall {
    pub(super) id: String,
    pub(super) arguments: Value,
    pub(super) query: String,
    pub(super) config: HybridSearchConfig,
}

#[cfg(test)]
impl SearchCall {
    pub(super) fn continue_with(
        self,
        body: &mut Value,
        text: String,
        result: &SearchResponse,
    ) -> Result<()> {
        let content = json!({
            "keyword_search": stage(result.outcomes.fts.status),
            "standard_semantic": stage(result.outcomes.standard_semantic.status),
            "matches": result.results.iter().map(|hit| json!({
                "id": hit.node.id,
                "name": hit.node.name,
                "source": hit.sources.label(),
                "excerpt": hit.matched_chunks.first().map(|c| &c.content),
            })).collect::<Vec<_>>(),
        })
        .to_string();
        ensure!(
            content.len() <= MAX_TOOL_RESULT_BYTES,
            "native proof search result exceeds its wire bound"
        );
        let messages = body["messages"]
            .as_array_mut()
            .context("missing native proof messages")?;
        messages.push(json!({"role":"assistant","content":text,"tool_calls":[{
            "id":self.id,"type":"function","function":{"name":SEARCH,"arguments":self.arguments.to_string()}
        }]}));
        messages.push(json!({"role":"tool","tool_call_id":self.id,"content":content}));
        // Keep the definition for templates that need it when replaying the
        // tool history, but do not permit a second call on the answer turn.
        body["tool_choice"] = json!("none");
        Ok(())
    }
}

#[cfg(test)]
fn stage(status: SearchStageStatus) -> &'static str {
    match status {
        SearchStageStatus::Applied => "applied",
        SearchStageStatus::Unavailable => "unavailable",
        SearchStageStatus::Failed => "failed",
        SearchStageStatus::IntentionallySkipped => "skipped",
    }
}

// Parse before converting to Value: repeated top-level keys must not be
// silently collapsed and then pass the registered GraphAgent validator.
struct SearchFields(serde_json::Map<String, Value>);

impl<'de> Deserialize<'de> for SearchFields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Unique;

        impl<'de> de::Visitor<'de> for Unique {
            type Value = SearchFields;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object with unique tool argument names")
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut fields: A,
            ) -> Result<SearchFields, A::Error> {
                let mut args = serde_json::Map::new();
                while let Some((key, value)) = fields.next_entry()? {
                    if args.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate tool argument"));
                    }
                }
                Ok(SearchFields(args))
            }
        }

        deserializer.deserialize_map(Unique)
    }
}

/// Serde's struct derives also accept positional sequences. Require the
/// pinned JSON object shape while preserving typed duplicate-field checks.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MapOnly<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for MapOnly<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(MapOnly(std::marker::PhantomData))
    }
}

pub(super) fn parse_search_arguments(raw: &str) -> Result<Value> {
    ensure!(
        raw.len() <= MAX_ARGS_BYTES,
        "native search tool arguments exceed their wire bound"
    );
    let SearchFields(fields) = serde_json::from_str(raw)
        .map_err(|_| anyhow::anyhow!("invalid native search tool arguments"))?;
    Ok(Value::Object(fields))
}

struct CallFragments {
    id: String,
    arguments: String,
    oversized: bool,
}

impl CallFragments {
    fn push(call: &mut Option<Self>, delta: CallDelta) -> Result<()> {
        ensure!(delta.index == 0, "unexpected native tool call index");
        let (name, arguments) = match delta.function {
            Some(Object(function)) => (function.name, function.arguments),
            None => (None, None),
        };
        let (call, arguments) = if let Some(call) = call {
            ensure!(
                delta.id.is_none() && delta.kind.is_none() && name.is_none(),
                "repeated native tool call identity"
            );
            let arguments = arguments
                .filter(|s| !s.is_empty())
                .context("missing native tool argument fragment")?;
            (call, arguments)
        } else {
            // b12973's task_result_state::update_chat_msg emits the complete
            // ID and name once, before or alongside the first argument bytes.
            // Later deltas for that index carry only arguments.
            let id = delta
                .id
                .filter(|id| !id.is_empty())
                .context("missing native tool call ID")?;
            ensure!(
                id.len() <= MAX_ID_BYTES && valid_id_chars(&id),
                "invalid native tool call ID"
            );
            ensure!(
                delta.kind.as_deref() == Some("function"),
                "unexpected native tool call type"
            );
            let name = name.context("missing native tool name")?;
            ensure!(name == SEARCH, "unsupported native tool name");
            (
                call.insert(Self {
                    id,
                    arguments: String::new(),
                    oversized: false,
                }),
                arguments.unwrap_or_default(),
            )
        };
        // The SSE reader is separately bounded. Stop retaining invalid
        // arguments, but keep checking the envelope and framing to EOF.
        if !call.oversized && append(&mut call.arguments, &arguments, MAX_ARGS_BYTES).is_err() {
            call.oversized = true;
        }
        Ok(())
    }

    fn validate(self, turn: Turn) -> Result<SearchCall> {
        ensure!(
            !self.oversized,
            "native search tool arguments exceed their wire bound"
        );
        let arguments = parse_search_arguments(&self.arguments)?;
        let config = match turn {
            Turn::RigSearch {
                policy,
                keyword_only,
            } => {
                let options = (policy.validate)(&arguments)?;
                ensure!(
                    !keyword_only
                        || (options.alpha < 1.0
                            && arguments["query"]
                                .as_str()
                                .and_then(crate::search::fts5_sanitize)
                                .is_some()),
                    "unsupported native CPU search: this route requires keyword retrieval"
                );
                options.bounded_config()?
            }
            #[cfg(test)]
            Turn::Search => {
                ensure!(
                    arguments.as_object().unwrap().len() == 1,
                    "invalid native search tool arguments"
                );
                HybridSearchConfig {
                    rerank: false,
                    ..Default::default()
                }
            }
            Turn::Answer => anyhow::bail!("unexpected search on the answer turn"),
        };
        let query = arguments["query"]
            .as_str()
            .context("invalid native search tool arguments")?;
        ensure!(
            query.len() <= MAX_QUERY_BYTES
                && !query.trim().is_empty()
                && !query.chars().any(char::is_control),
            "invalid native search query"
        );
        Ok(SearchCall {
            id: self.id,
            query: query.to_owned(),
            arguments,
            config,
        })
    }
}

fn valid_id_chars(id: &str) -> bool {
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn append(output: &mut String, fragment: &str, max: usize) -> Result<()> {
    ensure!(
        fragment.len() <= max - output.len(),
        "native chat field exceeds its wire bound"
    );
    output.push_str(fragment);
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Chunk {
    id: String,
    object: String,
    model: String,
    choices: Vec<Object<Choice>>,
    usage: Option<Object<ChatUsage>>,
    #[serde(rename = "created")]
    _created: Option<u64>,
    #[serde(rename = "system_fingerprint")]
    _system_fingerprint: Option<String>,
    #[serde(rename = "timings")]
    _timings: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    index: usize,
    finish_reason: Option<String>,
    delta: Object<Delta>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Delta {
    Empty(EmptyDelta),
    Fields(DeltaFields),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyDelta {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeltaFields {
    role: Option<String>,
    content: Option<String>,
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<Object<CallDelta>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallDelta {
    index: usize,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<Object<FunctionDelta>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

enum Finish {
    ToolCalls,
    Stop,
    Length,
}

#[derive(Default)]
struct ChoiceState {
    completion_id: Option<String>,
    role_seen: bool,
    text: String,
    fragments: Option<CallFragments>,
    finish: Option<Finish>,
    usage: Option<ChatUsage>,
}

impl ChoiceState {
    fn event(&mut self, event: &[u8], model: &str, turn: Turn) -> Result<bool> {
        // The pinned routes emit a single data line or a comment heartbeat.
        // Do not let a generic SSE decoder erase error/alternate event fields.
        let event = std::str::from_utf8(event).context("invalid native chat SSE encoding")?;
        if event.starts_with(':') && !event.contains(['\r', '\n']) {
            return Ok(false);
        }
        let line = event
            .strip_prefix("data: ")
            .context("invalid native chat SSE field")?;
        ensure!(
            !line.contains(['\r', '\n']),
            "invalid native chat SSE record"
        );
        let Object(chunk): Object<Chunk> = serde_json::from_str(line)
            .map_err(|_| anyhow::anyhow!("invalid native chat SSE envelope"))?;
        ensure!(
            chunk.object == "chat.completion.chunk"
                && !chunk.id.is_empty()
                && chunk.id.len() <= MAX_ID_BYTES
                && valid_id_chars(&chunk.id),
            "invalid native chat SSE object or completion ID"
        );
        ensure!(chunk.model == model, "unexpected native chat SSE model tag");
        ensure!(
            self.completion_id.as_ref().is_none_or(|id| *id == chunk.id),
            "native chat SSE completion ID changed"
        );
        self.completion_id.get_or_insert(chunk.id);
        let mut choices = chunk.choices.into_iter();
        let Some(Object(choice)) = choices.next() else {
            ensure!(
                self.finish.is_some() && self.usage.is_none() && chunk.usage.is_some(),
                "unexpected native chat choice or usage record"
            );
            self.usage = chunk.usage.map(|Object(usage)| usage);
            return Ok(false);
        };
        ensure!(
            choices.next().is_none() && choice.index == 0,
            "unexpected native chat choice index or count"
        );
        ensure!(
            self.finish.is_none() && chunk.usage.is_none(),
            "unexpected native chat usage or output after final choice"
        );
        if let Some(reason) = choice.finish_reason {
            ensure!(
                matches!(choice.delta.0, Delta::Empty(_)),
                "native chat final choice must have an empty delta"
            );
            self.finish = Some(match (turn, reason.as_str()) {
                (_, "tool_calls") if turn.permits_search() && self.fragments.is_some() => {
                    Finish::ToolCalls
                }
                (Turn::Answer, "stop") => Finish::Stop,
                (_, "length") => Finish::Length,
                _ => anyhow::bail!("unexpected native chat finish reason"),
            });
            return Ok(true);
        }
        let Delta::Fields(DeltaFields {
            role,
            content,
            reasoning_content,
            tool_calls,
        }) = choice.delta.0
        else {
            return Ok(false);
        };
        if let Some(role) = role {
            ensure!(
                !self.role_seen
                    && self.text.is_empty()
                    && self.fragments.is_none()
                    && role == "assistant",
                "unexpected native chat SSE role"
            );
            self.role_seen = true;
        }
        // Thinking is disabled for this proof; don't silently discard a new
        // model dialect that may need reasoning in the tool-call history.
        ensure!(
            !reasoning_content.is_some_and(|s| !s.is_empty()),
            "unexpected native chat reasoning"
        );
        let content = content.unwrap_or_default();
        if !content.is_empty() {
            ensure!(
                self.fragments.is_none() && tool_calls.is_none(),
                "text interleaved with native tool call"
            );
            append(&mut self.text, &content, MAX_SSE_BYTES)?;
        }
        if let Some(mut calls) = tool_calls {
            ensure!(
                turn.permits_search() && calls.len() == 1,
                "unexpected native chat tool call count"
            );
            CallFragments::push(&mut self.fragments, calls.pop().unwrap().0)?;
            return Ok(true);
        }
        Ok(!content.is_empty())
    }

    fn validate(self, turn: Turn) -> Result<CompletedTurn> {
        let call = match self.finish.context("missing native chat finish reason")? {
            Finish::ToolCalls => Some(
                self.fragments
                    .context("missing native search tool identity")?
                    .validate(turn)?,
            ),
            Finish::Stop => {
                ensure!(
                    !self.text.trim().is_empty(),
                    "missing native chat answer text"
                );
                None
            }
            Finish::Length => anyhow::bail!("native chat output truncated at token limit"),
        };
        Ok(CompletedTurn {
            call,
            text: self.text,
            usage: self.usage,
        })
    }
}

pub(super) struct CompletedTurn {
    pub(super) call: Option<SearchCall>,
    pub(super) text: String,
    pub(super) usage: Option<ChatUsage>,
}

pub(super) async fn read_turn(
    client: &LemonadeHttpClient,
    body: &Value,
    model: &str,
    turn: Turn,
) -> WireOutcome<CompletedTurn> {
    // No logical publications here: cancellation drains this same bounded
    // reader, and only the owned driver can settle or discard its output.
    match read_framed_turn(client, body, model, turn).await {
        // The enclosing exchange still has to reconfirm the original child.
        // A semantic error then settles quiescently, without a lending pause.
        Ok(state) => {
            WireOutcome::TrustedCompletion(state.validate(turn).map_err(InferenceError::provider))
        }
        Err(err) => WireOutcome::Uncertain(InferenceError::classify_timeout(
            err,
            TimeoutClass::Provider,
        )),
    }
}

async fn read_framed_turn(
    client: &LemonadeHttpClient,
    body: &Value,
    model: &str,
    turn: Turn,
) -> Result<ChoiceState> {
    let timeouts = client.connection().timeouts();
    let deadline = tokio::time::Instant::now() + timeouts.first_token;
    let mut stream = open_chat_stream(client, body, deadline)
        .await?
        .bytes_stream();
    let mut state = ChoiceState::default();
    let mut buffer = Vec::new();
    let mut received = 0;
    let mut progress = false;
    let mut done = false;
    while let Some(chunk) = read_stream_chunk(&mut stream, &timeouts, deadline, progress).await? {
        ensure!(
            chunk.len() <= MAX_SSE_BYTES - received,
            "native chat SSE exceeds its wire bound"
        );
        received += chunk.len();
        buffer.extend_from_slice(&chunk);
        let mut consumed = 0;
        while !done && let Some((len, delim)) = event_boundary(&buffer[consumed..]) {
            let end = consumed + len + delim;
            if &buffer[consumed..end] == CANONICAL_DONE {
                ensure!(
                    state.finish.is_some(),
                    "native chat [DONE] without final choice"
                );
                done = true;
            } else {
                progress |= state.event(&buffer[consumed..consumed + len], model, turn)?;
            }
            consumed = end;
        }
        buffer.drain(..consumed);
        // Match the pinned proxy's tolerated duplicate canonical [DONE]. No
        // other record or trailing data may appear within the framed body.
        ensure!(
            !done || CANONICAL_DONE.starts_with(&buffer),
            "native chat bytes after [DONE]"
        );
    }
    ensure!(
        done && (buffer.is_empty() || buffer == CANONICAL_DONE),
        "native chat ended without a complete framed terminal"
    );
    Ok(state)
}
