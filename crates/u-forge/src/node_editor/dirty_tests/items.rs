use super::*;
use u_forge_core::{EdgeAnchor, EdgeType, SchemaIngestion};

#[gpui::test]
fn situations_edit_only_the_selected_row_in_the_properties_draft(cx: &mut TestAppContext) {
    let (_temp, graph) = directed::shipped();
    let mut place = ObjectMetadata::new("place".into(), "Airlock".into());
    place.properties = json!({"situations": [
        {"issue":"Leak", "status":"contained"},
        {"issue":"Leak", "stakes":"Air", "if_ignored":"Evacuate"}
    ]});
    let id = graph.add_object(place.clone()).unwrap();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    cx.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(2400.)));
    cx.run_until_parked();
    panel.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();

    click_control(cx, "Edit situations 2");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Discard");
    click_control(cx, "Cancel situations 2");
    panel.read_with(cx, |p, _| assert!(!p.tabs[0].dirty));

    click_control(cx, "Entire list for situations: Private");
    click_control(cx, "Public · entire list");
    click_control(cx, "Edit situations 2");
    click(cx, "item-situations-2-status");
    cx.simulate_input("active");
    click_control(cx, "Done situations 2");
    click_control(cx, "Add item situations");
    cx.simulate_input("Power failure");
    click_control(cx, "Done situations 3");
    assert_eq!(
        graph.get_object(id).unwrap().unwrap().properties,
        place.properties
    );

    let mut expected = place.properties["situations"].clone();
    expected[1]["status"] = json!("active");
    expected
        .as_array_mut()
        .unwrap()
        .push(json!({"issue":"Power failure"}));
    panel.update(cx, |p, cx| {
        let result = p.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
        p.close_tab(0, cx);
        p.open_or_focus_tab(id, cx);
        assert_eq!(p.tabs[0].edited_values["situations"], expected);
        assert_eq!(p.tabs[0].visibility("situations"), "Public");
    });
    cx.run_until_parked();
    click_control(cx, "Remove situations 2");
    panel.update(cx, |p, cx| {
        assert_eq!(p.save_active_tab(cx).saved_ids, [id]);
    });
    let saved = graph.get_object(id).unwrap().unwrap();
    assert_eq!(
        saved.properties["situations"],
        json!([expected[0], expected[2]])
    );
}

#[gpui::test]
fn first_situation_can_be_reverted_or_corrected_after_failed_save(cx: &mut TestAppContext) {
    let (_temp, graph) = directed::shipped();
    let id = graph
        .add_object(ObjectMetadata::new("place".into(), "Vault".into()))
        .unwrap();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    cx.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(2400.)));
    cx.run_until_parked();
    panel.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();

    for undo in ["Cancel situations 1", "Remove situations 1"] {
        click_control(cx, "Add item situations");
        cx.simulate_input("Draft");
        if undo.starts_with("Remove") {
            click_control(cx, "Done situations 1");
        }
        click_control(cx, undo);
        panel.read_with(cx, |p, _| {
            assert!(!p.tabs[0].dirty);
            assert!(!p.tabs[0].edited_values.contains_key("situations"));
        });
    }

    click_control(cx, "Add item situations");
    panel.update(cx, |p, cx| {
        assert!(p.save_active_tab(cx).has_failures());
        assert!(
            p.tabs[0]
                .save_error
                .as_deref()
                .unwrap()
                .contains("Situation 1: Enter a nonempty issue")
        );
    });
    assert!(
        graph
            .get_object(id)
            .unwrap()
            .unwrap()
            .properties
            .get("situations")
            .is_none()
    );
    cx.simulate_input("Smoke");
    click(cx, "item-situations-1-if_ignored");
    cx.simulate_input("Shelves burn");
    panel.update(cx, |p, cx| {
        assert_eq!(p.save_active_tab(cx).saved_ids, [id]);
        p.close_tab(0, cx);
        p.open_or_focus_tab(id, cx);
        assert_eq!(
            p.tabs[0].edited_values["situations"],
            json!([{"issue":"Smoke","if_ignored":"Shelves burn"}])
        );
    });
}

