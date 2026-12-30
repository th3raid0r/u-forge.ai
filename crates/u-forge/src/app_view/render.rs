use gpui::base::ElementExt;
use gpui::component::{
    Disableable, Selectable, Sizable, WindowExt,
    button::{Button, ButtonGroup, ButtonVariants},
    resizable::resize_handle,
    status_bar::StatusBar,
    tab::{Tab, TabBar},
};
use std::time::Instant;

use gpui::{
    AnyView, App, Axis, Context, Render, StyleRefinement, Window, canvas, div, point, prelude::*,
    px, relative,
};

use crate::actions::{
    ActionContext, ActionDescriptor, ActionId, ActionMenu, ActionTone, StatusSide,
    menu_descriptors, status_descriptors,
};
use crate::{
    ClearData, ClearSchema, DetailsCloseTab, DetailsNextTab, DetailsPreviousTab, ExportData,
    ExportWorld, FitGraph, FocusNextRegion, FocusPreviousRegion, ImportData, ImportSchema,
    OpenLemonadeSetup, OpenLibrary, OpenSettings, SaveActiveItem, SaveAllItems, ToggleDetailsPanel,
    ToggleFocusedPanelZoom, TogglePerfOverlay, ToggleRightPanel, ToggleSearchPanel, ToggleSidebar,
};

use super::{AppView, KeywordStatus, ResizeEditorCanvas, ResizeRightPanel, ResizeSidebar};
use crate::dock_state::RESIZE_HANDLE_SIZE;
use crate::panel_contracts::{DockPosition, PanelId, WorldCanvasViewId};
use crate::search_panel::SearchPanelStatus;
use crate::startup::StartupMilestone;
use crate::ui::components::{StatusItem, StatusTone, power_button, power_help};
use u_forge_core::routing_policy::ManualRoutingPreference as PowerMode;

use crate::ui::theme::UiTheme;

fn operation_status_tone(message: &str) -> StatusTone {
    let message = message.to_ascii_lowercase();
    if ["failed", "cannot", "could not", "not applied", "error"]
        .iter()
        .any(|marker| message.contains(marker))
    {
        StatusTone::Danger
    } else if ["loading", "importing", "exporting", "checking", "preparing"]
        .iter()
        .any(|marker| message.contains(marker))
    {
        StatusTone::Warning
    } else {
        StatusTone::Success
    }
}

fn menu_button(
    kind: ActionMenu,
    index: usize,
    focus: &gpui::FocusHandle,
    cx: &mut Context<AppView>,
) -> Button {
    Button::new(kind.title())
        .label(kind.title())
        .ghost()
        .small()
        .track_focus(focus)
        .on_click(cx.listener(move |view, _, window, cx| {
            view.remember_current_region_focus(window, cx);
            let focus = match kind {
                ActionMenu::File => &view.file_menu_button_focus,
                ActionMenu::View => &view.view_menu_button_focus,
            };
            let context = view.action_context(cx);
            view.menu = Some(crate::ui::popup::Popup::open(
                view.menu_anchors.get()[index],
                focus.clone(),
                window,
                cx,
                |view| &mut view.menu,
                |mut menu| {
                    let mut section = None;
                    for descriptor in menu_descriptors(kind, &context) {
                        let placement = descriptor.menu.expect("filtered by menu");
                        if section.is_some_and(|previous| previous != placement.section) {
                            menu = menu.separator();
                        }
                        section = Some(placement.section);
                        menu = menu.item(
                            gpui::component::menu::PopupMenuItem::new(descriptor.label)
                                .action(descriptor.action())
                                .disabled(!descriptor.is_enabled(&context))
                                .checked(descriptor.is_selected(&context))
                                .when(descriptor.tone == ActionTone::Danger, |item| item.danger()),
                        );
                    }
                    menu.accessibility_label(kind.title()).scrollable(true)
                },
            ));
        }))
}

// Clip Kit's straddling band to the reserved seam, not adjacent panel controls.
fn dock_seam<T: Render + 'static>(
    position: DockPosition,
    visible: bool,
    marker: fn() -> T,
    cx: &Context<AppView>,
) -> impl IntoElement {
    let (id, axis) = match position {
        DockPosition::Left => ("sidebar-resize-handle", Axis::Horizontal),
        DockPosition::Right => ("right-panel-resize-handle", Axis::Horizontal),
        DockPosition::Bottom => ("editor-canvas-resize-handle", Axis::Vertical),
    };
    let extent = px(if visible { RESIZE_HANDLE_SIZE } else { 0. });
    let slot = div()
        .debug_selector(move || id.into())
        .relative()
        .flex_none()
        .overflow_hidden();
    let slot = match axis {
        Axis::Horizontal => slot.w(extent).h_full(),
        Axis::Vertical => slot.h(extent).w_full(),
    };
    slot.when(visible, |slot| {
        let anchor = div().absolute().size_full();
        let anchor = match axis {
            Axis::Horizontal => anchor.left(extent / 2.).top_0(),
            Axis::Vertical => anchor.top(extent / 2.).left_0(),
        };
        slot.child(
            anchor.child(
                resize_handle(id, axis)
                    .on_drag(marker(), move |_, _, _, cx| cx.new(|_| marker()))
                    .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
                        if event.click_count() == 2 {
                            view.dock_state.reset_size(position);
                            view.schedule_workspace_persist(cx);
                            cx.notify();
                        }
                    })),
            ),
        )
    })
}

