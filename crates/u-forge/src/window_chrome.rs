//! Cross-platform policy and rendering primitives for application-owned window chrome.
//!
//! The compositor remains authoritative: callers request client decorations where
//! supported, then select this chrome only from GPUI's negotiated [`Decorations`]
//! value. Desktop-name environment variables are deliberately absent.

use gpui::component::{
    TitleBar,
    button::{Button, ButtonVariants},
};
use std::rc::Rc;

use gpui::{
    App, Decorations, FocusHandle, IntoElement, MouseButton, RenderOnce, Window, WindowControlArea,
    WindowControls, div, prelude::*,
};

use crate::ui::{
    icons::{Icon, IconName, IconSize},
    theme::UiTheme,
};

pub const APPLICATION_NAME: &str = "u-forge.ai";
pub const APPLICATION_ID: &str = "ai.u-forge.u-forge";

/// The desktop and the native screenshot smoke must negotiate the same chrome.
pub fn main_window_options(cx: &mut App) -> gpui::WindowOptions {
    use gpui::{Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
    #[cfg(target_os = "linux")]
    use gpui::{WindowBackgroundAppearance, WindowDecorations};

    let bounds = Bounds::centered(None, size(px(1200.), px(800.)), cx);
    let mut window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(APPLICATION_NAME.into()),
            ..Default::default()
        }),
        app_id: Some(APPLICATION_ID.to_owned()),
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    {
        // Ask the compositor for application chrome, then honor the mode
        // that it actually negotiates via Window::window_decorations().
        window_options.window_decorations = Some(WindowDecorations::Client);
        window_options.window_background = WindowBackgroundAppearance::Transparent;
    }
    window_options
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowChromeAction {
    Minimize,
    ToggleMaximize,
    Close,
}

pub type WindowChromeActionHandler =
    Rc<dyn Fn(WindowChromeAction, &mut Window, &mut App) + 'static>;

#[derive(Clone)]
pub struct WindowControlFocusHandles {
    pub minimize: FocusHandle,
    pub maximize: FocusHandle,
    pub close: FocusHandle,
}

#[derive(IntoElement)]
pub struct WindowTitleBar {
    side: WindowControlSide,
    controls: WindowControls,
    maximized: bool,
    active: bool,
    focus: WindowControlFocusHandles,
    on_action: WindowChromeActionHandler,
}

impl WindowTitleBar {
    pub fn new(
        side: WindowControlSide,
        controls: WindowControls,
        maximized: bool,
        active: bool,
        focus: WindowControlFocusHandles,
        on_action: WindowChromeActionHandler,
    ) -> Self {
        Self {
            side,
            controls,
            maximized,
            active,
            focus,
            on_action,
        }
    }
}

