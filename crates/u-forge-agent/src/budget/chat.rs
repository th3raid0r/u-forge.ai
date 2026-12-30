//! Fit ranked graph evidence into the same measured Pi working set as history.
use super::*;
use serde_json::Value;
use u_forge_core::search::ChatContext;

impl ContextHook {
    pub(crate) fn fit_chat_wire(
        &self,
        messages: &mut Vec<Value>,
        evidence: &mut ChatContext,
    ) -> anyhow::Result<(String, usize, usize)> {
        use std::fmt::Write;
        let context = self.lock().limits.context_tokens;
        let reserve = working_set::fitting_reserve(self.generation_ceiling, context);
        let question = messages.last().expect("Pi user prompt");
        let history = &messages[..messages.len() - 1];
        let total = evidence.excerpts.len();
        // Each probe first compacts ordinary history. Keep a prefix, never
        // reorder a reranked result or cut a record's identity off its text.
        let fit = |count: usize| {
            let mut budget = self.clone();
            let text = &mut budget.preamble;
            write!(
                text,
                "\n\nBest Match ({}): {}. Missing evidence is not proof of absence.",
                evidence.world, evidence.coverage
            )
            .unwrap();
            if count < total {
                write!(
                    text,
                    " {} lower-ranked excerpts omitted for context.",
                    total - count
                )
                .unwrap();
            }
            for item in &evidence.excerpts[..count] {
                text.push_str("\n\n[");
                for ch in item.name.chars() {
                    if matches!(ch, '\\' | '[' | ']') {
                        text.push('\\');
                    }
                    text.push(ch);
                }
                write!(
                    text,
                    "](cite:{}) ({}) [id: {}] · chunk {} · {}\n{}",
                    item.handle, item.object_type, item.id, item.chunk, item.signal, item.text
                )
                .unwrap();
            }
            budget.fit_serialized::<Value>(serialize_message(question), history, context, false)
        };
        let mut count = total;
        let mut selected = fit(total);
        if total > 1 && !fits_context(selected.estimate.tokens, reserve, context) {
            let mut high = total;
            count = 1;
            selected = fit(count);
            while high - count > 1 {
                let mid = count + (high - count) / 2;
                let candidate = fit(mid);
                if fits_context(candidate.estimate.tokens, reserve, context) {
                    selected = candidate;
                    count = mid;
                } else {
                    high = mid;
                }
            }
        }
        let input = selected.estimate.tokens;
        let reserve = self.generation_reserve(context, input);
        let mut state = self.lock();
        state.diagnostics.estimation_fallback |= selected.estimate.used_fallback;
        if let Err(mut reason) = admit_completion(&mut state, input, 1, reserve) {
            if total > 0 {
                reason.push_str(" Best Match found records but the highest-ranked excerpt does not fit. Increase the context size or shorten the question.");
            }
            Self::set_termination(&mut state, BudgetTermination::Budget(reason.clone()));
            anyhow::bail!(reason);
        }
        evidence.excerpts.truncate(count);
        evidence.omitted = total - count;
        if let Some(mut retained) = selected.history {
            retained.push(question.clone());
            *messages = retained;
        }
        Ok((selected.preamble, input, reserve))
    }
}
