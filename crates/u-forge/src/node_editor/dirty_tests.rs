use super::*;
use crate::ui::theme::UiTheme;
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use serde_json::json;
use tempfile::TempDir;
use u_forge_core::{ObjectTypeSchema, PropertySchema, SchemaDefinition};

fn open_bound_service(
    cx: &mut TestAppContext,
) -> (TempDir, Entity<NodeEditorPanel>, &mut VisualTestContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let schemas = graph.get_schema_manager();
    for (namespace, tags, description) in [
        (
            "imported_schemas",
            PropertySchema::array(PropertyType::String),
            PropertySchema::text("description"),
        ),
        (
            "archive",
            PropertySchema::string("tags"),
            PropertySchema::boolean("description"),
        ),
    ] {
        let mut schema = SchemaDefinition::new(namespace.into(), "1".into(), String::new());
        schema.add_object_type(
            "Service".into(),
            ObjectTypeSchema::new("Service".into(), String::new())
                .with_property("tags".into(), tags)
                .with_property("description".into(), description),
        );
        schemas.save_schema(&schema).unwrap();
    }
    let service = ObjectMetadata::new("Service".into(), "Search".into())
        .with_schema("archive".into())
        .with_json_property("tags".into(), json!("blue"))
        .with_json_property("description".into(), json!(false));
    let id = service.id;
    graph.add_object(service).unwrap();
    let snapshot = Arc::new(RwLock::new(
        u_forge_graph_view::build_snapshot(&graph).unwrap(),
    ));

    cx.update(UiTheme::init);
    let (panel, cx) = cx.add_window_view(|_, cx| {
        let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
        let mut panel = NodeEditorPanel::new(snapshot, selection, graph, cx);
        panel.open_or_focus_tab(id, cx);
        panel
    });
    cx.run_until_parked();
    panel.read_with(cx, |panel, _| assert!(!panel.has_dirty_tabs()));
    (temp, panel, cx)
}

fn save_and_reopen(
    panel: &Entity<NodeEditorPanel>,
    expected: serde_json::Value,
    cx: &mut VisualTestContext,
) {
    panel.update(cx, |panel, cx| {
        let tab = &panel.tabs[0];
        let id = tab.node_id;
        assert!(tab.dirty && tab.pinned);
        let result = panel.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
        assert!(!panel.has_dirty_tabs());
        panel.close_tab(0, cx);
        panel.open_or_focus_tab(id, cx);
        let tab = &panel.tabs[0];
        assert_eq!(tab.baseline.node.schema_name.as_deref(), Some("archive"));
        assert_eq!(tab.baseline.node.properties, expected);
        assert!(!tab.dirty);
    });
    cx.run_until_parked();
}

#[gpui::test]
fn bound_scalar_tags_save_reopen_and_revert(cx: &mut TestAppContext) {
    let (_temp, panel, cx) = open_bound_service(cx);
    let replace_tags = |value: &str, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            panel.read(cx).tabs[0].field_entities["tags"]
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        });
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(value);
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.tabs[0].edited_values["tags"], value)
        });
    };

    replace_tags("green", cx);
    save_and_reopen(&panel, json!({"tags": "green", "description": false}), cx);
    replace_tags("blue", cx);
    panel.read_with(cx, |panel, _| assert!(panel.has_dirty_tabs()));
    replace_tags("green", cx);
    panel.read_with(cx, |panel, _| assert!(!panel.has_dirty_tabs()));
}

#[gpui::test]
fn bound_boolean_description_save_reopen_and_revert(cx: &mut TestAppContext) {
    let (_temp, panel, cx) = open_bound_service(cx);
    let toggle = |cx: &mut VisualTestContext| {
        let checkbox = cx
            .debug_bounds("bool-description")
            .expect("description checkbox");
        cx.simulate_click(checkbox.center(), Modifiers::none());
        cx.run_until_parked();
    };

    toggle(cx);
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.tabs[0].edited_values["description"], true)
    });
    save_and_reopen(&panel, json!({"tags": "blue", "description": true}), cx);
    toggle(cx);
    panel.read_with(cx, |panel, _| assert!(panel.has_dirty_tabs()));
    toggle(cx);
    panel.read_with(cx, |panel, _| assert!(!panel.has_dirty_tabs()));
}

#[test]
fn empty_legacy_controls_stay_clean_after_reverting_edits() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    let original = ObjectMetadata::new("Service".into(), "Search".into());
    graph.add_object(original.clone()).unwrap();
    let mut tab = EditorTab::from_edit(graph.begin_patch(original.id).unwrap());
    tab.recompute_dirty();
    assert!(!tab.dirty);
    for (key, value, empty) in [
        ("tags", json!(["blue"]), json!([])),
        ("description", json!("notes"), json!("")),
    ] {
        tab.edited_values.insert(key.into(), value);
        tab.recompute_dirty();
        assert!(tab.dirty);
        tab.edited_values.insert(key.into(), empty);
        tab.recompute_dirty();
        assert!(!tab.dirty);
    }
}
