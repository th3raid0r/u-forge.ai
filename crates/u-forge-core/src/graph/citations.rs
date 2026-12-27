//! A handle addresses a node in one world. It is not part of the node's
//! editable metadata, revision digest or portable handoff.

use rusqlite::{Transaction, params};

fn slug(value: &str, fallback: &str) -> String {
    let mut slug = String::new();
    for word in value
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
    {
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word.to_lowercase());
    }
    if slug.is_empty() {
        slug.push_str(fallback);
    }
    slug
}

/// Allocate under the node writer's reservation. The base row remembers where
/// to resume for large groups of duplicates. A literal name such as "Port 2"
/// can occupy a generated suffix, so every spelling still competes on the PK.
pub(super) fn assign(
    tx: &Transaction<'_>,
    id: &str,
    object_type: &str,
    name: &str,
) -> rusqlite::Result<()> {
    if tx
        .prepare_cached("SELECT 1 FROM citation_handles WHERE node_id=?1")?
        .exists([id])?
    {
        return Ok(());
    }

    let base = format!("{}:{}", slug(object_type, "node"), slug(name, "unnamed"));
    let mut insert = tx.prepare_cached(
        "INSERT INTO citation_handles(handle, node_id) VALUES (?1, ?2)
         ON CONFLICT(handle) DO NOTHING",
    )?;
    let mut candidate = base.clone();
    while insert.execute(params![candidate, id])? == 0 {
        let suffix: i64 = tx.query_row(
            "UPDATE citation_handles SET next_suffix=next_suffix+1
             WHERE handle=?1 RETURNING next_suffix-1",
            [&base],
            |row| row.get(0),
        )?;
        candidate = format!("{base}-{suffix}");
    }
    Ok(())
}
