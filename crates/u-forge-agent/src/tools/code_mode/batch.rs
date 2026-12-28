//! A single host start, one owner in memory at a time. No snapshot across reads.
use super::{EdgeInput, Versioned, encode};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use u_forge_core::{
    Edge, KnowledgeGraph, ObjectId,
    graph::read::{PAGE_SIZE, Page},
    queue::CancellationToken,
};

#[derive(Serialize)]
pub(super) struct Selection {
    name: String,
    object_type: String,
    schema_name: Option<String>,
    properties: Value,
}

pub(super) fn node(
    graph: &KnowledgeGraph,
    id: ObjectId,
    properties: &BTreeSet<String>,
) -> Result<Option<Selection>, &'static str> {
    let Some(mut fact) = graph.get_object(id).map_err(|_| "node read failed")? else {
        return Ok(None);
    };
    fact.properties
        .as_object_mut()
        .ok_or("invalid node properties")?
        .retain(|key, _| properties.contains(key));
    Ok(Some(Selection {
        name: fact.name,
        object_type: fact.object_type,
        schema_name: fact.schema_name,
        properties: fact.properties,
    }))
}

// Share the single-owner versioning and paging path (including both selectors).
pub(super) fn edges(
    graph: &KnowledgeGraph,
    id: ObjectId,
    offset: usize,
) -> Result<Option<Page<Versioned<Edge>>>, &'static str> {
    let Some(page) = graph
        .incident_edges(id, offset)
        .map_err(|_| "edge read failed")?
    else {
        return Ok(None);
    };
    encode(&page)?;
    let items = page
        .items
        .into_iter()
        .map(|fact| {
            let version = fact.revision_digest().map_err(|_| "edge version failed")?;
            Ok(Versioned { fact, version })
        })
        .collect::<Result<Vec<_>, &'static str>>()?;
    Ok(Some(Page {
        items,
        next_offset: page.next_offset,
    }))
}

#[derive(Serialize)]
struct Row<T> {
    id: ObjectId,
    value: T,
}

pub(super) fn read<T: Serialize>(
    cancel: &CancellationToken,
    inputs: impl IntoIterator<Item = EdgeInput>,
    fetch: impl Fn(ObjectId, usize) -> Result<T, &'static str>,
) -> Result<String, &'static str> {
    // Keep the existing 1 MiB escaped-row budget, reserving room for
    // framing and an error per input even when an early row is too large.
    const BATCH_BYTES: usize = 1 << 20;
    let mut remaining = BATCH_BYTES - 256 * (PAGE_SIZE + 1);
    let mut reply = String::from("[");
    for EdgeInput { id, offset } in inputs {
        cancel.check_cancelled().map_err(|_| "cancelled")?;
        let id = ObjectId::parse_str(&id).ok();
        let row = id.ok_or("invalid UUID").and_then(|id| {
            let value = fetch(id, offset)?;
            let text = encode(&Row { id, value })?;
            let bytes = encode(&text)?.len();
            remaining = remaining
                .checked_sub(bytes)
                .ok_or("Batch full; read this input separately")?;
            Ok(text)
        });
        if reply.len() > 1 {
            reply.push(',');
        }
        match row {
            Ok(text) => reply.push_str(&text),
            Err(error) => reply.push_str(&json!({"id": id, "error": error}).to_string()),
        }
    }
    reply.push(']');
    Ok(reply)
}
