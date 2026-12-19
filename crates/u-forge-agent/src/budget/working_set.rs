//! One measured working set per Rig dispatch. History patches are request-local:
//! neither Rig's original transcript nor the raw result used for repeats changes.

use super::*;
use rig::completion::message::ToolResultContent;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

// ceil(90% of context), without multiplication overflow for automatic contexts.
fn pressure(context: usize) -> usize {
    context - context / 10
}

fn message_cost(serialized: &str) -> TokenEstimate {
    let mut estimate = estimate_tokens(serialized);
    estimate.tokens = estimate.tokens.saturating_add(TOKENS_PER_MESSAGE);
    estimate
}

/// The host classifies execution *before* presentation. Only completed native
/// searches have a smaller representation. Unknown shapes stay verbatim.
#[derive(Default)]
pub(super) struct NativeResults {
    searches: HashMap<String, HashSet<String>>,
}

impl NativeResults {
    pub(super) fn observe(&mut self, name: &str, success: bool, raw: String) {
        if success
            && matches!(
                name,
                validation::FTS_NAME | validation::SEMANTIC_NAME | validation::HYBRID_NAME
            )
        {
            self.searches.entry(name.into()).or_default().insert(raw);
        }
    }

    fn project(&self, calls: &Message, results: &Message) -> Option<Message> {
        let Message::Assistant { content: calls, .. } = calls else {
            return None;
        };
        let Message::User { content } = results else {
            return None;
        };
        // Only project a complete, unambiguous batch. A split result or
        // unknown ID must not turn into a guessed match.
        let mut ids = HashMap::new();
        for item in calls.iter() {
            if let AssistantContent::ToolCall(call) = item
                && ids.insert(&call.id, call.function.name.as_str()).is_some()
            {
                return None;
            }
        }
        if ids.len() != content.len() {
            return None;
        }
        let mut projected = content.clone();
        let mut changed = false;
        for item in projected.iter_mut() {
            let UserContent::ToolResult(result) = item else {
                return None;
            };
            let name = ids.remove(&result.id)?;
            // In a mixed batch, retain failed calls and writes verbatim.
            let Some(raw) = result.content.first_ref().as_text() else {
                continue;
            };
            if result.content.len() != 1
                || !self
                    .searches
                    .get(name)
                    .is_some_and(|values| values.contains(raw))
            {
                continue;
            }
            // Preserve whole node headers, bindings, chunk IDs and stage warnings.
            // Never parse arbitrary JSON or turn untrusted evidence into instructions.
            let mut lines = raw.lines();
            let Some(header) = lines.next().filter(|s| s.contains(" search results for ")) else {
                continue;
            };
            let mut visible = vec![
                header,
                "[Earlier search: evidence and descriptions omitted for context. Search again for detail.]",
            ];
            for line in lines {
                if line.starts_with('[') && line.contains("[id: ")
                    || line.starts_with("  Schema binding: ")
                    || line.starts_with("  Chunk: ")
                    || line.starts_with("Search completed with reduced capabilities:")
                {
                    visible.push(line);
                }
            }
            if !visible.iter().skip(2).any(|line| line.contains("[id: ")) {
                continue;
            }
            changed = true;
            result.content = rig::OneOrMany::one(ToolResultContent::text(visible.join("\n")));
        }
        changed.then_some(Message::User { content: projected })
    }
}

pub(super) struct Fit {
    pub preamble: String,
    pub history: Option<Vec<Message>>,
    pub estimate: TokenEstimate,
}

fn user_turn(message: &Message) -> bool {
    matches!(message, Message::User { content } if content.iter().all(|part| matches!(part, UserContent::Text(_))))
}

/// Only plain conversation can be removed. Never cut across system messages,
/// tool calls, receipts, or mixed content. Preserve explicit references and
/// decisions even when they occur outside the newest turn.
fn archived_text(message: &Message) -> bool {
    let disposable = |text: &str| {
        !text
            .split(|ch: char| !ch.is_ascii_hexdigit() && ch != '-')
            .any(|word| word.len() >= 32 && u_forge_core::ObjectId::parse_str(word).is_ok())
            && !text.to_lowercase().split_whitespace().any(|word| {
                matches!(
                    word.trim_matches(|c: char| !c.is_alphabetic()),
                    "decision"
                        | "decided"
                        | "agreed"
                        | "approved"
                        | "committed"
                        | "error"
                        | "failed"
                )
            })
    };
    match message {
        Message::User { content } => content
            .iter()
            .all(|part| matches!(part, UserContent::Text(t) if disposable(&t.text))),
        Message::Assistant { content, .. } => content
            .iter()
            .all(|part| matches!(part, AssistantContent::Text(t) if disposable(&t.text))),
        _ => false,
    }
}

