use anyhow::Result;
use serde_json::json;
use std::{
    fs,
    path::Path,
    sync::{Arc, Barrier},
};
use tempfile::TempDir;
use u_forge_core::{
    Edge, EdgeAnchor, EdgeEdit, EdgeKey, EdgeType, GraphMutation, KnowledgeGraph, ObjectBuilder,
    ObjectId, ObjectMetadata, SchemaDefinition, SchemaIngestion, queue::CancellationToken,
    schema::package::Candidate,
};

fn starter() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../defaults/ontology"
    ))
}

fn candidate() -> Result<Candidate> {
    let chain = u_forge_core::schema::package::load_chain(starter(), "u-forge-default", 1)?;
    Ok(chain[0].source().clone())
}

fn schema() -> Result<SchemaDefinition> {
    // Exercise the loose loader without maintaining a second copy of the starter.
    let loose = TempDir::new()?;
    for (label, declaration) in candidate()?.definitions {
        fs::write(
            loose.path().join(format!("{label}.schema.json")),
            serde_json::to_vec(&declaration)?,
        )?;
    }
    SchemaIngestion::load_import_directory(loose.path())
}

fn world() -> Result<(TempDir, KnowledgeGraph)> {
    let dir = TempDir::new()?;
    let g = KnowledgeGraph::new(dir.path())?;
    let preview = g.preview_imported_schemas(schema()?)?;
    g.activate_schemas(&preview, &CancellationToken::new())?;
    Ok((dir, g))
}

fn add(g: &KnowledgeGraph, kind: &str, name: &str) -> Result<ObjectId> {
    g.add_object(ObjectMetadata::new(kind.into(), name.into()))
}

fn edge(from: ObjectId, label: &str, to: ObjectId) -> Edge {
    Edge::new(from, to, EdgeType::new(label))
}

fn put(g: &KnowledgeGraph, e: Edge) -> Result<()> {
    g.apply_mutation(GraphMutation::UpsertEdge(e))?;
    Ok(())
}

#[test]
fn fresh_source_matches_loose_and_defines_identity() -> Result<()> {
    let loose = schema()?;
    let c = candidate()?;
    let release = c.clone().validate(None)?;
    for label in c.definitions.keys() {
        assert!(release.resolve_icon(label).key.is_some(), "{label}");
    }
    let roundtrip: Candidate = serde_json::from_slice(&serde_json::to_vec(release.source())?)?;
    assert_eq!(release.identity(), roundtrip.validate(None)?.identity());
    assert_eq!(loose.object_types.len(), 8);
    assert_eq!(loose.edge_types.len(), 25);
    assert_eq!(release.definition().edge_types, loose.edge_types);
    assert_eq!(release.definition().object_types, loose.object_types);
    for (path, value) in [
        ("/edgeRules/member_of/inverseLabel", "other"),
        ("/properties/role/visibility", "private"),
    ] {
        let mut edited = c.clone();
        *edited
            .definitions
            .get_mut("actor")
            .unwrap()
            .pointer_mut(path)
            .unwrap() = json!(value);
        assert_ne!(release.identity(), edited.validate(None)?.identity());
    }
    let (_dir, g) = world()?;
    let view = g.ontology();
    let within = view.edge("within").unwrap();
    assert!(
        within.allows_endpoints("event", "event")
            && within.allows_endpoints("temporal", "temporal")
    );
    assert!(!within.allows_endpoints("event", "temporal"));
    let (event, span) = (add(&g, "event", "Siege")?, add(&g, "temporal", "Winter")?);
    assert!(put(&g, edge(event, "within", span)).is_err());
    assert!(
        !view
            .edge("scene_result")
            .unwrap()
            .allows_endpoints("event", "place")
    );
    Ok(())
}

#[test]
fn panel_parent_direction_survives_schema_activation_and_reopen() -> Result<()> {
    use u_forge_core::schema::ParentDirection::{Source, Target};
    let files = TempDir::new()?;
    fs::write(
        files.path().join("place.json"),
        serde_json::to_vec(&json!({
            "name":"add_place", "properties":{}, "edgeRules":{
                "governs":{"endpoints":[{"targetType":"place"}],"parentDirection":"source"},
                "part_of":{"endpoints":[{"targetType":"place"}],"parentDirection":"target"},
                "within":{"endpoints":[{"targetType":"place"}]}
            }
        }))?,
    )?;
    let schema = SchemaIngestion::load_import_directory(files.path())?;
    let dir = TempDir::new()?;
    let g = KnowledgeGraph::new(dir.path())?;
    g.activate_schemas(
        &g.preview_imported_schemas(schema)?,
        &CancellationToken::new(),
    )?;
    drop(g);
    let view = KnowledgeGraph::open_existing(dir.path())?.ontology();
    for (label, expected) in [
        ("governs", Some(Source)),
        ("part_of", Some(Target)),
        ("within", None),
    ] {
        let rule = view.edge(label).unwrap().definition.rule.as_ref().unwrap();
        assert_eq!(rule.parent_direction, expected);
        assert_eq!(
            serde_json::to_value(rule)?.get("parentDirection").is_some(),
            expected.is_some()
        );
    }
    Ok(())
}

