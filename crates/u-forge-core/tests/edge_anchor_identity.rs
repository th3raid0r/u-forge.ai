use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::json;
use u_forge_core::{
    Edge, EdgeEdit, EdgeKey, EdgeType, EditError, KnowledgeGraph, ObjectMetadata,
    queue::CancellationToken,
};

#[test]
fn objective_metadata_cannot_distinguish_parallel_graph_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    // No schema is loaded: isolate identity from the separate problem of
    // declaring and validating anchors in a governed world.
    let mut actor = ObjectMetadata::new("actor".into(), "Siv".into());
    actor.properties["objectives"] = json!([
        {"key": "toll-exemption", "aim": "Exempt bread boats"},
        {"key": "winter-supply", "aim": "Secure winter supplies"}
    ]);
    let actor_id = graph.add_object(actor)?;
    let event = graph.add_object(ObjectMetadata::new(
        "event".into(),
        "The second seal".into(),
    ))?;
    let completes = |key: &str| {
        Edge::new(event, actor_id, EdgeType::new("completes"))
            .with_metadata("objective".into(), key.into())
    };
    let first = completes("toll-exemption");
    let second = completes("winter-supply");

    let key = EdgeKey::from(&first);
    let token = CancellationToken::new();
    let mut edit = graph.begin_patch(event)?;
    edit.edges
        .extend([EdgeEdit::Put(first), EdgeEdit::Put(second.clone())]);

    // The desired assertion is a successful commit with two edges. Today the
    // edit is rejected before either edge can be written.
    assert!(matches!(
        graph.commit_edit(&edit, &token),
        Err(EditError::InvalidOperation(conflict)) if conflict == key
    ));
    assert!(graph.get_relationships(event)?.is_empty());

    // Separate edits do not help: the second is an update to the first key.
    edit.edges.pop();
    let mut edit = graph.commit_edit(&edit, &token)?.committed.patch();
    edit.edges.push(EdgeEdit::Put(second.clone()));
    graph.commit_edit(&edit, &token)?;
    drop(graph);

    let graph = KnowledgeGraph::new(dir.path())?;
    assert_eq!(graph.get_relationships(event)?, vec![second.clone()]);
    assert_eq!(graph.get_relationships(actor_id)?, vec![second]);
    Ok(())
}

// A disposable SQLite model of the proposed key, NOT the world catalog or a
// migration. Only one collection (objectives) is needed for the experiment.
type Endpoint<'a> = (i64, &'a str); // owner, objective key (empty for the owner itself)
type ProbeEdge = (i64, String, i64, String, String);

fn insert_probe_edge(
    db: &Connection,
    from: Endpoint<'_>,
    to: Endpoint<'_>,
    label: &str,
) -> Result<usize> {
    Ok(db.execute(
        "INSERT INTO edge
         SELECT ?1, ?2, ?3, ?4, ?5
         WHERE EXISTS (SELECT 1 FROM owner WHERE id = ?1 AND (?2 = '' OR
             1 = (SELECT count(*) FROM json_each(objectives) WHERE value->>'key' = ?2)))
           AND EXISTS (SELECT 1 FROM owner WHERE id = ?3 AND (?4 = '' OR
             1 = (SELECT count(*) FROM json_each(objectives) WHERE value->>'key' = ?4)))",
        params![from.0, from.1, to.0, to.1, label],
    )?)
}