#[gpui::test]
fn keyboard_and_narrow_item_errors_keep_the_draft(cx: &mut TestAppContext) {
    use gpui::{
        base::test_support::{snapshots, texts},
        px, size,
    };
    let (_temp, graph, id, edge) = world();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    let viewport = size(px(260.), px(1800.));
    cx.update(|window, cx| {
        UiTheme::set_sizes(cx, 24., 22.);
        window.set_rem_size(px(22.));
    });
    cx.simulate_resize(viewport);
    cx.run_until_parked();
    panel.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    let button = |cx: &mut VisualTestContext, name: &str| {
        cx.update(|window, _| {
            snapshots(window)
                .into_iter()
                .find(|s| s.label() == Some(name))
                .unwrap_or_else(|| panic!("missing {name}"))
        })
    };
    let inside = |bounds: gpui::Bounds<gpui::Pixels>| {
        assert!(
            bounds.left() >= px(0.)
                && bounds.right() <= viewport.width
                && bounds.size.width > px(0.),
            "{bounds:?}"
        )
    };
    for _ in 0..30 {
        if button(cx, "Inspect secrets a").focused() == Some(true) {
            break;
        }
        cx.simulate_keystrokes("tab");
    }
    assert_eq!(button(cx, "Inspect secrets a").focused(), Some(true));
    let enter = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
    };
    enter(cx);
    cx.run_until_parked();
    for label in [
        "Collapse secrets a",
        "Correct secrets a",
        "Retire + new secrets a",
        "Down secrets a",
    ] {
        inside(button(cx, label).bounds());
    }
    cx.update(|window, _| {
        assert!(
            !snapshots(window)
                .iter()
                .any(|s| s.label() == Some("Delete secrets a"))
        );
        let links = texts(window);
        let link = links
            .iter()
            .find(|s| s.text().contains("supports"))
            .unwrap();
        assert!(
            !link.text().contains(&edge.to.to_string())
                && link.text().contains("Ivo · actor")
                && link.text().contains("rumors: Door")
                && link.text().contains("secrets: Same · Door"),
            "{link:?}"
        );
        inside(link.bounds());
        assert!(link.visible());
    });
    assert_eq!(button(cx, "Collapse secrets a").focused(), Some(true));
    cx.simulate_keystrokes("tab");
    enter(cx);
    cx.simulate_input("change");
    assert!(panel.read_with(cx, |p, _| p.tabs[0].dirty));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(button(cx, "Inspect secrets a").focused(), Some(true));
    assert!(!panel.read_with(cx, |p, _| p.tabs[0].dirty));
    click_control(cx, "Add item secrets");
    panel.update(cx, |p, cx| {
        let result = p.save_active_tab(cx);
        assert!(result.has_failures());
        assert!(p.tabs[0].dirty);
    });
    cx.run_until_parked();
    cx.update(|window, _| {
        let labels = texts(window);
        let error = labels
            .iter()
            .find(|s| s.text().contains("secrets[2].fact"))
            .unwrap();
        inside(error.bounds());
        assert!(
            error.visible() && error.bounds().size.height > px(30.),
            "{error:?}"
        );
    });
    cx.simulate_input("Third");
    let key = panel.read_with(cx, |p, _| {
        p.tabs[0].edited_values["secrets"][2]["token"].clone()
    });
    panel.update(cx, |p, cx| {
        let result = p.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
    });
    let saved = graph.get_object(id).unwrap().unwrap();
    assert_eq!(
        saved.properties["secrets"][2],
        json!({"token":key,"fact":"Third"})
    );
}

