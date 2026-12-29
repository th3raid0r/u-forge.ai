use super::*;
use crate::ui::click_control;
use std::{fs, path::Path};
use u_forge_core::{
    ObjectBuilder, SchemaIngestion,
    schema::package::{Candidate, Origin, Rule},
};

fn preview(cx: &mut gpui::VisualTestContext, path: &Path) {
    click_control(cx, "File");
    click_control(cx, "Import Schema…");
    let file = path.is_file();
    click_control(
        cx,
        if file {
            "Choose file…"
        } else {
            "Browse for a path"
        },
    );
    cx.simulate_path_prompt_response(|opts| {
        assert_eq!(
            (opts.files, opts.directories, opts.multiple),
            (file, !file, false)
        );
        Some(vec![path.to_owned()])
    });
    cx.run_until_parked();
    click_control(cx, "Preview");
}

fn assert_decline_only(cx: &mut gpui::VisualTestContext) {
    cx.update(|window, _| {
        let controls = gpui::base::test_support::snapshots(window);
        assert!(controls.iter().any(|el| el.label() == Some("Decline")));
        assert!(
            !controls
                .iter()
                .any(|el| el.label().is_some_and(|s| s.starts_with("Apply")))
        );
    });
    click_control(cx, "Decline");
}

#[gpui::test]
fn import_schema_direct_v2_keeps_existing_facts(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let graph = &fixture.graph;
    let v1 = TempDir::new().unwrap();
    fs::write(
        v1.path().join("u-forge-default.v1.ontology.json"),
        include_bytes!("../../../../../defaults/ontology/u-forge-default.v1.ontology.json"),
    )
    .unwrap();
    let original = SchemaIngestion::load_import_directory(v1.path()).unwrap();
    graph
        .activate_schemas(
            &graph.preview_imported_schemas(original).unwrap(),
            &CancellationToken::new(),
        )
        .unwrap();
    let mara = ObjectBuilder::custom("actor".into(), "Mara".into())
        .with_property("role".into(), "ferryman".into())
        .build();
    graph.add_object(mara.clone()).unwrap();
    let old = graph.ontology();
    let latest = crate::startup::packaged_defaults_dir()
        .unwrap()
        .join("schemas/u-forge-default/v2");
    let view = fixture.start(build_snapshot(graph).unwrap(), cx);
    let (_, cx) = cx.add_window_view(|window, cx| gpui::base::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    preview(cx, &latest);
    click_control(cx, "Decline");
    assert!(Arc::ptr_eq(&old, &graph.ontology()));
    preview(cx, &latest.join("schema.json"));
    click_control(cx, "Apply definitions");
    assert!(view.read_with(cx, |app, _| app.previous_schemas.is_some()));
    let reopened = KnowledgeGraph::with_storage_config(&fixture.config.storage).unwrap();
    assert_eq!(
        reopened
            .ontology()
            .object("actor", None)
            .unwrap()
            .schema
            .version,
        "2"
    );
    assert_eq!(reopened.get_object(mara.id).unwrap(), Some(mara));
}

#[gpui::test]
fn import_schema_package_repairs_only_on_approved_current_preview(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let graph = &fixture.graph;
    let loose = TempDir::new().unwrap();
    let packages = TempDir::new().unwrap();
    fs::write(
        loose.path().join("location.json"),
        json!({
            "name":"add_location", "properties":{"description":{"type":"string"}}
        })
        .to_string(),
    )
    .unwrap();
    let rules = SchemaIngestion::load_import_directory(loose.path()).unwrap();
    graph
        .activate_schemas(
            &graph.preview_imported_schemas(rules).unwrap(),
            &CancellationToken::new(),
        )
        .unwrap();
    let pier = ObjectBuilder::location("Salt Pier".into())
        .with_description("The bell rings below the water.".into())
        .build();
    graph.add_object(pier.clone()).unwrap();
    graph.refresh_search(&CancellationToken::new()).unwrap();
    let words = |term| {
        graph
            .search_chunks_fts(term, 1)
            .unwrap()
            .first()
            .map(|hit| hit.1)
    };
    assert_eq!(words("bell"), Some(pier.id));
    assert_eq!(words("slackwater"), None);
    let root = Candidate::legacy("coast", loose.path()).unwrap();
    let start = root.publish(packages.path()).unwrap();
    let mut change = root.successor().unwrap();
    change.definitions.get_mut("location").unwrap()["properties"] = json!({
        "landmark":{"type":"string"}, "tide":{"type":"string","required":true}
    });
    let Origin::Upgrade { rules, .. } = &mut change.origin else {
        unreachable!()
    };
    rules.push(Rule::Rename {
        object: "location".into(),
        from: "description".into(),
        to: "landmark".into(),
    });
    rules.push(Rule::DefaultIfAbsent {
        object: "location".into(),
        field: "tide".into(),
        value: json!("slackwater"),
    });
    let target = change.validate(Some(&root)).unwrap();
    let path = target.publish(packages.path()).unwrap();
    let mut blocked = target.successor().unwrap();
    blocked.definitions.get_mut("location").unwrap()["properties"]["pilot"] =
        json!({"type":"string","required":true});
    let blocked = blocked
        .validate(Some(&target))
        .unwrap()
        .publish(packages.path())
        .unwrap();
    let view = fixture.start(build_snapshot(graph).unwrap(), cx);
    let (_, cx) = cx.add_window_view(|window, cx| gpui::base::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    let old = graph.ontology();
    preview(cx, &blocked);
    assert_decline_only(cx);
    preview(cx, &path);
    click_control(cx, "Decline");
    assert!(Arc::ptr_eq(&old, &graph.ontology()));
    assert_eq!(graph.get_object(pier.id).unwrap().as_ref(), Some(&pier));
    preview(cx, &path);
    fs::remove_file(&path).unwrap();
    click_control(cx, "Apply repairs");
    assert_decline_only(cx);
    assert!(Arc::ptr_eq(&old, &graph.ontology()));
    assert_eq!(graph.get_object(pier.id).unwrap().as_ref(), Some(&pier));
    target.publish(packages.path()).unwrap();

    // Adopting the matching root alone records its version but rewrites no facts.
    preview(cx, &start);
    click_control(cx, "Apply package");
    assert_eq!(
        graph.installed_package(packages.path()).unwrap().as_ref(),
        Some(root.identity())
    );
    assert_eq!(graph.get_object(pier.id).unwrap().as_ref(), Some(&pier));

    preview(cx, &path);
    click_control(cx, "Apply repairs");
    assert!(view.read_with(cx, |app, _| app.previous_schemas.is_none()
        && app.state.schema_loaded));
    assert_eq!(words("slackwater"), Some(pier.id));
    let reopened = KnowledgeGraph::with_storage_config(&fixture.config.storage).unwrap();
    assert_eq!(
        reopened
            .installed_package(packages.path())
            .unwrap()
            .as_ref(),
        Some(target.identity())
    );
    assert_eq!(
        reopened.get_object(pier.id).unwrap().unwrap().properties,
        json!({
            "landmark":"The bell rings below the water.", "tide":"slackwater"
        })
    );
    preview(cx, &path);
    assert_decline_only(cx);
    preview(cx, &blocked);
    assert_decline_only(cx);
}
