//! Recover entity IDs from the evidence already stored in a chat row. Never
//! search for a name or scan free text for UUIDs (chunks and operations use them too).
use super::ReceiptEvidence;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use u_forge_agent::ScriptSources;
use u_forge_core::ObjectId;

#[derive(Default)]
pub(crate) struct ToolEvidence {
    pub ids: Vec<ObjectId>,
    pub handles: HashMap<ObjectId, String>,
    pub receipts: Vec<ReceiptEvidence>,
    // None leaves the last map alone, Some(empty) explicitly clears it.
    pub sources: Option<Arc<ScriptSources>>,
}

pub(super) fn source_id(entry: &str) -> Option<ObjectId> {
    let (_, id) = entry.rsplit_once(": `")?;
    ObjectId::parse_str(id.strip_suffix('`')?).ok()
}

/// The exact suffix is shared by streaming, restored Markdown and link binding.
/// A cleared map or a nonmatching suffix must not hide any model prose.
pub(super) fn prose<'a>(text: &'a str, supplied: Option<&ScriptSources>) -> &'a str {
    let Some(map) = supplied else {
        return legacy_prose(text);
    };
    if let Some(body) = text.strip_suffix(&map.suffix) {
        return body;
    }

    // Older answers can list the same single-line entries in another order.
    // Check the whole map-sized suffix, not a heading in the prose or a label.
    const HEADER: &str = "\n\nScript sources:\n";
    if text.ends_with('`')
        && map.entries.len() > 1
        && let Some((body, tail)) =
            text.split_at_checked(text.len().saturating_sub(map.suffix.len()))
        && let Some(entries) = tail.strip_prefix(HEADER)
        && !map.entries.keys().any(|label| label.contains('\n'))
        && let Some(expected) = map.suffix.strip_prefix(HEADER)
        && entries.split('\n').collect::<HashSet<_>>()
            == expected.split('\n').collect::<HashSet<_>>()
    {
        return body;
    }
    text
}

/// Without a saved map, only hide an unambiguous, complete terminal list.
pub(super) fn legacy_prose(text: &str) -> &str {
    if !text.ends_with('`') {
        return text;
    }
    let Some((body, sources)) = text.split_once("\n\nScript sources:\n- ") else {
        return text;
    };
    let mut lines = sources.lines();
    let mut previous = lines.next().unwrap_or_default();
    for line in lines {
        if line.starts_with("- ") != source_id(previous).is_some() {
            return text;
        }
        previous = line;
    }
    if source_id(previous).is_some() {
        body
    } else {
        text
    }
}

pub(super) fn answer(
    text: &str,
    supplied: Option<&ScriptSources>,
    inline: &[String],
    mut resolve: impl FnMut(&str) -> Option<ObjectId>,
) -> Vec<ObjectId> {
    let mut body = prose(text, supplied);
    let mut script_ids = Vec::new();
    if body.len() < text.len() {
        if let Some(map) = supplied
            && text.ends_with(&map.suffix)
        {
            // Labels may themselves contain a list, UUIDs or symbolic markers.
            script_ids.extend(map.entries.values().copied());
        } else {
            script_ids.extend(text[body.len()..].lines().filter_map(source_id));
        }
    } else if supplied.is_none()
        && let Some((prefix, sources)) = text.rsplit_once("Script sources:\n")
        && (prefix.is_empty() || prefix.ends_with('\n'))
    {
        // Legacy incomplete lists remain readable. Recover explicit UUIDs
        // without treating ambiguous label text as symbolic citations.
        script_ids.extend(
            sources
                .lines()
                .map_while(|line| line.strip_prefix("- "))
                .filter_map(source_id),
        );
        if !script_ids.is_empty() {
            body = prefix
                .split_once("\n\nScript sources:\n- ")
                .map_or(prefix, |(before, _)| before);
        }
    }

    let mut ids = Vec::new();
    for marker in body.split('[').skip(1) {
        let Some((field, _)) = marker.split_once(']') else {
            continue;
        };
        if let Some(handle) = field.strip_prefix("cite: ")
            && let Some(id) = resolve(handle)
        {
            ids.push(id);
        } else if script_ids.is_empty()
            && let Some(raw) = field.strip_prefix("id: ")
        {
            push(&mut ids, raw);
        }
    }
    for url in inline {
        if let Some(handle) = url.strip_prefix("cite:")
            && let Some(id) = resolve(handle)
        {
            ids.push(id);
        } else if script_ids.is_empty()
            && let Some(raw) = url.strip_prefix("id:")
        {
            push(&mut ids, raw);
        }
    }
    ids.extend(script_ids);
    distinct(ids)
}

