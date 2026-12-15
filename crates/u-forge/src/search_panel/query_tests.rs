use super::*;
use crate::selection_model::SelectionModel;
use gpui::EntityInputHandler;
use gpui::base::input::InputEvent;
use parking_lot::RwLock;
use std::sync::Arc;
use u_forge_core::KnowledgeGraph;

#[gpui::test]
fn search_edits_compose_and_submit_only_on_enter(cx: &mut gpui::TestAppContext) {
    cx.update(UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let snapshot = Arc::new(RwLock::new(
        u_forge_graph_view::build_snapshot(&graph).unwrap(),
    ));
    let selection = cx.new(|_| SelectionModel::new(snapshot));
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let (panel, cx) = cx.add_window_view(|_, cx| {
        let mut panel = SearchPanel::new(selection, graph, Default::default(), runtime, cx);
        panel.managed_demand = true;
        panel
    });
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
    assert!(cx.debug_bounds("field-edit-actions").is_some());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("field-edit-actions").is_none());
    assert!(cx.update(|window, cx| state.focus_handle(cx).is_focused(window)));
    cx.simulate_keystrokes("ctrl-a backspace");
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("Vault".into()));
    cx.simulate_mouse_down(position, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(position, gpui::MouseButton::Right, Default::default());
    cx.run_until_parked();
    let menu = cx.debug_bounds("field-edit-actions").unwrap();
    let paste = menu.center() + gpui::point(px(0.), menu.size.height / 4.);
    cx.simulate_click(paste, Default::default());
    assert_eq!(state.read_with(cx, |s, _| s.value().to_string()), "Vault");
    panel.update(cx, |panel, cx| panel.resume_pending_search(cx));
    assert!(panel.read_with(cx, |p, _| p.pending_query.is_none() && !p.searching));
    cx.simulate_keystrokes("ctrl-a backspace enter");
    assert!(panel.read_with(cx, |p, _| p.pending_query.is_none() && !p.searching));
}