#[test]
fn a_loose_declaration_can_have_a_package_like_filename() -> Result<()> {
    let files = TempDir::new()?;
    fs::write(
        files.path().join("town.v1.ontology.json"),
        r#"{"name":"add_town","properties":{}}"#,
    )?;
    let schema = SchemaIngestion::load_import_directory(files.path())?;
    assert!(schema.object_types.contains_key("town"));
    Ok(())
}

#[test]
fn desktop_import_keeps_the_icon_not_a_package_installation() -> Result<()> {
    let files = TempDir::new()?;
    let name = "u-forge-default.v1.ontology.json";
    let package = files.path().join(name);
    fs::copy(starter().join(name), &package)?;
    let load = || SchemaIngestion::load_import_directory(files.path());
    let schema = load()?;
    assert_eq!(schema.object_types.len(), 8);
    assert!(schema.metadata.is_empty());
    let bust = schema.object_types["actor"].canvas_icon().unwrap();
    assert_ne!(bust, schema.object_types["place"].canvas_icon().unwrap());
    let sibling = files.path().join("other.json");
    fs::write(&sibling, "{}")?;
    assert!(load().is_err());
    fs::remove_file(sibling)?;
    let bytes = fs::read_to_string(&package)?;
    fs::write(&package, bytes.replace("\"bust\"", "\"other\""))?;
    assert!(load().is_err());
    drop(files);

    let dir = TempDir::new()?;
    {
        let graph = KnowledgeGraph::new(dir.path())?;
        let preview = graph.preview_imported_schemas(schema)?;
        graph.activate_schemas(&preview, &CancellationToken::new())?;
    }
    let graph = KnowledgeGraph::new(dir.path())?;
    let icon = || {
        graph
            .ontology()
            .object("actor", None)
            .unwrap()
            .definition
            .canvas_icon()
    };
    assert_eq!(icon(), Some(bust));
    let loose = self::schema()?;
    let preview = graph.preview_imported_schemas(loose)?;
    let previous = graph.activate_schemas(&preview, &CancellationToken::new())?;
    assert_eq!(icon(), None);
    let restore = graph.preview_previous_schemas(&previous)?;
    graph.activate_schemas(&restore, &CancellationToken::new())?;
    assert!(icon().is_some());
    Ok(())
}

#[test]
fn conflicting_mixed_or_dangling_rules_fail_load() -> Result<()> {
    let c = candidate()?;
    for (key, value) in [
        ("edgeRules.located_at.description", json!("conflict")),
        ("edgeRules.member_of.endpoints", json!([])),
        (
            "edgeRules.member_of.endpoints",
            json!([{"targetType":"actor","targetCollection":"missing"}]),
        ),
        ("edgeRules.member_of.properties.role.type", json!("object")),
        ("edgeRules.member_of.properties.role.type", json!("number")),
        (
            "properties.role.relationship",
            json!({"edgeType":"member_of","targetType":"faction"}),
        ),
        (
            "properties.role.relationship",
            json!({"edgeType":"member_of","targetType":"faction","idField":{"cardinality":"one","inverseLabel":"owner"}}),
        ),
        (
            "anchoredEdges",
            json!([{"edgeType":"member_of","sourceCollection":"secrets","targetType":"faction"}]),
        ),
        ("properties.name.visibility", json!("secret")),
        (
            "properties.rumors.items.properties.source.visibility",
            json!("private"),
        ),
        ("properties.secrets.visibility", json!("public")),
        ("edgeRules.shared_with.visibility", json!("public")),
        ("edgeRules.shared_with.disclosure.when", json!("unknown")),
        (
            "edgeRules.shared_with.properties.message.required",
            json!(false),
        ),
        (
            "edgeRules.shared_with.endpoints",
            json!([{"targetType":"actor","sourceCollection":"secrets","targetCollection":"secrets"}]),
        ),
    ] {
        let mut edited = c.clone();
        let mut field = edited.definitions.get_mut("actor").unwrap();
        for segment in key.split('.') {
            field = &mut field[segment];
        }
        *field = value;
        assert!(edited.validate(None).is_err(), "{key}");
    }
    Ok(())
}

