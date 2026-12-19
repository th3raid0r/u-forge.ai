use super::*;
mod directed;
mod items;
use crate::ui::theme::UiTheme;
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use serde_json::json;
use tempfile::TempDir;
use u_forge_core::{ObjectTypeSchema, PropertySchema, SchemaDefinition};

#[path = "../../../u-forge-core/tests/support/location_world.rs"]
mod location_world;
#[path = "../../../u-forge-core/tests/support/pairs.rs"]
mod pairs;

use crate::ui::click_control;

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn narrow_evidence_link_distinguishes_duplicates_and_only_stages_confirmation(
    cx: &mut TestAppContext,
) {
    use gpui::base::test_support::{snapshots, texts};
    use gpui::{px, size};
    use location_world::{VAULT, WARDEN};

    let temp = TempDir::new().unwrap();
    let graph = Arc::new(
        futures::executor::block_on(location_world::world(
            temp.path(),
            Some("Windport"),
            Some("Windport"),
        ))
        .unwrap(),
    );
    let before = graph.find_by_name("npc", WARDEN).unwrap().remove(0);
    let old = graph.get_relationships(before.id).unwrap();
    let name = "Chroniclevault".repeat(6);
    let mut vault = graph.find_by_name("location", VAULT).unwrap().remove(0);
    let target = vault.id;
    let mut windport = graph.get_object(old[0].to).unwrap().unwrap();
    for node in [&mut windport, &mut vault] {
        node.name = name.clone();
        graph.update_object(node.clone()).unwrap();
    }
    let (panel, cx) = open_panel(graph.clone(), before.id, cx);
    let viewport = size(px(260.), px(900.));
    cx.simulate_resize(viewport);
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    click_control(cx, "Choose location by ID (located_in)");
    click_control(cx, &format!("{name} · location [{target}]"));
    let assert_staged = |cx: &mut VisualTestContext, expected| {
        panel.read_with(cx, |p, _| {
            let tab = &p.tabs[0];
            assert_eq!(tab.edited_edges[0].to, Some(target));
            assert_eq!(
                tab.baseline.confirmations().get("located_in").copied(),
                expected
            );
        });
        assert_eq!(
            graph.get_object(before.id).unwrap().unwrap().properties,
            before.properties
        );
        assert_eq!(graph.get_relationships(before.id).unwrap(), old);
    };
    assert_staged(cx, None);
    let identity = format!("{name} [{target}]");
    let confirm = format!("Confirm and archive original on Save: {identity}");
    let undo = format!("Undo confirmation: {identity}");
    for (action, expected) in [(&confirm, Some(target)), (&undo, None)] {
        let link = |cx: &mut VisualTestContext| {
            cx.update(|window, _| {
                snapshots(window)
                    .into_iter()
                    .find(|el| el.label() == Some(action.as_str()))
                    .unwrap()
            })
        };
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            assert!(tree["nodes"].as_object().unwrap().values().any(|node| {
                let aria = &node["aria"];
                aria["role"] == "Link" && aria["label"] == action.as_str()
            }));
        });
        let text = cx.update(|window, _| {
            texts(window)
                .into_iter()
                .find(|t| t.text() == identity)
                .unwrap()
        });
        let bounds = text.bounds();
        assert!(text.visible() && bounds.size.height > px(40.), "{bounds:?}");
        let button = link(cx).bounds();
        assert!(bounds.bottom() <= button.top(), "{bounds:?} {button:?}");
        for b in [bounds, button] {
            assert!(
                b.left() >= px(0.)
                    && b.right() <= viewport.width
                    && b.top() >= px(0.)
                    && b.bottom() <= viewport.height,
                "{b:?}"
            );
        }
        for _ in 0..20 {
            if link(cx).focused() == Some(true) {
                break;
            }
            cx.simulate_keystrokes("tab");
        }
        assert_eq!(link(cx).focused(), Some(true));
        cx.simulate_keystrokes("shift-tab");
        assert_ne!(link(cx).focused(), Some(true));
        cx.simulate_keystrokes("tab");
        assert_eq!(link(cx).focused(), Some(true));
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        cx.run_until_parked();
        assert_staged(cx, expected);
    }
    click_control(cx, &confirm);
    assert_staged(cx, Some(target));
    click_control(cx, &undo);
    assert_staged(cx, None);
}

