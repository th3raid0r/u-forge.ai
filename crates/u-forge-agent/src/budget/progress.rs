//! One frustration budget per accepted send. Collect host evidence across all
//! siblings and native children; only the *next* model call can use feedback.
use super::validation;
use serde_json::Value;
use std::{
    collections::{HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub(crate) struct Progress(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    seen: HashSet<u64>,
    advanced: bool,
    observed_fact: bool,
    refusal: Option<&'static str>,
    feedback: HashSet<Stall>,
    spent: usize,
}

// Only host-defined classes. Neither changing a query, source, exception or
// call ID nor alternating between already tried strategies earns a reset.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Stall {
    Invalid(&'static str),
    Read,
    Write,
    Script,
    EmptyScript,
}

impl Stall {
    fn explain(self) -> String {
        match self {
            Self::Invalid(name) => format!(
                "`{name}` failed again. Check its arguments and the world rules in the tool results."
            ),
            Self::Read => "No new graph evidence. Check the name or ID, or follow the next page instead of repeating the lookup.".into(),
            Self::Write => "No new changes. Check the saved records and request only the missing edit.".into(),
            Self::Script => "The script failed again. Check the script error and correct the failing call.".into(),
            Self::EmptyScript => "Scripts returned no new graph evidence or changes. Read the relevant records or return the awaited result.".into(),
        }
    }
}

impl Progress {
    pub(crate) fn edit(&self) {
        self.0.lock().unwrap().advanced = true;
    }

    /// Keep only digests, not another copy of the working set. Hash each fact
    /// separately so permutations, overlapping batches and rank changes don't
    /// count as discovery. Compute outside the lock (Promise.all is allowed).
    pub(crate) fn fact(&self, fact: impl Hash) {
        let mut hasher = DefaultHasher::new();
        fact.hash(&mut hasher);
        let mut state = self.0.lock().unwrap();
        state.observed_fact = true;
        if state.seen.insert(hasher.finish()) {
            state.advanced = true;
        }
    }

    pub(crate) fn host_result(
        &self,
        name: &str,
        args: &Value,
        result: &rpi_agent::AgentToolResult,
        error: bool,
    ) {
        if matches!(name, "codemode" | "saved_script") {
            return;
        }
        if error {
            let tool = match name {
                "read" => "read",
                "edit" => "edit",
                _ => validation::find(name).map_or("tool", |spec| spec.name),
            };
            self.0.lock().unwrap().refusal = Some(tool);
            return;
        }
        if !matches!(name, "read" | validation::VIEWPOINT_NAME) {
            return;
        }
        let [rpi_agent::TextContentOrImage::Text(text)] = result.content.as_slice() else {
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text.text) else {
            return;
        };
        let op = args["op"].as_str().unwrap_or(name);
        let record = |value: &Value| self.fact((op, value));
        let rows = |items: &Value| {
            if let Some(items) = items.as_array() {
                items.iter().for_each(record);
            }
        };
        match op {
            "inventory" | "edges" => rows(&value["items"]),
            "exact" => rows(&value["candidates"]["items"]),
            validation::VIEWPOINT_NAME => rows(&value["records"]),
            "nodes" | "edges_many" => {
                for item in value.as_array().into_iter().flatten() {
                    if !item["value"].is_null() {
                        if op == "edges_many" {
                            rows(&item["value"]["items"]);
                        } else {
                            record(item);
                        }
                    }
                }
            }
            "object_schema" | "edge_schema" if !value.is_null() => {
                self.fact((op, args["name"].as_str(), &value));
            }
            "node" | "stats" if !value.is_null() => record(&value),
            _ => (),
        }
    }

    pub(super) fn finish(&self, name: &str, error: bool, limit: usize) -> Option<String> {
        let mut state = self.0.lock().unwrap();
        let refusal = state.refusal.take();
        let observed = std::mem::take(&mut state.observed_fact);
        if std::mem::take(&mut state.advanced) {
            state.feedback.clear();
            state.spent = 0;
            return None;
        }
        let stall = match refusal {
            Some(tool) => Stall::Invalid(tool),
            None if name == "codemode" && error => Stall::Script,
            None if name == "codemode" => Stall::EmptyScript,
            None if error => Stall::Invalid(validation::find(name).map_or("tool", |s| s.name)),
            None if validation::is_mutation(name) => Stall::Write,
            None => Stall::Read,
        };
        // Give a first miss in each class a chance to teach. It doesn't
        // refund spent attempts; only a new fact or a real change does.
        if state.feedback.insert(stall) && !(stall == Stall::Read && observed) {
            return None;
        }
        state.spent = state.spent.saturating_add(1);
        (state.spent >= limit).then(|| {
            format!(
                "{} {} repeat(s) without progress. Review saved edits before continuing.",
                stall.explain(),
                state.spent
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn first_feedback_is_free_but_only_evidence_or_an_edit_refills_the_budget() {
        let progress = Progress::default();
        let miss = || progress.finish("upsert_node", true, 2);
        for step in 0..3 {
            assert!(miss().is_none()); // first failure
            assert!(miss().is_none()); // spent one
            assert!(progress.finish("codemode", true, 2).is_none()); // new error class
            match step {
                0 => progress.fact("new evidence"),
                1 => progress.edit(),
                _ => {
                    progress.fact("new evidence"); // unchanged
                    let reason = miss().expect("second unresolved repeat should stop");
                    assert!(reason.contains("2 repeat(s)") && reason.contains("upsert_node"));
                    return;
                }
            }
            assert!(progress.finish("codemode", false, 2).is_none());
        }
    }

    #[test]
    fn pages_count_new_records_not_offsets_or_overlapping_results() {
        let progress = Progress::default();
        for (index, page) in [json!([1, 2]), json!([2, 3]), json!([3, 2])]
            .into_iter()
            .enumerate()
        {
            let reply = json!({"records":page, "next_offset":index + 1});
            progress.host_result(
                "viewpoint",
                &json!({"offset":index}),
                &rpi_agent::AgentToolResult::text(reply.to_string()),
                false,
            );
            assert_eq!(progress.finish("viewpoint", false, 1).is_some(), index == 2);
        }
    }
}
