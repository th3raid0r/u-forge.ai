use gpui::{
    assets::IconName,
    component::{
        Selectable, Sizable,
        button::{Button, ButtonVariants},
        list::ListItem,
    },
};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, ListAlignment, ListState, MouseButton,
    MouseDownEvent, Pixels, Point, Window, div, list, point, prelude::*, px, relative, rgb, rgba,
};
use parking_lot::RwLock;
use u_forge_core::ObjectId;
use u_forge_graph_view::GraphSnapshot;

use crate::actions::{ContextActionId, ContextActionState, ContextScope};
use crate::selection_model::SelectionModel;
use crate::ui::graph_colors::node_type_color;
use crate::ui::graph_icon::paint_world_icon;
use crate::ui::popup::{Popup, context_items};

use crate::ui::theme::UiTheme;
use crate::{
    WorldActivateRow, WorldDeleteRow, WorldNextRow, WorldOpenContextMenu, WorldPreviousRow,
};

pub(crate) struct CreateNodeRequest(pub String);
#[cfg_attr(test, derive(Clone))]
pub(crate) struct DeleteNodeRequest(pub ObjectId);

#[derive(Clone)]
pub(crate) struct TypeGroup {
    type_name: String,
    entries: Vec<(String, ObjectId)>,
}

#[derive(Clone)]
enum WorldRow {
    Group {
        type_name: String,
        count: usize,
        collapsed: bool,
    },
    Item {
        name: String,
        node_id: ObjectId,
    },
}

#[derive(Clone)]
enum WorldContextTarget {
    Group(String),
    Item(ObjectId),
}

pub(crate) struct NodePanel {
    focus: FocusHandle,
    selection: Entity<SelectionModel>,
    snapshot: Arc<RwLock<GraphSnapshot>>,
    groups: Vec<TypeGroup>,
    collapsed: HashSet<String>,
    visible_rows: Vec<WorldRow>,
    list_state: ListState,
    cursor_index: Option<usize>,
    context_menu: Option<Popup>,
}

impl gpui::EventEmitter<CreateNodeRequest> for NodePanel {}
impl gpui::EventEmitter<DeleteNodeRequest> for NodePanel {}

impl NodePanel {
    pub(crate) fn new(
        snapshot: Arc<RwLock<GraphSnapshot>>,
        selection: Entity<SelectionModel>,
        cx: &mut Context<Self>,
    ) -> Self {
        let groups = Self::build_groups(&snapshot.read());
        let collapsed = HashSet::new();
        let visible_rows = Self::flatten_rows(&groups, &collapsed);
        Self {
            focus: cx.focus_handle(),
            selection,
            snapshot,
            groups,
            collapsed,
            list_state: ListState::new(visible_rows.len(), ListAlignment::Top, px(200.0)),
            visible_rows,
            cursor_index: None,
            context_menu: None,
        }
    }

    /// A rename can reorder one group but cannot change its membership.
    /// Preserve the list's scroll state and avoid rebuilding unrelated rows.
    pub(crate) fn refresh_metadata(&mut self, ids: &HashSet<ObjectId>, cx: &mut Context<Self>) {
        let snapshot = self.snapshot.read();
        let cursor = self
            .cursor_index
            .and_then(|i| match self.visible_rows.get(i)? {
                WorldRow::Item { node_id, .. } => Some(*node_id),
                _ => None,
            });
        for &id in ids {
            let index = snapshot.id_to_idx[&id];
            let node = &snapshot.nodes[index];
            let mut row = 0;
            for group in &mut self.groups {
                row += 1; // group header
                let visible = !self.collapsed.contains(&group.type_name);
                if group.type_name != node.object_type {
                    if visible {
                        row += group.entries.len();
                    }
                    continue;
                }
                let entries = &mut group.entries;
                let Some(old) = entries.iter().position(|entry| entry.1 == id) else {
                    break;
                };
                if entries[old].0 == node.name {
                    break;
                }
                // Match build_groups' stable ordering even for equal names.
                entries.remove(old);
                let key = (node.name.to_lowercase(), index);
                let new = entries.partition_point(|(name, other)| {
                    (name.to_lowercase(), snapshot.id_to_idx[other]) < key
                });
                entries.insert(new, (node.name.clone(), id));
                if visible {
                    self.visible_rows.remove(row + old);
                    self.visible_rows.insert(
                        row + new,
                        WorldRow::Item {
                            name: node.name.clone(),
                            node_id: id,
                        },
                    );
                }
                break;
            }
        }
        if let Some(id) = cursor {
            self.cursor_index = self
                .visible_rows
                .iter()
                .position(|item| matches!(item, WorldRow::Item { node_id, .. } if *node_id == id));
        }
        cx.notify();
    }