#[gpui::test]
fn shallow_item_form_reveals_inputs_and_keeps_actions_in_reach(cx: &mut TestAppContext) {
    use gpui::{base::test_support::snapshots, px, size};

    let (_temp, graph, id, _) = world();
    let (panel, cx) = open_panel(graph, id, cx);
    let resize = |cx: &mut VisualTestContext, width| {
        cx.simulate_resize(size(px(width), px(200.)));
        cx.run_until_parked();
        panel.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    };
    let check = |cx: &mut VisualTestContext, field: &str| {
        cx.update(|window, _| {
            let controls = snapshots(window);
            let input = controls
                .iter()
                .find(|s| s.label() == Some(field))
                .unwrap_or_else(|| panic!("missing {field}"));
            assert!(input.visible() && input.focused() == Some(true), "{field}");
            for action in ["Done secrets ", "Cancel secrets "] {
                let button = controls
                    .iter()
                    .find(|s| s.label().is_some_and(|label| label.starts_with(action)))
                    .unwrap();
                assert!(button.visible() && button.bounds().bottom() <= px(200.));
                assert!(input.bounds().bottom() <= button.bounds().top());
            }
        });
    };
    resize(cx, 1360.);
    click_control(cx, "Edit secrets a");
    check(cx, "fact");
    resize(cx, 420.);
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    check(cx, "title");
    resize(cx, 1360.);
    click_control(cx, "Cancel secrets a");
    // From Edit, tab past Inspect and the other row to the offscreen Add button.
    cx.simulate_keystrokes("tab tab tab tab");
    cx.run_until_parked();
    assert!(cx.update(|window, _| {
        snapshots(window).iter().any(|s| {
            s.label() == Some("Add item secrets") && s.focused() == Some(true) && s.visible()
        })
    }));
    click_control(cx, "Add item secrets");
    check(cx, "fact");
    cx.simulate_input("New secret");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!panel.read_with(cx, |panel, _| panel.tabs[0].dirty));
}

