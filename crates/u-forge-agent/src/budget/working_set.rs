//! One measured working set per Pi dispatch. Fit the provider request without
//! changing Pi's transcript or the raw result used to detect repeats.

use super::*;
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
}

fn search_projection(raw: &str) -> Option<String> {
    // Preserve whole node headers, bindings, chunk IDs and stage warnings.
    // Never parse arbitrary JSON or turn untrusted evidence into instructions.
    let mut lines = raw.lines();
    let header = lines
        .next()
        .filter(|s| s.contains(" search results for "))?;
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
        return None;
    }
    Some(visible.join("\n"))
}

pub(super) trait ArchiveMessage: Clone + serde::Serialize + std::fmt::Debug {
    fn starts_turn(&self) -> bool;
    fn disposable(&self) -> bool;
    fn is_result(&self) -> bool;
    fn project(&self, results: &NativeResults) -> Option<Self>;
}

impl ArchiveMessage for serde_json::Value {
    fn starts_turn(&self) -> bool {
        self["role"] == "user"
    }
    fn disposable(&self) -> bool {
        (self.starts_turn() || self["role"] == "assistant")
            && self.get("tool_calls").is_none()
            && self["content"]
                .as_str()
                .is_some_and(u_forge_core::lemonade::chat::disposable_history_text)
    }
    fn is_result(&self) -> bool {
        self["role"] == "tool"
    }
    fn project(&self, results: &NativeResults) -> Option<Self> {
        if !self.is_result() {
            return None;
        }
        let raw = self["content"].as_str()?;
        if !results.searches.values().any(|values| values.contains(raw)) {
            return None;
        }
        let mut message = self.clone();
        message["content"] = search_projection(raw)?.into();
        Some(message)
    }
}

pub(super) struct Fit<M> {
    pub preamble: String,
    pub history: Option<Vec<M>>,
    pub estimate: TokenEstimate,
}

// A whole-window ceiling means "as much as fits", not "discard all
// input". Leave a headroom-sized share for output during compaction;
// after fitting, give generation the spare space below pressure.
pub(super) fn fitting_reserve(ceiling: usize, context: usize) -> usize {
    if ceiling >= context && context != usize::MAX {
        (context / 10).max(1)
    } else {
        ceiling
    }
}

pub(super) fn generation_reserve(ceiling: usize, context: usize, input: usize) -> usize {
    if context == usize::MAX || ceiling == 0 {
        return ceiling;
    }
    let desired = if ceiling >= context {
        pressure(context)
            .saturating_sub(1)
            .saturating_sub(input)
            .max(fitting_reserve(ceiling, context))
    } else {
        ceiling
    };
    // Never send zero to mean unlimited. Admission rejects a request
    // without space for even one generated token.
    desired.min(context.saturating_sub(input).max(1))
}

impl ContextHook {
    pub(super) fn generation_reserve(&self, context: usize, input: usize) -> usize {
        generation_reserve(self.generation_ceiling, context, input)
    }