#[test]
fn typed_schema_rejects_nested_visibility() -> Result<()> {
    use u_forge_core::schema::{PropertyType, Visibility};
    let (_dir, g) = world()?;
    let mut definition = schema()?;
    let actor = definition.object_types.get_mut("actor").unwrap();
    let rumors = actor.properties.get_mut("rumors").unwrap();
    rumors.visibility = Some(Visibility::Public);
    let PropertyType::Array(item) = &mut rumors.property_type else {
        panic!()
    };
    let PropertyType::Object(fields) = item.as_mut() else {
        panic!()
    };
    fields.get_mut("source").unwrap().visibility = Some(Visibility::Private);
    let error = g.get_schema_manager().save_schema(&definition).unwrap_err();
    assert!(format!("{error:#}").contains("rumors.items.properties.source.visibility"));
    Ok(())
}

#[test]
fn binding_changes_protect_existing_and_concurrently_added_plain_rules() -> Result<()> {
    let (dir, g) = world()?;
    let mut alternate = schema()?;
    alternate.name = "alternate".into();
    g.get_schema_manager().save_schema(&alternate)?;
    let peer = KnowledgeGraph::new(dir.path())?;
    let a = add(&g, "event", "Siege")?;
    let b = add(&g, "temporal", "Winter")?;
    let fact = edge(a, "marks_boundary", b).with_metadata("boundary".into(), "begins".into());
    let key = EdgeKey::from(&fact);
    let cancel = CancellationToken::new();
    let pending = [g.begin_patch(a)?, g.begin_patch(b)?];
    put(&peer, fact.clone())?;
    for mut edit in pending
        .into_iter()
        .chain([g.begin_patch(a)?, g.begin_patch(b)?])
    {
        let before = edit.node.clone();
        edit.node.schema_name = Some("alternate".into());
        assert!(
            matches!(g.commit_edit(&edit, &cancel), Err(u_forge_core::EditError::InvalidEdge { key: invalid, .. }) if invalid == key)
        );
        assert_eq!(peer.get_object(before.id)?.unwrap(), before);
        assert_eq!(peer.get_all_edges()?, std::slice::from_ref(&fact));
    }
    let mut edit = g.begin_patch(b)?;
    edit.node.schema_name = Some("alternate".into());
    edit.edges.push(EdgeEdit::Remove(key));
    g.commit_edit(&edit, &cancel)?;
    assert_eq!(
        peer.get_object(b)?.unwrap().schema_name.as_deref(),
        Some("alternate")
    );
    assert!(peer.get_all_edges()?.is_empty());
    Ok(())
}

#[test]
fn validate_empty_unknown_enum_and_retained_payloads() -> Result<()> {
    let (dir, g) = world()?;
    let a = add(&g, "event", "Siege")?;
    let b = add(&g, "temporal", "Winter")?;
    let plain = edge(a, "marks_boundary", b);
    for bad in [
        plain.clone(),
        plain
            .clone()
            .with_metadata("boundary".into(), "maybe".into()),
        plain
            .clone()
            .with_metadata("boundary".into(), "begins".into())
            .with_metadata("extra".into(), "x".into()),
    ] {
        assert!(put(&g, bad).unwrap_err().to_string().contains("metadata."));
    }
    let mut edit = g.begin_patch(a)?;
    edit.node.name = "Changed".into();
    edit.edges.push(EdgeEdit::Put(edge(a, "during", b)));
    edit.edges.push(EdgeEdit::Put(plain.clone()));
    assert!(g.commit_edit(&edit, &CancellationToken::new()).is_err());
    assert_eq!(g.get_object(a)?.unwrap().name, "Siege");
    assert!(g.get_all_edges()?.is_empty());
    let valid = plain.with_metadata("boundary".into(), "begins".into());
    put(&g, valid.clone())?;
    let mut c = candidate()?;
    c.definitions.get_mut("event").unwrap()["edgeRules"]["marks_boundary"]["properties"]["boundary"]
        ["validation"]["allowed_values"] = json!(["ends"]);
    let release = c.validate(None)?;
    let preview = g.preview_imported_schemas(release.definition().clone())?;
    assert!(!preview.conflicts().is_empty());
    assert!(
        g.activate_schemas(&preview, &CancellationToken::new())
            .is_err()
    );
    assert!(
        g.get_schema_manager()
            .save_schema(release.definition())
            .is_err()
    );
    let storage = u_forge_core::KnowledgeGraphStorage::new(dir.path())?;
    let before = storage.get_schema("imported_schemas")?.unwrap();
    assert!(storage.save_schema(release.definition()).is_err());
    assert!(storage.delete_schema("imported_schemas").is_err());
    drop(storage);
    drop(g);
    let reopened = KnowledgeGraph::new(dir.path())?;
    assert_eq!(
        reopened.ontology().edge("marks_boundary").unwrap().schema,
        &before
    );
    assert_eq!(reopened.get_all_edges()?, [valid]);
    Ok(())
}