fn status_action_item(
    action_descriptor: &ActionDescriptor,
    context: &ActionContext,
    target: gpui::FocusHandle,
    theme: &UiTheme,
) -> Button {
    let placement = action_descriptor
        .status
        .expect("status descriptors must have a status placement");
    let selected = action_descriptor.is_selected(context);
    let action = action_descriptor.action();
    Button::new(placement.element_id)
        .ghost()
        .selected(selected)
        .toggled(selected)
        .disabled(!action_descriptor.is_enabled(context))
        .accessibility_label(placement.label)
        .tooltip(action_descriptor.display_tooltip())
        .when_some(placement.icon, |button, icon| {
            button
                .icon(icon)
                .with_size(theme.metrics.control_height_small)
        })
        .when(!placement.icon_only, |button| {
            button.xsmall().label(placement.label)
        })
        .on_click(move |_, window, cx| target.dispatch_action(action.as_ref(), window, cx))
}

impl AppView {
    fn power_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use u_forge_core::routing_activation::{RoutingMode, RoutingPhase};

        let (selected, pending, disabled) = if self.uses_cpu_routing() {
            let status = self
                .cpu_chat
                .as_ref()
                .and_then(|session| session.changes())
                .map(|changes| changes.borrow().clone());
            let mode = status.as_ref().and_then(|s| match s.requested {
                RoutingMode::Performance => Some(PowerMode::Performance),
                RoutingMode::PowerSaver => Some(PowerMode::PowerSaver),
                RoutingMode::Legacy => None,
            });
            (
                mode.or(self.state.app_config.manual_routing_preference),
                status.as_ref().is_some_and(|s| {
                    matches!(s.phase, RoutingPhase::Draining | RoutingPhase::Pending)
                }),
                status.is_none_or(|s| !s.accepts_requests()),
            )
        } else {
            (
                Some(self.saved_settings().chat.mode()),
                self.profile_pending,
                self.setup_installing,
            )
        };
        let choices = [
            ("power-performance", PowerMode::Performance),
            ("power-saver", PowerMode::PowerSaver),
        ];
        let group = ButtonGroup::new("power-profiles")
            .small()
            .disabled(disabled)
            .children(choices.map(|(id, mode)| {
                let help = if self.uses_cpu_routing() {
                    format!("{} · Uses the verified CPU profile.", mode.label())
                } else {
                    format!(
                        "{}\nApplies to chat, indexing and search.",
                        power_help(mode)
                    )
                };
                power_button(id, mode, selected == Some(mode), cx)
                    .accessibility_label(format!("Power profile: {}", mode.label()))
                    .tooltip(help)
            }))
            .on_click(cx.listener(move |view, indices: &Vec<usize>, window, cx| {
                if let Some(&index) = indices.first() {
                    view.switch_power_profile(choices[index].1, window, cx);
                }
            }));
        div()
            .ml_auto()
            .mr_2()
            .flex()
            .items_center()
            .gap_2()
            .when(pending, |row| {
                row.child(div().text_sm().child("Switching…"))
            })
            .child(group)
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *UiTheme::get(cx);

        // Capture frame start time. The canvas element appended at the end of the
        // tree records elapsed time in its paint closure — after GPUI's full layout
        // pass — giving an honest measure of frame cost rather than render() call
        // frequency.
        let frame_start = Instant::now();
        let timing_entity = cx.entity().clone();

        let sidebar_open = self.dock_state.is_open(DockPosition::Left);
        let sidebar_tab = self.dock_state.active_panel(DockPosition::Left);
        let right_panel_open = self.dock_state.is_open(DockPosition::Right);
        let details_open = self.dock_state.is_open(DockPosition::Bottom);
        let zoomed_panel = self.dock_state.zoomed_panel();
        let left_zoomed = matches!(zoomed_panel, Some(PanelId::World | PanelId::Search));
        let assistant_zoomed = zoomed_panel == Some(PanelId::Assistant);
        let details_zoomed = zoomed_panel == Some(PanelId::Details);
        let any_zoomed = zoomed_panel.is_some();
        let sidebar_width = self.dock_state.size(DockPosition::Left);
        let details_height = self.dock_state.size(DockPosition::Bottom);
        let right_panel_width = self.dock_state.size(DockPosition::Right);
        let embedding_status = self.state.embedding_status.clone();
        let management_status = self.state.management_status.clone();
        let search_status = self.search_panel.read(cx).status();
        let inference_ready = self.state.inference_queue.is_some();
        let perf_enabled = self.perf_enabled;
        let startup = self.startup.clone();
        let app_first_paint_pending = !startup.contains(StartupMilestone::AppFirstPaint);