    pub(super) fn fit_serialized<M: ArchiveMessage>(
        &self,
        prompt_json: String,
        history: &[impl std::borrow::Borrow<M>],
        context: usize,
        citing: bool,
    ) -> Fit<M> {
        let reserve = fitting_reserve(self.generation_ceiling, context);
        let target = pressure(context).saturating_sub(1).saturating_sub(reserve);
        let limit = context.saturating_sub(reserve);
        let mut input = message_cost(&prompt_json).plus(self.definitions);
        input.tokens = input
            .tokens
            .saturating_add(REPLY_PRIMING_TOKENS + REQUEST_ENVELOPE_TOKENS);
        let mut serialized: Vec<_> = history
            .iter()
            .map(|m| serialize_message(m.borrow()))
            .collect();
        let costs: Vec<_> = serialized.iter().map(|text| message_cost(text)).collect();
        for cost in &costs {
            input = input.plus(*cost);
        }
        let base = self.base_preamble();
        let schema = |messages: &[Option<Cow<'_, M>>], serialized: &[String], available| {
            if self.ontology.is_empty() {
                return String::new();
            }
            let mut retained = String::new();
            let mut tools = prompt_json.clone();
            for (message, json) in messages.iter().zip(serialized) {
                let Some(message) = message else { continue };
                let text = if message.is_result() {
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
            .map(|m| Some(Cow::Borrowed(m.borrow())))
            .collect::<Vec<_>>();
        let mut records = schema(&messages, &serialized, usize::MAX);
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
            // Keep task patterns close to the request, after potentially long schema records.
            text.push_str(&self.script_guidance);
            if citing {
                text.push_str(
                    "\nSource IDs captured for this answer. The app will append them. \
                    Give the requested facts and item keys without a sources section. \
                    Use UUIDs only in id: link destinations, not visible text. \
                    If the facts are sufficient, answer now.",
                );
            }
            text
        };
        let original_preamble = preamble(&records, false);
        let system_cost = |text: &str| {
            if self.chat {
                message_cost(&serde_json::json!({"role":"system","content":text}).to_string())
            } else {
                estimate_tokens(text)
            }
        };
        let mut overhead = system_cost(&original_preamble);
        let original = input.plus(overhead);
        if original.tokens <= target {
            return Fit {
                preamble: original_preamble,
                history: None,
                estimate: original,
            };
        }

        // Measure each message once. Change cached costs, not an ever-shrinking
        // serialized suffix. A safe suffix alone could still discard a receipt.
        // Keep all tool messages.
        let mut omitted = false;
        let mut projected_read = false;
        let mut starts = history
            .iter()
            .enumerate()
            .filter_map(|(i, m)| m.borrow().starts_turn().then_some(i))
            .peekable();
        while let Some(start) = starts.next() {
            let end = starts.peek().copied().unwrap_or(history.len());
            if input.plus(overhead).tokens <= target {
                break;
            }
            if history[start..end].iter().all(|m| m.borrow().disposable()) {
                // Prefer keeping the newest turn over filling the window with
                // less relevant schema. Only reclaim it if needed to fit.
                if end == history.len() && !records.is_empty() {
                    let notice = omission_notice(
                        self.ontology.object_names().len(),
                        self.ontology.edge_names().len(),
                    );
                    if input.plus(system_cost(&preamble(&notice, omitted))).tokens <= limit {
                        break;
                    }
                }
                let savings = costs[start..end].iter().map(|c| c.tokens).sum::<usize>();
                if !omitted {
                    overhead = system_cost(&preamble(&records, true));
                    omitted = true;
                }
                input.tokens = input.tokens.saturating_sub(savings);
                messages[start..end].fill(None);
            } else {
                for index in start + 1..end {
                    if input.plus(overhead).tokens <= target {
                        break;
                    }
                    let Some(projected) = history[index].borrow().project(&self.lock().results)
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
        if input.plus(overhead).tokens > target && !records.is_empty() {
            let fixed = input.plus(system_cost(&preamble("", omitted)));
            let summary = schema(&messages, &serialized, target.saturating_sub(fixed.tokens));
            let cost = system_cost(&preamble(&summary, omitted));
            if cost.tokens < overhead.tokens {
                records = summary;
                overhead = cost;
            }
            if input.plus(overhead).tokens > limit {
                let notice = omission_notice(
                    self.ontology.object_names().len(),
                    self.ontology.edge_names().len(),
                );
                let cost = system_cost(&preamble(&notice, omitted));
                if cost.tokens < overhead.tokens {
                    records = notice;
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
            // Script and citation guidance can follow the history notice.
            let restored = system_cost(&preamble(&records, false));
            if restored.tokens.saturating_add(removed) <= overhead.tokens {
                overhead = restored;
                input.tokens = input.tokens.saturating_add(removed);
                omitted = false;
                for (message, original) in messages.iter_mut().zip(history) {
                    message.get_or_insert(Cow::Borrowed(original.borrow()));
                }
            }
        }
        let estimate = input.plus(overhead);
        if estimate.tokens >= original.tokens {
            return Fit {
                preamble: original_preamble,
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
            preamble: preamble(&records, omitted),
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