#[test]
fn single_target_reserved_even_when_edited_from_recipient() -> Result<()> {
    let (dir, g) = world()?;
    let source = add(&g, "asset", "Seal")?;
    let a = add(&g, "actor", "A")?;
    let b = add(&g, "actor", "B")?;
    let barrier = Arc::new(Barrier::new(2));
    let writers = [a, b].map(|id| {
        let graph = KnowledgeGraph::new(dir.path()).unwrap();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            let mut edit = graph.begin_patch(id).unwrap();
            edit.edges
                .push(EdgeEdit::Put(edge(source, "carried_by", id)));
            barrier.wait();
            graph.commit_edit(&edit, &CancellationToken::new()).is_ok()
        })
    });
    assert_eq!(
        writers
            .into_iter()
            .map(|w| w.join().unwrap())
            .filter(|ok| *ok)
            .count(),
        1
    );
    assert_eq!(g.get_all_edges()?.len(), 1);
    Ok(())
}

fn mara(g: &KnowledgeGraph) -> Result<ObjectId> {
    let mut n = ObjectMetadata::new("actor".into(), "Mara".into());
    n.properties = json!({"role":"miller","secrets":[
        {"id":"entrance","fact":"latch to west bank"},
        {"id":"password","fact":"Nine crows."}
    ]});
    g.add_object(n)
}

fn disclosure(a: ObjectId, b: ObjectId, key: &str) -> Edge {
    edge(a, "shared_with", b)
        .with_from_anchor(EdgeAnchor::new("secrets", key))
        .with_metadata("message".into(), "Look beneath the mill".into())
        .with_metadata("when".into(), "During the siege".into())
}

#[test]
fn parallel_payloads_reopen_and_preserve_revision_and_retirement() -> Result<()> {
    let (dir, g) = world()?;
    let a = mara(&g)?;
    let b = add(&g, "actor", "Ivo")?;
    let group = add(&g, "faction", "Guild")?;
    let membership = edge(a, "member_of", group).with_metadata("role".into(), "master".into());
    let first = disclosure(a, b, "entrance");
    let second = disclosure(a, b, "password");
    let mut edit = g.begin_patch(a)?;
    edit.edges
        .extend([first.clone(), second.clone(), membership.clone()].map(EdgeEdit::Put));
    let token = CancellationToken::new();
    g.commit_edit(&edit, &token)?;
    drop(g);
    let g = KnowledgeGraph::new(dir.path())?;
    for e in [&first, &second, &membership] {
        for id in [e.from, e.to] {
            assert!(g.get_relationships(id)?.contains(e));
        }
    }
    let mut stale = g.begin_patch(b)?;
    stale.edges.push(EdgeEdit::Remove(EdgeKey::from(&first)));
    let changed = first
        .clone()
        .with_metadata("message".into(), "Correction".into());
    put(&g, changed.clone())?;
    assert!(g.commit_edit(&stale, &token).is_err());
    let mut retire = g.begin_patch(a)?;
    retire.node.properties["secrets"][0]["retired"] = json!(true);
    g.commit_edit(&retire, &token)?;
    assert!(put(&g, first.clone()).is_err());
    let mut unlink = g.begin_patch(b)?;
    assert_eq!(
        unlink.original().unwrap().edges()[&EdgeKey::from(&first)],
        changed
    );
    unlink.edges.push(EdgeEdit::Remove(EdgeKey::from(&first)));
    g.commit_edit(&unlink, &token)?;
    assert_eq!(g.get_relationships(b)?, [second]);
    assert!(put(&g, first).is_err());
    Ok(())
}

