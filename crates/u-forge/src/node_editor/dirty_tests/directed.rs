use super::*;
use gpui::{
    base::test_support::{snapshots, texts},
    px, size,
};
use u_forge_core::{EdgeAnchor, EdgeKey, EdgeType, SchemaIngestion};

fn proposal() -> (TempDir, Arc<KnowledgeGraph>) {
    let temp = TempDir::new().unwrap();
    let g = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/drafts/sine-nomine/proposal/schemas");
    let schema =
        SchemaIngestion::load_schemas_from_directory(path, "imported_schemas", "1").unwrap();
    let preview = g.preview_imported_schemas(schema).unwrap();
    g.activate_schemas(&preview, &CancellationToken::new())
        .unwrap();
    (temp, g)
}

fn add(g: &KnowledgeGraph, kind: &str, name: &str, props: serde_json::Value) -> ObjectId {
    let mut obj = ObjectMetadata::new(kind.into(), name.into());
    obj.properties = props;
    g.add_object(obj).unwrap()
}

fn put(g: &KnowledgeGraph, edge: Edge) {
    let mut edit = g.begin_patch(edge.from).unwrap();
    edit.edges.push(EdgeEdit::Put(edge));
    g.commit_edit(&edit, &CancellationToken::new()).unwrap();
}

fn choose(cx: &mut VisualTestContext, name: &str, id: ObjectId) {
    click_control(cx, &format!("Choose {name} [{id}]"));
}

fn relationships(cx: &mut VisualTestContext) {
    cx.simulate_resize(size(px(550.), px(3600.)));
    cx.run_until_parked();
    click_control(cx, "Relationships");
}

fn type_field(cx: &mut VisualTestContext, selector: &'static str, value: &str) {
    click(cx, selector);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(value);
    cx.run_until_parked();
}

fn contains(cx: &mut VisualTestContext, part: &str) -> bool {
    cx.update(|w, _| {
        texts(w).iter().any(|t| t.text().contains(part))
            || snapshots(w)
                .iter()
                .any(|s| s.value().is_some_and(|v| v.contains(part)))
    })
}

fn open_edge(cx: &mut VisualTestContext, part: &str) -> String {
    let name = cx.update(|w, _| {
        snapshots(w)
            .into_iter()
            .find_map(|s| {
                let name = s.label()?;
                (name.starts_with("Edit ") && name.contains(part)).then(|| name.to_owned())
            })
            .unwrap_or_else(|| panic!("missing edit {part}"))
    });
    click_control(cx, &name);
    name
}

fn save(panel: &Entity<NodeEditorPanel>, cx: &mut VisualTestContext) {
    panel.update(cx, |p, cx| {
        let result = p.save_active_tab(cx);
        assert!(!result.has_failures(), "{:?}", result.user_diagnostic());
        assert_eq!(result.saved_ids.len(), 1);
    });
    cx.run_until_parked();
}

