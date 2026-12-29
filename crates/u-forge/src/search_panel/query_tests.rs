use super::*;
use crate::selection_model::SelectionModel;
use gpui::EntityInputHandler;
use gpui::base::input::InputEvent;
use parking_lot::RwLock;
use std::sync::Arc;
use u_forge_core::KnowledgeGraph;

fn search_window(
    cx: &mut gpui::TestAppContext,
) -> (
    tempfile::TempDir,
    Entity<SearchPanel>,
    &mut gpui::VisualTestContext,
) {
    cx.update(|cx| {
        UiTheme::init(cx);
        cx.bind_keys(crate::actions::action_key_bindings(cx));
    });
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let snapshot = Arc::new(RwLock::new(
        u_forge_graph_view::build_snapshot(&graph).unwrap(),
    ));
    let selection = cx.new(|_| SelectionModel::new(snapshot));
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let panel = cx.new(|cx| {
        let mut panel = SearchPanel::new(selection, graph, Default::default(), runtime, cx);
        panel.managed_demand = true;
        panel
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    cx.run_until_parked();
    (dir, panel, cx)
}

// GPUI's native click is completed on key-up; simulate_keystrokes sends only key-down.
fn activate(cx: &mut gpui::VisualTestContext, key: &str) {
    let keystroke =
        cx.update(|_, cx| gpui::Keystroke::parse_with_os(key, cx.platform_info().os).unwrap());
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

#[gpui::test]
fn component_search_controls(cx: &mut gpui::TestAppContext) {
    let (_dir, _panel, cx) = search_window(cx);
    cx.simulate_accessibility_activation();
    let tree: serde_json::Value = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
    });
    let aria = |role: &str, name: &str| {
        tree["nodes"]
            .as_object()
            .unwrap()
            .values()
            .map(|node| &node["aria"])
            .find(|node| node["role"] == role && node["label"] == name)
            .unwrap_or_else(|| panic!("missing {role} {name}: {tree}"))
    };
    assert_eq!(aria("Tab", "Best Match")["selected"], true);
    assert_eq!(aria("Tab", "Words")["selected"], false);
    aria("Tab", "Meaning");
    aria("Button", "Search the universe");
}

fn control(
    cx: &mut gpui::VisualTestContext,
    name: &str,
) -> gpui::base::test_support::ElementSnapshot {
    cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .find(|item| item.label() == Some(name))
            .unwrap_or_else(|| panic!("missing {name}"))
    })
}

#[gpui::test]
fn limited_search_without_results_does_not_claim_no_matches(cx: &mut gpui::TestAppContext) {
    let (_dir, panel, cx) = search_window(cx);
    panel.update(cx, |panel, cx| {
        panel.empty = true;
        panel.degradation_hint = Some("Search limited · meaning".into());
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, _| {
        let labels = gpui::base::test_support::texts(window);
        let shows = |text: &str| {
            labels
                .iter()
                .any(|label| label.visible() && label.text().contains(text))
        };
        assert!(shows("Search limited · meaning"));
        assert!(!shows("No matches"));
    });
}

#[gpui::test]
fn words_search_returns_a_local_object_without_managed_demand(cx: &mut gpui::TestAppContext) {
    use u_forge_core::{ChunkType, ObjectBuilder};

    let (_dir, panel, cx) = search_window(cx);
    let graph = panel.read_with(cx, |p, _| p.graph.clone());
    let id = ObjectBuilder::character("Mayor".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(id, "Seldon Vault".into(), ChunkType::Description)
        .unwrap();
    let mut events = cx.events::<SearchDemand, _>(&panel);
    let words = control(cx, "Words");
    cx.simulate_click(words.bounds().center(), Default::default());
    let state = panel.read_with(cx, |p, cx| p.query_field.read(cx).line());
    let position = state.read_with(cx, |s, _| s.input_bounds().center());
    cx.simulate_click(position, Default::default());
    cx.simulate_input("Vault");
    let button = control(cx, "Search the universe");
    cx.simulate_click(button.bounds().center(), Default::default());
    cx.run_until_parked();
    assert!(events.try_recv().is_err());
    assert!(panel.read_with(cx, |p, _| p.has_test_result(id)));
}

#[gpui::test]
fn words_distinguishes_duplicate_names_before_keyboard_and_pointer_activation(
    cx: &mut gpui::TestAppContext,
) {
    let (_dir, panel, cx) = search_window(cx);
    let graph = panel.read_with(cx, |p, _| p.graph.clone());
    let records = ["Iron gate", "Salt pier"].map(|description| {
        let id = u_forge_core::ObjectBuilder::location("Echo [North]".into())
            .with_description(description.into())
            .add_to_graph(&graph)
            .unwrap();
        (description, id)
    });
    graph.refresh_search(&CancellationToken::new()).unwrap();
    cx.simulate_resize(gpui::size(px(220.), px(480.)));
    cx.run_until_parked();
    let words = control(cx, "Words");
    cx.simulate_click(words.bounds().center(), Default::default());
    let state = panel.read_with(cx, |p, cx| p.query_field.read(cx).line());
    let position = state.read_with(cx, |s, _| s.input_bounds().center());
    cx.simulate_click(position, Default::default());
    cx.simulate_input("Echo [North]");
    activate(cx, "enter");
    let selected = |cx: &mut gpui::VisualTestContext| {
        panel.read_with(cx, |p, cx| p.selection.read(cx).selected_node_id)
    };
    let mut rows = records.map(|(description, id)| {
        let label = format!("Echo [North] — {description}");
        let row = control(cx, &label);
        assert!(row.visible() && row.bounds().right() <= px(220.));
        (row.bounds().center(), id)
    });
    rows.sort_by_key(|row| row.0.y);
    let focused = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            panel
                .read(cx)
                .results
                .iter()
                .find(|row| row.focus.is_focused(window))
                .map(|row| row.node_id)
        })
    };
    cx.simulate_keystrokes("tab tab");
    assert_eq!(focused(cx), Some(rows[0].1));
    cx.simulate_keystrokes("down");
    assert_eq!(focused(cx), Some(rows[1].1));
    assert_eq!(selected(cx), None);
    activate(cx, "enter");
    assert_eq!(selected(cx), Some(rows[1].1));
    cx.simulate_keystrokes("up");
    activate(cx, "space");
    assert_eq!(selected(cx), Some(rows[0].1));
    for (point, id) in rows.into_iter().rev() {
        cx.simulate_click(point, Default::default());
        assert_eq!(selected(cx), Some(id));
    }
}