impl ContextHook {
    // A whole-window ceiling means "as much as fits", not "discard all
    // input". Leave a headroom-sized share for output during compaction;
    // after fitting, give generation the spare space below pressure.
    fn fitting_reserve(&self, context: usize) -> usize {
        if self.generation_ceiling >= context && context != usize::MAX {
            (context / 10).max(1)
        } else {
            self.generation_ceiling
        }
    }

    pub(super) fn generation_reserve(&self, context: usize, input: usize) -> usize {
        if context == usize::MAX || self.generation_ceiling == 0 {
            return self.generation_ceiling;
        }
        let desired = if self.generation_ceiling >= context {
            pressure(context)
                .saturating_sub(1)
                .saturating_sub(input)
                .max(self.fitting_reserve(context))
        } else {
            self.generation_ceiling
        };
        // Never send zero to mean unlimited. Admission rejects a request
        // without space for even one generated token.
        desired.min(context.saturating_sub(input).max(1))
    }

    pub(super) fn fit(&self, prompt: &Message, history: &[Message], context: usize) -> Fit {
        let reserve = self.fitting_reserve(context);
        let target = pressure(context).saturating_sub(1).saturating_sub(reserve);
        let limit = context.saturating_sub(reserve);
        let prompt_json = serialize_message(prompt);
        let mut input = message_cost(&prompt_json).plus(self.definitions);
        input.tokens = input
            .tokens
            .saturating_add(REPLY_PRIMING_TOKENS + REQUEST_ENVELOPE_TOKENS);
        let mut serialized: Vec<_> = history.iter().map(serialize_message).collect();
        let costs: Vec<_> = serialized.iter().map(|text| message_cost(text)).collect();
        for cost in &costs {
            input = input.plus(*cost);
        }
        let base = self.base_preamble();
        let schema = |messages: &[Option<Cow<'_, Message>>], serialized: &[String], available| {
            if self.ontology.is_empty() {
                return String::new();
            }
            let mut retained = String::new();
            let mut tools = prompt_json.clone();
            for (message, json) in messages.iter().zip(serialized) {
                let Some(message) = message else { continue };
                let text = if matches!(message.as_ref(), Message::User { content } if content.iter().any(|item| matches!(item, UserContent::ToolResult(_))))
                {
                    &mut tools
                } else {
                    &mut retained
                };
                text.push('\n');
                text.push_str(json);
            }
            let summary = bounded_schema_summary(
                &self.ontology,
                SchemaPriorityContext {
                    current_request: &self.current_request,
                    retained_history: &retained,
                    recent_tool_results: &tools,
                },
                available,
            );
            if summary.text.is_empty() {
                omission_notice(summary.omitted_object_types, summary.omitted_edge_types)
            } else {
                summary.text
            }
        };
        let mut messages = history
            .iter()
            .map(|m| Some(Cow::Borrowed(m)))
            .collect::<Vec<_>>();
        let full = schema(&messages, &serialized, usize::MAX);
        let preamble = |records: &str, omitted: bool| {
            let mut text = base.to_owned();
            if !records.is_empty() {
                text.push_str("\n\n");
                text.push_str(records);
            }
            if omitted {
                text.push_str("\n\n");
                text.push_str(HISTORY_OMISSION_NOTICE);
            }
            text
        };
        let mut text = preamble(&full, false);
        let mut overhead = estimate_tokens(&text);
        let original = input.plus(overhead);
        if original.tokens <= target {
            return Fit {
                preamble: text,
                history: None,
                estimate: original,
            };
        }

        // Measure each message once. Change cached costs, not an ever-shrinking
        // serialized suffix. Rig 0.41 has no pairing helper; safe_start on newer
        // Rig can discard the current result. We never delete a tool message.
        let mut omitted = false;
        let mut projected_read = false;
        let mut starts = history
            .iter()
            .enumerate()
            .filter_map(|(i, m)| user_turn(m).then_some(i))
            .peekable();
        while let Some(start) = starts.next() {
            let end = starts.peek().copied().unwrap_or(history.len());
            if input.plus(overhead).tokens <= target {
                break;
            }
            if history[start..end].iter().all(archived_text) {
                // Prefer keeping the newest turn over filling the window with
                // less relevant schema. Only reclaim it if needed to fit.
                if end == history.len() && !full.is_empty() {
                    let notice = omission_notice(
                        self.ontology.object_names().len(),
                        self.ontology.edge_names().len(),
                    );
                    if input
                        .plus(estimate_tokens(&preamble(&notice, omitted)))
                        .tokens
                        <= limit
                    {
                        break;
                    }
                }
                let savings = costs[start..end].iter().map(|c| c.tokens).sum::<usize>();
                if !omitted {
                    let notice = preamble(&full, true);
                    let cost = estimate_tokens(&notice);
                    text = notice;
                    overhead = cost;
                    omitted = true;
                }
                input.tokens = input.tokens.saturating_sub(savings);
                messages[start..end].fill(None);
            } else {
                for index in start + 1..end {
                    if input.plus(overhead).tokens <= target {
                        break;
                    }
                    let Some(projected) = self
                        .lock()
                        .results
                        .project(&history[index - 1], &history[index])
                    else {
                        continue;
                    };
                    let json = serialize_message(&projected);
                    let cost = message_cost(&json);
                    if cost.tokens < costs[index].tokens {
                        input.tokens -= costs[index].tokens - cost.tokens;
                        serialized[index] = json;
                        messages[index] = Some(Cow::Owned(projected));
                        projected_read = true;
                    }
                }
            }
        }
        if input.plus(overhead).tokens > target && !full.is_empty() {
            let fixed = input.plus(estimate_tokens(&preamble("", omitted)));
            let summary = schema(&messages, &serialized, target.saturating_sub(fixed.tokens));
            let candidate = preamble(&summary, omitted);
            let cost = estimate_tokens(&candidate);
            if cost.tokens < overhead.tokens {
                text = candidate;
                overhead = cost;
            }
            if input.plus(overhead).tokens > limit {
                let notice = omission_notice(
                    self.ontology.object_names().len(),
                    self.ontology.edge_names().len(),
                );
                let candidate = preamble(&notice, omitted);
                let cost = estimate_tokens(&candidate);
                if cost.tokens < overhead.tokens {
                    text = candidate;
                    overhead = cost;
                }
            }
        }
        // On a short archive the notice may cost more than the original
        // messages. Compare the final joined preambles, including any schema
        // omissions, before treating the compacted form as irreducible.
        if omitted {
            let removed = messages
                .iter()
                .zip(&costs)
                .filter_map(|(message, cost)| message.is_none().then_some(cost.tokens))
                .sum::<usize>();
            let without_notice = text
                .strip_suffix(HISTORY_OMISSION_NOTICE)
                .and_then(|s| s.strip_suffix("\n\n"))
                .expect("omission notice is last");
            let restored = estimate_tokens(without_notice);
            if restored.tokens.saturating_add(removed) <= overhead.tokens {
                text = without_notice.to_owned();
                overhead = restored;
                input.tokens = input.tokens.saturating_add(removed);
                omitted = false;
                for (message, original) in messages.iter_mut().zip(history) {
                    message.get_or_insert(Cow::Borrowed(original));
                }
            }
        }
        let estimate = input.plus(overhead);
        if estimate.tokens >= original.tokens {
            return Fit {
                preamble: preamble(&full, false),
                history: None,
                estimate: original,
            };
        }
        tracing::debug!(
            before = original
                .tokens
                .saturating_add(self.generation_reserve(context, original.tokens)),
            after = estimate
                .tokens
                .saturating_add(self.generation_reserve(context, estimate.tokens)),
            context,
            omitted,
            projected_read,
            "compacted agent request"
        );
        Fit {
            preamble: text,
            history: (omitted || projected_read).then(|| {
                messages
                    .into_iter()
                    .flatten()
                    .map(Cow::into_owned)
                    .collect()
            }),
            estimate,
        }
    }
}