#[test]
fn visibility_is_local_to_one_property_and_survives_value_changes() -> Result<()> {
    use u_forge_core::{graph::viewpoint::Availability::*, schema::Visibility::*};
    let (dir, g) = world()?;
    let schema = g.ontology().revision_digest()?;
    let a = mara(&g)?;
    let b = mara(&g)?;
    let observer = add(&g, "actor", "Stranger")?;
    for id in [a, b] {
        let mut edit = g.begin_patch(id)?;
        edit.node.properties["traits"] = json!(["watchful"]);
        g.commit_edit(&edit, &CancellationToken::new())?;
    }
    put(&g, disclosure(a, b, "entrance"))?;
    let other = g.get_object(b)?;
    let stale = g.begin_patch(a)?;
    let mut reveal = g.begin_patch(a)?;
    reveal
        .node
        .visibility_overrides
        .insert("traits".into(), Public);
    g.commit_edit(&reveal, &CancellationToken::new())?;
    assert!(matches!(g.commit_edit(&stale, &CancellationToken::new()),
        Err(u_forge_core::EditError::NodeChanged(id)) if id == a));
    drop(g);

    let g = KnowledgeGraph::new(dir.path())?;
    let page = |viewer, subject| -> Result<String> {
        Ok(serde_json::to_string(&g.viewpoint(
            Some(viewer),
            Some(subject),
            0,
            100,
        )?)?)
    };
    let check = |visible: bool| -> Result<()> {
        let (_, cues) = g.viewpoint_canvas(Some(observer))?;
        let fields = &cues.nodes[&a].properties;
        assert_eq!(
            fields["traits"].availability,
            if visible { Background } else { Unavailable }
        );
        assert_eq!(fields["role"].availability, Background);
        assert_eq!(fields["secrets"].availability, Unavailable);
        assert_eq!(
            cues.nodes[&b].properties["traits"].availability,
            Unavailable
        );
        let full = g.viewpoint(Some(observer), None, 0, 100)?;
        assert_eq!(serde_json::to_string(&full)?.contains("watchful"), visible);
        let seen = page(observer, a)?;
        assert_eq!(seen.contains("watchful"), visible);
        assert!(seen.contains("miller") && !seen.contains("Nine crows"));
        assert!(!page(observer, b)?.contains("watchful"));
        assert!(page(a, a)?.contains("watchful"));
        let tip = page(b, a)?;
        assert!(tip.contains("Look beneath the mill") && !tip.contains("Nine crows"));
        assert_eq!(g.get_object(b)?, other);
        assert_eq!(g.ontology().revision_digest()?, schema);
        Ok(())
    };
    check(true)?;
    let mut clear = g.begin_patch(a)?;
    clear
        .node
        .properties
        .as_object_mut()
        .unwrap()
        .remove("traits");
    g.commit_edit(&clear, &CancellationToken::new())?;
    let mut refill = g.begin_patch(a)?;
    refill.node.properties["traits"] = json!(["watchful", "quiet"]);
    g.commit_edit(&refill, &CancellationToken::new())?;
    assert!(page(observer, a)?.contains("quiet"));
    let values = g.get_object(a)?.unwrap().properties;
    let mut hide = g.begin_patch(a)?;
    hide.node
        .visibility_overrides
        .insert("traits".into(), Private);
    g.commit_edit(&hide, &CancellationToken::new())?;
    check(false)?;
    let mut reset = g.begin_patch(a)?;
    assert_eq!(
        reset.node.visibility_overrides.remove("traits"),
        Some(Private)
    );
    g.commit_edit(&reset, &CancellationToken::new())?;
    check(false)?;
    let saved = g.get_object(a)?.unwrap();
    assert_eq!(saved.properties, values);
    assert!(saved.visibility_overrides.is_empty());
    Ok(())
}

#[test]
fn personal_viewpoint_pages_public_background_without_implying_involvement() -> Result<()> {
    use u_forge_core::graph::viewpoint::{Availability, Basis, ContextRecord::*, Cue};
    let mut c = candidate()?;
    let faction = c.definitions.get_mut("faction").unwrap();
    faction["properties"]["capital"] = json!({"type":"string","visibility":"public"});
    faction["properties"]["invasion_plans"] = json!({"type":"text","visibility":"private"});
    faction["edgeRules"]["trades_with"] = json!({
        "endpoints":[{"targetType":"place"}], "visibility":"public"
    });
    c.definitions.get_mut("actor").unwrap()["edgeRules"]["at_war_with"] = json!({
        "endpoints":[{"targetType":"faction"}], "visibility":"public"
    });

    let dir = TempDir::new()?;
    let g = KnowledgeGraph::new(dir.path())?;
    g.get_schema_manager()
        .save_schema(c.validate(None)?.definition())?;
    let salvor = add(&g, "actor", "Salvor Hardin")?;
    let smyrno = ObjectBuilder::faction("Kingdom of Smyrno".into())
        .with_property("capital".into(), "Highwater".into())
        .with_property("invasion_plans".into(), "Land at low tide.".into())
        .add_to_graph(&g)?;
    let port = add(&g, "place", "Port Meridian")?;
    let route = edge(smyrno, "trades_with", port);
    put(&g, route.clone())?;
    let conflict = edge(salvor, "at_war_with", smyrno);

    let check = |at_war: bool| -> Result<()> {
        let mut records = Vec::new();
        let mut offset = Some(0);
        while let Some(start) = offset {
            let page = g.viewpoint(Some(salvor), None, start, 2)?;
            records.extend(page.records);
            offset = page.next_offset;
            assert!(offset.is_none_or(|next| next == start + 2));
        }
        let focused = g.viewpoint(Some(salvor), Some(smyrno), 0, 16)?.records;
        assert_eq!(focused.len(), if at_war { 4 } else { 3 });
        assert!(focused.iter().all(|r| records.contains(r)));
        assert_eq!(records.len(), focused.len() + 2); // Salvor and the port
        let public = Cue {
            availability: Availability::Background,
            basis: Basis::Public,
        };
        let direct = Cue {
            availability: Availability::Connected,
            basis: Basis::Direct,
        };
        let identity = if at_war { direct } else { public };
        assert!(focused.iter().any(|r| matches!(r, Identity { subject, cue }
            if subject.id == smyrno && *cue == identity)));
        assert!(focused.iter().any(|r| matches!(r, Property { subject, field, value, cue }
            if subject.id == smyrno && field == "capital" && value == "Highwater" && *cue == public)));
        let relationship = |edge: &Edge| {
            focused.iter().find_map(|r| match r {
                Relationship { key, cue, .. } if key == &EdgeKey::from(edge) => Some(*cue),
                _ => None,
            })
        };
        assert_eq!(relationship(&route), Some(public));
        assert_eq!(relationship(&conflict), at_war.then_some(direct));
        let own = g.viewpoint(Some(salvor), Some(salvor), 0, 16)?;
        assert_eq!(own.records.len(), if at_war { 2 } else { 1 });
        assert!(!serde_json::to_string(&records)?.contains("Land at low tide."));
        Ok(())
    };
    check(false)?;
    put(&g, conflict.clone())?;
    check(true)?;
    g.delete_edge(salvor, smyrno, "at_war_with")?;
    check(false)
}

