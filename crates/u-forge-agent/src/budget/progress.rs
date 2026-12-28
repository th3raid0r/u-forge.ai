//! One frustration budget per accepted send. Collect host evidence across all
//! siblings and native children; only the *next* model call can use feedback.
use super::validation;
use serde_json::Value;
use std::{
    collections::{HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    sync::{Arc, Mutex},
};
use u_forge_core::{ObjectId, types::ChunkId};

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

fn object_id(value: &Value) -> Option<ObjectId> {
    ObjectId::parse_str(value.as_str()?).ok()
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

    // The same fact may arrive via ordinary search or a structured Pi child.
    // Count the node and each delivered chunk once, independently of rank.
    pub(crate) fn search_hit(
        &self,
        id: ObjectId,
        name: &str,
        object_type: &str,
        schema: Option<&str>,
        chunks: impl IntoIterator<Item = (ChunkId, impl AsRef<str>)>,
    ) {
        self.fact((id, name, object_type, schema));
        for (chunk, text) in chunks {
            self.fact((id, chunk, text.as_ref()));
        }
    }

    fn structured_hit(&self, hit: &Value) {
        let Some(id) = object_id(&hit["id"]) else {
            return;
        };
        let chunks = hit["matched_chunks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|chunk| {
                Some((
                    ChunkId::parse_str(chunk["id"].as_str()?).ok()?,
                    chunk["content"].as_str()?,
                ))
            });
        self.search_hit(
            id,
            hit["name"].as_str().unwrap_or_default(),
            hit["object_type"].as_str().unwrap_or_default(),
            hit["schema_name"].as_str(),
            chunks,
        );
    }

    fn neighborhood(&self, input: &Value, page: &Value) {
        let Some(edges) = page["items"].as_array() else {
            return; // missing owner or a refused batch row
        };
        if edges.is_empty()
            && page["next_offset"].is_null()
            && input.get("offset").is_none_or(|offset| offset == 0)
            && let Some(owner) = object_id(&input["id"])
        {
            self.fact(("isolated", owner));
        }
        for edge in edges {
            self.fact(("edge", edge));
        }
    }

    fn node_fields(&self, id: &Value, node: &Value) {
        self.fact((
            "identity",
            id,
            &node["name"],
            &node["object_type"],
            &node["schema_name"],
        ));
        if let Some(properties) = node["properties"].as_object() {
            for (key, value) in properties {
                self.fact(("property", id, key, value));
            }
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
                "search" => "search",
                "edit" => "edit",
                _ => validation::find(name).map_or("tool", |spec| spec.name),
            };
            self.0.lock().unwrap().refusal = Some(tool);
            return;
        }
        if !matches!(
            name,
            "read" | "search" | "list_documents" | "search_documents" | validation::VIEWPOINT_NAME
        ) {
            return;
        }
        let [rpi_agent::TextContentOrImage::Text(text)] = result.content.as_slice() else {
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text.text) else {
            return;
        };
        let op = if name == "read" {
            args["op"].as_str().unwrap_or(name)
        } else {
            name
        };
        let record = |value: &Value| self.fact((op, value));
        let rows = |items: &Value| {
            if let Some(items) = items.as_array() {
                items.iter().for_each(record);
            }
        };
        match op {
            "search" => {
                for hit in value["hits"].as_array().into_iter().flatten() {
                    self.structured_hit(hit);
                }
            }
            "list_documents" => rows(&value),
            "search_documents" => {
                for hit in value["hits"].as_array().into_iter().flatten() {
                    if let Some(passage) = hit.get("passage") {
                        record(passage);
                    }
                }
            }
            "inventory" => rows(&value["items"]),
            "exact" => rows(&value["candidates"]["items"]),
            validation::VIEWPOINT_NAME => {
                let viewer = object_id(&args["viewpoint_id"]);
                for row in value["records"].as_array().into_iter().flatten() {
                    self.fact((op, viewer, row));
                }
            }
            "edges" => self.neighborhood(args, &value),
            "edges_many" => {
                let inputs = args["inputs"].as_array().into_iter().flatten();
                for (input, row) in inputs.zip(value.as_array().into_iter().flatten()) {
                    self.neighborhood(input, &row["value"]);
                }
            }
            "nodes" => {
                for item in value.as_array().into_iter().flatten() {
                    if !item["value"].is_null() {
                        self.node_fields(&item["id"], &item["value"]);
                    }
                }
            }
            "node" if !value.is_null() => {
                self.node_fields(&value["id"], &value);
                record(&value); // the complete read also carries version and visibility
            }
            "object_schema" | "edge_schema" if !value.is_null() => {
                self.fact((op, args["name"].as_str(), &value));
            }
            "stats" if !value.is_null() => record(&value),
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
    fn native_search_counts_new_evidence_not_query_ids_scores_or_ranks() {
        let (graph, _dir, ..) = crate::tests::graph_with_edge_contract();
        let tool = crate::FtsSearchTool::new(graph);
        let progress = Progress::default();
        let args = json!({"query":"Guardian"});
        tool.search_for_turn(args.clone(), Some(&progress)).unwrap();
        assert!(progress.finish("search_fts", false, 1).is_none());
        for (query, seen) in [("Guardian", true), ("Sanctum", false), ("Sanctum", true)] {
            let args = json!({"query":query});
            let evidence = tool.evidence(args.clone()).unwrap();
            assert_eq!(evidence.hits.len(), 1);
            let mut value = serde_json::to_value(evidence).unwrap();
            value["hits"][0]["rank"] = json!(if seen { 3 } else { 1 });
            value["hits"][0]["rrf_score"] = json!(if seen { 0.1 } else { 0.3 });
            progress.host_result(
                "search",
                &args,
                &rpi_agent::AgentToolResult::text(value.to_string()),
                false,
            );
            assert_eq!(progress.finish("search", false, 1).is_some(), seen);
        }
    }

    #[test]
    fn passage_identity_includes_its_source_not_the_query() {
        let progress = Progress::default();
        for (rank, source) in ["first", "second", "first"].into_iter().enumerate() {
            let value = json!({"hits":[{"rank":rank, "query_id":rank, "passage":{"source":source, "text":"Port"}}]});
            progress.host_result(
                "search_documents",
                &json!({}),
                &rpi_agent::AgentToolResult::text(value.to_string()),
                false,
            );
            assert_eq!(
                progress.finish("search_documents", false, 1).is_some(),
                rank == 2
            );
        }
    }

    #[test]
    fn projection_facts_belong_to_an_owner_and_include_the_field_value() {
        let progress = Progress::default();
        for (id, value) in [("first", 1), ("second", 1), ("second", 2)] {
            let fields = json!({"name":"Twin", "properties":{"score":value}});
            progress.node_fields(&json!(id), &fields);
            assert!(progress.finish("codemode", false, 1).is_none());
            assert!(progress.finish("codemode", false, 1).is_none());
        }
        assert!(progress.finish("codemode", false, 1).is_some());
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
