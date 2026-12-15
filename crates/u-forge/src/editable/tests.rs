use super::*;
use gpui::TestAppContext;
use gpui::px;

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
fn wrapped_caret_stays_within_field_at_supported_scales(cx: &mut TestAppContext) {
    struct Form(Entity<TextFieldView>);
    impl Render for Form {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(240.)).flex().flex_col().child(self.0.clone())
        }
    }

    cx.update(UiTheme::init);
    for (interface, font) in [(14., 10.), (16., 16.), (14., 28.), (32., 28.)] {
        cx.update(|cx| UiTheme::set_interface_size(cx, interface));
        for multiline in [false, true] {
            let field = cx.new(|cx| TextFieldView::new(multiline, "Test", cx));
            let (_, cx) = cx.add_window_view(|window, cx| {
                window.set_rem_size(px(font));
                field.focus_handle(cx).focus(window, cx);
                Form(field.clone())
            });
            let initial = cx.debug_bounds("editable-field").unwrap();
            cx.simulate_input(&"Foundations and empires ".repeat(16));
            let bounds = cx.debug_bounds("editable-field").unwrap();
            if multiline {
                assert!(bounds.size.height > initial.size.height);
            }
            field.read_with(cx, |field, cx| {
                let caret = match field.editor.as_ref().unwrap() {
                    Editor::Line(s) => s.read(cx).prepaint_caret_geometry(),
                    Editor::Area(s) => s.read(cx).prepaint_caret_geometry(),
                }
                .unwrap()
                .cursor_bounds();
                assert!(
                    bounds.contains(&caret.center())
                        && caret.top() >= bounds.top()
                        && caret.bottom() <= bounds.bottom(),
                    "interface={interface} font={font} multiline={multiline}: {caret:?} outside {bounds:?}"
                );
            });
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
        field.area()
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
