//! Cross-platform policy and rendering primitives for application-owned window chrome.
//!
//! The compositor remains authoritative: callers request client decorations where
//! supported, then select this chrome only from GPUI's negotiated [`Decorations`]
//! value. Desktop-name environment variables are deliberately absent.

use gpui::component::tooltip::Tooltip;
use std::rc::Rc;

use gpui::{
    App, Decorations, FocusHandle, IntoElement, KeyDownEvent, MouseButton, Pixels, Point,
    RenderOnce, Window, WindowControlArea, WindowControls, div, prelude::*,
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
    Move,
    DoubleClick,
    ShowMenu(Point<Pixels>),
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

struct WindowControlButtonSpec {
    id: &'static str,
    icon: IconName,
    label: &'static str,
    area: WindowControlArea,
    focus: FocusHandle,
    action: WindowChromeAction,
}

fn window_control_button(
    spec: WindowControlButtonSpec,
    active: bool,
    handler: WindowChromeActionHandler,
    theme: UiTheme,
) -> impl IntoElement {
    let focus_on_press = spec.focus.clone();
    let click_handler = handler.clone();
    let key_handler = handler;
    let color = if active {
        theme.colors.text
    } else {
        theme.colors.text_muted
    };

    div()
        .id(spec.id)
        .debug_selector(move || spec.id.to_owned())
        .window_control_area(spec.area)
        .track_focus(&spec.focus)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(theme.metrics.title_bar_height)
        .cursor_pointer()
        .text_color(color)
        .hover(move |style| style.bg(theme.colors.selected))
        .active(move |style| style.bg(theme.colors.border))
        .focus_visible(move |style| style.border_1().border_color(theme.colors.focus))
        .tooltip({
            let text = spec.label;
            move |window, cx| Tooltip::new(text).build(window, cx)
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            focus_on_press.focus(window, cx);
            cx.stop_propagation();
        })
        .on_click(move |event, window, cx| {
            if !event.is_right_click() {
                click_handler(spec.action, window, cx);
            }
            cx.stop_propagation();
        })
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                key_handler(spec.action, window, cx);
                cx.stop_propagation();
            }
        })
        .child(Icon::new(spec.icon, IconSize::Medium, color))
}

