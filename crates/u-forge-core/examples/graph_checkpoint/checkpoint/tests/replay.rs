use super::*;
use location_world::{VAULT, WARDEN};
use u_forge_core::{EdgeEdit, EditError, MutationRun, queue::CancellationToken};

#[path = "../../../../tests/support/location_world.rs"]
mod location_world;

#[tokio::test]
async fn restored_resolution_replays_without_rewriting_or_claiming_search_is_ready() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("world");
    let checkpoint = root.path().join("checkpoint");
    let restored = root.path().join("restored");
    let graph = location_world::world(&world, Some("Windport"), Some("Windport")).await?;
    let warden = graph.find_by_name("npc", WARDEN)?[0].id;
    let vault = graph.find_by_name("location", VAULT)?[0].id;
    let old = graph.get_relationships(warden)?.remove(0);
    let token = CancellationToken::new();
    graph.refresh_search(&token)?;
    assert!(!graph.search_pending()?);
    let authored = graph.add_text_chunks(vec![
        (
            warden,
            "Private note:\nkeep the key.".into(),
            ChunkType::UserNote,
        ),
        (
            warden,
            "Warden of Windport — still.".into(),
            ChunkType::Description,
        ),
    ])?;
    let notes = graph
        .get_text_chunks(warden)?
        .into_iter()
        .filter(|chunk| authored.contains(&chunk.id))
        .collect::<Vec<_>>();
    assert_eq!(notes.len(), 2);

    // Explicit user confirmation at the graph boundary, not an inferred tool permission.
    let binding = graph.begin_mutation_run(Some(warden), true)?;
    let saved_turn = serde_json::to_vec(&binding)?;
    let request =
        |turn: &MutationRun, target| turn.request(0, "resolve_location", (warden, target));
    let edge = Edge::new(warden, vault, EdgeType::new("located_in"));
    let mut edit = graph.begin_patch(warden)?;
    edit.confirm_field("located_in", Some(vault));
    edit.edges.push(EdgeEdit::Remove((&old).into()));
    edit.edges.push(EdgeEdit::Put(edge.clone()));
    let receipt = graph.commit_mutation(&request(&binding, vault)?, &edit, &token)?;
    assert!(receipt.publication.is_some());
    let operation = receipt.operation_id;
    drop(receipt); // Lost reply; only the host's original turn survives outside the checkpoint.
    let interrupted = CancellationToken::new();
    interrupted.cancel();
    assert!(graph.refresh_search(&interrupted).is_err());
    assert!(graph.search_pending()?);
    let query = "\"Reed located_in Copper Vault\"";
    assert!(graph.search_chunks_fts(query, 10)?.is_empty());
    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    drop(graph);

    let graph = run(Action::Restore, &checkpoint, &restored, || Ok(()))?.open(&restored)?;
    assert!(graph.search_pending()?);
    let binding = serde_json::from_slice(&saved_turn)?;
    let retry = request(&binding, vault)?;
    let mut changes = graph.subscribe_changes();
    // A restarted host can retrieve the outcome before reconstructing any edit.
    let saved = graph.lookup_mutation(&retry)?.expect("restored receipt");
    assert_eq!(saved.operation_id, operation);
    assert!(saved.publication.is_none());
    // Even an in-flight writer carrying the stale patch must see the same outcome.
    let replay = graph.commit_mutation(&retry, &edit, &token)?;
    assert_eq!(replay.operation_id, operation);
    assert_eq!(replay.node, warden);
    assert_eq!(replay.edges, vec![(&old).into(), (&edge).into()]);
    assert!(replay.publication.is_none());
    assert!(matches!(
        graph.lookup_mutation(&request(&binding, old.to)?),
        Err(EditError::RequestConflict(id)) if id == operation
    ));
    assert!(matches!(
        changes.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    assert!(graph.search_pending()?);
    assert!(graph.search_chunks_fts(query, 10)?.is_empty());
    assert_eq!(graph.get_all_edges()?, vec![edge]);
    let node = graph.get_object(warden)?.unwrap();
    assert_eq!(node.properties["role"], "Warden of Windport");
    assert!(node.properties.get("currentLocation").is_none());
    let archive: Value = serde_json::from_str(
        node.properties["originalLocationEvidence"]
            .as_str()
            .unwrap(),
    )?;
    assert_eq!(archive, json!({"text":"Windport", "originalEdges":[old]}));

    graph.refresh_search(&token)?;
    assert!(!graph.search_pending()?);
    assert_eq!(graph.refresh_search(&token)?, 0);
    let hits = graph.search_chunks_fts(query, 10)?;
    assert_eq!(hits.len(), 2);
    let citation =
        format!("/relationships/located_in/{warden}/{vault}: {WARDEN} located_in {VAULT}");
    for owner in [warden, vault] {
        let (id, _, text) = hits.iter().find(|hit| hit.1 == owner).unwrap();
        assert_eq!(text.matches(&citation).count(), 1);
        assert!(
            graph
                .get_text_chunks(owner)?
                .iter()
                .any(|chunk| chunk.id == *id && chunk.content == *text)
        );
    }
    let chunks = graph.get_text_chunks(warden)?;
    for note in notes {
        let saved = chunks.iter().find(|chunk| chunk.id == note.id).unwrap();
        assert_eq!(json!(saved), json!(note));
    }

    // Exchange must point at the same UUIDs, not the archived location text.
    let export = root.path().join("export.jsonl");
    assert_eq!(
        u_forge_core::ingest::export_json_data(&graph, &export)?,
        (3, 1)
    );
    let data = fs::read_to_string(export)?;
    let relationship: Value = serde_json::from_str(data.lines().last().unwrap())?;
    assert_eq!(
        relationship,
        json!({
            "entitytype":"edge", "from":warden, "to":vault, "edgeType":"located_in"
        })
    );
    Ok(())
}