#[cfg(test)]
fn tool(name: &str, result: &str) -> Vec<ObjectId> {
    tool_evidence(name, result).ids
}

pub(super) fn tool_evidence(name: &str, result: &str) -> ToolEvidence {
    let mut evidence = ToolEvidence::default();
    let mut ids = Vec::new();
    match name {
        "run_js" => {
            if let Ok(envelope) = serde_json::from_str::<Value>(result) {
                if let Some(value) = envelope["value"].as_str() {
                    // The producer skips unrelated fields. A deep return value can
                    // exceed Value's recursion limit without invalidating sourceIds.
                    if envelope.get("error").is_none() {
                        evidence.sources = u_forge_agent::script_sources(value).map(Arc::new);
                    }
                    if let Ok(data) = serde_json::from_str::<Value>(value) {
                        records(&data, &mut ids);
                    } else if let Some(sources) = &evidence.sources {
                        ids.extend(sources.entries.values().copied());
                    } else {
                        search(value, &mut ids, None);
                    }
                }
                // A failed program can still have committed edits.
                if let Some(committed) = envelope["committed"].as_array() {
                    for entry in committed {
                        let mut targets = Vec::new();
                        records(entry, &mut targets);
                        ids.extend_from_slice(&targets);
                        evidence.receipts.push(ReceiptEvidence {
                            operation: entry["operation_id"]
                                .as_str()
                                .and_then(|id| id.parse().ok()),
                            replayed: entry["replayed"].as_bool(),
                            ids: targets,
                        });
                    }
                }
            }
        }
        "viewpoint" => {
            if let Ok(page) = serde_json::from_str::<Value>(result) {
                records(&page["records"], &mut ids);
                for record in page["records"].as_array().into_iter().flatten() {
                    for key in ["subject", "source", "target", "sender", "recipient"] {
                        let identity = &record[key];
                        if let Some(handle) = identity["handle"].as_str()
                            && let Some(id) = identity["id"]
                                .as_str()
                                .and_then(|s| ObjectId::parse_str(s).ok())
                        {
                            evidence.handles.insert(id, handle.to_owned());
                        }
                    }
                }
            }
        }
        "search_fts" | "search_semantic" | "search_hybrid" => {
            search(result, &mut ids, Some(&mut evidence.handles))
        }
        "upsert_node" | "upsert_edge" => {
            receipt(name, result, &mut ids);
            if let Some((header, _)) = result
                .strip_prefix("Committed ")
                .and_then(|s| s.split_once(". "))
            {
                let operation = header.strip_suffix(" (replay)");
                evidence.receipts.push(ReceiptEvidence {
                    operation: operation.unwrap_or(header).parse().ok(),
                    replayed: Some(operation.is_some()),
                    ids: ids.clone(),
                });
            }
        }
        _ => {}
    }
    evidence.ids = distinct(ids);
    evidence
}

// Ordinary mutation summaries are text. Only the committed target fields are
// identities, not the operation ID or the list of affected index documents.
fn receipt(name: &str, text: &str, ids: &mut Vec<ObjectId>) {
    if !text.starts_with("Committed ") {
        return;
    }
    if name == "upsert_node" {
        if let Some((_, rest)) = text.rsplit_once(". node_id: ")
            && let Some((id, _)) = rest.split_once(". Fields:")
        {
            push(ids, id);
        }
    } else if text.contains(" (replay). node_id: ") {
        if let Some((_, edge)) = text.split_once(" Edge: ")
            && let Some((from, rest)) = edge.split_once(" -[")
            && let Some((_, to)) = rest.rsplit_once("]-> ")
        {
            push(ids, from);
            push(ids, to.split('.').next().unwrap_or_default());
        }
    } else if let Some((_, rest)) = text.rsplit_once(". source: ")
        && let Some((from, to)) = rest.split_once(", target: ")
    {
        push(ids, from);
        push(ids, to.split('.').next().unwrap_or_default());
    }
}