#[test]
fn disclosure_projects_speech_not_private_notes_or_link_identity() -> Result<()> {
    use u_forge_core::graph::viewpoint::{Availability::*, Basis, ContextRecord};
    let (dir, g) = world()?;
    let a = mara(&g)?;
    let b = add(&g, "actor", "Ivo")?;
    let stranger = add(&g, "actor", "Ivo")?;
    let group = add(&g, "faction", "Guild")?;
    let link = disclosure(a, b, "entrance");
    let other = disclosure(a, group, "password");
    assert!(put(&g, other).is_err()); // not a plain actor recipient
    put(&g, link.clone())?;
    put(&g, edge(b, "member_of", group))?;
    put(&g, edge(stranger, "member_of", group))?;
    let before = g.get_all_edges()?;
    let context =
        |id| -> Result<String> { Ok(serde_json::to_string(&g.viewpoint(id, Some(a), 0, 100)?)?) };
    let own = context(Some(a))?;
    assert!(
        own.contains("Nine crows.") && own.contains("west bank") && own.contains("shared_with")
    );
    let tip = context(Some(b))?;
    for word in [
        "Mara",
        "Ivo",
        "miller",
        "Look beneath the mill",
        "During the siege",
        "speech",
    ] {
        assert!(tip.contains(word), "{word}");
    }
    for word in [
        "entrance",
        "password",
        "west bank",
        "Nine crows",
        "secrets",
        "shared_with",
        "anchor",
    ] {
        assert!(!tip.contains(word), "{word}");
    }
    let public = context(None)?;
    assert_eq!(public, context(Some(stranger))?);
    assert!(
        public.contains("miller") && !public.contains("speech") && !public.contains("disclosure")
    );
    let (rows, cues) = g.viewpoint_canvas(Some(b))?;
    assert!(rows.edges.contains(&link));
    assert_eq!(cues.nodes[&a].strongest.availability, Connected);
    assert_eq!(cues.nodes[&a].properties["role"].availability, Background);
    assert_eq!(
        cues.nodes[&a].properties["secrets"].availability,
        Unavailable
    );
    assert_eq!(cues.nodes[&stranger].strongest.availability, Background);
    let cue = &cues.edges[&EdgeKey::from(&link)];
    assert_eq!(cue.row.availability, Unavailable);
    assert_eq!(cue.speech.unwrap().basis, Basis::Disclosure);
    assert_eq!(cues.nodes[&group].strongest.basis, Basis::Direct);
    assert_eq!(g.get_all_edges()?, before);
    assert!(g.viewpoint(Some(ObjectId::new_v4()), None, 0, 10).is_err());
    assert!(
        g.viewpoint(Some(b), Some(ObjectId::new_v4()), 0, 10)
            .is_err()
    );
    let all = g.viewpoint(Some(b), None, 0, 100)?;
    assert!(
        all.records
            .iter()
            .any(|r| matches!(r, ContextRecord::Identity { subject, cue }
        if subject.id == stranger && cue.availability == Background && cue.basis == Basis::Public))
    );
    let unrelated = g.viewpoint(Some(stranger), None, 0, 100)?;
    assert!(
        all.records
            .iter()
            .any(|r| matches!(r, ContextRecord::Speech { cue, .. }
        if cue.basis == Basis::Disclosure))
    );
    assert!(
        !unrelated
            .records
            .iter()
            .any(|r| matches!(r, ContextRecord::Speech { .. }))
    );
    for (i, expected) in all.records.iter().enumerate() {
        let page = g.viewpoint(Some(b), None, i, 1)?;
        assert_eq!(page.records, std::slice::from_ref(expected));
        assert_eq!(
            page.next_offset,
            (i + 1 < all.records.len()).then_some(i + 1)
        );
    }
    let mut node = g.get_object(a)?.unwrap();
    node.properties["secrets"][1]["fact"] = json!("Changed password");
    g.update_object(node.clone())?;
    assert_eq!(tip, context(Some(b))?);
    node.properties["secrets"][0]["fact"] = json!("Changed source");
    node.properties["secrets"][0]["retired"] = json!(true);
    node.properties["secrets"].as_array_mut().unwrap().reverse();
    g.update_object(node)?;
    drop(g);
    let g = KnowledgeGraph::new(dir.path())?;
    assert_eq!(
        tip,
        serde_json::to_string(&g.viewpoint(Some(b), Some(a), 0, 100)?)?
    );
    let mut edit = g.begin_patch(b)?;
    edit.edges.push(EdgeEdit::Remove(EdgeKey::from(&link)));
    g.commit_edit(&edit, &CancellationToken::new())?;
    assert_eq!(
        g.viewpoint(Some(b), Some(a), 0, 100)?,
        g.viewpoint(None, Some(a), 0, 100)?
    );
    assert_eq!(
        g.get_object(a)?.unwrap().properties["secrets"][1]["fact"],
        "Changed source"
    );
    Ok(())
}