    pub(crate) fn refresh_groups(&mut self, groups: Vec<TypeGroup>, cx: &mut Context<Self>) {
        self.groups = groups;
        self.collapsed
            .retain(|name| self.groups.iter().any(|group| group.type_name == *name));
        self.rebuild_visible_rows();
        cx.notify();
    }

    pub(crate) fn build_groups(snapshot: &GraphSnapshot) -> Vec<TypeGroup> {
        let mut by_type: BTreeMap<String, Vec<(String, ObjectId)>> = BTreeMap::new();
        for node in &snapshot.nodes {
            by_type
                .entry(node.object_type.clone())
                .or_default()
                .push((node.name.clone(), node.id));
        }
        let mut groups = by_type
            .into_iter()
            .map(|(type_name, mut entries)| {
                entries.sort_by_key(|entry| entry.0.to_lowercase());
                TypeGroup { type_name, entries }
            })
            .collect::<Vec<_>>();
        groups.sort_by_key(|group| group.type_name.to_lowercase());
        groups
    }

    fn flatten_rows(groups: &[TypeGroup], collapsed: &HashSet<String>) -> Vec<WorldRow> {
        let mut rows = Vec::new();
        for group in groups {
            let is_collapsed = collapsed.contains(&group.type_name);
            rows.push(WorldRow::Group {
                type_name: group.type_name.clone(),
                count: group.entries.len(),
                collapsed: is_collapsed,
            });
            if !is_collapsed {
                rows.extend(group.entries.iter().map(|(name, node_id)| WorldRow::Item {
                    name: name.clone(),
                    node_id: *node_id,
                }));
            }
        }
        rows
    }

    fn rebuild_visible_rows(&mut self) {
        self.visible_rows = Self::flatten_rows(&self.groups, &self.collapsed);
        self.list_state.reset(self.visible_rows.len());
        self.cursor_index = self
            .cursor_index
            .map(|index| index.min(self.visible_rows.len().saturating_sub(1)))
            .filter(|_| !self.visible_rows.is_empty());
    }

    fn toggle_group(&mut self, type_name: &str) {
        if !self.collapsed.remove(type_name) {
            self.collapsed.insert(type_name.to_string());
        }
        self.rebuild_visible_rows();
    }

    fn move_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.visible_rows.is_empty() {
            self.cursor_index = None;
            return;
        }
        let current = self.cursor_index.unwrap_or(if delta < 0 {
            self.visible_rows.len()
        } else {
            usize::MAX
        });
        let next = if delta < 0 {
            current.wrapping_sub(1) % self.visible_rows.len()
        } else {
            current.wrapping_add(1) % self.visible_rows.len()
        };
        self.cursor_index = Some(next);
        self.list_state.scroll_to_reveal_item(next);
        if let WorldRow::Item { node_id, .. } = self.visible_rows[next] {
            self.selection.update(cx, |selection, cx| {
                selection.select_by_id(Some(node_id), cx)
            });
        }
        cx.notify();
    }

    fn activate_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.cursor_index else {
            return;
        };
        match self.visible_rows.get(index).cloned() {
            Some(WorldRow::Group { type_name, .. }) => self.toggle_group(&type_name),
            Some(WorldRow::Item { node_id, .. }) => self.selection.update(cx, |selection, cx| {
                selection.select_by_id(Some(node_id), cx)
            }),
            None => return,
        }
        cx.notify();
    }

    fn delete_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.cursor_index else {
            return;
        };
        if let Some(WorldRow::Item { node_id, .. }) = self.visible_rows.get(index) {
            cx.emit(DeleteNodeRequest(*node_id));
        }
    }

    fn open_cursor_context_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.cursor_index else {
            return;
        };
        let target = match self.visible_rows.get(index) {
            Some(WorldRow::Group { type_name, .. }) => WorldContextTarget::Group(type_name.clone()),
            Some(WorldRow::Item { node_id, .. }) => WorldContextTarget::Item(*node_id),
            None => return,
        };
        self.open_menu(target, point(px(24.), px(52.)), window, cx);
    }

    fn open_menu(
        &mut self,
        target: WorldContextTarget,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = match target {
            WorldContextTarget::Item(_) => ContextScope::WorldItem,
            WorldContextTarget::Group(_) => ContextScope::WorldGroup,
        };
        let owner = cx.weak_entity();
        self.context_menu = Some(Popup::open(
            position,
            self.focus.clone(),
            window,
            cx,
            |panel| &mut panel.context_menu,
            |menu| {
                context_items(
                    menu.accessibility_label("World"),
                    scope,
                    ContextActionState::default(),
                    false,
                    move |action, cx| {
                        owner
                            .update(cx, |panel, cx| {
                                match (&target, action) {
                                    (
                                        WorldContextTarget::Group(name),
                                        ContextActionId::ToggleWorldGroup,
                                    ) => panel.toggle_group(name),
                                    (
                                        WorldContextTarget::Group(name),
                                        ContextActionId::NewWorldItem,
                                    ) => {
                                        panel.collapsed.remove(name);
                                        panel.rebuild_visible_rows();
                                        cx.emit(CreateNodeRequest(name.clone()));
                                    }
                                    (
                                        WorldContextTarget::Item(id),
                                        ContextActionId::OpenDetails,
                                    ) => {
                                        panel.selection.update(cx, |selection, cx| {
                                            selection.select_by_id(Some(*id), cx);
                                        });
                                    }
                                    (
                                        WorldContextTarget::Item(id),
                                        ContextActionId::DeleteWorldItem,
                                    ) => cx.emit(DeleteNodeRequest(*id)),
                                    _ => unreachable!("World command scope"),
                                }
                                cx.notify();
                            })
                            .ok();
                    },
                )
            },
        ));
    }
}