impl RenderOnce for WindowTitleBar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        let height = theme.metrics.title_bar_height;
        let (background, foreground) = if self.active {
            (theme.colors.title_bar_surface, theme.colors.text)
        } else {
            (
                theme.colors.title_bar_surface_inactive,
                theme.colors.text_muted,
            )
        };

        // Component's built-in cluster follows the system layout, not the saved
        // side. Keep native hit areas and press focus around its named Buttons.
        let button = |action: WindowChromeAction| {
            let (id, label, icon, area, focus) = match action {
                WindowChromeAction::Minimize => (
                    "window-minimize",
                    "Minimize window",
                    IconName::WindowMinimize,
                    WindowControlArea::Min,
                    &self.focus.minimize,
                ),
                WindowChromeAction::ToggleMaximize => (
                    "window-maximize",
                    if self.maximized {
                        "Restore window"
                    } else {
                        "Maximize window"
                    },
                    if self.maximized {
                        IconName::WindowRestore
                    } else {
                        IconName::WindowMaximize
                    },
                    WindowControlArea::Max,
                    &self.focus.maximize,
                ),
                WindowChromeAction::Close => (
                    "window-close",
                    "Close window",
                    IconName::WindowClose,
                    WindowControlArea::Close,
                    &self.focus.close,
                ),
            };
            let on_action = self.on_action.clone();
            let focus_on_press = focus.clone();
            div()
                .debug_selector(move || id.to_owned())
                .window_control_area(area)
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    focus_on_press.focus(window, cx);
                    cx.stop_propagation();
                })
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(
                    Button::new(id)
                        .ghost()
                        .size(height)
                        .p_0()
                        .track_focus(focus)
                        .tab_stop(false)
                        .tooltip(label)
                        .child(Icon::new(icon, IconSize::Medium, foreground))
                        .on_click(move |event, window, cx| {
                            if !event.is_right_click() {
                                on_action(action, window, cx);
                            }
                            cx.stop_propagation();
                        }),
                )
        };
        let controls = div()
            .id("window-controls")
            .flex()
            .when(self.side == WindowControlSide::Left, |row| {
                row.flex_row_reverse()
            })
            .when(self.controls.minimize, |row| {
                row.child(button(WindowChromeAction::Minimize))
            })
            .when(self.controls.maximize, |row| {
                row.child(button(WindowChromeAction::ToggleMaximize))
            })
            .child(button(WindowChromeAction::Close));

        TitleBar::new()
            .window_controls(false)
            .pl_0()
            .h(height)
            .bg(background)
            .border_b_0()
            .text_color(foreground)
            .child(
                div()
                    .id("window-title-bar")
                    .debug_selector(|| "window-title-bar".to_owned())
                    .size_full()
                    .relative()
                    .flex()
                    .when(self.side == WindowControlSide::Right, |bar| {
                        bar.justify_end()
                    })
                    .border_b_1()
                    .border_color(theme.colors.border_subtle)
                    // TitleBar offers the menu on all Linux client decorations.
                    .when(!self.controls.window_menu, |bar| {
                        bar.on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    })
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(theme.typography.chrome)
                            .child(APPLICATION_NAME),
                    )
                    .child(controls),
            )
    }
}