fn search(
    text: &str,
    ids: &mut Vec<ObjectId>,
    mut handles: Option<&mut HashMap<ObjectId, String>>,
) {
    let Some((label, query_and_hits)) = text.split_once(" search results for \"") else {
        return;
    };
    if !matches!(
        label,
        "FTS"
            | "Semantic"
            | "Hybrid"
            | "FTS (keyword-only fallback: chat holds the serving slot; semantic and rerank not run)"
    ) {
        return;
    }
    // A query is reproduced verbatim, including blank lines. Only the
    // count-bearing end of the header separates it from the ranked hits.
    let Some((count, body)) =
        query_and_hits
            .match_indices(" nodes):\n\n")
            .find_map(|(end, suffix)| {
                let (_, count) = query_and_hits[..end].rsplit_once("\" (")?;
                Some((
                    count.parse::<usize>().ok()?,
                    &query_and_hits[end + suffix.len()..],
                ))
            })
    else {
        return;
    };

    // Evidence can contain newlines and even quoted search hits. Only accept
    // result headers at block boundaries, and never guess between duplicate ranks.
    let mut hits = std::collections::BTreeMap::new();
    for block in body.split("\n\n") {
        if let Some(line) = block.trim_start_matches('\n').lines().next()
            && let Some((rank, hit)) = line.strip_prefix('[').and_then(|s| s.split_once("] "))
            && let Ok(rank) = rank.parse::<usize>()
            && (1..=count).contains(&rank)
            && let Some((_, tail)) = hit.rsplit_once(") [id: ")
            && let Some((raw, rest)) = tail.split_once(']')
        {
            hits.entry(rank)
                .and_modify(|id| *id = None)
                .or_insert(Some((raw, rest)));
        }
    }
    for (raw, rest) in hits.into_values().flatten() {
        let Ok(id) = ObjectId::parse_str(raw) else {
            continue;
        };
        ids.push(id);
        if let Some(pins) = handles.as_deref_mut()
            && let Some((handle, _)) = rest
                .strip_prefix(" [cite: ")
                .and_then(|s| s.split_once(']'))
        {
            pins.insert(id, handle.to_owned());
        }
    }
}

// Scripts can wrap graph replies in their own arrays and named objects. Treat
// authored fields and item data as opaque, not additional graph records.
fn records(data: &Value, ids: &mut Vec<ObjectId>) {
    match data {
        Value::String(text) => search(text, ids, None),
        Value::Array(rows) => rows.iter().for_each(|row| records(row, ids)),
        Value::Object(fields) => {
            for (key, value) in fields {
                match key.as_str() {
                    "sourceIds" => {
                        if let Some(sources) = value.as_object() {
                            for id in sources.values().filter_map(Value::as_str) {
                                push(ids, id);
                            }
                        }
                    }
                    _ if entity_field(data, key) => {
                        if let Some(id) = value.as_str() {
                            push(ids, id);
                        }
                    }
                    "value" if fields.contains_key("anchor") || data["kind"] == "property" => {}
                    "message" if data["kind"] == "speech" => {}
                    "properties" if fields.contains_key("id") => {}
                    "metadata"
                        if fields.contains_key("edge_type") || data["kind"] == "relationship" => {}
                    "anchor" | "key" => {}
                    _ => records(value, ids),
                }
            }
        }
        _ => {}
    }
}

fn entity_field(record: &Value, field: &str) -> bool {
    match field {
        "id" => ["name", "object_type", "anchor", "outcome"]
            .iter()
            .any(|k| record.get(k).is_some()),
        "node_id" => true,
        "from" | "to" => record["edge_type"].is_string(),
        // The built-in graph.related example returns this compact join.
        "actor" | "target" => {
            record["actor"].is_string() && record["target"].is_string() && record["key"].is_string()
        }
        _ => false,
    }
}