#[gpui::test]
fn incoming_disclosure_and_item_navigation_share_one_draft(cx: &mut TestAppContext) {
    let (_temp, g) = proposal();
    let mara = add(
        &g,
        "actor",
        "Mara",
        json!({"role":"miller","secrets":[
            {"id":"entrance","title":"Same","fact":"The third floorboard lifts a latch."},
            {"id":"password","title":"Same","fact":"Nine crows."},
            {"id":"old","fact":"Forgotten","retired":true}
        ]}),
    );
    let ivo = add(&g, "actor", "Ivo", json!({}));
    add(&g, "actor", "Mara", json!({}));
    let (panel, cx) = open_panel(g.clone(), ivo, cx);
    relationships(cx);
    click_control(cx, "Incoming was told by · actor · there: secrets");
    type_field(cx, "relationship-search", &mara.to_string());
    choose(cx, "Mara", mara);
    cx.update(|w, _| {
        assert!(
            !snapshots(w)
                .iter()
                .any(|s| s.label() == Some("From secrets old"))
        )
    });
    click_control(cx, "From secrets entrance");
    assert!(contains(cx, "third floorboard"));
    click_control(cx, "Stage");
    assert!(contains(cx, "message is required"));
    type_field(cx, "relationship-message", "Look below the mill");
    click_control(cx, "Stage");
    assert!(g.get_relationships(mara).unwrap().is_empty());
    panel.update(cx, |p, cx| {
        assert_eq!(p.tabs[0].baseline.edges.len(), 1);
        p.open_or_focus_tab(mara, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(contains(cx, "role · Public"));
    assert!(contains(cx, "secrets · Private"));
    assert!(contains(cx, "Same · Private · 1 links"));
    click_control(cx, "Inspect secrets entrance");
    let open = cx.update(|w, _| {
        snapshots(w)
            .into_iter()
            .find_map(|s| {
                s.label()
                    .filter(|l| l.starts_with("Open ") && l.contains("entrance"))
                    .map(str::to_owned)
            })
            .unwrap()
    });
    click_control(cx, &open);
    panel.read_with(cx, |p, _| assert_eq!(p.active_tab, Some(0)));
    assert!(contains(cx, "third floorboard"));
    assert!(contains(cx, "Look below the mill"));
    type_field(cx, "relationship-when", "Discard me");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    open_edge(cx, "shared_with");
    assert!(!contains(cx, "Discard me"));
    type_field(cx, "relationship-when", "During the siege");
    click_control(cx, "Stage");
    save(&panel, cx);
    let edges = g.get_relationships(ivo).unwrap();
    assert_eq!(edges, g.get_relationships(mara).unwrap());
    assert_eq!(edges.len(), 1);
    let e = &edges[0];
    assert_eq!(
        (e.from, e.to, e.edge_type.as_str()),
        (mara, ivo, "shared_with")
    );
    assert_eq!(e.from_anchor.as_ref().unwrap().key, "entrance");
    assert_eq!(e.metadata["message"], "Look below the mill");
    assert_eq!(e.metadata["when"], "During the siege");
    panel.update(cx, |p, cx| p.activate_tab(1, cx));
    cx.run_until_parked();
    click_control(cx, "Relationships");
    open_edge(cx, "shared_with");
    assert!(contains(cx, "third floorboard"));
    assert!(contains(cx, "During the siege"));
    type_field(cx, "relationship-when", "Later");
    click_control(cx, "Stage");
    save(&panel, cx);
    let mut expected = e.clone();
    expected.metadata.insert("when".into(), "Later".into());
    assert_eq!(g.get_relationships(ivo).unwrap(), vec![expected]);
}

#[gpui::test]
fn retarget_one_completion_by_key_after_reorder_and_reject_collision(cx: &mut TestAppContext) {
    let (_temp, g) = proposal();
    let actor = add(
        &g,
        "actor",
        "Mara",
        json!({"objectives":[
            {"id":"a","aim":"Same"},{"id":"b","aim":"Same"},{"id":"c","aim":"Same"},
            {"id":"x","aim":"Gone","retired":true}
        ]}),
    );
    let event = add(&g, "event", "Siege", json!({}));
    let completion = |key: &str| {
        Edge::new(event, actor, EdgeType::new("completes"))
            .with_to_anchor(EdgeAnchor::new("objectives", key))
            .with_metadata("outcome".into(), format!("Result {key}"))
    };
    put(&g, completion("a"));
    put(&g, completion("b"));
    let before = g.get_relationships(actor).unwrap();
    let (panel, cx) = open_panel(g.clone(), actor, cx);
    relationships(cx);
    open_edge(cx, "objectives [a]");
    click_control(cx, "To objectives b");
    click_control(cx, "Stage");
    assert!(contains(cx, "already exists"));
    click_control(cx, "To objectives c");
    click_control(cx, "Stage");
    assert!(contains(cx, "Result a"));
    assert_eq!(g.get_relationships(actor).unwrap(), before);
    panel.update(cx, |p, cx| {
        p.tabs[0]
            .edited_values
            .get_mut("objectives")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .reverse();
        cx.notify();
    });
    cx.run_until_parked();
    click_control(cx, "Confirm replacement");
    panel.read_with(cx, |p, _| assert_eq!(p.tabs[0].baseline.edges.len(), 2));
    save(&panel, cx);
    let after = g.get_relationships(actor).unwrap();
    assert_eq!(after.len(), 2);
    assert!(
        after.iter().any(
            |e| e.to_anchor.as_ref().unwrap().key == "c" && e.metadata["outcome"] == "Result a"
        )
    );
    assert!(
        after.iter().any(
            |e| e.to_anchor.as_ref().unwrap().key == "b" && e.metadata["outcome"] == "Result b"
        )
    );
    open_edge(cx, "objectives [b]");
    click_control(cx, "Unlink");
    assert_eq!(g.get_relationships(actor).unwrap().len(), 2);
    save(&panel, cx);
    assert_eq!(g.get_relationships(actor).unwrap().len(), 1);
    assert_eq!(
        g.get_object(actor).unwrap().unwrap().properties["objectives"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}

#[gpui::test]
fn single_target_self_link_keyboard_conflict_retains_input(cx: &mut TestAppContext) {
    let (_temp, g) = proposal();
    let a = add(&g, "event", "Scene", json!({}));
    let b = add(&g, "event", "Scene", json!({}));
    let edge =
        Edge::new(a, b, EdgeType::new("within")).with_metadata("detail".into(), "Start".into());
    put(&g, edge);
    let (panel, cx) = open_panel(g.clone(), a, cx);
    relationships(cx);
    cx.update(|w, cx| {
        UiTheme::set_sizes(cx, 24., 22.);
        w.set_rem_size(px(22.));
    });
    cx.simulate_resize(size(px(260.), px(3400.)));
    cx.run_until_parked();
    let name = open_edge(cx, "within");
    cx.update(|w, _| {
        for label in ["Cancel", "Stage", "Unlink"] {
            let b = snapshots(w)
                .into_iter()
                .find(|s| s.label() == Some(label))
                .unwrap()
                .bounds();
            assert!(
                b.left() >= px(0.) && b.right() <= px(260.) && b.size.width > px(0.),
                "{label}: {b:?}"
            );
        }
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|w, _| {
        assert_eq!(
            snapshots(w)
                .into_iter()
                .find(|s| s.label() == Some(&name))
                .unwrap()
                .focused(),
            Some(true)
        )
    });
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    type_field(cx, "relationship-search", &a.to_string());
    choose(cx, "Scene", a);
    click_control(cx, "Stage");
    click_control(cx, "Confirm replacement");
    save(&panel, cx);
    assert!(g.get_relationships(b).unwrap().is_empty());
    let mut peer = g.get_relationships(a).unwrap().remove(0);
    assert_eq!((peer.from, peer.to), (a, a));
    open_edge(cx, "within");
    type_field(cx, "relationship-detail", "My revision");
    click_control(cx, "Stage");
    peer.metadata
        .insert("detail".into(), "External revision".into());
    put(&g, peer.clone());
    panel.update(cx, |p, cx| {
        assert!(p.save_active_tab(cx).has_failures());
        assert!(p.tabs[0].dirty);
        assert_eq!(
            p.incident(0)[&EdgeKey::from(&peer)].metadata["detail"],
            "My revision"
        );
    });
    assert_eq!(g.get_relationships(a).unwrap(), vec![peer]);
}
