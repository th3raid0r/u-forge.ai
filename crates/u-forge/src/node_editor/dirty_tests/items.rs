use super::*;
use u_forge_core::{EdgeAnchor, EdgeType, SchemaIngestion};

fn world() -> (TempDir, Arc<KnowledgeGraph>, ObjectId, Edge) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let dir = TempDir::new().unwrap();
    let fixture = json!({
        "name": "actor",
        "properties": {
            "secrets": {"type":"array","items":{"type":"object","properties":{
                "token":{"type":"string","required":true},
                "title":{"type":"string"},
                "fact":{"type":"text","required":true,"validation":{"pattern":"\\S"}},
                "details":{"type":"object","properties":{"note":{"type":"text"}}},
                "archived":{"type":"boolean"}
            }}},
            "rumors":{"type":"array","items":{"type":"object","properties":{
                "id":{"type":"string","required":true},"claim":{"type":"text"}
            }}}
        },
        "anchors":{"secrets":{"key":"token","retired":"archived"},"rumors":{"key":"id"}},
        "anchoredEdges":[{"edgeType":"supports","sourceCollection":"secrets","targetType":"actor","targetCollection":"rumors"}]
    });
    std::fs::write(dir.path().join("actor.schema.json"), fixture.to_string()).unwrap();
    let schema =
        SchemaIngestion::load_schemas_from_directory(dir.path(), "imported_schemas", "1").unwrap();
    graph.get_schema_manager().save_schema(&schema).unwrap();
    let add = |name: &str| {
        let mut actor = ObjectMetadata::new("actor".into(), name.into());
        actor.properties = json!({
            "secrets":[{"token":"a","title":"Same","fact":"Door","details":{"note":"Keep"}},
                       {"token":"b","title":"Same","fact":"Passphrase"}],
            "rumors":[{"id":"a","claim":"Door"}]
        });
        graph.add_object(actor).unwrap()
    };
    let owner = add("Mara");
    let other = add("Ivo");
    let edge = Edge::new(owner, other, EdgeType::new("supports"))
        .with_from_anchor(EdgeAnchor::new("secrets", "a"))
        .with_to_anchor(EdgeAnchor::new("rumors", "a"));
    let mut edit = graph.begin_patch(owner).unwrap();
    edit.edges.push(EdgeEdit::Put(edge.clone()));
    graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
    (temp, graph, owner, edge)
}

#[gpui::test]
fn correct_reorder_cancel_and_retire_keep_exact_links(cx: &mut TestAppContext) {
    let (_temp, graph, id, edge) = world();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    cx.simulate_resize(gpui::size(gpui::px(440.), gpui::px(1200.)));
    cx.run_until_parked();
    let before = graph.get_object(id).unwrap().unwrap();
    click_control(cx, "Inspect secrets a");
    click_control(cx, "Correct secrets a");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("First");
    click_control(cx, "Down secrets a");
    panel.read_with(cx, |p, _| {
        assert_eq!(p.tabs[0].edited_values["secrets"][1]["fact"], "First");
        assert!(p.tabs[0].dirty);
    });
    click_control(cx, "Cancel secrets a");
    panel.read_with(cx, |p, _| assert!(!p.tabs[0].dirty));
    click_control(cx, "Inspect secrets a");
    click_control(cx, "Correct secrets a");
    click_control(cx, "Down secrets a");
    let field = panel.read_with(cx, |p, _| {
        p.tabs[0].edited_values["secrets"][1]["token"].clone()
    });
    assert_eq!(field, "a");
    click_control(cx, "Done secrets a");
    click_control(cx, "Inspect secrets a");
    click_control(cx, "Correct secrets a");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Corrected");
    assert_eq!(graph.get_object(id).unwrap().unwrap(), before);
    panel.update(cx, |panel, cx| {
        let result = panel.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
        panel.close_tab(0, cx);
        panel.open_or_focus_tab(id, cx);
    });
    cx.run_until_parked();
    let corrected = graph.get_object(id).unwrap().unwrap();
    let rows = &corrected.properties["secrets"];
    assert_eq!(rows[0], before.properties["secrets"][1]);
    assert_eq!(rows[1]["fact"], "Corrected");
    assert_eq!(rows[1]["details"]["note"], "Keep");
    assert_eq!(graph.get_relationships(id).unwrap(), [edge.clone()]);
    click_control(cx, "Inspect secrets a");
    click_control(cx, "Retire + new secrets a");
    cx.simulate_input("New intention");
    let key = panel.read_with(cx, |p, _| {
        p.tabs[0].edited_values["secrets"][2]["token"]
            .as_str()
            .unwrap()
            .to_owned()
    });
    assert!(uuid::Uuid::parse_str(&key).is_ok());
    panel.update(cx, |panel, cx| {
        let result = panel.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
        let rows = &panel.tabs[0].edited_values["secrets"];
        assert_eq!(rows[1]["archived"], true);
        assert_eq!(rows[1]["fact"], "Corrected");
        assert_eq!(rows[2], json!({"token":key,"fact":"New intention"}));
    });
    assert_eq!(graph.get_relationships(id).unwrap(), [edge]);
    assert!(
        graph
            .get_anchor_relationships(id, &EdgeAnchor::new("secrets", key))
            .unwrap()
            .is_empty()
    );
}