fn push(ids: &mut Vec<ObjectId>, raw: &str) {
    if let Ok(id) = ObjectId::parse_str(raw) {
        ids.push(id);
    }
}

fn distinct(mut ids: Vec<ObjectId>) -> Vec<ObjectId> {
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(*id));
    ids
}

#[cfg(test)]
mod tests {
    use super::legacy_prose as prose;
    use super::*;
    use serde_json::json;

    fn answer(text: &str) -> Vec<ObjectId> {
        super::answer(text, None, &[], |_| None)
    }

    #[test]
    fn only_explicit_answer_citations_are_targets() {
        let id = ObjectId::new_v4();
        let other = ObjectId::new_v4();
        assert!(answer(&format!("Siv · {id} · toll · [id: 0000…]")).is_empty());
        assert_eq!(answer(&format!("Place [id: {id}]")), [id]);
        let cited = format!("Siv [id: {other}]\n\nScript sources:\n- Siv: `{id}`\n- Toll: `toll`");
        assert_eq!(answer(&cited), [id]);
        assert_eq!(prose(&cited), cited);
        let malformed = format!("Keep this\n\nScript sources:\n- Toll: `toll`\n- Siv: `{id}`");
        assert_eq!(prose(&malformed), malformed);
        assert_eq!(answer(&malformed), [id]);
        let body = format!("Keep `{other}` and [id: {id}]");
        let complete = format!("{body}\n\nScript sources:\n- A: B: `{id}`\n- C: `{other}`");
        assert_eq!(prose(&complete), body);
        let wrapped = format!("{body}\n\nScript sources:\n- River\nGate: `{id}`\n- Siv: `{other}`");
        assert_eq!(prose(&wrapped), body);
        assert_eq!(answer(&wrapped), [id, other]);
        let label =
            format!("Pier\n\nScript sources:\n- [cite: place:gate] Script sources:\nGate: `{id}`");
        assert_eq!(
            super::answer(&label, None, &[], |_| panic!("script label")),
            [id]
        );
        let continued = format!("{complete}\nMore about `{id}`");
        assert_eq!(prose(&continued), continued);
    }

    #[test]
    fn ordinary_headings_do_not_end_symbolic_prose() {
        let pier = ObjectId::new_v4();
        for heading in [
            "JavaScript sources:\n",
            "Script sources:\n",
            "Script sources:\n- ",
        ] {
            let text = format!("{heading}Pier [cite: place:pier]");
            assert_eq!(prose(&text), text);
            assert_eq!(
                super::answer(&text, None, &[], |s| (s == "place:pier").then_some(pier)),
                [pier]
            );
        }
    }

    #[test]
    fn absent_or_mismatched_maps_leave_ambiguous_text_visible() {
        let gate = ObjectId::new_v4();
        let text = format!(
            "Both.\n\nScript sources:\n- Pier [cite: place:pier]\n\nScript sources:\n- Gate: `{gate}`"
        );
        assert_eq!(super::prose(&text, None), text);
        for ids in [
            json!({}),
            json!({"Other":gate}),
            json!({"Gate":ObjectId::new_v4()}),
        ] {
            let supplied =
                u_forge_agent::script_sources(&json!({"sourceIds":ids}).to_string()).unwrap();
            assert_eq!(super::prose(&text, Some(&supplied)), text);
        }
    }

    #[test]
    fn nested_source_headings_never_make_labels_into_answer_links() {
        let gate = ObjectId::new_v4();
        let pier = ObjectId::new_v4();
        let text = format!(
            "Pier [cite: place:pier]\n\nScript sources:\n- Gate [cite: place:other]\n\nScript sources:\n- North: `{gate}`"
        );
        assert_eq!(prose(&text), text, "ambiguous legacy prose stays visible");
        assert_eq!(
            super::answer(&text, None, &[], |handle| {
                assert_eq!(handle, "place:pier");
                Some(pier)
            }),
            [pier, gate]
        );
    }