pub(crate) fn frame(
    app_root: impl IntoElement,
    controls_left: bool,
    focus: WindowControlFocusHandles,
    window: &mut Window,
) -> gpui::AnyElement {
    // Component Root owns WindowBorder, including insets and resize hit testing.
    if !DecorationMode::negotiated(window.window_decorations())
        .show_title_bar(window.is_fullscreen())
    {
        return app_root.into_any_element();
    }
    let maximized = window.is_maximized();

    let action_handler: WindowChromeActionHandler = Rc::new(|action, window, _cx| match action {
        WindowChromeAction::Minimize => window.minimize_window(),
        WindowChromeAction::ToggleMaximize => window.zoom_window(),
        WindowChromeAction::Close => window.remove_window(),
    });
    let title_bar = WindowTitleBar::new(
        WindowControlSide::from_left_preference(controls_left),
        window.window_controls(),
        maximized,
        window.is_window_active(),
        focus,
        action_handler,
    );
    div()
        .size_full()
        .flex()
        .flex_col()
        .child(title_bar)
        .child(div().flex_1().min_h_0().child(app_root))
        .into_any_element()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecorationMode {
    Server,
    Client,
}

impl DecorationMode {
    pub fn show_title_bar(self, fullscreen: bool) -> bool {
        self == Self::Client && !fullscreen
    }

    pub fn negotiated(decorations: Decorations) -> Self {
        match decorations {
            Decorations::Server => Self::Server,
            Decorations::Client { .. } => Self::Client,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowControlSide {
    Left,
    Right,
}

impl WindowControlSide {
    pub fn from_left_preference(left: bool) -> Self {
        if left { Self::Left } else { Self::Right }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui::{
        Context, Decorations, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Render,
        TestAppContext, Tiling, Window, WindowControls, div, prelude::*, px,
    };

    use super::{
        DecorationMode, WindowChromeAction, WindowControlFocusHandles, WindowControlSide,
        WindowTitleBar,
    };
    use crate::UiTheme;

    struct ChromeHarness {
        side: WindowControlSide,
        controls: WindowControls,
        maximized: bool,
        focus: WindowControlFocusHandles,
        actions: Rc<RefCell<Vec<WindowChromeAction>>>,
    }

    impl ChromeHarness {
        fn new(side: WindowControlSide, controls: WindowControls, cx: &mut Context<Self>) -> Self {
            Self {
                side,
                controls,
                maximized: false,
                focus: WindowControlFocusHandles {
                    minimize: cx.focus_handle(),
                    maximize: cx.focus_handle(),
                    close: cx.focus_handle(),
                },
                actions: Rc::default(),
            }
        }
    }

    impl Render for ChromeHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let actions = self.actions.clone();
            let title_bar = WindowTitleBar::new(
                self.side,
                self.controls,
                self.maximized,
                true,
                self.focus.clone(),
                Rc::new(move |action, _, _| actions.borrow_mut().push(action)),
            );
            div()
                .id("harness-root")
                .debug_selector(|| "harness-root".to_owned())
                .w(px(800.0))
                .h(px(600.0))
                .child(title_bar)
        }
    }

    fn all_controls() -> WindowControls {
        WindowControls {
            fullscreen: true,
            maximize: true,
            minimize: true,
            window_menu: true,
        }
    }

    #[test]
    fn decoration_mode_uses_the_negotiated_gpui_value() {
        assert_eq!(
            DecorationMode::negotiated(Decorations::Server),
            DecorationMode::Server
        );
        assert_eq!(
            DecorationMode::negotiated(Decorations::Client {
                tiling: Tiling::default()
            }),
            DecorationMode::Client
        );
    }

    #[test]
    fn window_control_preference_defaults_to_right_semantics() {
        assert_eq!(
            WindowControlSide::from_left_preference(false),
            WindowControlSide::Right
        );
        assert_eq!(
            WindowControlSide::from_left_preference(true),
            WindowControlSide::Left
        );
    }

    #[test]
    fn only_windowed_client_decorations_need_our_title_bar() {
        for tiling in [
            Tiling::default(),
            Tiling {
                left: true,
                ..Default::default()
            },
            Tiling::tiled(),
        ] {
            let mode = DecorationMode::negotiated(Decorations::Client { tiling });
            assert!(mode.show_title_bar(false));
            assert!(!mode.show_title_bar(true));
        }
        assert!(!DecorationMode::Server.show_title_bar(false));
        assert!(!DecorationMode::Server.show_title_bar(true));
    }

    fn open(
        cx: &mut TestAppContext,
        side: WindowControlSide,
        controls: WindowControls,
    ) -> (gpui::Entity<ChromeHarness>, &mut gpui::VisualTestContext) {
        cx.update(UiTheme::init);
        let harness = cx.new(|cx| ChromeHarness::new(side, controls, cx));
        let (_, cx) = cx
            .add_window_view(|window, cx| gpui::component::Root::new(harness.clone(), window, cx));
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_decorations_change(
            handle,
            Decorations::Client {
                tiling: Tiling::default(),
            },
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        (harness, cx)
    }

    #[gpui::test]
    fn pointer_controls_emit_native_actions_without_triggering_drag(cx: &mut TestAppContext) {
        let (harness, cx) = open(cx, WindowControlSide::Right, all_controls());
        for (id, label) in [
            ("window-minimize", "Minimize window"),
            ("window-maximize", "Maximize window"),
            ("window-close", "Close window"),
        ] {
            cx.update(|window, _| {
                let button = gpui::base::test_support::find(window, &[], &id.into()).unwrap();
                assert_eq!(button.role(), Some(gpui::Role::Button));
                assert_eq!(button.label(), Some(label));
            });
            let at = cx.debug_bounds(id).unwrap().center();
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
            let drift = gpui::point(at.x + px(1.), at.y);
            cx.simulate_mouse_move(drift, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(drift, MouseButton::Left, Modifiers::none());
        }

        assert_eq!(
            harness.read_with(cx, |harness, _| harness.actions.borrow().clone()),
            vec![
                WindowChromeAction::Minimize,
                WindowChromeAction::ToggleMaximize,
                WindowChromeAction::Close,
            ]
        );
    }

    // Like Component's TitleBar tests, exercise the native boundary: GPUI's
    // test window leaves start_window_move, zoom and show_window_menu unimplemented.
    #[gpui::test]
    #[should_panic(expected = "not implemented")]
    fn dragging_the_title_starts_a_native_move(cx: &mut TestAppContext) {
        let (_, cx) = open(cx, WindowControlSide::Right, all_controls());
        let at = cx.debug_bounds("window-title-bar").unwrap().center();
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            gpui::point(at.x + px(2.), at.y),
            MouseButton::Left,
            Modifiers::none(),
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    #[should_panic(expected = "not implemented")]
    fn double_clicking_the_title_zooms(cx: &mut TestAppContext) {
        let (_, cx) = open(cx, WindowControlSide::Right, all_controls());
        let position = cx.debug_bounds("window-title-bar").unwrap().center();
        cx.simulate_event(MouseDownEvent {
            position,
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position,
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 2,
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    #[should_panic(expected = "not implemented")]
    fn right_clicking_the_title_opens_the_native_menu(cx: &mut TestAppContext) {
        let (_, cx) = open(cx, WindowControlSide::Right, all_controls());
        let position = cx.debug_bounds("window-title-bar").unwrap().center();
        cx.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
    }

    #[gpui::test]
    fn controls_support_keyboard_activation_but_are_not_workspace_tab_stops(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = open(cx, WindowControlSide::Right, all_controls());
        cx.update(|window, app| {
            window.focus_next(app);
            assert!(window.focused(app).is_none());
        });
        let focus = harness.read_with(cx, |harness, _| harness.focus.clone());
        for (handle, key) in [
            (&focus.minimize, "enter"),
            (&focus.maximize, "space"),
            (&focus.close, "enter"),
        ] {
            cx.update(|window, app| {
                handle.focus(window, app);
                window.draw(app).clear(app);
            });
            // GPUI activates focused Buttons on release, not on key down.
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
        }

        assert_eq!(
            harness.read_with(cx, |harness, _| harness.actions.borrow().clone()),
            vec![
                WindowChromeAction::Minimize,
                WindowChromeAction::ToggleMaximize,
                WindowChromeAction::Close,
            ]
        );

        cx.update(|window, app| focus.minimize.focus(window, app));
        let close = cx.debug_bounds("window-close").unwrap();
        cx.simulate_click(close.center(), Modifiers::none());
        cx.update(|window, app| assert!(harness.read(app).focus.close.is_focused(window)));
    }

    #[gpui::test]
    fn control_side_capabilities_and_interface_scale_drive_layout(cx: &mut TestAppContext) {
        let controls = WindowControls {
            minimize: false,
            maximize: true,
            ..all_controls()
        };
        let (harness, cx) = open(cx, WindowControlSide::Left, controls);
        cx.update(|window, app| {
            UiTheme::set_interface_size(app, 16.0);
            window.refresh();
        });
        cx.run_until_parked();

        assert!(cx.debug_bounds("window-minimize").is_none());
        let compact_title = cx.debug_bounds("window-title-bar").unwrap();
        let compact_close = cx.debug_bounds("window-close").unwrap();
        let compact_maximize = cx.debug_bounds("window-maximize").unwrap();
        assert!(compact_close.center().x < compact_title.center().x);
        assert!(compact_close.center().x < compact_maximize.center().x);

        cx.update(|window, app| {
            UiTheme::set_interface_size(app, 24.0);
            harness.update(app, |_, cx| cx.notify());
            window.refresh();
        });
        cx.run_until_parked();
        let large_title = cx.debug_bounds("window-title-bar").unwrap();
        assert_eq!(
            f32::from(large_title.size.height),
            f32::from(compact_title.size.height) * 1.5
        );

        harness.update(cx, |harness, cx| {
            harness.side = WindowControlSide::Right;
            harness.maximized = true;
            harness.controls.window_menu = false;
            cx.notify();
        });
        cx.run_until_parked();
        let right_close = cx.debug_bounds("window-close").unwrap();
        let right_maximize = cx.debug_bounds("window-maximize").unwrap();
        let title = cx.debug_bounds("window-title-bar").unwrap();
        assert!(right_close.center().x > title.center().x);
        assert!(right_maximize.center().x < right_close.center().x);

        cx.update(|window, _| {
            let restore =
                gpui::base::test_support::find(window, &[], &"window-maximize".into()).unwrap();
            assert_eq!(restore.label(), Some("Restore window"));
        });
        let title_position = title.center();
        cx.simulate_mouse_down(title_position, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(title_position, MouseButton::Right, Modifiers::none());
        assert!(harness.read_with(cx, |harness, _| harness.actions.borrow().is_empty()));
    }
}