#[gpui::test]
fn warden_id_field_moves_in_one_save_and_reopens_offline(cx: &mut TestAppContext) {
    use location_world::{VAULT, WARDEN};
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(
        futures::executor::block_on(location_world::world(
            temp.path(),
            Some("Windport"),
            Some("Windport"),
        ))
        .unwrap(),
    );
    let before = graph.find_by_name("npc", WARDEN).unwrap().remove(0);
    let id = before.id;
    let mut vault = graph.find_by_name("location", VAULT).unwrap().remove(0);
    let old = graph.get_relationships(id).unwrap();
    graph
        .save_layout(&[(id, -125.5, 42.0), (vault.id, 80.0, -90.5)])
        .unwrap();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    panel.read_with(cx, |panel, _| {
        let tab = &panel.tabs[0];
        assert!(!tab.field_entities.contains_key("currentLocation"));
        assert!(!tab.field_entities.contains_key("originalLocationEvidence"));
    });
    assert!(before.properties.get("originalLocationEvidence").is_none());
    click_control(cx, "Visibility for originalLocationEvidence: Unmarked");
    click_control(cx, "Private");
    let windport = old[0].to;
    panel.update(cx, |panel, cx| {
        panel.tabs[0].pinned = true;
        panel.open_or_focus_tab(windport, cx);
        panel.tabs[1].pinned = true;
        panel.open_or_focus_tab(vault.id, cx);
        panel.tabs[2].pinned = true;
        panel.open_or_focus_tab(id, cx);
    });
    cx.run_until_parked();
    click_control(cx, "Choose location by ID (located_in)");
    assert_eq!(candidates(cx).len(), 2);
    click_control(cx, &format!("{VAULT} · location [{}]", vault.id));
    let confirm = format!(
        "Confirm and archive original on Save: {VAULT} [{}]",
        vault.id
    );
    click_control(cx, &confirm);
    click_control(cx, &format!("Undo confirmation: {VAULT} [{}]", vault.id));
    assert!(panel.read_with(cx, |p, _| p.tabs[0].baseline.confirmations().is_empty()));
    click_control(cx, &confirm);
    panel.update(cx, |panel, cx| {
        assert_eq!(panel.tabs[0].edited_edges[0].to, Some(vault.id));
        assert_eq!(
            panel.tabs[0].baseline.confirmations()["located_in"],
            vault.id
        );
        assert_eq!(graph.get_relationships(id).unwrap(), old);
        let result = panel.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
        panel.open_or_focus_tab(windport, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("inverse-hosts").is_none());
    panel.update(cx, |panel, cx| panel.open_or_focus_tab(vault.id, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("inverse-hosts").is_some());
    click_control(cx, "Relationships");
    assert!(cx.debug_bounds("inverse-hosts").is_some());
    vault.name = "Chroniclevault".into();
    graph.update_object(vault.clone()).unwrap();
    let reopened = KnowledgeGraph::new(temp.path()).unwrap();
    reopened.refresh_search(&CancellationToken::new()).unwrap();
    let saved = reopened.get_object(id).unwrap().unwrap();
    assert_eq!(
        saved.visibility_overrides["originalLocationEvidence"],
        u_forge_core::schema::Visibility::Private
    );
    assert_eq!(saved.properties["role"], "Warden of Windport");
    assert_eq!(
        saved.properties["description"],
        before.properties["description"]
    );
    assert!(saved.properties.get("currentLocation").is_none());
    let evidence: serde_json::Value = serde_json::from_str(
        saved.properties["originalLocationEvidence"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(evidence, json!({"text":"Windport","originalEdges":old}));
    let hits = reopened.search_chunks_fts("Chroniclevault", 10).unwrap();
    assert!(hits.iter().any(|h| {
        h.1 == id
            && h.2.contains("Warden Mira Reed located_in Chroniclevault")
            && h.2
                .contains(&format!("/relationships/located_in/{id}/{}", vault.id))
    }));
    let snapshot = u_forge_graph_view::build_snapshot(&reopened).unwrap();
    assert_eq!(snapshot.edges.len(), 1);
    let edge = &snapshot.edges[0];
    assert_eq!(snapshot.nodes[edge.source_idx].id, id);
    assert_eq!(snapshot.nodes[edge.target_idx].id, vault.id);
    assert_eq!(snapshot.nodes[edge.target_idx].name, "Chroniclevault");
    assert_eq!(
        snapshot.nodes[edge.source_idx].position.to_array(),
        [-125.5, 42.0]
    );
    assert_eq!(
        snapshot.nodes[edge.target_idx].position.to_array(),
        [80.0, -90.5]
    );
    panel.update(cx, |panel, cx| {
        *panel.snapshot.write() = snapshot;
        while !panel.tabs.is_empty() {
            panel.close_tab(0, cx);
        }
        panel.open_or_focus_tab(id, cx);
        let tab = &panel.tabs[panel.active_tab.unwrap()];
        assert_eq!(tab.edited_edges[0].to_name, "Chroniclevault");
        assert_eq!(tab.visibility("originalLocationEvidence"), "Private");
        assert!(!tab.field_entities.contains_key("currentLocation"));
    });
}

#[gpui::test]
fn details_retains_draft_and_selection_across_tabs(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(
        futures::executor::block_on(location_world::world(temp.path(), Some("Windport"), None))
            .unwrap(),
    );
    let id = graph.find_by_name("npc", location_world::WARDEN).unwrap()[0].id;
    let other = graph
        .find_by_name("location", location_world::VAULT)
        .unwrap()[0]
        .id;
    let (panel, cx) = open_panel(graph, id, cx);
    let field = panel.read_with(cx, |p, _| {
        assert!(!p.tabs[0].dirty);
        p.tabs[0].field_entities["role"].clone()
    });
    cx.update(|window, cx| field.focus_handle(cx).focus(window, cx));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Mayor");
    cx.simulate_keystrokes("shift-left");
    panel.update(cx, |p, cx| {
        assert!(p.tabs[0].dirty);
        p.open_or_focus_tab(other, cx);
        cx.notify();
    });
    cx.run_until_parked();
    panel.update(cx, |p, cx| {
        assert_eq!(p.active_tab, Some(1));
        assert!(!p.tabs[1].dirty);
        p.activate_tab(0, cx);
    });
    cx.run_until_parked();
    panel.read_with(cx, |p, cx| {
        assert_eq!(p.tabs[0].edited_values["role"], json!("Mayor"));
        assert_eq!(p.tabs[0].field_entities["role"], field);
        assert_eq!(field.read(cx).selected_text(cx), "r");
    });
}

fn candidates(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|window, _| {
        let mut rows = gpui::base::test_support::snapshots(window)
            .into_iter()
            .filter(|row| row.role() == Some(gpui::Role::ListItem) && row.visible())
            .collect::<Vec<_>>();
        // The registry is unordered. Keyboard navigation follows visual order.
        rows.sort_by_key(|row| row.bounds().top());
        rows.into_iter()
            .filter_map(|row| row.label().map(str::to_owned))
            .collect()
    })
}

#[gpui::test]
fn relationship_picker_receives_filter_and_keyboard_choice(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(
        futures::executor::block_on(location_world::world(
            temp.path(),
            Some("Windport"),
            Some("Windport"),
        ))
        .unwrap(),
    );
    let id = graph.find_by_name("npc", location_world::WARDEN).unwrap()[0].id;
    let (panel, cx) = open_panel(graph, id, cx);
    click_control(cx, "Choose location by ID (located_in)");
    cx.simulate_keystrokes("down up escape");
    panel.read_with(cx, |p, _| assert!(!p.has_dirty_tabs()));
    cx.simulate_keystrokes("down");
    cx.simulate_input("vault");
    cx.run_until_parked();
    assert_eq!(candidates(cx).len(), 1);
    cx.simulate_keystrokes("enter");
    panel.read_with(cx, |p, _| {
        assert!(p.has_dirty_tabs());
        assert_eq!(p.tabs[0].edited_edges[0].to_name, location_world::VAULT);
    });
}

fn refresh_objects(panel: &Entity<NodeEditorPanel>, cx: &mut VisualTestContext) {
    panel.update(cx, |p, cx| {
        *p.snapshot.write() = u_forge_graph_view::build_snapshot(&p.graph).unwrap();
        cx.notify();
    });
    cx.run_until_parked();
}

#[gpui::test]
fn relationship_picker_tracks_ids_across_filter_refresh_removal_and_tabs(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    graph
        .get_schema_manager()
        .save_schema(&pairs::rules(temp.path(), "Bell", "one").unwrap())
        .unwrap();
    let add = |kind: &str, name: &str| {
        graph
            .add_object(ObjectMetadata::new(kind.into(), name.into()))
            .unwrap()
    };
    let oath = add("Oath", "First");
    let other = add("Oath", "Second");
    let a = add("Bell", "Echo");
    let b = add("Bell", "Echo");
    let (panel, cx) = open_panel(graph.clone(), oath, cx);
    const FIELD: &str = "Choose Bell by ID (binds)";
    click_control(cx, FIELD);
    cx.simulate_input("Echo");
    cx.simulate_keystrokes("escape");
    panel.read_with(cx, |p, _| {
        assert!(p.tabs[0].edited_edges.is_empty());
        assert!(!p.has_dirty_tabs());
    });

    cx.simulate_keystrokes("down");
    cx.simulate_input("Echo");
    cx.run_until_parked();
    let titles = candidates(cx);
    assert_eq!(titles.len(), 2);
    let (removed, chosen) = if a.to_string() < b.to_string() {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(
        titles,
        [removed, chosen].map(|id| format!("Echo · Bell [{id}]"))
    );
    cx.simulate_keystrokes("down");
    let mut renamed = graph.get_object(chosen).unwrap().unwrap();
    renamed.name = "Alpha".into();
    graph.update_object(renamed).unwrap();
    refresh_objects(&panel, cx);
    cx.simulate_keystrokes("enter");
    panel.read_with(cx, |p, _| {
        assert_eq!(p.tabs[0].edited_edges.len(), 1);
        assert_eq!(p.tabs[0].edited_edges[0].to, Some(chosen));
        assert_eq!(p.tabs[0].edited_edges[0].to_name, "Alpha");
        assert!(p.tabs[0].dirty);
    });

    click_control(cx, "Relationships");
    click_control(cx, "Relationship 1 target");
    cx.simulate_input(&removed.to_string());
    cx.run_until_parked();
    assert_eq!(candidates(cx), [format!("Echo · Bell [{removed}]")]);
    graph.delete_object(removed).unwrap();
    add("Bell", "Echo");
    refresh_objects(&panel, cx);
    click_control(cx, &format!("Echo · Bell [{removed}]"));
    panel.read_with(cx, |p, _| {
        assert_eq!(p.tabs[0].edited_edges[0].to, Some(chosen))
    });

    click_control(cx, "Relationship 1 target");
    assert!(
        candidates(cx)
            .iter()
            .all(|title| !title.contains(&removed.to_string()))
    );
    cx.simulate_input("Echo");
    panel.update(cx, |p, cx| {
        p.open_or_focus_tab(other, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(candidates(cx).is_empty());
    cx.simulate_keystrokes("enter");
    panel.update(cx, |p, cx| {
        assert_eq!(p.active_tab, Some(1));
        assert!(!p.tabs[1].dirty);
        assert!(p.tabs[1].edited_edges.is_empty());
        assert_eq!(p.tabs[0].edited_edges[0].to, Some(chosen));
        p.activate_tab(0, cx);
    });
    cx.run_until_parked();
    click_control(cx, "Relationship 1 target");
    click_control(cx, &format!("Alpha · Bell [{chosen}]"));
    panel.update(cx, |p, cx| {
        assert_eq!(p.save_active_tab(cx).saved_ids, [oath])
    });
    assert_eq!(graph.get_relationships(oath).unwrap()[0].to, chosen);
}

#[gpui::test]
fn defer_resolution_after_removing_confirmed_target(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(
        futures::executor::block_on(location_world::world(temp.path(), Some("Windport"), None))
            .unwrap(),
    );
    let id = graph.find_by_name("npc", location_world::WARDEN).unwrap()[0].id;
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    cx.update(|window, cx| {
        panel.read(cx).tabs[0].field_entities["role"]
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Mayor");
    click_control(cx, "Choose location by ID (located_in)");
    let first = candidates(cx).remove(0);
    click_control(cx, &first);
    let target = first.replace(" · location", "");
    click_control(
        cx,
        &format!("Confirm and archive original on Save: {target}"),
    );
    assert_eq!(
        panel.read_with(cx, |p, _| p.tabs[0].baseline.confirmations().len()),
        1
    );
    click_control(cx, "Relationships");
    click(cx, "remove-edge-0");
    panel.update(cx, |panel, cx| {
        assert!(panel.tabs[0].edited_edges.is_empty());
        let result = panel.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
    });
    let saved = graph.get_object(id).unwrap().unwrap();
    assert_eq!(saved.properties["role"], "Mayor");
    assert_eq!(saved.properties["currentLocation"], "Windport");
    assert!(saved.properties.get("originalLocationEvidence").is_none());
    assert!(graph.get_relationships(id).unwrap().is_empty());
}

#[gpui::test]
fn oath_id_picker_and_atomic_rejected_replacement_keep_draft(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    graph
        .get_schema_manager()
        .save_schema(&pairs::rules(temp.path(), "Bell", "one").unwrap())
        .unwrap();
    let add = |kind: &str| {
        graph
            .add_object(ObjectMetadata::new(kind.into(), kind.into()))
            .unwrap()
    };
    let oath = add("Oath");
    let bell = add("Bell");
    let door = add("Door");
    let (panel, cx) = open_panel(graph.clone(), oath, cx);
    click_control(cx, "Choose Bell by ID (binds)");
    let title = format!("Bell · Bell [{bell}]");
    assert_eq!(candidates(cx), std::slice::from_ref(&title));
    click_control(cx, &title);
    panel.update(cx, |panel, cx| {
        assert_eq!(panel.save_active_tab(cx).saved_ids, [oath]);
        let tab = &mut panel.tabs[0];
        tab.edited_edges[0].to = Some(door);
        tab.edited_values
            .insert("name".into(), json!("Uncommitted"));
        tab.recompute_dirty();
        assert!(panel.save_active_tab(cx).has_failures());
        assert!(panel.tabs[0].dirty);
        assert_eq!(panel.tabs[0].edited_edges[0].to, Some(door));
        assert_eq!(graph.get_relationships(oath).unwrap()[0].to, bell);
        assert_eq!(graph.get_object(oath).unwrap().unwrap().name, "Oath");
        panel.tabs[0].edited_edges[0].to = Some(bell);
        assert_eq!(panel.save_active_tab(cx).saved_ids, [oath]);
    });
}

#[gpui::test]
fn enum_select_commits_only_confirmed_values(cx: &mut TestAppContext) {
    let (_temp, panel, cx) = open_bound_service(cx);
    click_control(cx, "status");
    cx.simulate_keystrokes("down escape");
    panel.read_with(cx, |p, _| assert!(!p.has_dirty_tabs()));
    let trigger = panel.read_with(cx, |p, cx| p.enum_fields["status"].0.focus_handle(cx));
    cx.update(|window, _| assert!(trigger.is_focused(window)));
    cx.simulate_keystrokes("tab");
    cx.update(|window, _| assert!(!trigger.is_focused(window)));
    cx.simulate_keystrokes("shift-tab");
    cx.update(|window, _| assert!(trigger.is_focused(window)));
    cx.simulate_keystrokes("down down enter");
    panel.read_with(cx, |p, _| {
        assert_eq!(p.tabs[0].edited_values["status"], json!("final"));
        assert!(p.has_dirty_tabs());
    });
    click_control(cx, "status");
    click_control(cx, "draft");
    panel.read_with(cx, |p, _| assert!(!p.has_dirty_tabs()));
}

#[gpui::test]
fn enum_selection_belongs_to_the_visible_draft(cx: &mut TestAppContext) {
    let (_temp, panel, cx) = open_bound_service(cx);
    click_control(cx, "status");
    cx.simulate_keystrokes("down");
    let draft = ObjectMetadata::new("Service".into(), "Second".into())
        .with_schema("archive".into())
        .with_json_property("status".into(), json!("draft"));
    let draft_id = draft.id;
    panel.update(cx, |p, cx| {
        p.tabs[0].pinned = true;
        p.open_new_draft(draft, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(candidates(cx).is_empty());
    click_control(cx, "status");
    click_control(cx, "final");
    panel.update(cx, |p, cx| {
        assert!(!p.tabs[0].dirty);
        assert_eq!(p.tabs[0].edited_values["status"], json!("draft"));
        assert_eq!(p.tabs[1].node_id, draft_id);
        assert!(p.tabs[1].dirty);
        assert_eq!(p.tabs[1].edited_values["status"], json!("final"));
        assert!(p.graph.get_object(draft_id).unwrap().is_none());
        assert_eq!(p.save_active_tab(cx).saved_ids, [draft_id]);
        assert_eq!(
            p.graph.get_object(draft_id).unwrap().unwrap().properties["status"],
            json!("final")
        );
    });
}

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
                .with_property(
                    "status".into(),
                    PropertySchema::new(
                        PropertyType::Enum(vec!["draft".into(), "final".into()]),
                        "Status".into(),
                    ),
                )
                .with_property("tags".into(), tags)
                .with_property("description".into(), description),
        );
        schemas.save_schema(&schema).unwrap();
    }
    let service = ObjectMetadata::new("Service".into(), "Search".into())
        .with_schema("archive".into())
        .with_json_property("status".into(), json!("draft"))
        .with_json_property("tags".into(), json!("blue"))
        .with_json_property("description".into(), json!(false));
    let id = service.id;
    graph.add_object(service).unwrap();
    let (panel, cx) = open_panel(graph, id, cx);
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
fn new_draft_accepts_required_empty_values_and_primitive_lists(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let mut schema = SchemaDefinition::new("imported_schemas".into(), "1".into(), String::new());
    schema.add_object_type(
        "Service".into(),
        ObjectTypeSchema::new("Service".into(), String::new())
            .with_property("tags".into(), PropertySchema::array(PropertyType::String))
            .with_property("annotation".into(), PropertySchema::string("Annotation"))
            .with_property("scores".into(), PropertySchema::array(PropertyType::Number))
            .with_property("flags".into(), PropertySchema::array(PropertyType::Boolean))
            .with_required_property("annotation".into())
            .with_required_property("scores".into())
            .with_required_property("flags".into())
            .with_required_property("tags".into()),
    );
    graph.get_schema_manager().save_schema(&schema).unwrap();
    let first = graph
        .add_object(
            ObjectMetadata::new("Service".into(), "First".into())
                .with_json_property("tags".into(), json!([]))
                .with_json_property("annotation".into(), json!(""))
                .with_json_property("scores".into(), json!([]))
                .with_json_property("flags".into(), json!([])),
        )
        .unwrap();
    let (panel, cx) = open_panel(graph.clone(), first, cx);
    let draft = ObjectMetadata::new("Service".into(), "Second".into());
    let id = draft.id;
    panel.update(cx, |p, cx| {
        p.open_new_draft(draft, cx);
        cx.notify();
    });
    cx.simulate_resize(gpui::size(gpui::px(550.), gpui::px(1400.)));
    cx.run_until_parked();
    cx.update(|window, cx| {
        let p = panel.read(cx);
        p.tabs[p.active_tab.unwrap()].field_entities["annotation"]
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    });
    cx.simulate_input("x");
    cx.simulate_keystrokes("ctrl-a backspace");
    for (key, text) in [("scores", "7"), ("flags", "true")] {
        click_control(cx, &format!("Add to {key}"));
        cx.simulate_input(text);
        cx.simulate_keystrokes("enter");
    }
    panel.update(cx, |p, cx| {
        let result = p.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
    });
    assert_eq!(
        graph.get_object(id).unwrap().unwrap().properties,
        json!({"tags":[], "annotation":"", "scores":[7.0], "flags":[true]})
    );
}

#[gpui::test]
fn clearing_schema_keeps_absent_field_overrides_resettable(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let mut schema = SchemaDefinition::new("imported_schemas".into(), "1".into(), String::new());
    schema.add_object_type(
        "actor".into(),
        ObjectTypeSchema::new("actor".into(), String::new())
            .with_property("role".into(), PropertySchema::string("Role")),
    );
    let token = CancellationToken::new();
    let preview = graph.preview_imported_schemas(schema.clone()).unwrap();
    graph.activate_schemas(&preview, &token).unwrap();
    let id = graph
        .add_object(ObjectMetadata::new("actor".into(), "Mara".into()))
        .unwrap();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    click_control(cx, "Visibility for role: Unmarked");
    click_control(cx, "Public");
    panel.update(cx, |p, cx| {
        assert_eq!(p.save_active_tab(cx).saved_ids, [id])
    });
    let clear = graph.preview_clear_schemas().unwrap();
    graph.activate_schemas(&clear, &token).unwrap();
    schema
        .object_types
        .get_mut("actor")
        .unwrap()
        .properties
        .remove("role");
    let blocked = graph.preview_imported_schemas(schema.clone()).unwrap();
    assert!(blocked.conflicts().iter().any(|m| m.contains("role")));
    panel.update(cx, |p, cx| {
        p.refresh_clean_edges(HashMap::from([(id, graph.begin_patch(id).unwrap())]), cx);
        assert_eq!(p.tabs[0].visibility("role"), "Unmarked");
        cx.notify();
    });
    cx.run_until_parked();
    click_control(cx, "Reset visibility for role");
    click_control(cx, "Undo reset visibility for role");
    panel.update(cx, |p, cx| {
        assert!(!p.has_dirty_tabs());
        p.close_tab(0, cx);
        p.open_or_focus_tab(id, cx);
        cx.notify();
    });
    cx.run_until_parked();
    click_control(cx, "Reset visibility for role");
    panel.update(cx, |p, cx| {
        assert_eq!(p.save_active_tab(cx).saved_ids, [id])
    });
    let saved = graph.get_object(id).unwrap().unwrap();
    assert!(saved.visibility_overrides.is_empty());
    assert_eq!(saved.properties, json!({}));
    let replacement = graph.preview_imported_schemas(schema).unwrap();
    graph.activate_schemas(&replacement, &token).unwrap();
}

#[gpui::test]
fn visibility_revert_restores_unmarked_and_keeps_the_boolean(cx: &mut TestAppContext) {
    let (_temp, panel, cx) = open_bound_service(cx);
    click_control(cx, "Visibility for description: Unmarked");
    click_control(cx, "Private");
    panel.read_with(cx, |p, _| assert!(p.has_dirty_tabs()));
    click_control(cx, "Visibility for description: Private");
    click_control(cx, "Use schema default");
    panel.read_with(cx, |p, _| {
        assert!(!p.has_dirty_tabs());
        assert_eq!(p.tabs[0].visibility("description"), "Unmarked");
        assert_eq!(p.tabs[0].edited_values["description"], false);
    });
}

#[gpui::test]
fn invalid_name_keeps_editable_draft_until_corrected(cx: &mut TestAppContext) {
    let (_temp, panel, cx) = open_bound_service(cx);
    let field = panel.read_with(cx, |p, _| p.tabs[0].field_entities["name"].clone());
    cx.update(|window, cx| field.focus_handle(cx).focus(window, cx));
    cx.simulate_keystrokes("ctrl-a backspace");
    panel.update(cx, |p, cx| {
        let result = p.save_active_tab(cx);
        assert!(result.saved_ids.is_empty());
        assert!(result.failures[0].message.contains("Enter a name"));
        assert!(p.tabs[0].dirty);
        assert_eq!(field.read(cx).value(cx), "");
    });
    cx.simulate_input("Directory");
    panel.update(cx, |p, cx| {
        assert!(p.tabs[0].save_error.is_none());
        let id = p.tabs[0].node_id;
        assert_eq!(p.save_active_tab(cx).saved_ids, [id]);
        assert_eq!(p.graph.get_object(id).unwrap().unwrap().name, "Directory");
    });
}

#[gpui::test]
fn details_list_stays_inside_its_column(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let mut schema = SchemaDefinition::new("imported_schemas".into(), "1".into(), String::new());
    schema.add_object_type(
        "Service".into(),
        ObjectTypeSchema::new("Service".into(), String::new())
            .with_property(
                "effects".into(),
                PropertySchema::array(PropertyType::String),
            )
            .with_property("rarity".into(), PropertySchema::number(""))
            .with_property("reaction".into(), PropertySchema::text(""))
            .with_property(
                "related".into(),
                PropertySchema::array(PropertyType::String),
            ),
    );
    graph.get_schema_manager().save_schema(&schema).unwrap();
    let sentence = "The lantern glows until the next moonrise. ".repeat(6);
    let token = "界".repeat(120);
    let id = graph
        .add_object(
            ObjectMetadata::new("Service".into(), "Directory".into())
                .with_json_property("effects".into(), json!([sentence, token, "short"]))
                .with_json_property("rarity".into(), json!(2))
                .with_json_property("reaction".into(), json!("A neighboring note"))
                .with_json_property("related".into(), json!(["Guide"])),
        )
        .unwrap();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    for (interface, font) in [(14., 10.), (16., 16.), (14., 28.), (32., 28.)] {
        let height = cx.update(|_, cx| {
            UiTheme::set_sizes(cx, interface, font);
            let metrics = UiTheme::get(cx).metrics;
            let control = f32::from(metrics.control_height);
            // Fit name, effects and rarity, then break before reaction.
            f32::from(metrics.panel_header_height)
                + 2. * control
                + 2. * (24. + control)
                + 104.
                + (control - 28.).max(0.)
                + 70.
        });
        for width in [1160., 610.] {
            cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(height)));
            cx.run_until_parked();
            // Reflow with the panel bounds measured during the resize frame.
            panel.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            let column = cx.debug_bounds("field-rarity").unwrap();
            let neighbor = cx.debug_bounds("field-reaction").unwrap();
            assert!(column.right() < neighbor.left(), "{column:?} {neighbor:?}");
            let related = cx.debug_bounds("field-related").unwrap();
            assert!(column.right() < related.left() && neighbor.bottom() <= related.top());
            for (index, selector) in ["row-effects-0", "row-effects-1", "row-effects-2"]
                .into_iter()
                .enumerate()
            {
                let row = cx.debug_bounds(selector).unwrap();
                let remove = cx.update(|window, _| {
                    let label = format!("Remove effects item {}", index + 1);
                    gpui::base::test_support::snapshots(window)
                        .into_iter()
                        .find(|el| el.label() == Some(label.as_str()))
                        .unwrap()
                        .bounds()
                });
                assert!(
                    row.left() >= column.left() && row.right() <= column.right(),
                    "width={width} scale={interface}/{font} {row:?} outside {column:?}"
                );
                assert!(
                    remove.left() >= row.left()
                        && remove.right() <= row.right()
                        && remove.size.width > gpui::px(0.),
                    "{remove:?} {row:?}"
                );
                let field = panel.read_with(cx, |p, _| {
                    p.tabs[0].array_fields["effects"][index]
                        .as_ref()
                        .unwrap()
                        .field
                        .clone()
                });
                let input = field.read_with(cx, |f, cx| f.line().read(cx).input_bounds());
                assert!(
                    input.left() >= row.left()
                        && input.right() <= remove.left()
                        && input.size.width > gpui::px(0.),
                    "{input:?} {row:?} {remove:?}"
                );
                if index == 0 {
                    cx.simulate_click(input.center(), Modifiers::none());
                    cx.simulate_keystrokes("ctrl-a");
                    assert_eq!(field.read_with(cx, |f, cx| f.selected_text(cx)), sentence);
                }
            }

            let note = panel.read_with(cx, |p, _| p.tabs[0].field_entities["reaction"].clone());
            let bounds = note.read_with(cx, |f, cx| f.area().read(cx).input_bounds());
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
            assert!(cx.update(|window, cx| note.focus_handle(cx).is_focused(window)));
            assert!(panel.read_with(cx, |p, _| !p.tabs[0].dirty));
        }
    }

    click_control(cx, "Add to related");
    cx.simulate_input("Second");
    cx.simulate_keystrokes("enter");
    click_control(cx, "Remove effects item 2");
    panel.read_with(cx, |p, _| {
        assert_eq!(
            p.tabs[0].edited_values["effects"],
            json!([sentence, "short"])
        );
        assert_eq!(
            p.tabs[0].edited_values["related"],
            json!(["Guide", "Second"])
        );
    });
    // Edit the shifted row through Base; leave the first value byte-exact.
    click(cx, "row-effects-1");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Edited");
    panel.update(cx, |panel, cx| {
        assert_eq!(
            panel.tabs[0].edited_values["effects"],
            json!([sentence, "Edited"])
        );
        let result = panel.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
    });
    let saved = graph.get_object(id).unwrap().unwrap();
    assert_eq!(saved.properties["effects"], json!([sentence, "Edited"]));
    assert_eq!(saved.properties["reaction"], "A neighboring note");
    assert_eq!(saved.properties["related"], json!(["Guide", "Second"]));
}

fn graph_with_tag(tag: &str) -> (TempDir, Arc<KnowledgeGraph>, ObjectId) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let mut schema = SchemaDefinition::new("imported_schemas".into(), "1".into(), String::new());
    schema.add_object_type(
        "Service".into(),
        ObjectTypeSchema::new("Service".into(), String::new())
            .with_property("tags".into(), PropertySchema::array(PropertyType::String)),
    );
    graph.get_schema_manager().save_schema(&schema).unwrap();
    let id = graph
        .add_object(
            ObjectMetadata::new("Service".into(), "Directory".into())
                .with_json_property("tags".into(), json!([tag])),
        )
        .unwrap();
    (temp, graph, id)
}

#[gpui::test]
fn details_list_preserves_separators_when_editing(cx: &mut TestAppContext) {
    let tag = "first\nsecond\tthird\r\nlast";
    let (_temp, graph, id) = graph_with_tag(tag);
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    click(cx, "row-tags-0");
    cx.simulate_keystrokes("ctrl-a");
    panel.read_with(cx, |panel, cx| {
        let row = panel.tabs[0].array_fields["tags"][0].as_ref().unwrap();
        assert_eq!(row.field.read(cx).selected_text(cx), tag);
        assert!(!panel.tabs[0].dirty);
    });
    cx.simulate_keystrokes("right");
    cx.simulate_input("!");
    panel.update(cx, |panel, cx| {
        assert_eq!(panel.save_active_tab(cx).saved_ids, [id]);
    });
    let saved = graph.get_object(id).unwrap().unwrap();
    assert_eq!(saved.properties["tags"], json!([format!("{tag}!")]));
}

#[gpui::test]
fn details_list_commits_once_on_enter_and_ignores_whitespace(cx: &mut TestAppContext) {
    let (_temp, graph, id) = graph_with_tag("old");
    let (panel, cx) = open_panel(graph, id, cx);
    for value in ["   ", " new "] {
        click_control(cx, "Add to tags");
        let input = panel.read_with(cx, |p, _| p.array_add_field.as_ref().unwrap().1.clone());
        assert!(
            cx.update(|window, cx| input.focus_handle(cx).is_focused(window)),
            "inline list editor was not focused for {value:?}"
        );
        cx.simulate_input(value);
        assert_eq!(input.read_with(cx, |f, cx| f.value(cx)), value);
        assert!(panel.read_with(cx, |p, _| !p.tabs[0].dirty));
        cx.simulate_keystrokes("enter");
        assert!(panel.read_with(cx, |p, _| p.array_add_field.is_none()));
    }
    panel.read_with(cx, |p, _| {
        assert!(p.tabs[0].dirty);
        assert_eq!(p.tabs[0].edited_values["tags"], json!(["old", "new"]));
    });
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
    save_and_reopen(
        &panel,
        json!({"status": "draft", "tags": "green", "description": false}),
        cx,
    );
    replace_tags("blue", cx);
    panel.read_with(cx, |panel, _| assert!(panel.has_dirty_tabs()));
    replace_tags("green", cx);
    panel.read_with(cx, |panel, _| assert!(!panel.has_dirty_tabs()));
}

#[gpui::test]
fn bound_boolean_description_save_reopen_and_revert(cx: &mut TestAppContext) {
    let (_temp, panel, cx) = open_bound_service(cx);
    let checkbox = |cx: &mut VisualTestContext| {
        cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .into_iter()
                .find(|el| el.label() == Some("Description"))
                .unwrap()
        })
    };
    assert_eq!(checkbox(cx).checked(), Some(false));
    click_control(cx, "Description");
    assert_eq!(checkbox(cx).checked(), Some(true));
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.tabs[0].edited_values["description"], true)
    });
    save_and_reopen(
        &panel,
        json!({"status": "draft", "tags": "blue", "description": true}),
        cx,
    );
    for _ in 0..20 {
        if checkbox(cx).focused() == Some(true) {
            break;
        }
        cx.simulate_keystrokes("tab");
    }
    assert_eq!(checkbox(cx).focused(), Some(true));
    cx.simulate_keystrokes("space");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    cx.run_until_parked();
    assert_eq!(checkbox(cx).checked(), Some(false));
    panel.read_with(cx, |panel, _| assert!(panel.has_dirty_tabs()));
    click_control(cx, "Description");
    panel.read_with(cx, |panel, _| assert!(!panel.has_dirty_tabs()));
}

fn open_panel(
    graph: Arc<KnowledgeGraph>,
    id: ObjectId,
    cx: &mut TestAppContext,
) -> (Entity<NodeEditorPanel>, &mut VisualTestContext) {
    let avatars = cx.new(|_| Default::default());
    open_panel_with_avatars(graph, id, avatars, cx)
}

fn open_panel_with_avatars(
    graph: Arc<KnowledgeGraph>,
    id: ObjectId,
    avatars: Entity<crate::avatar::Avatars>,
    cx: &mut TestAppContext,
) -> (Entity<NodeEditorPanel>, &mut VisualTestContext) {
    let snapshot = Arc::new(RwLock::new(
        u_forge_graph_view::build_snapshot(&graph).unwrap(),
    ));
    cx.update(UiTheme::init);
    let panel = cx.new(|cx| {
        let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
        let mut panel = NodeEditorPanel::new(snapshot, selection, graph, avatars, cx);
        panel.open_or_focus_tab(id, cx);
        panel
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    cx.run_until_parked();
    (panel, cx)
}

#[gpui::test]
fn avatar_picker_keeps_drafts_and_targets_only_the_original_saved_tab(cx: &mut TestAppContext) {
    use gpui::{base::test_support::snapshots, px, size};

    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let add = |name: &str| {
        graph
            .add_object(ObjectMetadata::new("Service".into(), name.into()))
            .unwrap()
    };
    let (id, other) = (add("Store"), add("Cache"));
    let avatars = cx.new(|cx| crate::avatar::Avatars::open(temp.path(), cx));
    let source = temp.path().join("example.png");
    image::RgbImage::new(18, 10).save(&source).unwrap();
    let (panel, cx) = open_panel_with_avatars(graph.clone(), id, avatars.clone(), cx);
    let viewport = size(px(260.), px(900.));
    cx.simulate_resize(viewport);
    cx.update(|_, cx| UiTheme::set_sizes(cx, 22., 20.));
    panel.update(cx, |panel, cx| {
        let tab = &mut panel.tabs[0];
        tab.edited_values.insert("name".into(), json!("Shop"));
        tab.recompute_dirty();
        cx.notify();
    });
    cx.run_until_parked();

    // At this scale the third Kit tab is beyond the visible strip.
    let position = cx.update(|window, _| {
        snapshots(window)
            .into_iter()
            .find(|el| el.label() == Some("Properties"))
            .unwrap()
            .bounds()
            .center()
    });
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Lines(gpui::point(0., -100.)),
        touch_phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_control(cx, "Avatar");
    panel.read_with(cx, |p, _| {
        assert!(p.tabs[0].active_subtab == field_spec::SubTab::Avatar)
    });
    let choose = "Choose avatar…";
    let reset = "Reset avatar to schema icon";
    click_control(cx, choose);
    panel.update(cx, |panel, cx| panel.open_or_focus_tab(other, cx));
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    cx.run_until_parked();
    avatars.read_with(cx, |store, _| assert!(store.images.is_empty()));
    panel.update(cx, |panel, cx| panel.open_or_focus_tab(id, cx));
    cx.run_until_parked();
    click_control(cx, choose);
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories && !options.multiple);
        Some(vec![source.clone()])
    });
    cx.run_until_parked();
    let image = avatars.read_with(cx, |store, _| store.images[&id].clone());
    cx.update(|window, _| {
        for name in [choose, reset] {
            let button = snapshots(window)
                .into_iter()
                .find(|el| el.label() == Some(name))
                .unwrap();
            let b = button.bounds();
            assert!(
                button.visible()
                    && b.left() >= px(0.)
                    && b.right() <= viewport.width
                    && b.bottom() <= viewport.height,
                "{name}: {b:?}"
            );
        }
    });
    std::fs::write(&source, b"invalid").unwrap();
    for response in [None, Some(vec![source])] {
        let invalid = response.is_some();
        click_control(cx, choose);
        cx.simulate_path_prompt_response(|_| response);
        cx.run_until_parked();
        avatars.read_with(cx, |store, _| {
            assert_eq!(store.error.is_some(), invalid);
            assert!(Arc::ptr_eq(&image, &store.images[&id]));
            assert!(!store.images.contains_key(&other));
        });
    }
    assert_eq!(graph.get_object(id).unwrap().unwrap().name, "Store");
    panel.update(cx, |panel, cx| {
        assert!(panel.tabs[0].dirty);
        assert_eq!(panel.tabs[0].edited_values["name"], "Shop");
        assert_eq!(panel.save_active_tab(cx).saved_ids, [id]);
    });
    cx.run_until_parked();
    assert_eq!(graph.get_object(id).unwrap().unwrap().name, "Shop");
    click_control(cx, reset);
    avatars.read_with(cx, |store, _| assert!(store.images.is_empty()));
    panel.read_with(cx, |panel, _| assert!(!panel.has_dirty_tabs()));
}

#[gpui::test]
fn custom_currency_quantity_edit_round_trips_without_synthetic_optional_fields(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let schema = super::quantity::schema();
    graph.get_schema_manager().save_schema(&schema).unwrap();
    let id = graph
        .add_object(
            ObjectMetadata::new("currency".into(), "Crowns".into())
                .with_schema("imported_schemas".into())
                .with_json_property("quantity".into(), json!("1")),
        )
        .unwrap();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    cx.update(|window, cx| {
        panel.read(cx).tabs[0].field_entities["quantity"]
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("42");
    panel.update(cx, |panel, cx| {
        assert!(panel.tabs[0].dirty);
        let result = panel.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
        let stored = graph.get_object(id).unwrap().unwrap();
        assert_eq!(stored.properties, json!({"quantity":"42"}));
        assert_eq!(panel.tabs[0].baseline.node, stored);
        assert!(!panel.tabs[0].dirty);
    });
}

#[gpui::test]
fn name_only_save_preserves_exact_relationship(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let add = |name: &str| {
        graph
            .add_object(ObjectMetadata::new("Service".into(), name.into()))
            .unwrap()
    };
    let (id, other) = (add("Store"), add("Cache"));
    graph
        .apply_mutation(u_forge_core::GraphMutation::UpsertEdge(
            Edge::new(id, other, u_forge_core::EdgeType::new(" calls "))
                .with_weight(0.75)
                .with_metadata("role".into(), "miller".into()),
        ))
        .unwrap();
    let before = graph.get_relationships(id).unwrap();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    panel.update(cx, |panel, cx| {
        let tab = &mut panel.tabs[0];
        tab.edited_values.insert("name".into(), json!("Shop"));
        tab.recompute_dirty();
        let result = panel.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
        assert_eq!(graph.get_object(id).unwrap().unwrap().name, "Shop");
        assert_eq!(graph.get_relationships(id).unwrap(), before);
        assert!(!panel.tabs[0].dirty);
    });
}

#[gpui::test]
fn shifted_row_keeps_its_payload_and_new_row_gets_defaults_even_when_keys_are_reused(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let add = |name: &str| {
        graph
            .add_object(ObjectMetadata::new("Service".into(), name.into()))
            .unwrap()
    };
    let (id, other) = (add("Store"), add("Cache"));
    for (label, weight) in [("calls", 0.75), ("uses", 0.25)] {
        graph
            .connect_objects_weighted_str(id, other, label, weight)
            .unwrap();
    }
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    panel.update(cx, |panel, cx| {
        let rows = &panel.tabs[0].edited_edges;
        let removed = rows[0].key().unwrap();
        let retained = rows[1].key().unwrap();
        let mut expected = panel.tabs[0].baseline.original().unwrap().edges()[&retained].clone();
        expected.edge_type = removed.edge_type;

        panel.remove_edge_row(0, cx);
        panel.tabs[0].edited_edges[0].edge_type = expected.edge_type.as_str().into();
        panel.add_edge_row(cx);
        let tab = &mut panel.tabs[0];
        tab.edited_edges[1].to = Some(other);
        tab.edited_edges[1].edge_type = retained.edge_type.as_str().into();
        tab.recompute_dirty();
        // The set of keys is unchanged, but both rows now have different payloads.
        assert!(tab.dirty);
        let result = panel.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
        let saved = graph.get_relationships(id).unwrap();
        assert_eq!(saved.len(), 2);
        assert!(saved.contains(&expected));
        let new = saved
            .iter()
            .find(|e| e.edge_type == retained.edge_type)
            .unwrap();
        assert_eq!(new.weight, 1.0);
        assert!(new.metadata.is_empty());
        assert!(!panel.tabs[0].dirty);
    });
}

#[gpui::test]
fn replacement_is_atomic_through_incomplete_invalid_and_storage_failures(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let mut schema = SchemaDefinition::new("services".into(), "1".into(), String::new());
    schema.add_object_type(
        "Service".into(),
        ObjectTypeSchema::new("Service".into(), String::new()),
    );
    for label in ["calls", "uses"] {
        schema.add_edge_type(
            label.into(),
            u_forge_core::EdgeTypeSchema::new(label.into(), String::new())
                .with_property("context".into(), PropertySchema::string("Context"))
                .with_source_types(vec!["Service".into()])
                .with_target_types(vec!["Service".into()]),
        );
    }
    graph.get_schema_manager().save_schema(&schema).unwrap();
    let add = |name: &str| {
        graph
            .add_object(ObjectMetadata::new("Service".into(), name.into()))
            .unwrap()
    };
    let (id, other) = (add("Store"), add("Cache"));
    let mut seed = graph.begin_patch(id).unwrap();
    seed.edges.push(EdgeEdit::Put(
        Edge::new(id, other, u_forge_core::EdgeType::new("calls"))
            .with_weight(0.75)
            .with_metadata("context".into(), "inventory".into()),
    ));
    graph.commit_edit(&seed, &CancellationToken::new()).unwrap();
    let original = graph.get_object(id).unwrap().unwrap();
    let edges = graph.get_relationships(id).unwrap();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    let db = rusqlite::Connection::open(temp.path().join("knowledge.db")).unwrap();
    db.execute_batch("CREATE TRIGGER reject_delete BEFORE DELETE ON edges BEGIN SELECT RAISE(ABORT, 'fixture edge rollback'); END;").unwrap();
    for (label, why) in [
        (" ", "Relationship 1: fill in type"),
        ("unknown", "Invalid relationship"),
        ("uses", "fixture edge rollback"),
    ] {
        panel.update(cx, |panel, cx| {
            let tab = &mut panel.tabs[0];
            tab.name = "Shop".into();
            tab.edited_values.insert("name".into(), json!("Shop"));
            tab.edited_edges[0].edge_type = label.into();
            tab.recompute_dirty();
            assert!(tab.save_error.is_none());
            let result = panel.save_and_close_tab(0, cx);
            assert!(
                result.user_diagnostic().unwrap().contains(why),
                "{result:?}"
            );
            assert!(result.saved_ids.is_empty());
            let tab = &panel.tabs[0];
            assert!(tab.dirty && tab.save_error.as_deref().unwrap().contains(why));
            assert_eq!(tab.edited_values["name"], "Shop");
            assert_eq!(tab.edited_edges[0].edge_type, label);
            assert_eq!(graph.get_object(id).unwrap().unwrap(), original);
            assert_eq!(graph.get_relationships(id).unwrap(), edges);
        });
        cx.run_until_parked();
    }
    db.execute_batch("DROP TRIGGER reject_delete").unwrap();
    panel.update(cx, |panel, cx| {
        let result = panel.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
        let tab = &mut panel.tabs[0];
        tab.recompute_dirty();
        assert!(!tab.dirty && tab.save_error.is_none());
        assert_eq!(graph.get_object(id).unwrap().unwrap().name, "Shop");
        let saved = graph.get_relationships(id).unwrap();
        let mut expected = edges[0].clone();
        expected.edge_type = u_forge_core::EdgeType::new("uses");
        assert_eq!(saved, [expected]);
        panel.remove_edge_row(0, cx);
        assert_eq!(panel.save_and_close_tab(0, cx).saved_ids, [id]);
        assert!(panel.tabs.is_empty());
        assert!(graph.get_relationships(id).unwrap().is_empty());

        // A complete, invalid row must also roll back a new node.
        let draft = ObjectMetadata::new("Service".into(), "New".into());
        let draft_id = draft.id;
        panel.open_new_draft(draft, cx);
        panel.add_edge_row(cx);
        let row = &mut panel.tabs[0].edited_edges[0];
        row.to = Some(other);
        row.edge_type = "unknown".into();
        assert!(panel.save_active_tab(cx).has_failures());
        assert!(graph.get_object(draft_id).unwrap().is_none());
        assert!(panel.tabs[0].dirty && panel.tabs[0].baseline.original().is_none());
        panel.tabs[0].edited_edges[0].edge_type = "calls".into();
        panel.tabs[0].recompute_dirty();
        assert_eq!(panel.save_active_tab(cx).saved_ids, [draft_id]);
        assert!(panel.tabs[0].baseline.original().is_some());
        assert_eq!(graph.get_relationships(draft_id).unwrap().len(), 1);

        // A concurrent payload-only change also invalidates a replacement.
        graph
            .connect_objects_weighted_str(draft_id, other, "calls", 0.5)
            .unwrap();
        panel.tabs[0].edited_edges[0].edge_type = "uses".into();
        panel.tabs[0].recompute_dirty();
        let result = panel.save_active_tab(cx);
        assert!(
            result
                .user_diagnostic()
                .unwrap()
                .contains("Relationship changed")
        );
        assert!(panel.tabs[0].dirty);
        assert_eq!(panel.tabs[0].edited_edges[0].edge_type, "uses");
        assert_eq!(graph.get_relationships(draft_id).unwrap()[0].weight, 0.5);
    });
}

#[gpui::test]
fn schema_activation_keeps_stale_details_edits_visible_and_unsaved(cx: &mut TestAppContext) {
    let (_temp, panel, cx) = open_bound_service(cx);
    panel.update(cx, |panel, cx| {
        let tab = &mut panel.tabs[0];
        tab.edited_values.insert("tags".into(), json!("green"));
        tab.recompute_dirty();
        // Explicit archive binding remains valid, but the whole revision changed.
        let preview = panel
            .graph
            .preview_imported_schemas(SchemaDefinition::new(
                "imported_schemas".into(),
                "2".into(),
                String::new(),
            ))
            .unwrap();
        panel
            .graph
            .activate_schemas(&preview, &u_forge_core::queue::CancellationToken::new())
            .unwrap();
        let result = panel.save_active_tab(cx);
        assert!(
            result
                .user_diagnostic()
                .unwrap()
                .contains("ontology changed")
        );
        let tab = &panel.tabs[0];
        assert!(tab.dirty);
        assert_eq!(tab.edited_values["tags"], "green");
        assert_eq!(
            panel
                .graph
                .get_object(tab.node_id)
                .unwrap()
                .unwrap()
                .properties["tags"],
            "blue"
        );
    });
}

#[gpui::test]
fn stale_tab_cannot_overwrite_a_concurrent_edit(cx: &mut TestAppContext) {
    let (_temp, panel, cx) = open_bound_service(cx);
    panel.update(cx, |panel, cx| {
        let tab = &mut panel.tabs[0];
        let mut concurrent = tab.baseline.node.clone();
        concurrent.name = "External".into();
        panel.graph.update_object(concurrent).unwrap();
        tab.edited_values.insert("tags".into(), json!("green"));
        tab.recompute_dirty();
        for _ in 0..2 {
            let result = panel.save_active_tab(cx);
            assert!(
                result
                    .user_diagnostic()
                    .unwrap()
                    .contains("changed since the edit began")
            );
            let tab = &panel.tabs[0];
            assert!(tab.dirty);
            assert_eq!(tab.edited_values["tags"], "green");
            let stored = panel.graph.get_object(tab.node_id).unwrap().unwrap();
            assert_eq!(stored.name, "External");
            assert_eq!(stored.properties["tags"], "blue");
        }
    });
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
