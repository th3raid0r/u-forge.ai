use anyhow::Result;
use serde_json::json;
use std::path::Path;
use u_forge_core::{
    Edge, EdgeAnchor, EdgeEdit, EdgeKey, EdgeType, GraphMutation, KnowledgeGraph, ObjectMetadata,
    SchemaIngestion,
    graph::viewpoint::{Availability, Basis, ContextRecord, Cue},
    queue::CancellationToken,
};
use u_forge_graph_view::viewpoint::Viewpoint;

// Compare both directions of the contract: no missing explanations and
// nothing grey in a subject read. Speech has deliberately lost its selector.
fn compare(graph: &KnowledgeGraph, view: &Viewpoint) -> Result<()> {
    let visible = |cue: Cue| cue.availability != Availability::Unavailable;
    for (&id, node) in &view.nodes {
        let mut expected = Vec::new();
        if visible(node.cue.identity) {
            expected.push(ContextRecord::Identity {
                subject: (&node.object).into(),
                cue: node.cue.identity,
            });
        }
        for (field, &cue) in &node.cue.properties {
            if visible(cue) {
                expected.push(ContextRecord::Property {
                    subject: (&node.object).into(),
                    field: field.clone(),
                    value: node.object.properties[field].clone(),
                    cue,
                });
            }
        }
        for key in &node.incident {
            let link = &view.links[key];
            let source = &view.nodes[&key.from].object;
            let target = &view.nodes[&key.to].object;
            if visible(link.cue.row) {
                expected.push(ContextRecord::Relationship {
                    source: source.into(),
                    target: target.into(),
                    key: key.clone(),
                    metadata: link.edge.metadata.clone().into_iter().collect(),
                    cue: link.cue.row,
                });
            }
            if let Some(speech) = &link.speech {
                expected.push(ContextRecord::Speech {
                    sender: source.into(),
                    recipient: target.into(),
                    message: speech.message.clone(),
                    when: speech.when.clone(),
                    cue: link.cue.speech.unwrap(),
                });
            }
        }
        let page = graph.viewpoint(Some(view.id), Some(id), 0, 100)?;
        assert_eq!(page.next_offset, None);
        for fact in page.records {
            let index = expected
                .iter()
                .position(|f| f == &fact)
                .expect("missing canvas explanation");
            expected.swap_remove(index);
        }
        assert!(expected.is_empty(), "{expected:?}");
    }
    Ok(())
}

#[test]
fn same_name_siblings_and_unlink_match_subject_reads() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let schema = SchemaIngestion::load_schemas_from_directory(
        Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/drafts/sine-nomine/proposal/schemas"
        )),
        "imported_schemas",
        "1",
    )?;
    let token = CancellationToken::new();
    graph.activate_schemas(&graph.preview_imported_schemas(schema)?, &token)?;
    let mut n = ObjectMetadata::new("actor".into(), "Mara".into());
    n.properties = json!({"role":"miller","secrets":[
        {"id":"entrance","title":"Tunnel entrance","fact":"The third floorboard lifts a latch leading to the west bank."},
        {"id":"password","title":"Passphrase","fact":"Nine crows."}
    ]});
    let mara = graph.add_object(n)?;
    let add = |name: &str| graph.add_object(ObjectMetadata::new("actor".into(), name.into()));
    let ivo = add("Ivo")?;
    let stranger = add("Ivo")?;
    let tip = Edge::new(mara, ivo, EdgeType::new("shared_with"))
        .with_from_anchor(EdgeAnchor::new("secrets", "entrance"))
        .with_metadata(
            "message".into(),
            "Look beneath the mill’s third floorboard.".into(),
        )
        .with_metadata("when".into(), "During the siege.".into());
    let key = EdgeKey::from(&tip);
    graph.apply_mutation(GraphMutation::UpsertEdge(tip.clone()))?;
    let check = || -> Result<()> {
        for id in [ivo, stranger, mara] {
            compare(&graph, &Viewpoint::read(&graph, id)?)?;
        }
        Ok(())
    };
    check()?;
    let view = Viewpoint::read(&graph, ivo)?;
    assert_eq!(view.nodes[&mara].cue.strongest.basis, Basis::Disclosure);
    assert_eq!(
        view.nodes[&mara].cue.properties["role"].basis,
        Basis::Public
    );
    assert_eq!(
        view.nodes[&mara].cue.properties["secrets"].basis,
        Basis::Private
    );
    assert_eq!(view.links[&key].cue.row.basis, Basis::Private);
    assert!(view.links[&key].speech.is_some());
    assert!(
        Viewpoint::read(&graph, stranger)?.links[&key]
            .speech
            .is_none()
    );
    let mut unlink = graph.begin_patch(ivo)?;
    unlink.edges.push(EdgeEdit::Remove(key.clone()));
    graph.commit_edit(&unlink, &token)?;
    check()?;
    assert_eq!(
        Viewpoint::read(&graph, ivo)?.nodes[&mara]
            .cue
            .strongest
            .basis,
        Basis::Public
    );

    let sibling = tip
        .clone()
        .with_from_anchor(EdgeAnchor::new("secrets", "password"))
        .with_metadata("message".into(), "Something else".into());
    let other = EdgeKey::from(&sibling);
    for edge in [tip, sibling] {
        graph.apply_mutation(GraphMutation::UpsertEdge(edge))?;
    }
    check()?;
    let view = Viewpoint::read(&graph, ivo)?;
    assert_eq!(view.nodes[&ivo].incident.len(), 2);
    assert_ne!(view.links[&key].speech, view.links[&other].speech);
    Ok(())
}