    #[test]
    fn script_links_follow_records_and_commits_not_local_keys_or_payloads() {
        let [a, b, unrelated] = std::array::from_fn(|_| ObjectId::new_v4());
        let data = json!([
            {"id":a,"name":"Siv","properties":{"id":unrelated}},
            {"id":a,"anchor":{"key":unrelated},"value":{"id":unrelated}},
            {"items":[{"edge_type":"targets","from":a,"to":b,"metadata":{"id":unrelated}}]},
            {"actor":a,"key":"toll","target":b},
            {"candidates":{"items":[{"id":a,"object_type":"actor"}]}}
        ]);
        let script = json!({"value":data.to_string(),"committed":[],"refused":[]});
        assert_eq!(tool("run_js", &script.to_string()), [a, b]);
        let failed = json!({"error":"failed","committed":[{
            "operation_id":unrelated,"node_id":a,"edges":[{"from":a,"to":b,"edge_type":"targets"}]
        }],"refused":[2]});
        let ids = tool("run_js", &failed.to_string());
        assert!(ids.contains(&a) && ids.contains(&b) && ids.len() == 2);
        let keys = json!({"value":json!([{"id":unrelated}]).to_string()});
        assert!(tool("run_js", &keys.to_string()).is_empty());
        assert!(tool("run_js", &format!("{{\"value\":\"{unrelated}\"}}")).is_empty());
    }

    #[test]
    fn native_results_distinguish_entities_from_other_uuids() {
        let [a, b, unrelated] = std::array::from_fn(|_| ObjectId::new_v4());
        let page = json!({"records":[{"kind":"speech","sender":{"id":a,"name":"A"},"recipient":{"id":b,"name":"B"},"message":unrelated}]});
        let ids = tool("viewpoint", &page.to_string());
        assert!(ids.contains(&a) && ids.contains(&b) && ids.len() == 2);
        let search = format!(
            "FTS search results for \"x\" (1 nodes):\n\n[1] Siv (actor) [id: {a}]\n  Chunk: {unrelated}\n  Matched content: [id: {unrelated}]"
        );
        assert_eq!(tool("search_fts", &search), [a]);
        for label in [
            "FTS",
            "Hybrid",
            "Semantic",
            "FTS (keyword-only fallback: chat holds the serving slot; semantic and rerank not run)",
        ] {
            let multiline = format!(
                "{label} search results for \"Echo\n\nNorth\" (1 nodes):\n\n[1] Siv (actor) [id: {a}] [cite: actor:siv]"
            );
            assert_eq!(
                tool_evidence("search_fts", &multiline).handles[&a],
                "actor:siv"
            );
        }
        assert_eq!(tool("run_js", &json!({"value":search}).to_string()), [a]);
        let quoted = format!("{search}\n[2] Other (actor) [id: {unrelated}]");
        assert_eq!(tool("search_fts", &quoted), [a]);
        let multiple = format!(
            "{}\n\n\n[2] River Gate (place) [id: {b}]\n",
            search.replace("(1 nodes)", "(2 nodes)")
        );
        assert_eq!(tool("search_fts", &multiple), [a, b]);
        let second = format!(
            "Hybrid search results for \"y\" (1 nodes):\n\n[1] River Gate (place) [id: {b}] — score: 0.9000 FTS\n"
        );
        let combined = json!({"value":json!([{"value":quoted}, second]).to_string()});
        assert_eq!(tool("run_js", &combined.to_string()), [a, b]);
        let property =
            json!({"records":[{"kind":"property","subject":{"id":b,"name":"B"},"value":search}]});
        assert_eq!(tool("viewpoint", &property.to_string()), [b]);
        let summary = format!(
            "Committed {unrelated}. Created node \"Siv\" (actor). node_id: {a}. Fields: /name"
        );
        assert_eq!(tool("upsert_node", &summary), [a]);
        let edge = format!(
            "Committed {unrelated}. Edge upserted: A -[targets]-> B (weight: 1.00). source: {a}, target: {b}."
        );
        assert_eq!(tool("upsert_edge", &edge), [a, b]);
        let replay =
            format!("Committed {unrelated} (replay). node_id: {a}.  Edge: {a} -[targets]-> {b}.");
        assert_eq!(tool("upsert_edge", &replay), [a, b]);
    }
}
