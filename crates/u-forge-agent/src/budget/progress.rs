//! One frustration budget per accepted send. Collect host evidence across all
//! siblings and native children; only the *next* model call can use feedback.
use super::validation;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    sync::{Arc, Mutex},
};
use u_forge_core::{ObjectId, types::ChunkId};

#[derive(Clone, Default)]
pub(crate) struct Progress(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    seen: HashSet<u64>,
    pages: HashMap<Membership, Prefix>,
    advanced: bool,
    observed_fact: bool,
    refusal: Option<&'static str>,
    feedback: HashSet<Stall>,
    spent: usize,
}

impl State {
    fn observe(&mut self, hash: u64) {
        self.observed_fact = true;
        self.advanced |= self.seen.insert(hash);
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Membership {
    Neighborhood(ObjectId),
    Viewpoint(ObjectId, Option<ObjectId>),
}

#[derive(Default)]
struct Prefix {
    next: u64,
    occurrences: BTreeMap<u64, usize>,
}

fn digest(fact: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    fact.hash(&mut hasher);
    hasher.finish()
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
                "`{name}` failed again. Check its arguments and the universe rules in the tool results."
            ),
            Self::Read => "No new graph evidence. Check the name or ID, or follow the next page instead of repeating the lookup.".into(),
            Self::Write => "No new changes. Check the saved records and request only the missing edit.".into(),
            Self::Script => "The script failed again. Check the script error and correct the failing call.".into(),
            Self::EmptyScript => "Scripts returned no new graph evidence or changes. Read the relevant records or return the awaited result.".into(),
        }
    }
}

