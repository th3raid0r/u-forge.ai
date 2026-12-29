use super::*;
use serde_json::json;
use tempfile::TempDir;
use u_forge_core::{
    Edge, EdgeAnchor, EdgeType, GraphMutation, ObjectBuilder,
    schema::package::{Candidate, Release, Rule},
};

fn install(graph: &KnowledgeGraph, dir: &Path, candidate: Candidate) -> Result<Release> {
    let root = candidate.validate(None)?;
    let path = root.publish(dir)?;
    graph.apply_migration(&preview_package(graph, &path)?, &CancellationToken::new())?;
    Ok(root)
}

#[test]
fn import_schema_round_trip_reviews_current_owner_and_leaves_facts_intact() -> Result<()> {
    let dir = TempDir::new()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let mut candidate = Candidate::initial("heraldry");
    candidate.definitions.insert(
        "banner".into(),
        json!({"name":"banner","properties":{"shade":{"type":"string"}}}),
    );
    let root = install(&graph, dir.path(), candidate)?;
    let mut banner = ObjectBuilder::custom("banner".into(), "Queen's Guard".into())
        .with_property("shade".into(), "scarlet".into())
        .build();
    graph.add_object(banner.clone())?;
    banner.name = "Free Company".into();
    graph.update_object(banner.clone())?;
    let original = graph.get_object(banner.id)?;
    let rename = |release: &Release, from: &str, to: &str| -> Result<Release> {
        let mut next = release.successor()?;
        next.definitions.get_mut("banner").unwrap()["properties"] = json!({to:{"type":"string"}});
        let Origin::Upgrade { rules, .. } = &mut next.origin else {
            unreachable!()
        };
        rules.push(Rule::Rename {
            object: "banner".into(),
            from: from.into(),
            to: to.into(),
        });
        next.validate(Some(release))
    };
    let middle = rename(&root, "shade", "color")?;
    let path = middle.publish(dir.path())?;
    let review = Review::package(preview_package(&graph, &path)?);
    assert!(review.message.contains("Free Company"));
    assert!(!review.message.contains("Queen's Guard"));
    assert_eq!(review.action, "Apply repairs");

    let target = rename(&middle, "color", "shade")?;
    let path = target.publish(dir.path())?;
    let review = Review::package(preview_package(&graph, &path)?);
    assert_eq!(review.action, "Apply package");
    assert!(review.message.contains("unchanged"));
    assert!(review.message.contains("intermediate"));
    assert!(review.message.contains("Move shade → color"));
    assert!(review.message.contains("Move color → shade"));
    let Some(Approval::Package(preview)) = review.approval else {
        panic!("missing package approval")
    };
    graph.apply_migration(&preview, &CancellationToken::new())?;
    assert_eq!(
        graph.installed_package(dir.path())?.as_ref(),
        Some(target.identity())
    );
    assert_eq!(graph.get_object(banner.id)?, original);
    Ok(())
}

#[test]
fn import_schema_conflict_identifies_only_the_blocked_objective_link() -> Result<()> {
    let dir = TempDir::new()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let mut candidate = Candidate::initial("allies");
    candidate.definitions.insert("actor".into(), json!({
        "name":"actor",
        "properties":{"objectives":{"type":"array","items":{"type":"object","properties":{
            "id":{"type":"string","required":true}
        }}}},
        "anchors":{"objectives":{"key":"id"}},
        "edgeRules":{"supports":{
            "endpoints":[{"sourceCollection":"objectives","targetType":"actor","targetCollection":"objectives"}],
            "properties":{"pledge":{"type":"string"}}
        }}
    }));
    let release = install(&graph, dir.path(), candidate)?;
    let actor = |name: &str, objectives| {
        let mut node = ObjectMetadata::new("actor".into(), name.into());
        node.properties = json!({"objectives":objectives});
        graph.add_object(node)
    };
    let mara = actor("Mara", json!([{"id":"guard-ferry"}]))?;
    let ivo = actor("Ivo", json!([{"id":"rescue-crew"},{"id":"hold-pier"}]))?;
    for key in ["rescue-crew", "hold-pier"] {
        let mut edge = Edge::new(mara, ivo, EdgeType::new("supports"))
            .with_from_anchor(EdgeAnchor::new("objectives", "guard-ferry"))
            .with_to_anchor(EdgeAnchor::new("objectives", key));
        if key == "hold-pier" {
            edge = edge.with_metadata("pledge".into(), "Keep the ferry moored until dawn.".into());
        }
        graph.apply_mutation(GraphMutation::UpsertEdge(edge))?;
    }
    let mut next = release.successor()?;
    let actor = next.definitions.get_mut("actor").unwrap();
    actor["edgeRules"]["supports"]["properties"]["pledge"]["required"] = json!(true);
    let path = next.validate(Some(&release))?.publish(dir.path())?;
    let preview = preview_package(&graph, &path)?;
    assert_eq!(preview.report().steps[0].conflicts.len(), 1);
    let review = Review::package(preview);
    assert!(review.approval.is_none());
    assert!(
        review.message.contains("Source: objectives[guard-ferry]"),
        "{}",
        review.message
    );
    assert!(review.message.contains("Target: objectives[rescue-crew]"));
    assert!(!review.message.contains("hold-pier"));
    Ok(())
}