impl RenderOnce for WindowTitleBar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        let on_action = self.on_action.clone();
        let show_window_menu = self.controls.window_menu;
        let control_count =
            usize::from(self.controls.minimize) + usize::from(self.controls.maximize) + 1;
        let side_width = theme.metrics.title_bar_height * control_count as f32;
        let mut controls = div()
            .id("window-controls")
            .flex()
            .when(self.side == WindowControlSide::Left, |controls| {
                controls.flex_row_reverse()
            })
            .flex_none()
            .h_full()
            .w(side_width);

        if self.controls.minimize {
            controls = controls.child(window_control_button(
                WindowControlButtonSpec {
                    id: "window-minimize",
                    icon: IconName::WindowMinimize,
                    label: "Minimize window",
                    area: WindowControlArea::Min,
                    focus: self.focus.minimize,
                    action: WindowChromeAction::Minimize,
                },
                self.active,
                self.on_action.clone(),
                theme,
            ));
        }
        if self.controls.maximize {
            controls = controls.child(window_control_button(
                WindowControlButtonSpec {
                    id: "window-maximize",
                    icon: if self.maximized {
                        IconName::WindowRestore
                    } else {
                        IconName::WindowMaximize
                    },
                    label: if self.maximized {
                        "Restore window"
                    } else {
                        "Maximize window"
                    },
                    area: WindowControlArea::Max,
                    focus: self.focus.maximize,
                    action: WindowChromeAction::ToggleMaximize,
                },
                self.active,
                self.on_action.clone(),
                theme,
            ));
        }
        controls = controls.child(window_control_button(
            WindowControlButtonSpec {
                id: "window-close",
                icon: IconName::WindowClose,
                label: "Close window",
                area: WindowControlArea::Close,
                focus: self.focus.close,
                action: WindowChromeAction::Close,
            },
            self.active,
            self.on_action.clone(),
            theme,
        ));

        let (left_side, right_side) = match self.side {
            WindowControlSide::Left => (
                controls.into_any_element(),
                div().flex_none().h_full().w(side_width).into_any_element(),
            ),
            WindowControlSide::Right => (
                div().flex_none().h_full().w(side_width).into_any_element(),
                controls.into_any_element(),
            ),
        };
        let background = if self.active {
            theme.colors.title_bar_surface
        } else {
            theme.colors.title_bar_surface_inactive
        };

        div()
            .id("window-title-bar")
            .debug_selector(|| "window-title-bar".to_owned())
            .window_control_area(WindowControlArea::Drag)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .w_full()
            .h(theme.metrics.title_bar_height)
            .bg(background)
            .border_b_1()
            .border_color(theme.colors.border_subtle)
            .text_size(theme.typography.chrome)
            .text_color(if self.active {
                theme.colors.text
            } else {
                theme.colors.text_muted
            })
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                on_action(
                    if event.click_count >= 2 {
                        WindowChromeAction::DoubleClick
                    } else {
                        WindowChromeAction::Move
                    },
                    window,
                    cx,
                );
            })
            .when(show_window_menu, |title_bar| {
                title_bar.on_mouse_down(MouseButton::Right, {
                    let on_action = self.on_action.clone();
                    move |event, window, cx| {
                        on_action(WindowChromeAction::ShowMenu(event.position), window, cx);
                    }
                })
            })
            .child(left_side)
            .child(
                div()
                    .id("window-title")
                    .debug_selector(|| "window-title".to_owned())
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(APPLICATION_NAME),
            )
            .child(right_side)
    }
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

    #[gpui::test]
    fn pointer_controls_emit_native_actions_without_triggering_drag(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let (harness, cx) = cx.add_window_view(|_, cx| {
            ChromeHarness::new(WindowControlSide::Right, all_controls(), cx)
        });
        cx.update(|window, app| {
            harness.update(app, |_, cx| cx.notify());
            window.refresh();
        });
        cx.run_until_parked();

        for id in ["window-minimize", "window-maximize", "window-close"] {
            let bounds = cx.debug_bounds(id).expect("control should be rendered");
            cx.simulate_click(bounds.center(), Modifiers::none());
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

    #[gpui::test]
    fn title_bar_emits_drag_double_click_and_native_menu_actions(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let (harness, cx) = cx.add_window_view(|_, cx| {
            ChromeHarness::new(WindowControlSide::Right, all_controls(), cx)
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let position = cx.debug_bounds("window-title-bar").unwrap().center();

        cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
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
        cx.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());

        let actions = harness.read_with(cx, |harness, _| harness.actions.borrow().clone());
        assert_eq!(actions[0], WindowChromeAction::Move);
        assert_eq!(actions[1], WindowChromeAction::DoubleClick);
        assert!(matches!(actions[2], WindowChromeAction::ShowMenu(_)));
    }

    #[gpui::test]
    fn controls_support_keyboard_activation_but_are_not_workspace_tab_stops(
        cx: &mut TestAppContext,
    ) {
        cx.update(UiTheme::init);
        let (harness, cx) = cx.add_window_view(|_, cx| {
            ChromeHarness::new(WindowControlSide::Right, all_controls(), cx)
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        cx.update(|window, app| {
            window.focus_next(app);
            assert!(window.focused(app).is_none());
            harness.read(app).focus.minimize.clone().focus(window, app);
        });
        cx.simulate_keystrokes("enter");
        cx.update(|window, app| harness.read(app).focus.maximize.clone().focus(window, app));
        cx.simulate_keystrokes("space");
        cx.update(|window, app| harness.read(app).focus.close.clone().focus(window, app));
        cx.simulate_keystrokes("enter");

        assert_eq!(
            harness.read_with(cx, |harness, _| harness.actions.borrow().clone()),
            vec![
                WindowChromeAction::Minimize,
                WindowChromeAction::ToggleMaximize,
                WindowChromeAction::Close,
            ]
        );

        let close = cx.debug_bounds("window-close").unwrap();
        cx.simulate_click(close.center(), Modifiers::none());
        cx.update(|window, app| assert!(harness.read(app).focus.close.is_focused(window)));
    }

    #[gpui::test]
    fn control_side_capabilities_and_interface_scale_drive_layout(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        cx.update(|app| UiTheme::set_interface_size(app, 16.0));
        let controls = WindowControls {
            minimize: false,
            maximize: true,
            ..all_controls()
        };
        let (harness, cx) = cx.add_window_view(move |_, cx| {
            ChromeHarness::new(WindowControlSide::Left, controls, cx)
        });
        cx.update(|window, _| window.refresh());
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
            harness.controls.window_menu = false;
            cx.notify();
        });
        cx.run_until_parked();
        let right_close = cx.debug_bounds("window-close").unwrap();
        let right_maximize = cx.debug_bounds("window-maximize").unwrap();
        let title = cx.debug_bounds("window-title-bar").unwrap();
        assert!(right_close.center().x > title.center().x);
        assert!(right_maximize.center().x < right_close.center().x);

        harness.update(cx, |harness, _| harness.actions.borrow_mut().clear());
        let title_position = title.center();
        cx.simulate_mouse_down(title_position, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(title_position, MouseButton::Right, Modifiers::none());
        assert!(harness.read_with(cx, |harness, _| harness.actions.borrow().is_empty()));
    }
}