#[test]
fn exact_selectors_and_own_private_rows_do_not_transfer_to_neighbor() -> Result<()> {
    use u_forge_core::graph::viewpoint::{Availability::*, Basis, ContextRecord};
    let (_dir, g) = world()?;
    let a = mara(&g)?;
    let b = add(&g, "actor", "Ivo")?;
    let c = add(&g, "actor", "Rae")?;
    let first = disclosure(a, b, "entrance");
    let sibling = disclosure(a, c, "password");
    put(&g, first.clone())?;
    put(&g, sibling.clone())?;
    let private = edge(a, "stance_toward", b).with_metadata("stance".into(), "uneasy".into());
    put(&g, private.clone())?;
    let (_, cues) = g.viewpoint_canvas(Some(b))?;
    assert!(cues.edges[&EdgeKey::from(&sibling)].speech.is_none());
    assert!(cues.edges[&EdgeKey::from(&first)].speech.is_some());
    assert_eq!(
        cues.edges[&EdgeKey::from(&private)].row.availability,
        Unavailable
    );
    let (_, own) = g.viewpoint_canvas(Some(a))?;
    assert_eq!(
        own.edges[&EdgeKey::from(&private)].row.basis,
        Basis::OwnPrivate
    );
    let new = first.with_metadata("message".into(), "Different words".into());
    put(&g, new)?;
    let page = g.viewpoint(Some(b), Some(a), 0, 100)?;
    assert!(
        page.records
            .iter()
            .any(|r| matches!(r,ContextRecord::Speech{message,..} if message=="Different words"))
    );
    assert!(!serde_json::to_string(&page)?.contains("uneasy"));
    Ok(())
}

#[test]
fn bindings_private_names_unmarked_and_stale_ontology_fail_closed() -> Result<()> {
    use u_forge_core::schema::Visibility;
    let (dir, g) = world()?;
    let a = mara(&g)?;
    let mut other = schema()?;
    other.name = "alternate".into();
    let actor = other.object_types.get_mut("actor").unwrap();
    actor.properties.get_mut("role").unwrap().visibility = None;
    actor.properties.get_mut("name").unwrap().visibility = Some(Visibility::Private);
    g.get_schema_manager().save_schema(&other)?;
    let bound = g.add_object(
        ObjectMetadata::new("actor".into(), "Hidden".into())
            .with_schema("alternate".into())
            .with_json_property("role".into(), json!("unmarked")),
    )?;
    assert!(g.viewpoint(Some(a), Some(bound), 0, 10)?.records.is_empty());
    let full = g.viewpoint(Some(a), None, 0, 10)?;
    assert!(!serde_json::to_string(&full)?.contains(&bound.to_string()));
    let own = serde_json::to_string(&g.viewpoint(Some(bound), Some(bound), 0, 10)?)?;
    assert!(own.contains("Hidden") && !own.contains("unmarked"));
    assert!(
        put(
            &g,
            edge(a, "stance_toward", bound).with_metadata("stance".into(), "intent".into())
        )
        .is_err()
    );
    let stale = KnowledgeGraph::new(dir.path())?;
    other
        .object_types
        .get_mut("actor")
        .unwrap()
        .properties
        .get_mut("name")
        .unwrap()
        .visibility = Some(Visibility::Public);
    g.get_schema_manager().save_schema(&other)?;
    assert!(stale.viewpoint(Some(a), None, 0, 5).is_err());
    assert!(stale.viewpoint_canvas(Some(a)).is_err());
    let bare = TempDir::new()?;
    let unsupported = KnowledgeGraph::new(bare.path())?;
    assert!(unsupported.viewpoint(None, None, 0, 5).is_err());
    Ok(())
}