fn probe_incident(db: &Connection, endpoint: Endpoint<'_>) -> Result<Vec<ProbeEdge>> {
    let mut stmt = db.prepare(
        "SELECT src, src_key, dst, dst_key, label FROM edge
         WHERE (src, src_key) = (?1, ?2) OR (dst, dst_key) = (?1, ?2)
         ORDER BY src, src_key, dst, dst_key, label",
    )?;
    let rows = stmt.query_map(params![endpoint.0, endpoint.1], |row| {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn probe_aim(db: &Connection, (owner, key): Endpoint<'_>) -> Result<String> {
    Ok(db.query_row(
        "SELECT value->>'aim' FROM owner, json_each(objectives)
         WHERE owner.id = ?1 AND value->>'key' = ?2",
        params![owner, key],
        |row| row.get(0),
    )?)
}

#[test]
fn owner_local_key_probe_survives_reorder_rename_and_reopen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("key-probe.sqlite");
    let db = Connection::open(&path)?;
    db.execute_batch(
        r#"
        PRAGMA foreign_keys = ON;
        CREATE TABLE owner (id INTEGER PRIMARY KEY, name TEXT NOT NULL, objectives TEXT NOT NULL);
        CREATE TABLE edge (
            src INTEGER NOT NULL REFERENCES owner(id), src_key TEXT NOT NULL,
            dst INTEGER NOT NULL REFERENCES owner(id), dst_key TEXT NOT NULL,
            label TEXT NOT NULL, PRIMARY KEY (src, src_key, dst, dst_key, label)
        );
        INSERT INTO owner VALUES
            (1, 'The second seal', '[]'),
            (2, 'Siv', '[{"key":"toll-exemption","aim":"Exempt bread boats"},{"key":"winter-supply","aim":"Secure winter supplies"}]'),
            (3, 'Orra', '[{"key":"toll-exemption","aim":"Exempt bread boats"}]'),
            (4, 'Eel Gate', '[]'),
            (5, 'Invalid actor', '[{"key":"duplicate"},{"key":"duplicate"}]');
        "#,
    )?;
    let (seal, siv, orra, gate) = (
        (1, ""),
        (2, "toll-exemption"),
        (3, "toll-exemption"),
        (4, ""),
    );
    let (winter, siv_node) = ((2, "winter-supply"), (2, ""));
    for (from, to, label) in [
        (seal, siv, "completes"),
        (seal, winter, "completes"),
        (seal, siv_node, "completes"),
        (siv, gate, "targets"),
        (orra, gate, "targets"),
    ] {
        assert_eq!(insert_probe_edge(&db, from, to, label)?, 1);
    }
    assert_eq!(
        insert_probe_edge(&db, seal, (2, "missing"), "completes")?,
        0
    );
    assert_eq!(
        insert_probe_edge(&db, (5, "duplicate"), gate, "targets")?,
        0
    );
    assert_eq!(probe_aim(&db, siv)?, probe_aim(&db, orra)?);
    db.execute_batch(
        r#"UPDATE owner SET name = 'Siv of Eel Gate', objectives =
        '[{"key":"winter-supply","aim":"Secure winter supplies"},{"key":"toll-exemption","aim":"End the toll"}]'
        WHERE id = 2;"#,
    )?;
    drop(db);

    let db = Connection::open(&path)?;
    assert_eq!(probe_aim(&db, siv)?, "End the toll");
    assert_eq!(probe_aim(&db, orra)?, "Exempt bread boats");
    let edge = |(src, src_key): Endpoint<'_>, (dst, dst_key): Endpoint<'_>, label: &str| {
        (
            src,
            src_key.to_owned(),
            dst,
            dst_key.to_owned(),
            label.to_owned(),
        )
    };
    let completion = edge(seal, siv, "completes");
    let owner_edge = edge(seal, siv_node, "completes");
    let winter_edge = edge(seal, winter, "completes");
    let siv_target = edge(siv, gate, "targets");
    let orra_target = edge(orra, gate, "targets");
    assert_eq!(
        probe_incident(&db, seal)?,
        [owner_edge.clone(), completion.clone(), winter_edge.clone()]
    );
    assert_eq!(probe_incident(&db, siv)?, [completion, siv_target.clone()]);
    assert_eq!(
        probe_incident(&db, orra)?,
        std::slice::from_ref(&orra_target)
    );
    assert_eq!(probe_incident(&db, gate)?, [siv_target, orra_target]);
    assert_eq!(
        probe_incident(&db, winter)?,
        std::slice::from_ref(&winter_edge)
    );

    assert_eq!(
        db.execute(
            "DELETE FROM edge WHERE (src, src_key, dst, dst_key, label) = (?1, ?2, ?3, ?4, ?5)",
            params![seal.0, seal.1, siv.0, siv.1, "completes"],
        )?,
        1
    );
    assert_eq!(probe_incident(&db, seal)?, [owner_edge, winter_edge]);
    Ok(())
}