// Only the ordinary tool decorates projected identities with citations.
// Normalize the tracker's private parse, never the delivered page or user data.
fn normalize_viewpoint(row: &mut Value) {
    let identities: &[&str] = match row["kind"].as_str() {
        Some("identity" | "property") => &["subject"],
        Some("relationship") => &["source", "target"],
        Some("speech") => &["sender", "recipient"],
        _ => return,
    };
    for key in identities {
        if let Some(identity) = row.get_mut(*key).and_then(Value::as_object_mut) {
            identity.remove("handle");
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
        let hash = digest(fact);
        self.0.lock().unwrap().observe(hash);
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

    // Listing and searching expose the same edition rows, even on a miss.
    // A scoped subset of a known catalog is not new evidence.
    fn document_editions(&self, editions: &Value) {
        for edition in editions.as_array().into_iter().flatten() {
            self.fact(("edition", edition));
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

    // Only a scan from zero through actual host continuations can prove
    // exhaustion or count equal rows across pages. Never hash page boundaries
    // or private selectors: use the multiset of delivered records.
    fn membership(&self, scope: Membership, input: &Value, page: &Value, rows: &Value) {
        let Some(rows) = rows.as_array() else {
            return; // missing owner or a refused batch row
        };
        let offset = input["offset"].as_u64().unwrap_or(0);
        let hashes = rows.iter().map(digest).collect::<Vec<_>>();
        let mut state = self.0.lock().unwrap();
        let mut scan = state.pages.remove(&scope).unwrap_or_default();
        if offset == 0 {
            scan = Prefix::default();
        } else if scan.next != offset {
            // An overlapping or skipped page breaks this scan. It may still
            // teach a new fact, but cannot establish another occurrence.
            for hash in hashes {
                state.observe(digest((scope, hash, 1usize)));
            }
            return;
        }
        for hash in hashes {
            let count = scan.occurrences.entry(hash).or_default();
            *count += 1;
            state.observe(digest((scope, hash, *count)));
        }
        if let Some(next) = page["next_offset"].as_u64() {
            scan.next = next;
            state.pages.insert(scope, scan);
        } else {
            drop(state);
            self.fact(("complete", scope, scan.occurrences));
        }
    }

    fn neighborhood(&self, input: &Value, page: &Value) {
        if let Some(owner) = object_id(&input["id"]) {
            self.membership(Membership::Neighborhood(owner), input, page, &page["items"]);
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
            "read"
                | "search"
                | validation::LIST_DOCUMENTS
                | validation::SEARCH_DOCUMENTS
                | validation::VIEWPOINT_NAME
        ) {
            return;
        }
        let [rpi_agent::TextContentOrImage::Text(text)] = result.content.as_slice() else {
            return;
        };
        let Ok(mut value) = serde_json::from_str::<Value>(&text.text) else {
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
            validation::LIST_DOCUMENTS => self.document_editions(&value),
            validation::SEARCH_DOCUMENTS => {
                self.document_editions(&value["editions"]);
                for hit in value["hits"].as_array().into_iter().flatten() {
                    if let Some(passage) = hit.get("passage") {
                        record(passage);
                    }
                }
            }
            "inventory" => rows(&value["items"]),
            "exact" => rows(&value["candidates"]["items"]),
            validation::VIEWPOINT_NAME => {
                if let Some(viewer) = object_id(&args["viewpoint_id"])
                    && let Some(records) = value.get_mut("records").and_then(Value::as_array_mut)
                {
                    records.iter_mut().for_each(normalize_viewpoint);
                    let subject = object_id(&args["subject_id"]);
                    self.membership(
                        Membership::Viewpoint(viewer, subject),
                        args,
                        &value,
                        &value["records"],
                    );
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
    fn viewpoint_handles_in_authored_fields_are_still_evidence() {
        let mut property = json!({"kind":"property","subject":{"id":"a","handle":"actor:a"},
            "field":"handle","value":{"handle":"Captain"}});
        normalize_viewpoint(&mut property);
        assert_eq!(property["subject"], json!({"id":"a"}));
        assert_eq!(property["field"], "handle");
        assert_eq!(property["value"], json!({"handle":"Captain"}));
        let mut edge = json!({"kind":"relationship","source":{"id":"a","handle":"actor:a"},
            "target":{"id":"b","handle":"actor:b"},"metadata":{"handle":"Captain"}});
        normalize_viewpoint(&mut edge);
        assert_eq!(edge["source"], json!({"id":"a"}));
        assert_eq!(edge["target"], json!({"id":"b"}));
        assert_eq!(edge["metadata"], json!({"handle":"Captain"}));
    }

    #[test]
    fn complete_membership_ignores_order_and_page_boundaries_but_counts_occurrences() {
        let progress = Progress::default();
        let viewer = ObjectId::new_v4();
        let observe = |offset: usize, next: Option<usize>, rows: Value| {
            let reply = json!({"records":rows, "next_offset":next});
            progress.host_result(
                "viewpoint",
                &json!({"viewpoint_id":viewer, "offset":offset}),
                &rpi_agent::AgentToolResult::text(reply.to_string()),
                false,
            );
            progress.finish("viewpoint", false, 1).is_some()
        };
        assert!(!observe(0, Some(1), json!(["same"])));
        assert!(!observe(1, Some(2), json!(["same"])));
        assert!(!observe(2, None, json!(["other"])));
        assert!(observe(0, None, json!(["same", "other", "same"])));
        assert!(observe(0, Some(2), json!(["other", "same"])));
        assert!(observe(2, None, json!(["same"])));
    }

    #[test]
    fn pages_count_new_records_not_offsets_or_overlapping_results() {
        let progress = Progress::default();
        let viewer = ObjectId::new_v4();
        for (index, page) in [json!([1, 2]), json!([2, 3]), json!([3, 2])]
            .into_iter()
            .enumerate()
        {
            let reply = json!({"records":page, "next_offset":index + 2});
            progress.host_result(
                "viewpoint",
                &json!({"viewpoint_id":viewer, "offset":index}),
                &rpi_agent::AgentToolResult::text(reply.to_string()),
                false,
            );
            assert_eq!(progress.finish("viewpoint", false, 1).is_some(), index == 2);
        }
    }
}