#[test]
fn one_per_source_item_across_target_types_and_raw_batches() -> Result<()> {
    let mut candidate = candidate()?;
    let actor = candidate.definitions.get_mut("actor").unwrap();
    actor["edgeRules"]["assign"] = json!({
        "endpoints":[{"targetType":"actor","sourceCollection":"secrets"},{"targetType":"place","sourceCollection":"secrets"}],
        "cardinality":"one","visibility":"public",
        "properties":{"name":{"type":"string","required":true,"validation":{"min_length":2}}}
    });
    let release = candidate.validate(None)?;
    let dir = TempDir::new()?;
    let g = KnowledgeGraph::new(dir.path())?;
    let preview = g.preview_imported_schemas(release.definition().clone())?;
    assert!(preview.changes().iter().any(|s| s.contains("assign")
        && s.contains("actor.secrets[]")
        && s.contains("name: string required")));
    g.activate_schemas(&preview, &CancellationToken::new())?;
    let a = mara(&g)?;
    let b = add(&g, "actor", "Ivo")?;
    let place = add(&g, "place", "Mill")?;
    let assign =
        |key: &str, to| edge(a, "assign", to).with_from_anchor(EdgeAnchor::new("secrets", key));
    let named = |key: &str, to| assign(key, to).with_metadata("name".into(), "same words".into());
    let storage = u_forge_core::KnowledgeGraphStorage::new(dir.path())?;
    assert!(storage.upsert_edge(assign("entrance", b)).is_err());
    assert!(
        storage
            .upsert_edges(&[named("entrance", b), named("entrance", place)])
            .is_err()
    );
    assert!(g.get_all_edges()?.is_empty());
    storage.upsert_edges(&[named("entrance", b), named("password", place)])?;
    assert_eq!(g.get_all_edges()?.len(), 2);
    // Public row, private selector. Even direct incident availability requires the selector.
    let (_, cues) = g.viewpoint_canvas(Some(b))?;
    let key = EdgeKey::from(&assign("entrance", b));
    assert_eq!(
        cues.edges[&key].row.basis,
        u_forge_core::graph::viewpoint::Basis::HiddenEndpoint
    );
    assert!(
        !serde_json::to_string(&g.viewpoint(Some(b), Some(a), 0, 100)?)?.contains("same words")
    );
    assert!(serde_json::to_string(&g.viewpoint(Some(a), Some(b), 0, 100)?)?.contains("same words"));
    Ok(())
}

#[test]
fn parallel_edges_with_the_same_owners_obey_individual_selector_visibility() -> Result<()> {
    use u_forge_core::graph::viewpoint::{Availability::*, ContextRecord};
    let mut c = candidate()?;
    let actor = c.definitions.get_mut("actor").unwrap();
    actor["properties"]["rumors"]["visibility"] = json!("public");
    actor["edgeRules"]["mentions"] = json!({
        "endpoints":[
            {"targetType":"actor","sourceCollection":"rumors"},
            {"targetType":"actor","sourceCollection":"secrets"}
        ],"visibility":"public"
    });
    let dir = TempDir::new()?;
    let g = KnowledgeGraph::new(dir.path())?;
    g.get_schema_manager()
        .save_schema(c.validate(None)?.definition())?;
    let a = mara(&g)?;
    let b = add(&g, "actor", "Ivo")?;
    let mut actor = g.get_object(a)?.unwrap();
    actor.properties["rumors"] = json!([{"id":"entrance","claim":"public tale"}]);
    g.update_object(actor)?;
    let link = |collection: &str| {
        edge(a, "mentions", b).with_from_anchor(EdgeAnchor::new(collection, "entrance"))
    };
    let public = link("rumors");
    let private = link("secrets");
    put(&g, public.clone())?;
    put(&g, private.clone())?;
    let (rows, cues) = g.viewpoint_canvas(Some(b))?;
    assert_eq!(rows.edges.len(), 2);
    assert_eq!(
        cues.edges[&EdgeKey::from(&public)].row.availability,
        Connected
    );
    assert_eq!(
        cues.edges[&EdgeKey::from(&private)].row.availability,
        Unavailable
    );
    let page = g.viewpoint(Some(b), Some(a), 0, 100)?;
    assert!(page.records.iter().any(|r|matches!(r, ContextRecord::Property{field,value,..} if field=="rumors" && value[0]["claim"]=="public tale")));
    let projected = page
        .records
        .iter()
        .filter_map(|r| {
            if let ContextRecord::Relationship { key, .. } = r {
                Some(key.clone())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(projected, [EdgeKey::from(&public)]);
    Ok(())
}