#[gpui::test]
fn item_form_keeps_tab_context_menu_and_input_accessible(cx: &mut TestAppContext) {
    use gpui::{MouseButton, base::test_support::snapshots, px, size};

    let (_temp, graph, id, _) = world();
    let (panel, cx) = open_panel(graph, id, cx);
    cx.simulate_resize(size(px(1000.), px(800.)));
    cx.run_until_parked();
    for (open, cancel) in [
        ("Edit secrets a", "Cancel secrets a"),
        ("Add item secrets", "Cancel secrets "),
    ] {
        click_control(cx, open);
        let position = cx.debug_bounds("details-tab-0").unwrap().center();
        cx.simulate_mouse_down(position, MouseButton::Right, Default::default());
        cx.simulate_mouse_up(position, MouseButton::Right, Default::default());
        cx.run_until_parked();
        cx.update(|window, _| {
            let controls = snapshots(window);
            assert!(
                controls.iter().any(|s| matches!(
                    s.label(),
                    Some("Keep Open" | "Allow Preview Replacement")
                ) && s.visible()),
                "{controls:?}"
            );
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let input = cx.update(|window, _| {
            snapshots(window)
                .into_iter()
                .find(|s| s.label() == Some("fact") && s.visible())
                .unwrap()
                .bounds()
                .center()
        });
        cx.simulate_mouse_down(input, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(input, MouseButton::Left, Default::default());
        cx.simulate_input(" accessible");
        assert!(panel.read_with(cx, |p, _| p.tabs[0].dirty));
        if cancel == "Cancel secrets " {
            cx.simulate_keystrokes("escape");
        } else {
            click_control(cx, cancel);
        }
        cx.run_until_parked();
    }
}

#[gpui::test]
fn stale_item_edit_stays_in_its_own_tab(cx: &mut TestAppContext) {
    let (_temp, graph, id, edge) = world();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    cx.simulate_resize(gpui::size(gpui::px(440.), gpui::px(1200.)));
    cx.run_until_parked();
    click_control(cx, "Inspect secrets a");
    click_control(cx, "Retire + new secrets a");
    cx.simulate_input("Different intent");
    cx.simulate_keystrokes("escape");
    assert!(!panel.read_with(cx, |p, _| p.tabs[0].dirty));
    click_control(cx, "Inspect secrets b");
    click_control(cx, "Correct secrets b");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Local");
    panel.update(cx, |p, cx| {
        p.open_or_focus_tab(edge.to, cx);
        cx.notify();
    });
    cx.run_until_parked();
    click_control(cx, "Inspect secrets a");
    click_control(cx, "Delete secrets a");
    cx.run_until_parked();
    cx.update(|window, _| {
        assert!(
            gpui::base::test_support::snapshots(window)
                .iter()
                .any(|s| { s.label() == Some("Add item secrets") && s.focused() == Some(true) })
        );
    });
    panel.update(cx, |p, cx| {
        assert_eq!(p.tabs[1].edited_values["secrets"][0]["token"], "b");
        assert_eq!(p.tabs[0].edited_values["secrets"][0]["token"], "a");
        p.activate_tab(0, cx);
        let mut other = graph.get_object(id).unwrap().unwrap();
        other.properties["secrets"][1]["fact"] = json!("Remote");
        graph.update_object(other.clone()).unwrap();
        let result = p.save_active_tab(cx);
        assert!(result.has_failures());
        assert_eq!(result.failures[0].stage, EditorSaveFailureStage::Conflict);
        assert!(p.tabs[0].dirty && p.tabs[1].dirty);
        assert_eq!(p.tabs[0].edited_values["secrets"][1]["fact"], "Local");
        assert_eq!(
            graph.get_object(id).unwrap().unwrap().properties,
            other.properties
        );
        assert_eq!(
            graph.get_object(edge.to).unwrap().unwrap().properties["secrets"][0]["token"],
            "a"
        );
    });
}

#[gpui::test]
fn keyed_number_and_checkbox_use_schema_types_on_save(cx: &mut TestAppContext) {
    let (_temp, graph, id, _) = world();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    cx.simulate_resize(gpui::size(gpui::px(440.), gpui::px(1200.)));
    cx.run_until_parked();
    click_control(cx, "Inspect rumors a");
    click_control(cx, "Correct rumors a");
    click(cx, "item-rumors-a-progress");
    cx.simulate_input("2");
    click_control(cx, "disputed");
    click_control(cx, "Done rumors a");
    panel.update(cx, |p, cx| {
        let result = p.save_active_tab(cx);
        assert_eq!(result.saved_ids, [id], "{result:?}");
    });
    let saved = graph.get_object(id).unwrap().unwrap();
    assert_eq!(
        saved.properties["rumors"][0],
        json!({"id":"a","claim":"Door","progress":2.0,"disputed":true})
    );
}

#[gpui::test]
fn add_and_replace_initialize_required_retirement_flags(cx: &mut TestAppContext) {
    let (_temp, graph, id, edge) = world_with_retirement(true);
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    cx.simulate_resize(gpui::size(gpui::px(440.), gpui::px(1600.)));
    cx.run_until_parked();
    for (action, fact) in [
        ("Add item secrets", "Added"),
        ("Retire + new secrets a", "Replacement"),
    ] {
        if action.starts_with("Retire") {
            click_control(cx, "Inspect secrets a");
        }
        click_control(cx, action);
        cx.simulate_input(fact);
        panel.update(cx, |p, cx| {
            let result = p.save_active_tab(cx);
            assert_eq!(result.saved_ids, [id], "{result:?}");
            p.close_tab(0, cx);
            p.open_or_focus_tab(id, cx);
        });
        cx.run_until_parked();
    }
    let saved = graph.get_object(id).unwrap().unwrap();
    let rows = saved.properties["secrets"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["token"], "a");
    assert_eq!(rows[0]["archived"], true);
    assert!(rows[1..].iter().all(|row| row["archived"] == false));
    assert_eq!(rows[1]["fact"], "Replacement");
    assert_eq!(rows[3]["fact"], "Added");
    assert_eq!(graph.get_relationships(id).unwrap(), [edge]);
}

fn world() -> (TempDir, Arc<KnowledgeGraph>, ObjectId, Edge) {
    world_with_retirement(false)
}

fn world_with_retirement(required: bool) -> (TempDir, Arc<KnowledgeGraph>, ObjectId, Edge) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let dir = TempDir::new().unwrap();
    let fixture = json!({
        "name": "actor",
        "properties": {
            "name": {"type":"string","visibility":"public"},
            "Name": {"type":"array","items":{"type":"string"},"visibility":"private"},
            "secrets": {"type":"array","items":{"type":"object","properties":{
                "token":{"type":"string","required":true},
                "title":{"type":"string"},
                "fact":{"type":"text","required":true,"validation":{"pattern":"\\S"}},
                "details":{"type":"object","properties":{"note":{"type":"text"}}},
                "archived":{"type":"boolean","required":required}
            }}},
            "rumors":{"type":"array","items":{"type":"object","properties":{
                "id":{"type":"string","required":true},"claim":{"type":"text"},
                "progress":{"type":"number","validation":{"min_value":0}},
                "disputed":{"type":"boolean"}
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
        if required {
            for row in actor.properties["secrets"].as_array_mut().unwrap() {
                row["archived"] = json!(false);
            }
        }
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
fn inspect_nested_and_case_distinct_values_before_publishing(cx: &mut TestAppContext) {
    use gpui::base::test_support::texts;
    use u_forge_core::graph::viewpoint::ContextRecord;
    let (_temp, graph, id, edge) = world();
    let mut actor = graph.get_object(id).unwrap().unwrap();
    actor.properties["Name"] = json!(["hidden alias"]);
    graph.update_object(actor.clone()).unwrap();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    cx.simulate_resize(gpui::size(gpui::px(550.), gpui::px(1800.)));
    cx.run_until_parked();
    panel.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    click_control(cx, "Inspect secrets a");
    assert!(cx.update(|window, _| {
        texts(window)
            .iter()
            .any(|t| t.visible() && t.text().contains(r#"details: {"note":"Keep"}"#))
    }));
    panel.read_with(cx, |p, cx| {
        let item = p.tabs[0].array_fields["Name"][0].as_ref().unwrap();
        assert_eq!(item.field.read(cx).value(cx), "hidden alias");
    });
    for label in [
        "Entire list for Name: Private",
        "Entire list for secrets: Unmarked",
    ] {
        click_control(cx, label);
        click_control(cx, "Public · entire list");
    }
    panel.update(cx, |p, cx| {
        assert_eq!(p.save_active_tab(cx).saved_ids, [id])
    });
    let page = graph.viewpoint(Some(edge.to), Some(id), 0, 100).unwrap();
    for key in ["Name", "secrets"] {
        assert!(
            page.records
                .iter()
                .any(|r| matches!(r, ContextRecord::Property {field, value, ..}
            if field == key && value == &actor.properties[key]))
        );
    }
}

#[gpui::test]
fn correct_reorder_cancel_and_retire_keep_exact_links(cx: &mut TestAppContext) {
    let (_temp, graph, id, edge) = world();
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    cx.simulate_resize(gpui::size(gpui::px(440.), gpui::px(1200.)));
    cx.run_until_parked();
    let before = graph.get_object(id).unwrap().unwrap();
    click_control(cx, "Edit secrets a");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("First");
    click_control(cx, "Down secrets a");
    panel.read_with(cx, |p, _| {
        assert_eq!(p.tabs[0].edited_values["secrets"][1]["fact"], "First");
        assert!(p.tabs[0].dirty);
    });
    click_control(cx, "Cancel secrets a");
    panel.read_with(cx, |p, _| assert!(!p.tabs[0].dirty));
    assert!(cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .iter()
            .any(|s| s.label() == Some("Edit secrets a") && s.focused() == Some(true))
    }));
    click_control(cx, "Edit secrets a");
    click_control(cx, "Down secrets a");
    // Keep typing in the same live control after the row moves.
    click(cx, "item-secrets-a-fact");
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
    assert_eq!(
        graph.get_relationships(id).unwrap(),
        std::slice::from_ref(&edge)
    );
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
    cx.run_until_parked();
    click_control(cx, "Inspect secrets a");
    cx.update(|window, _| {
        let labels = gpui::base::test_support::texts(window);
        assert!(
            labels
                .iter()
                .any(|t| t.text().contains("Retired") && t.text().contains("Same"))
        );
        assert!(labels.iter().any(|t| t.text().contains("Corrected")));
        assert!(
            !gpui::base::test_support::snapshots(window)
                .iter()
                .any(|s| matches!(
                    s.label(),
                    Some("Delete secrets a" | "Retire + new secrets a")
                ))
        );
    });
    assert_eq!(graph.get_relationships(id).unwrap(), [edge]);
    assert!(
        graph
            .get_anchor_relationships(id, &EdgeAnchor::new("secrets", key))
            .unwrap()
            .is_empty()
    );
}
