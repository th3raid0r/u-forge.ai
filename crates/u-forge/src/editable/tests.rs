use super::*;
use gpui::TestAppContext;

#[gpui::test]
fn retained_textarea_replaces_selection_and_obeys_both_submit_modes(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let (field, cx) = cx.add_window_view(|_, cx| TextFieldView::new(true, "Message", cx));
    let mut submits = cx.events::<TextSubmit, _>(&field);
    let mut changes = cx.events::<TextChanged, _>(&field);
    field.update_in(cx, |field, window, cx| {
        field.focus_handle(cx).focus(window, cx);
        field.set_content("🧙ab", cx);
    });
    cx.run_until_parked();
    assert!(changes.try_recv().is_err());
    assert!(submits.try_recv().is_err());
    cx.simulate_keystrokes("right shift-right");
    field.update_in(cx, |field, window, cx| {
        assert_eq!(field.selected_text(cx), "a");
        field.insert_at_cursor("é", window, cx);
    });
    cx.run_until_parked();
    assert_eq!(changes.try_recv().unwrap().0, "🧙éb");
    assert!(changes.try_recv().is_err());
    for enabled in [false, true] {
        field.update(cx, |f, cx| f.set_submit_on_enter(enabled, cx));
        cx.run_until_parked();
        for (key, sends) in [
            ("enter", enabled),
            ("shift-enter", false),
            (
                if cfg!(target_os = "macos") {
                    "cmd-enter"
                } else {
                    "ctrl-enter"
                },
                true,
            ),
        ] {
            let before = field.read_with(cx, |f, cx| f.value(cx));
            cx.simulate_keystrokes(key);
            assert_eq!(submits.try_recv().is_ok(), sends, "{key} in mode {enabled}");
            assert!(submits.try_recv().is_err());
            let expected = if sends {
                before.to_string()
            } else {
                before.replace('b', "\nb")
            };
            assert_eq!(field.read_with(cx, |f, cx| f.value(cx)), expected);
        }
    }
}

#[gpui::test]
fn preedit_enter_does_not_submit_or_replace_marked_text(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let (field, cx) = cx.add_window_view(|_, cx| TextFieldView::new(true, "Message", cx));
    let mut submits = cx.events::<TextSubmit, _>(&field);
    let state = field.update_in(cx, |field, window, cx| {
        field.set_submit_on_enter(true, cx);
        field.focus_handle(cx).focus(window, cx);
        let Some(Editor::Area(state)) = &field.editor else {
            panic!()
        };
        state.clone()
    });
    for committed in ["", "日"] {
        state.update_in(cx, |s, window, cx| {
            s.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx);
        });
        cx.simulate_keystrokes("enter shift-enter ctrl-enter");
        assert!(submits.try_recv().is_err());
        state.update_in(cx, |s, window, cx| {
            assert!(s.is_composing());
            assert_eq!(s.value(), "に");
            s.replace_text_in_range(None, committed, window, cx);
            assert!(!s.is_composing());
            assert_eq!(s.value(), committed);
        });
        assert!(submits.try_recv().is_err());
    }
    cx.simulate_keystrokes("enter");
    assert!(submits.try_recv().is_ok());
    assert!(submits.try_recv().is_err());
}

#[gpui::test]
fn picker_accepts_focus_before_mount_and_routes_arrows(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let (field, cx) = cx.add_window_view(|window, cx| {
        let mut f = TextFieldView::new(false, "Filter", cx);
        f.picker = true;
        f.focus_handle(cx).focus(window, cx);
        f
    });
    let mut arrows = cx.events::<TextArrowKey, _>(&field);
    let mut submits = cx.events::<TextSubmit, _>(&field);
    cx.simulate_input("Vault");
    cx.simulate_keystrokes("down up enter");
    assert!(arrows.try_recv().unwrap().0);
    assert!(!arrows.try_recv().unwrap().0);
    assert!(submits.try_recv().is_ok());
    assert_eq!(field.read_with(cx, |f, cx| f.value(cx)), "Vault");
}

#[gpui::test]
fn editable_text_field_window_launches_paints_and_closes(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let (_field, cx) = cx.add_window_view(|window, cx| {
        window.on_window_should_close(cx, |_window, _cx| true);
        TextFieldView::new(false, "Search", cx)
    });
    cx.update(|window, _cx| window.refresh());
    cx.run_until_parked();
    assert!(cx.simulate_close());
}