#[gpui::test]
fn identical_descriptions_use_handles_and_unique_names_stay_compact(cx: &mut gpui::TestAppContext) {
    let (_dir, panel, cx) = search_window(cx);
    let graph = panel.read_with(cx, |p, _| p.graph.clone());
    for name in ["Echo", "Echo", "Echo Tower"] {
        u_forge_core::ObjectBuilder::location(name.into())
            .with_description("Same shore".into())
            .add_to_graph(&graph)
            .unwrap();
    }
    graph.refresh_search(&CancellationToken::new()).unwrap();
    panel.update(cx, |p, cx| {
        p.submit_test_query_in_mode("Echo", SearchMode::Fts5, cx);
    });
    cx.run_until_parked();
    for label in [
        "Echo — location:echo",
        "Echo — location:echo-2",
        "Echo Tower",
    ] {
        assert!(control(cx, label).visible());
    }
}

#[gpui::test]
fn result_hover_and_copy_do_not_select_but_left_press_focuses_and_selects(
    cx: &mut gpui::TestAppContext,
) {
    let (_dir, panel, cx) = search_window(cx);
    let id = ObjectId::new_v4();
    let chunk = u_forge_core::ChunkId::new_v4();
    let name = "The Mayor of Seldon Vault and its surrounding lands";
    let content = "Seldon Vault\nSecond line";
    cx.simulate_accessibility_activation();
    panel.update(cx, |panel, cx| {
        panel.results.push(SearchResult {
            name: name.into(),
            node_id: id,
            object_type: "Character".into(),
            cue: None,
            focus: cx.focus_handle().tab_stop(true),
            evidence: Some(SearchEvidence::new(id, chunk, content, "Vault")),
        });
        panel.results_list.reset(1);
        cx.notify();
    });
    cx.run_until_parked();
    let row = control(cx, name);
    assert_eq!(row.role(), Some(gpui::Role::ListItem));
    assert_eq!(row.selected(), Some(false));
    let point = row.bounds().center();
    cx.simulate_mouse_move(point, None, Default::default());
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let tree: serde_json::Value =
            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
        assert!(
            tree["nodes"]
                .as_object()
                .unwrap()
                .values()
                .any(|n| n["aria"]["role"] == "Tooltip")
        );
    });
    cx.simulate_mouse_down(point, MouseButton::Right, Default::default());
    cx.simulate_mouse_up(point, MouseButton::Right, Default::default());
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().unwrap(),
        format!("Node: {id}\nChunk: {chunk}\n{content}")
    );
    assert!(panel.read_with(cx, |p, cx| p.selection.read(cx).selected_node_id.is_none()));
    cx.simulate_click(point, Default::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let p = panel.read(cx);
        assert!(p.focus.contains_focused(window, cx));
        assert!(p.results[0].focus.is_focused(window));
        assert_eq!(p.selection.read(cx).selected_node_id, Some(id));
    });
    assert_eq!(control(cx, name).selected(), Some(true));
}