        // Build perf overlay text when enabled.
        // `last_frame_cost_us` is populated by the timing canvas at the bottom of
        // the tree — it captures render-tree build + full GPUI layout pass + paint
        // start, which is the actual frame cost the user perceives.
        let perf_text: Option<String> = if perf_enabled {
            let frame_ms = self.last_frame_cost_us as f32 / 1_000.0;
            let avg_ms = self
                .frame_times_us
                .average()
                .map(|us| us as f32 / 1_000.0)
                .unwrap_or(frame_ms);
            let chat_us = self.chat_panel.read(cx).last_render_us;
            let chat_ms = chat_us as f32 / 1_000.0;
            Some(format!(
                "frame:{frame_ms:.1}ms  avg:{avg_ms:.1}ms  chat:{chat_ms:.2}ms"
            ))
        } else {
            None
        };

        // Read graph stats for the status bar and menu grey-out logic.
        let snap = self.state.snapshot.read();
        let node_count = snap.nodes.len();
        let edge_count = snap.edges.len() + snap.item_links.len();
        drop(snap);
        let action_context = self.action_context(cx);

        // Weak handle used by drag-move closures to update panel sizes.
        let handle = cx.weak_entity();

        let app_root = div()
            .id("app-root")
            .track_focus(&self.workspace_actions)
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.colors.app_surface);
        // Base contains Tab, but workspace shortcuts (including F6) can
        // otherwise move focus out from under an open dialog.
        let app_root = if self.path_picker.is_some()
            || self.confirmation.is_some()
            || self.world_setup.is_some()
        {
            app_root
        } else {
            app_root
                .when(
                    crate::actions::descriptor(ActionId::SaveActiveItem)
                        .is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &SaveActiveItem, _window, cx| {
                            this.do_save_active(cx);
                            cx.notify();
                        }))
                    },
                )
                .when(
                    crate::actions::descriptor(ActionId::SaveAllItems).is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &SaveAllItems, _window, cx| {
                            this.do_save_all(cx);
                            cx.notify();
                        }))
                    },
                )
                .on_action(cx.listener(|this, _: &OpenLemonadeSetup, window, cx| {
                    this.world_setup = None;
                    this._world_setup_subs.clear();
                    this.open_backend_settings(window, cx);
                }))
                .on_action(
                    cx.listener(|this, _: &OpenLibrary, window, cx| this.open_library(window, cx)),
                )
                .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                    this.open_settings(window, cx);
                }))
                .on_action(cx.listener(|this, _: &ToggleFocusedPanelZoom, window, cx| {
                    this.toggle_focused_panel_zoom(window, cx);
                    this.refresh_native_menus(cx);
                }))
                .on_action(cx.listener(|this, _: &FocusNextRegion, window, cx| {
                    this.cycle_workspace_focus(false, window, cx);
                }))
                .on_action(cx.listener(|this, _: &FocusPreviousRegion, window, cx| {
                    this.cycle_workspace_focus(true, window, cx);
                }))
                .when(
                    crate::actions::descriptor(ActionId::DetailsNextTab)
                        .is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &DetailsNextTab, _window, cx| {
                            this.node_editor
                                .update(cx, |editor, cx| editor.activate_relative_tab(false, cx));
                        }))
                    },
                )
                .when(
                    crate::actions::descriptor(ActionId::DetailsPreviousTab)
                        .is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &DetailsPreviousTab, _window, cx| {
                            this.node_editor
                                .update(cx, |editor, cx| editor.activate_relative_tab(true, cx));
                        }))
                    },
                )
                .when(
                    crate::actions::descriptor(ActionId::DetailsCloseTab)
                        .is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &DetailsCloseTab, window, cx| {
                            this.request_close_active_editor_tab(window, cx);
                        }))
                    },
                )
                .when(
                    crate::actions::descriptor(ActionId::FitGraph).is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &FitGraph, _window, cx| {
                            this.graph_canvas
                                .update(cx, |canvas, cx| canvas.fit_graph(cx));
                        }))
                    },
                )
                .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                    this.toggle_dock_panel(PanelId::World, window, cx);
                    this.refresh_native_menus(cx);
                }))
                .on_action(cx.listener(|this, _: &ToggleSearchPanel, window, cx| {
                    this.toggle_dock_panel(PanelId::Search, window, cx);
                    this.refresh_native_menus(cx);
                }))
                .on_action(cx.listener(|this, _: &ToggleRightPanel, window, cx| {
                    this.toggle_dock_panel(PanelId::Assistant, window, cx);
                    this.refresh_native_menus(cx);
                }))
                .on_action(cx.listener(|this, _: &ToggleDetailsPanel, window, cx| {
                    this.toggle_dock_panel(PanelId::Details, window, cx);
                    this.refresh_native_menus(cx);
                }))
                .when(
                    crate::actions::descriptor(ActionId::ClearData).is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &ClearData, window, cx| {
                            this.request_clear_data(window, cx);
                        }))
                    },
                )
                .when(
                    crate::actions::descriptor(ActionId::ClearSchema).is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &ClearSchema, window, cx| {
                            this.request_clear_schema(window, cx);
                        }))
                    },
                )
                .when(
                    crate::actions::descriptor(ActionId::ImportData).is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &ImportData, window, cx| {
                            this.do_import_data_picker(window, cx);
                        }))
                    },
                )
                .on_action(cx.listener(|this, _: &ImportSchema, window, cx| {
                    this.do_import_schema_picker(window, cx);
                }))
                .when(
                    crate::actions::descriptor(ActionId::ExportData).is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &ExportData, window, cx| {
                            this.do_export_picker(false, window, cx);
                        }))
                    },
                )
                .when(
                    crate::actions::descriptor(ActionId::ExportWorld).is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &ExportWorld, window, cx| {
                            this.do_export_picker(true, window, cx);
                        }))
                    },
                )
                .when(
                    crate::actions::descriptor(ActionId::TogglePerfOverlay)
                        .is_enabled(&action_context),
                    |root| {
                        root.on_action(cx.listener(|this, _: &TogglePerfOverlay, _window, cx| {
                            this.perf_enabled = !this.perf_enabled;
                            if !this.perf_enabled {
                                this.frame_times_us.clear();
                            }
                            this.refresh_native_menus(cx);
                            cx.notify();
                        }))
                    },
                )
        };
        let app_root = app_root
            // ── Menu bar ──────────────────────────────────────────────────────
            .child(
                div()
                    .on_children_prepainted({
                        let anchors = self.menu_anchors.clone();
                        move |bounds, _window, _cx| {
                            if bounds.len() >= 2 {
                                anchors.set([
                                    point(
                                        bounds[0].origin.x,
                                        bounds[0].origin.y + bounds[0].size.height,
                                    ),
                                    point(
                                        bounds[1].origin.x,
                                        bounds[1].origin.y + bounds[1].size.height,
                                    ),
                                ]);
                            }
                        }
                    })
                    .id("menu-bar")
                    .flex()
                    .flex_none()
                    .h(theme.metrics.menu_bar_height)
                    .w_full()
                    .bg(theme.colors.panel_surface)
                    .border_b_1()
                    .border_color(theme.colors.border_subtle)
                    .items_center()
                    .child(menu_button(
                        ActionMenu::File,
                        0,
                        &self.file_menu_button_focus,
                        cx,
                    ))
                    .child(menu_button(
                        ActionMenu::View,
                        1,
                        &self.view_menu_button_focus,
                        cx,
                    ))
                    .child(self.power_toggle(cx)),
            )
            .child({
                let handle_sidebar = handle.clone();
                let handle_right = handle.clone();

                let mut body = div()
                    .id("body")
                    .flex()
                    .flex_row()
                    .min_h_0()
                    .overflow_hidden()
                    .on_drag_move::<ResizeSidebar>(move |event, _window, cx: &mut App| {
                        let mouse_x = f32::from(event.event.position.x);
                        let body_left = f32::from(event.bounds.origin.x);
                        let body_w = f32::from(event.bounds.size.width);
                        let new_width = mouse_x - body_left;
                        handle_sidebar
                            .update(cx, |view, cx| {
                                view.dock_state.resize_horizontal(
                                    DockPosition::Left,
                                    new_width,
                                    body_w,
                                );
                                view.schedule_workspace_persist(cx);
                                cx.notify();
                            })
                            .ok();
                    })
                    // Handle right panel resize drags
                    .on_drag_move::<ResizeRightPanel>(move |event, _window, cx: &mut App| {
                        let mouse_x = f32::from(event.event.position.x);
                        let body_right =
                            f32::from(event.bounds.origin.x) + f32::from(event.bounds.size.width);
                        let body_w = f32::from(event.bounds.size.width);
                        let new_width = body_right - mouse_x;
                        handle_right
                            .update(cx, |view, cx| {
                                view.dock_state.resize_horizontal(
                                    DockPosition::Right,
                                    new_width,
                                    body_w,
                                );
                                view.schedule_workspace_persist(cx);
                                cx.notify();
                            })
                            .ok();
                    });
                body.style().flex_grow = Some(1.0);
                body.style().flex_shrink = Some(1.0);
                body.style().flex_basis = Some(relative(0.).into());

                // World and Search remain mounted even while inactive or while
                // the left dock is closed. Each cached inner view keeps stable
                // bounds. Clipping alone still paints GPUI tab stops. Invisible
                // skips paint without removing the view or changing layout.
                let left_open_width = if sidebar_open && !any_zoomed {
                    sidebar_width
                } else {
                    0.0
                };
                body = body.child(
                    div()
                        .id("left-dock-container")
                        .relative()
                        .flex_none()
                        .when(left_zoomed, |dock| dock.w_full())
                        .when(!left_zoomed, |dock| dock.w(px(left_open_width)))
                        .h_full()
                        .overflow_hidden()
                        .child({
                            let active = sidebar_tab == PanelId::World;
                            div()
                                .id("world-panel-mount")
                                .when(
                                    !active || (!left_zoomed && left_open_width == 0.),
                                    |mount| mount.invisible(),
                                )
                                .absolute()
                                .top_0()
                                .left_0()
                                .when(left_zoomed && active, |mount| mount.w_full())
                                .when(!left_zoomed || !active, |mount| {
                                    mount.w(px(if active { sidebar_width } else { 0.0 }))
                                })
                                .h_full()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .when(left_zoomed, |inner| inner.w_full())
                                        .when(!left_zoomed, |inner| inner.w(px(sidebar_width)))
                                        .h_full()
                                        .child(
                                            AnyView::from(self.node_panel.clone())
                                                .cached(StyleRefinement::default().size_full()),
                                        ),
                                )
                        })
                        .child({
                            let active = sidebar_tab == PanelId::Search;
                            div()
                                .id("search-panel-mount")
                                .when(
                                    !active || (!left_zoomed && left_open_width == 0.),
                                    |mount| mount.invisible(),
                                )
                                .absolute()
                                .top_0()
                                .left_0()
                                .when(left_zoomed && active, |mount| mount.w_full())
                                .when(!left_zoomed || !active, |mount| {
                                    mount.w(px(if active { sidebar_width } else { 0.0 }))
                                })
                                .h_full()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .when(left_zoomed, |inner| inner.w_full())
                                        .when(!left_zoomed, |inner| inner.w(px(sidebar_width)))
                                        .h_full()
                                        .child(
                                            AnyView::from(self.search_panel.clone())
                                                .cached(StyleRefinement::default().size_full()),
                                        ),
                                )
                        }),
                );

                body = body.child(dock_seam(
                    DockPosition::Left,
                    sidebar_open && !any_zoomed,
                    || ResizeSidebar,
                    cx,
                ));

                // Main workspace: World Canvas with an optional bottom Details dock.
                let handle_editor = handle.clone();
                let mut workspace = div()
                    .id("workspace")
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .capture_any_mouse_down(cx.listener(|this, event, window, cx| {
                        this.graph_canvas.update(cx, |canvas, cx| {
                            canvas.continue_covered_click(event, window, cx);
                        });
                    }))
                    .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                        if event.pressed_button == Some(gpui::MouseButton::Left) {
                            this.graph_canvas.update(cx, |canvas, _| {
                                canvas.cancel_covered_drag(event.position);
                            });
                        }
                    }))
                    // Handle Details/World Canvas resize drags.
                    .on_drag_move::<ResizeEditorCanvas>(move |event, _window, cx: &mut App| {
                        let mouse_y = f32::from(event.event.position.y);
                        let ws_bottom =
                            f32::from(event.bounds.origin.y) + f32::from(event.bounds.size.height);
                        let ws_h = f32::from(event.bounds.size.height);
                        if ws_h > 0.0 {
                            let requested = ws_bottom - mouse_y;
                            handle_editor
                                .update(cx, |view, cx| {
                                    view.dock_state.resize_bottom(requested, ws_h);
                                    view.schedule_workspace_persist(cx);
                                    cx.notify();
                                })
                                .ok();
                        }
                    });
                workspace.style().flex_grow = Some(1.0);
                workspace.style().flex_shrink = Some(1.0);
                workspace.style().flex_basis = Some(relative(0.).into());
                if assistant_zoomed || left_zoomed {
                    workspace = workspace.w(px(0.0)).invisible();
                    workspace.style().flex_grow = Some(0.0);
                    workspace.style().flex_shrink = Some(0.0);
                }

                let editor_canvas_handle = dock_seam(
                    DockPosition::Bottom,
                    details_open && !any_zoomed,
                    || ResizeEditorCanvas,
                    cx,
                );

                // World Canvas center views. Keep Connections mounted while
                // another tab is active so graph viewport state is preserved.
                let active_canvas_view = self.active_world_canvas_view;
                let selected = self.canvas_tab_index();
                let tabs = self.canvas_tab_scroll.clone();
                let open_connections = handle.clone();

                let connections_tab = Tab::new()
                    .label(WorldCanvasViewId::Connections.title())
                    .aria_label("Connections")
                    .on_click(move |_, window, cx| {
                        open_connections
                            .update(cx, |view, cx| view.show_connections(window, cx))
                            .ok();
                    });
                let preferences_tab = |backend: bool| {
                    let open_settings = handle.clone();
                    let close_settings_tab = handle.clone();
                    let page = if backend {
                        WorldCanvasViewId::BackendSettings
                    } else {
                        WorldCanvasViewId::Settings
                    };

                    let settings_dirty = self
                        .settings_view
                        .as_ref()
                        .is_some_and(|settings| settings.read(cx).dirty_for(backend));
                    let settings_close = Button::new(if backend {
                        "backend-tab-close"
                    } else {
                        "settings-tab-close"
                    })
                    .ghost()
                    .icon(crate::assets::TAB_CLOSE)
                    .accessibility_label(format!("Close {}", page.title()))
                    .tooltip(if settings_dirty {
                        format!(
                            "Close {} — unsaved changes will require confirmation",
                            page.title()
                        )
                    } else {
                        format!("Close {}", page.title())
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        close_settings_tab
                            .update(cx, |view, cx| {
                                view.select_preferences(backend, cx);
                                view.request_close_settings(window, cx)
                            })
                            .ok();
                    });
                    Tab::new()
                        .label(if settings_dirty {
                            format!("{} •", page.title())
                        } else {
                            page.title().to_owned()
                        })
                        .aria_label(page.title())
                        .suffix(settings_close)
                        .on_click(move |_, window, cx| {
                            open_settings
                                .update(cx, |view, cx| view.open_preferences(backend, window, cx))
                                .ok();
                        })
                };
                let library_tab = || {
                    let title = WorldCanvasViewId::DocumentLibrary.title();
                    Tab::new()
                        .label(title)
                        .aria_label(title)
                        .suffix(
                            Button::new("library-tab-close")
                                .ghost()
                                .icon(crate::assets::TAB_CLOSE)
                                .accessibility_label("Close Document Library")
                                .tooltip("Close Document Library")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    cx.stop_propagation();
                                    view.close_library(window, cx);
                                })),
                        )
                        .on_click(cx.listener(|view, _, window, cx| view.open_library(window, cx)))
                };
                let mut graph_pane = div()
                    .id("world-canvas")
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .min_h(theme.metrics.panel_header_height)
                            .relative()
                            .on_prepaint(move |bounds, _, _| {
                                // A dock resize can hide the active tab's close button.
                                if bounds.size.width < tabs.bounds().size.width {
                                    tabs.scroll_to_item(selected);
                                }
                            })
                            .child(
                                TabBar::new("world-canvas-tab-bar")
                                    .track_scroll(&self.canvas_tab_scroll)
                                    .selected_index(selected)
                                    .child(connections_tab)
                                    .when(self.application_tab, |bar| {
                                        bar.child(preferences_tab(false))
                                    })
                                    .when(self.backend_tab, |bar| bar.child(preferences_tab(true)))
                                    .when(self.pdf_library.is_some(), |bar| {
                                        bar.child(library_tab())
                                    })
                                    .children(self.readers.iter().map(|reader| {
                                        let id = reader.entity_id();
                                        let edition = &reader.read(cx).edition;
                                        let title = crate::pdf_library::label(edition);
                                        Tab::new()
                                            .label(edition.title.clone())
                                            .aria_label(title.clone())
                                            .suffix(
                                                Button::new(format!("close-reader-{id}"))
                                                    .ghost()
                                                    .icon(crate::assets::TAB_CLOSE)
                                                    .accessibility_label(format!("Close {title}"))
                                                    .tooltip("Close reader")
                                                    .on_click(cx.listener(
                                                        move |view, _, window, cx| {
                                                            cx.stop_propagation();
                                                            view.close_reader(id, window, cx);
                                                        },
                                                    )),
                                            )
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.focus_reader(id, window, cx)
                                            }))
                                    })),
                            )
                            // Use TabBar's own scroll handle for keyboard reveal. A
                            // scrollbar overlay here would intercept the close buttons.
                            .map(|strip| {
                                gpui::base::Scrollbar::bind_scroll_parent(
                                    strip,
                                    std::rc::Rc::new(self.canvas_tab_scroll.clone()),
                                    gpui::base::ScrollbarAxis::Horizontal,
                                )
                            }),
                    )
                    .child({
                        let mut views = div().relative().min_h_0().overflow_hidden().child(
                            div()
                                .id("connections-view")
                                .absolute()
                                .top_0()
                                .left_0()
                                .when(
                                    active_canvas_view == WorldCanvasViewId::Connections,
                                    |canvas| canvas.w_full(),
                                )
                                .when(
                                    active_canvas_view != WorldCanvasViewId::Connections,
                                    |canvas| canvas.w(px(0.0)).invisible(),
                                )
                                .h_full()
                                .overflow_hidden()
                                .child(self.graph_canvas.clone()),
                        );
                        let page = match active_canvas_view {
                            WorldCanvasViewId::Connections => None,
                            WorldCanvasViewId::Settings | WorldCanvasViewId::BackendSettings => {
                                self.settings_view.clone().map(AnyView::from)
                            }
                            WorldCanvasViewId::DocumentReader(id) => self
                                .readers
                                .iter()
                                .find(|reader| reader.entity_id() == id)
                                .cloned()
                                .map(AnyView::from),
                            WorldCanvasViewId::DocumentLibrary => self
                                .pdf_library
                                .as_ref()
                                .map(|(library, _)| AnyView::from(library.clone())),
                        };
                        if let Some(page) = page {
                            views = views
                                .child(div().absolute().top_0().left_0().size_full().child(page));
                        }
                        views.style().flex_grow = Some(1.0);
                        views.style().flex_shrink = Some(1.0);
                        views.style().flex_basis = Some(relative(0.).into());
                        views
                    });
                graph_pane.style().flex_grow = Some(1.0);
                graph_pane.style().flex_shrink = Some(1.0);
                graph_pane.style().flex_basis = Some(relative(0.).into());
                if details_zoomed {
                    graph_pane = graph_pane.h(px(0.0)).invisible();
                    graph_pane.style().flex_grow = Some(0.0);
                    graph_pane.style().flex_shrink = Some(0.0);
                }

                // Details remains mounted with stable inner bounds. Closing the
                // dock clips the cached editor to a zero-height outer wrapper.
                let details_open_height = if details_open && !details_zoomed {
                    details_height
                } else {
                    0.0
                };
                let mut editor = div()
                    .id("details-dock-container")
                    .when(!details_zoomed && !details_open, |dock| dock.invisible())
                    .relative()
                    .flex_none()
                    .w_full()
                    .overflow_hidden();
                if details_zoomed {
                    editor = editor.h_full();
                    editor.style().flex_grow = Some(1.0);
                    editor.style().flex_shrink = Some(1.0);
                } else {
                    editor = editor.h(px(details_open_height));
                }
                editor = editor.child({
                    let inner = div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .w_full()
                        .overflow_hidden();
                    let inner = if details_zoomed {
                        inner.h_full()
                    } else {
                        inner.h(px(details_height))
                    };
                    inner.child(
                        AnyView::from(self.node_editor.clone())
                            .cached(StyleRefinement::default().size_full()),
                    )
                });

                body = body.child(
                    workspace
                        .child(graph_pane)
                        .child(editor_canvas_handle)
                        .child(editor),
                );

                // Right panel + resize handle.
                //
                // The chat panel is always mounted in the tree so its
                // element_state survives toggles. An outer wrapper sets the
                // visible width (0 when closed, right_panel_width when open)
                // with overflow_hidden; an inner absolute-positioned div
                // always lays out at right_panel_width so the cached chat
                // panel sees stable bounds across toggles.
                //
                // The AnyView::cached wrapper lets GPUI skip the chat panel's
                // layout + paint on frames where no ChatPanel / ChatMessageView
                // entity was notified (e.g. sidebar drags, status bar ticks).
                let right_open_w = if right_panel_open && !any_zoomed {
                    right_panel_width
                } else {
                    0.0
                };
                body = body.child(dock_seam(
                    DockPosition::Right,
                    right_panel_open && !any_zoomed,
                    || ResizeRightPanel,
                    cx,
                ));

                body = body.child({
                    let outer = div()
                        .id("right-panel-container")
                        .when(!assistant_zoomed && right_open_w == 0., |dock| {
                            dock.invisible()
                        })
                        .relative()
                        .flex_none()
                        .h_full()
                        .overflow_hidden();
                    let outer = if assistant_zoomed {
                        outer.w_full()
                    } else {
                        outer.w(px(right_open_w))
                    };
                    outer.child({
                        let inner = div()
                            .id("right-panel-inner")
                            .absolute()
                            .top_0()
                            .left_0()
                            .h_full()
                            .overflow_hidden();
                        let inner = if assistant_zoomed {
                            inner.w_full()
                        } else {
                            inner.w(px(right_panel_width))
                        };
                        inner.child(
                            AnyView::from(self.chat_panel.clone())
                                .cached(StyleRefinement::default().size_full()),
                        )
                    })
                });

                body
            })
            // ── Status bar ────────────────────────────────────────────────────
            .child(
                StatusBar::new()
                    .flex_none()
                    .w_full()
                    .min_h(theme.metrics.status_bar_height)
                    .py_0()
                    .map(|mut bar| {
                        for side in [StatusSide::Left, StatusSide::Right] {
                            for descriptor in status_descriptors(side, &action_context) {
                                let item = status_action_item(
                                    descriptor,
                                    &action_context,
                                    self.workspace_actions.clone(),
                                    &theme,
                                );
                                bar = match side {
                                    StatusSide::Left => bar.left(item),
                                    StatusSide::Right => bar.right(item),
                                };
                            }
                        }
                        bar
                    })
                    .child({
                        let data_status = self.state.data_status.clone();
                        let mut center = div()
                            .id("status-center")
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .min_w_0()
                            .overflow_hidden()
                            .gap(px(2.0));
                        center.style().flex_grow = Some(1.0);
                        let counts = format!("{node_count} items · {edge_count} relationships");
                        let mut world_hint = format!("Universe Canvas: {counts}");
                        if self.keyword_status == Some(KeywordStatus::Current) {
                            world_hint.push_str("\nKeyword search includes saved changes.");
                        }
                        center = center.child(
                            StatusItem::new("status-counts", counts)
                                .tone(StatusTone::Muted)
                                .tooltip(world_hint),
                        );
                        if let Some(msg) = self.keyword_status.and_then(KeywordStatus::notice) {
                            center = center.child(
                                StatusItem::new("status-keywords", msg)
                                    .tone(StatusTone::Warning)
                                    .tooltip(msg),
                            );
                        }
                        if let Some(msg) = data_status {
                            let summary = msg.lines().next().unwrap_or_default().to_owned();
                            center = center.child(
                                StatusItem::new("status-data", summary)
                                    .tone(operation_status_tone(&msg))
                                    .tooltip(msg),
                            );
                        }
                        if let Some(status) = search_status {
                            center = center.child(match status {
                                SearchPanelStatus::Searching => {
                                    StatusItem::new("status-search-activity", "Searching…")
                                        .tone(StatusTone::Normal)
                                        .tooltip("Searching the current universe")
                                }
                                SearchPanelStatus::Degraded(message) => {
                                    StatusItem::new("status-search-activity", "Search limited")
                                        .tone(StatusTone::Warning)
                                        .tooltip(message)
                                }
                                SearchPanelStatus::Failed(message) => {
                                    StatusItem::new("status-search-activity", "Search unavailable")
                                        .tone(StatusTone::Danger)
                                        .tooltip(message)
                                }
                            });
                        }
                        if let Some(msg) = embedding_status {
                            center = center.child(
                                StatusItem::new("status-embedding", msg.clone())
                                    .tone(StatusTone::Warning)
                                    .tooltip(msg),
                            );
                        }
                        if let Some(msg) = management_status {
                            center = center.child(
                                StatusItem::new("status-management", msg.clone())
                                    .tone(operation_status_tone(&msg))
                                    .tooltip(msg),
                            );
                        }
                        if let Some(perf) = perf_text {
                            center = center.child(
                                StatusItem::new("status-performance", perf.clone())
                                    .tone(StatusTone::Success)
                                    .tooltip(perf),
                            );
                        }
                        let readiness = StatusItem::new(
                            "status-inference",
                            if inference_ready {
                                "AI ready"
                            } else {
                                "AI unavailable"
                            },
                        )
                        .tone(if inference_ready {
                            StatusTone::Success
                        } else {
                            StatusTone::Muted
                        })
                        .tooltip(if inference_ready {
                            "Local AI capabilities are ready"
                        } else {
                            "Worldbuilding remains available without local AI"
                        });
                        center.child(div().flex_none().child(readiness))
                    }),
            )
            .when_some(self.menu.as_ref(), |root, menu| {
                root.child(menu.layer(window))
            })
            // ── Path picker modal ─────────────────────────────────────────────
            .when(self.path_picker.is_some(), |root| {
                root.child(self.path_picker.as_ref().unwrap().1.clone())
            })
            // ── Destructive-action confirmation ──────────────────────────────
            .when(self.confirmation.is_some(), |root| {
                root.child(self.confirmation.as_ref().unwrap().clone())
            })
            // ── Fresh-world schema/data setup ───────────────────────────────
            .when_some(self.world_setup.as_ref(), |root, setup| {
                // First launch has no opener for Root to restore on Escape or Create.
                if window.focused(cx).is_none() && !window.has_active_dialog(cx) {
                    self.workspace_actions.focus(window, cx);
                }
                root.child(setup.clone())
            })
            // ── Startup first-paint milestone ────────────────────────────────
            .when(app_first_paint_pending, |root| {
                root.child(
                    canvas(
                        |_, _, _| {},
                        move |_, (), _, cx| {
                            if startup.milestone(StartupMilestone::AppFirstPaint)
                                && startup.should_exit_after(StartupMilestone::AppFirstPaint)
                            {
                                cx.quit();
                            }
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(1.0))
                    .h(px(1.0)),
                )
            })
            // ── Frame-cost timing canvas ──────────────────────────────────────
            // Zero-size absolute element; its paint closure fires after GPUI
            // completes the full layout pass, making elapsed() an honest measure
            // of frame cost (tree build + layout + paint start).
            .when(perf_enabled, |root| {
                root.child(
                    canvas(
                        |_, _, _| {},
                        move |_, (), _, cx| {
                            let elapsed_us = frame_start.elapsed().as_micros() as u64;
                            timing_entity.update(cx, |this, _cx| {
                                this.last_frame_cost_us = elapsed_us;
                                this.frame_times_us.push(elapsed_us);
                            });
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(1.0))
                    .h(px(1.0)),
                )
            });

        crate::window_chrome::frame(
            app_root,
            self.window_controls_left,
            self.window_control_focus.clone(),
            window,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::operation_status_tone;
    use crate::ui::components::StatusTone;

    #[test]
    fn operation_status_tones_distinguish_progress_success_and_failure() {
        assert_eq!(operation_status_tone("Importing…"), StatusTone::Warning);
        assert_eq!(operation_status_tone("Data imported."), StatusTone::Success);
        assert_eq!(
            operation_status_tone("Cannot save unfinished relationships."),
            StatusTone::Danger
        );
    }
}