impl Focusable for NodePanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for NodePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        let panel_focused = self.focus.contains_focused(window, cx);
        let list_entity = cx.entity();
        let mut rows = list(
            self.list_state.clone(),
            move |index, _window, cx: &mut App| {
                let panel = list_entity.read(cx);
                let Some(row) = panel.visible_rows.get(index).cloned() else {
                    return div().into_any_element();
                };
                let selected_id = panel.selection.read(cx).selected_node_id;
                let cursor_index = panel.cursor_index;

                match row {
                    WorldRow::Group {
                        type_name,
                        count,
                        collapsed,
                    } => {
                        let toggle_entity = list_entity.clone();
                        let toggle_name = type_name.clone();
                        let add_entity = list_entity.clone();
                        let add_name = type_name.clone();
                        let cursor_entity = list_entity.clone();
                        let context_entity = list_entity.clone();
                        let context_name = type_name.clone();
                        let toggle_tooltip = if collapsed {
                            format!("Expand {type_name}")
                        } else {
                            format!("Collapse {type_name}")
                        };
                        let add_tooltip = format!("Add {type_name}");
                        let color = node_type_color(&type_name);
                        let icon = panel.snapshot.read().legend_icons.get(&type_name).cloned();
                        let symbol = gpui::canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                paint_world_icon(window, bounds, color, icon.as_deref());
                            },
                        )
                        .size(theme.typography.icon_medium.min(px(18.)))
                        .flex_shrink_0();
                        ListItem::new(("world-group", index))
                            .role(gpui::Role::ListItem)
                            .accessibility_label(format!("{type_name} ({count})"))
                            .secondary_selected(cursor_index == Some(index))
                            .h(px(24.0))
                            .py_0()
                            .px_2()
                            .child(
                                Button::new(("world-group-toggle", index))
                                    .ghost()
                                    .xsmall()
                                    .tooltip(toggle_tooltip)
                                    .aria_expanded(!collapsed)
                                    .icon(if collapsed {
                                        IconName::ChevronRight
                                    } else {
                                        IconName::ChevronDown
                                    })
                                    .accessibility_label(format!("{type_name} ({count})"))
                                    .child(symbol)
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(rgb(color))
                                            .child(format!("{type_name} ({count})")),
                                    )
                                    .on_click(move |_, _, cx| {
                                        toggle_entity.update(cx, |panel, cx| {
                                            panel.cursor_index = Some(index);
                                            panel.toggle_group(&toggle_name);
                                            cx.notify();
                                        });
                                    }),
                            )
                            .suffix(move |_, _| {
                                let add_entity = add_entity.clone();
                                let add_name = add_name.clone();
                                Button::new(("world-group-add", index))
                                    .ghost()
                                    .xsmall()
                                    .tooltip(add_tooltip.clone())
                                    .icon(IconName::Plus)
                                    .on_click(move |_, _, cx| {
                                        add_entity.update(cx, |panel, cx| {
                                            panel.collapsed.remove(&add_name);
                                            panel.rebuild_visible_rows();
                                            cx.emit(CreateNodeRequest(add_name.clone()));
                                            cx.notify();
                                        });
                                    })
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                move |_event: &MouseDownEvent, _window, cx: &mut App| {
                                    cursor_entity.update(cx, |panel, _cx| {
                                        panel.cursor_index = Some(index);
                                    });
                                },
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                move |event: &MouseDownEvent, window, cx: &mut App| {
                                    context_entity.update(cx, |panel, cx| {
                                        panel.cursor_index = Some(index);
                                        panel.focus.focus(window, cx);
                                        panel.open_menu(
                                            WorldContextTarget::Group(context_name.clone()),
                                            event.position,
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            )
                            .into_any_element()
                    }
                    WorldRow::Item { name, node_id } => {
                        let is_selected = selected_id == Some(node_id);
                        let select_entity = list_entity.clone();
                        let delete_entity = list_entity.clone();
                        let context_entity = list_entity.clone();
                        let delete_tooltip = format!("Delete {name}");
                        ListItem::new(("world-item", index))
                            .role(gpui::Role::ListItem)
                            .accessibility_label(name.clone())
                            .selected(is_selected)
                            .aria_selected(is_selected)
                            .py_0()
                            .pl(px(20.0))
                            .pr_1()
                            .on_mouse_down(
                                MouseButton::Right,
                                move |event: &MouseDownEvent, window, cx: &mut App| {
                                    context_entity.update(cx, |panel, cx| {
                                        panel.cursor_index = Some(index);
                                        panel.focus.focus(window, cx);
                                        panel.selection.update(cx, |selection, cx| {
                                            selection.select_by_id(Some(node_id), cx);
                                        });
                                        panel.open_menu(
                                            WorldContextTarget::Item(node_id),
                                            event.position,
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            )
                            // A delete press must not first open the item for editing.
                            .child(
                                div()
                                    .h(px(24.0))
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        move |_event: &MouseDownEvent, window, cx: &mut App| {
                                            select_entity.update(cx, |panel, cx| {
                                                panel.cursor_index = Some(index);
                                                panel.focus.focus(window, cx);
                                                panel.selection.update(cx, |selection, cx| {
                                                    selection.select_by_id(Some(node_id), cx);
                                                });
                                            });
                                        },
                                    )
                                    .child(div().truncate().child(name)),
                            )
                            .suffix(move |_, _| {
                                let delete_entity = delete_entity.clone();
                                Button::new(("world-item-delete", index))
                                    .ghost()
                                    .xsmall()
                                    .tooltip(delete_tooltip.clone())
                                    .icon(IconName::Trash)
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        delete_entity.update(cx, |_panel, cx| {
                                            cx.emit(DeleteNodeRequest(node_id));
                                        });
                                    })
                            })
                            .into_any_element()
                    }
                }
            },
        );
        rows.style().flex_grow = Some(1.0);
        rows.style().flex_shrink = Some(1.0);
        rows.style().flex_basis = Some(relative(0.0).into());

        let mut list_container = div()
            .id("world-list")
            .role(gpui::Role::List)
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_hidden()
            .child(rows);
        list_container.style().flex_grow = Some(1.0);
        list_container.style().flex_shrink = Some(1.0);
        list_container.style().flex_basis = Some(relative(0.0).into());

        let root = div()
            .id("node-panel")
            .flex()
            .flex_col()
            .w_full()
            .h_full()
            .min_h_0()
            // Row shortcuts (especially Enter and Delete) belong to the
            // list cursor, not to a focused child button.
            .when(self.focus.is_focused(window), |root| {
                root.key_context("WorldPanel")
            })
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &WorldNextRow, _window, cx| {
                this.move_cursor(1, cx);
            }))
            .on_action(cx.listener(|this, _: &WorldPreviousRow, _window, cx| {
                this.move_cursor(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &WorldActivateRow, _window, cx| {
                this.activate_cursor(cx);
            }))
            .on_action(cx.listener(|this, _: &WorldDeleteRow, _window, cx| {
                this.delete_cursor(cx);
            }))
            .on_action(cx.listener(|this, _: &WorldOpenContextMenu, window, cx| {
                this.open_cursor_context_menu(window, cx);
            }))
            .bg(rgb(0x181825))
            .border_r_1()
            .border_color(rgb(0x313244))
            .when(panel_focused, |panel| {
                panel.border_1().border_color(rgba(0xb4befeff))
            })
            .child(
                div()
                    .id("node-header")
                    .flex()
                    .items_center()
                    .h(theme.metrics.panel_header_height)
                    .px_3()
                    .flex_none()
                    .border_b_1()
                    .border_color(rgb(0x313244))
                    .text_color(rgba(0xcdd6f4ff))
                    .text_base()
                    .child(gpui::component::label::Label::new("World")),
            )
            .child(list_container);

        root.when_some(self.context_menu.as_ref(), |root, menu| {
            root.child(menu.layer(window))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world_window(
        cx: &mut gpui::TestAppContext,
    ) -> (
        Entity<NodePanel>,
        ObjectId,
        ObjectId,
        &mut gpui::VisualTestContext,
    ) {
        cx.update(|cx| {
            UiTheme::init(cx);
            cx.bind_keys(crate::actions::action_key_bindings(cx));
        });
        let dir = tempfile::TempDir::new().unwrap();
        let graph = u_forge_core::KnowledgeGraph::new(dir.path()).unwrap();
        let item = u_forge_core::ObjectMetadata::new("NPC".into(), "Alice".into());
        graph.add_object(item.clone()).unwrap();
        let other = u_forge_core::ObjectMetadata::new("NPC".into(), "Bob".into());
        graph.add_object(other.clone()).unwrap();
        let snapshot = Arc::new(RwLock::new(
            u_forge_graph_view::build_snapshot(&graph).unwrap(),
        ));
        let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
        let panel = cx.new(|cx| NodePanel::new(snapshot, selection.clone(), cx));
        let (_, cx) =
            cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
        cx.run_until_parked();
        (panel, item.id, other.id, cx)
    }

    #[gpui::test]
    fn right_click_targets_the_pressed_world_row_not_the_keyboard_cursor(
        cx: &mut gpui::TestAppContext,
    ) {
        let (panel, alice, bob, cx) = world_window(cx);
        let mut requests = cx.events::<DeleteNodeRequest, _>(&panel);
        let selection = panel.read_with(cx, |p, _| p.selection.clone());
        let row = |cx: &mut gpui::VisualTestContext, name: &str| {
            cx.update(|window, _| {
                gpui::base::test_support::snapshots(window)
                    .into_iter()
                    .find(|el| el.role() == Some(gpui::Role::ListItem) && el.label() == Some(name))
                    .unwrap()
            })
        };
        crate::ui::click_control(cx, "Bob");
        assert_eq!(
            selection.read_with(cx, |s, _| s.selected_node_id),
            Some(bob)
        );
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        assert_eq!(
            selection.read_with(cx, |s, _| s.selected_node_id),
            Some(alice)
        );
        assert_eq!(row(cx, "Alice").selected(), Some(true));
        let point = row(cx, "Bob").bounds().center();
        cx.simulate_mouse_move(point, None, Default::default());
        cx.run_until_parked();
        assert_eq!(row(cx, "Bob").selected(), Some(false));
        cx.simulate_mouse_down(point, MouseButton::Right, Default::default());
        cx.simulate_mouse_up(point, MouseButton::Right, Default::default());
        cx.run_until_parked();
        assert_eq!(
            selection.read_with(cx, |s, _| s.selected_node_id),
            Some(bob)
        );
        assert_eq!(panel.read_with(cx, |p, _| p.cursor_index), Some(2));
        crate::ui::click_control(cx, "Delete…");
        assert_eq!(requests.try_recv().unwrap().0, bob);
        assert!(requests.try_recv().is_err());
    }

    #[gpui::test]
    fn delete_click_does_not_also_select_the_row(cx: &mut gpui::TestAppContext) {
        let (panel, alice, _, cx) = world_window(cx);
        let selection = panel.read_with(cx, |p, _| p.selection.clone());
        let mut requests = cx.events::<DeleteNodeRequest, _>(&panel);
        // WorldPanel also binds Enter to row activation. A focused
        // button must receive the complete key pair instead.
        for _ in 0..3 {
            cx.simulate_keystrokes("tab");
        }
        assert!(cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .iter()
                .any(|el| el.label() == Some("Delete Alice") && el.focused() == Some(true))
        }));
        cx.simulate_keystrokes("enter");
        assert!(requests.try_recv().is_err());
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert_eq!(requests.try_recv().unwrap().0, alice);
        assert_eq!(selection.read_with(cx, |s, _| s.selected_node_id), None);
        crate::ui::click_control(cx, "Delete Alice");
        assert_eq!(requests.try_recv().unwrap().0, alice);
        assert!(requests.try_recv().is_err());
        assert_eq!(selection.read_with(cx, |s, _| s.selected_node_id), None);

        // Returning focus to the list restores its own Enter binding.
        panel.update_in(cx, |panel, window, cx| panel.focus.focus(window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("down enter");
        assert!(panel.read_with(cx, |panel, _| panel.collapsed.contains("NPC")));
        cx.simulate_keystrokes("enter down shift-f10");
        cx.run_until_parked();
        crate::ui::click_control(cx, "Delete…");
        assert_eq!(requests.try_recv().unwrap().0, alice);
        assert!(requests.try_recv().is_err());
        assert!(cx.update(|window, cx| panel.read(cx).focus.is_focused(window)));
    }

    #[gpui::test]
    fn rename_moves_only_the_item_and_preserves_cursor_and_collapsed_groups(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let graph = u_forge_core::KnowledgeGraph::new(dir.path()).unwrap();
        let mut first = u_forge_core::ObjectMetadata::new("NPC".into(), "Alice".into());
        let mut hidden = u_forge_core::ObjectMetadata::new("Location".into(), "Port".into());
        graph.add_object(first.clone()).unwrap();
        graph.add_object(hidden.clone()).unwrap();
        graph
            .add_object(u_forge_core::ObjectMetadata::new(
                "NPC".into(),
                "Bob".into(),
            ))
            .unwrap();
        let snapshot = Arc::new(RwLock::new(
            u_forge_graph_view::build_snapshot(&graph).unwrap(),
        ));
        let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
        let panel = cx.new(|cx| NodePanel::new(snapshot.clone(), selection, cx));
        panel.update(cx, |panel, cx| {
            panel.toggle_group("Location");
            panel.cursor_index = Some(2);
            first.name = "Zoe".into();
            hidden.name = "Harbor".into();
            let ids = HashSet::from([first.id, hidden.id]);
            graph.update_object(first.clone()).unwrap();
            graph.update_object(hidden).unwrap();
            assert!(snapshot.write().refresh_node_metadata(&graph, &ids).unwrap());
            panel.refresh_metadata(&ids, cx);
            assert_eq!(panel.cursor_index, Some(3));
            assert!(matches!(&panel.visible_rows[3], WorldRow::Item { name, node_id } if name == "Zoe" && *node_id == first.id));
            assert_eq!(panel.visible_rows.len(), 4);
            panel.toggle_group("Location");
            assert!(matches!(&panel.visible_rows[1], WorldRow::Item { name, .. } if name == "Harbor"));
        });
    }

    #[test]
    fn flattened_rows_preserve_group_and_item_order() {
        let groups = vec![
            TypeGroup {
                type_name: "Location".into(),
                entries: vec![("Alderaan".into(), ObjectId::new_v4())],
            },
            TypeGroup {
                type_name: "NPC".into(),
                entries: vec![("Bryn".into(), ObjectId::new_v4())],
            },
        ];
        let collapsed = HashSet::from(["NPC".to_string()]);
        let rows = NodePanel::flatten_rows(&groups, &collapsed);
        assert_eq!(rows.len(), 3);
        assert!(
            matches!(rows[0], WorldRow::Group { ref type_name, .. } if type_name == "Location")
        );
        assert!(matches!(rows[1], WorldRow::Item { ref name, .. } if name == "Alderaan"));
        assert!(
            matches!(rows[2], WorldRow::Group { ref type_name, collapsed: true, .. } if type_name == "NPC")
        );
    }

    #[test]
    fn initially_expanded_groups_include_every_item_row() {
        let groups = vec![
            TypeGroup {
                type_name: "Location".into(),
                entries: vec![
                    ("Alderaan".into(), ObjectId::new_v4()),
                    ("Bespin".into(), ObjectId::new_v4()),
                ],
            },
            TypeGroup {
                type_name: "NPC".into(),
                entries: vec![("Bryn".into(), ObjectId::new_v4())],
            },
        ];

        let rows = NodePanel::flatten_rows(&groups, &HashSet::new());

        assert_eq!(rows.len(), 5);
        assert_eq!(
            rows.iter()
                .filter(|row| matches!(row, WorldRow::Group { .. }))
                .count(),
            2
        );
        assert_eq!(
            rows.iter()
                .filter(|row| matches!(row, WorldRow::Item { .. }))
                .count(),
            3
        );
    }
}