#[gpui::test]
fn mode_and_search_activation_use_native_focus_and_clicks(cx: &mut gpui::TestAppContext) {
    let (_dir, panel, cx) = search_window(cx);
    let mode = |cx: &mut gpui::VisualTestContext| panel.read_with(cx, |panel, _| panel.mode);
    let meaning = control(cx, "Meaning");
    assert_eq!(meaning.disabled(), Some(true));
    cx.simulate_click(meaning.bounds().center(), Default::default());
    assert_eq!(mode(cx), SearchMode::Hybrid);
    let words = control(cx, "Words");
    cx.simulate_click(words.bounds().center(), Default::default());
    assert_eq!(mode(cx), SearchMode::Fts5);

    let state = panel.read_with(cx, |p, cx| p.query_field.read(cx).line());
    let position = state.read_with(cx, |s, _| s.input_bounds().center());
    cx.simulate_click(position, Default::default());
    cx.simulate_input("Vault");
    cx.simulate_keystrokes("shift-tab right");
    assert_eq!(control(cx, "Best Match").focused(), Some(true));
    assert_eq!(mode(cx), SearchMode::Fts5);
    activate(cx, "enter");
    assert_eq!(mode(cx), SearchMode::Hybrid);
    cx.simulate_keystrokes("tab");
    assert!(cx.update(|window, cx| state.focus_handle(cx).is_focused(window)));
    cx.simulate_keystrokes("tab");
    let button = control(cx, "Search the universe");
    assert_eq!(button.focused(), Some(true));
    let mut events = cx.events::<SearchDemand, _>(&panel);
    for key in [Some("enter"), Some("space"), None] {
        if let Some(key) = key {
            activate(cx, key);
        } else {
            cx.simulate_click(button.bounds().center(), Default::default());
        }
        cx.run_until_parked();
        assert!(events.try_recv().is_ok());
        assert!(events.try_recv().is_err());
        panel.read_with(cx, |p, _| {
            assert_eq!(p.pending_query, Some(("Vault".into(), SearchMode::Hybrid)))
        });
    }
}

#[gpui::test]
fn root_preserves_text_and_interface_sizes(cx: &mut gpui::TestAppContext) {
    let (_dir, _panel, cx) = search_window(cx);
    for (interface, font) in [(14., 10.), (14., 28.), (32., 28.), (32., 10.)] {
        cx.update(|window, cx| {
            UiTheme::set_sizes(cx, interface, font);
            window.refresh();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert_eq!(window.rem_size(), px(font));
            assert_eq!(cx.theme().font_size, px(font));
        });
        let min_height = cx.update(|_, cx| UiTheme::get(cx).metrics.control_height);
        assert!(control(cx, "Search the universe").bounds().size.height >= min_height);
    }
}

#[gpui::test]
fn search_edits_compose_and_submit_only_on_enter(cx: &mut gpui::TestAppContext) {
    let (_dir, panel, cx) = search_window(cx);
    let state = panel.read_with(cx, |p, cx| p.query_field.read(cx).line());
    let position = state.read_with(cx, |s, _| s.input_bounds().center());
    cx.simulate_click(position, Default::default());
    assert!(cx.update(|window, cx| state.focus_handle(cx).is_focused(window)));
    cx.run_until_parked();
    let mut events = cx.events::<InputEvent, _>(&state);
    panel.update(cx, |panel, cx| {
        panel
            .query_field
            .update(cx, |field, cx| field.set_content("e\u{301}🧙", cx))
    });
    cx.run_until_parked();
    assert!(
        events.try_recv().is_err(),
        "silent assignment emitted an event"
    );
    cx.simulate_keystrokes("left backspace");
    assert_eq!(state.read_with(cx, |s, _| s.value().to_string()), "🧙");
    cx.simulate_input("A");
    cx.simulate_keystrokes("ctrl-a ctrl-c backspace ctrl-v");
    assert_eq!(state.read_with(cx, |s, _| s.value().to_string()), "A🧙");
    state.update_in(cx, |s, window, cx| {
        s.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx);
        assert_eq!(s.marked_text_range(window, cx), Some(3..4));
        s.replace_text_in_range(None, "日", window, cx);
        assert_eq!(s.marked_text_range(window, cx), None);
    });
    assert!(panel.read_with(cx, |p, _| p.pending_query.is_none()));
    cx.simulate_keystrokes("enter");
    panel.read_with(cx, |p, _| {
        assert_eq!(p.pending_query.as_ref().unwrap().0, "A🧙日")
    });
    cx.simulate_mouse_down(position, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(position, gpui::MouseButton::Right, Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("command-popup").is_some());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("command-popup").is_none());
    assert!(cx.update(|window, cx| state.focus_handle(cx).is_focused(window)));
    cx.simulate_keystrokes("ctrl-a backspace");
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("Vault".into()));
    cx.simulate_mouse_down(position, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(position, gpui::MouseButton::Right, Default::default());
    cx.run_until_parked();
    let menu = cx.debug_bounds("command-popup").unwrap();
    let paste = menu.center() + gpui::point(px(0.), menu.size.height / 4.);
    cx.simulate_click(paste, Default::default());
    assert_eq!(state.read_with(cx, |s, _| s.value().to_string()), "Vault");
    panel.update(cx, |panel, cx| panel.resume_pending_search(cx));
    assert!(panel.read_with(cx, |p, _| p.pending_query.is_none() && !p.searching));
    cx.simulate_keystrokes("ctrl-a backspace enter");
    assert!(panel.read_with(cx, |p, _| p.pending_query.is_none() && !p.searching));
}
