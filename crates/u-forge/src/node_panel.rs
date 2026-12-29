mod group_controls;
mod groups;
pub(crate) use groups::GroupVisibility;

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
use crate::ui::components::{dock_list_row, row_with_action};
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
pub(crate) struct Section {
    heading: String,
    entries: Vec<(String, ObjectId)>,
}

#[derive(Clone)]
enum WorldRow {
    Group {
        heading: String,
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
    graph: Arc<u_forge_core::KnowledgeGraph>,
    directory: std::path::PathBuf,
    visibility: GroupVisibility,
    by_group: bool,
    group_name: Entity<crate::editable::TextFieldView>,
    group_error: Option<String>,
    other_collapsed: HashSet<String>,
    selection: Entity<SelectionModel>,
    snapshot: Arc<RwLock<GraphSnapshot>>,
    groups: Vec<Section>,
    collapsed: HashSet<String>,
    visible_rows: Vec<WorldRow>,
    list_state: ListState,
    cursor_index: Option<usize>,
    context_menu: Option<Popup>,
}

impl gpui::EventEmitter<GroupVisibility> for NodePanel {}
impl gpui::EventEmitter<CreateNodeRequest> for NodePanel {}
impl gpui::EventEmitter<DeleteNodeRequest> for NodePanel {}

impl NodePanel {
    pub(crate) fn new(
        snapshot: Arc<RwLock<GraphSnapshot>>,
        selection: Entity<SelectionModel>,
        graph: Arc<u_forge_core::KnowledgeGraph>,
        directory: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> Self {
        let groups = Self::build_groups(&snapshot.read());
        let group_name =
            cx.new(|cx| crate::editable::TextFieldView::new(false, "New group name", cx));
        cx.subscribe(
            &group_name,
            |this, _, _: &crate::editable::TextSubmit, cx| {
                this.create_group(cx);
            },
        )
        .detach();
        let (visibility, group_error) = match groups::Groups::load(directory, &graph) {
            Ok(groups) => (
                GroupVisibility {
                    groups: Arc::new(groups),
                    ..Default::default()
                },
                None,
            ),
            Err(error) => (
                GroupVisibility::default(),
                Some(format!("Cannot load groups: {error}")),
            ),
        };
        let collapsed = HashSet::new();
        let visible_rows = Self::flatten_rows(&groups, &collapsed);
        Self {
            focus: cx.focus_handle(),
            graph,
            directory: directory.to_owned(),
            visibility,
            by_group: false,
            group_name,
            group_error,
            other_collapsed: HashSet::new(),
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
            let section = if self.by_group {
                self.visibility.groups.group(id)
            } else {
                &node.object_type
            };
            let mut row = 0;
            for group in &mut self.groups {
                row += 1; // group header
                let visible = !self.collapsed.contains(&group.heading);
                if group.heading != section {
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

    pub(crate) fn refresh_groups(&mut self, groups: Vec<Section>, cx: &mut Context<Self>) {
        if self.visibility.forget_removed(&self.snapshot.read()) && !self.visibility.all_visible() {
            cx.emit(self.visibility.clone());
        }
        self.groups = if self.by_group {
            self.named_sections()
        } else {
            groups
        };
        self.collapsed
            .retain(|name| self.groups.iter().any(|group| group.heading == *name));
        self.rebuild_visible_rows();
        cx.notify();
    }

    pub(crate) fn build_groups(snapshot: &GraphSnapshot) -> Vec<Section> {
        Self::sections(
            snapshot,
            snapshot.legend_types.iter().map(String::as_str),
            |node| &node.object_type,
        )
    }

    fn named_sections(&self) -> Vec<Section> {
        Self::sections(
            &self.snapshot.read(),
            self.visibility.groups.names(),
            |node| self.visibility.groups.group(node.id),
        )
    }

    fn sections<'a>(
        snapshot: &'a GraphSnapshot,
        headings: impl Iterator<Item = &'a str>,
        heading: impl Fn(&'a u_forge_graph_view::NodeView) -> &'a str,
    ) -> Vec<Section> {
        let mut sections: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for node in &snapshot.nodes {
            sections
                .entry(heading(node))
                .or_default()
                .push((node.name.clone(), node.id));
        }
        headings
            .map(|heading| {
                let mut entries = sections.remove(heading).unwrap_or_default();
                entries.sort_by_key(|entry| entry.0.to_lowercase());
                Section {
                    heading: heading.to_owned(),
                    entries,
                }
            })
            .collect()
    }

    fn flatten_rows(groups: &[Section], collapsed: &HashSet<String>) -> Vec<WorldRow> {
        let mut rows = Vec::new();
        for group in groups {
            let is_collapsed = collapsed.contains(&group.heading);
            rows.push(WorldRow::Group {
                heading: group.heading.clone(),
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

    fn toggle_group(&mut self, heading: &str) {
        if !self.collapsed.remove(heading) {
            self.collapsed.insert(heading.to_string());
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
            Some(WorldRow::Group { heading, .. }) => self.toggle_group(&heading),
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
            Some(WorldRow::Group { .. }) if self.by_group => return,
            Some(WorldRow::Group { heading, .. }) => WorldContextTarget::Group(heading.clone()),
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
                    menu.accessibility_label("Universe"),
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
                        heading,
                        count,
                        collapsed,
                    } => {
                        if panel.by_group {
                            return panel.group_header(
                                &list_entity,
                                index,
                                heading,
                                count,
                                collapsed,
                            );
                        }
                        let toggle_entity = list_entity.clone();
                        let toggle_name = heading.clone();
                        let add_entity = list_entity.clone();
                        let add_name = heading.clone();
                        let cursor_entity = list_entity.clone();
                        let context_entity = list_entity.clone();
                        let context_name = heading.clone();
                        let toggle_tooltip = if collapsed {
                            format!("Expand {heading}")
                        } else {
                            format!("Collapse {heading}")
                        };
                        let add_tooltip = format!("Add {heading}");
                        let snapshot = panel.snapshot.read();
                        let marker = snapshot.type_marker(&heading);
                        let icon = snapshot.legend_icons.get(&heading).cloned();
                        let symbol = gpui::canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                paint_world_icon(window, bounds, marker, icon.as_deref());
                            },
                        )
                        .size(theme.typography.icon_medium.min(px(18.)))
                        .flex_shrink_0();
                        ListItem::new(("world-group", index))
                            .accessibility_label(format!("{heading} ({count})"))
                            .secondary_selected(cursor_index == Some(index))
                            .h(px(24.0))
                            .px_2()
                            .child(row_with_action(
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
                                    .accessibility_label(format!("{heading} ({count})"))
                                    .child(symbol)
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_base()
                                            .text_color(rgb(marker.color))
                                            .child(format!("{heading} ({count})")),
                                    )
                                    .on_click(move |_, _, cx| {
                                        toggle_entity.update(cx, |panel, cx| {
                                            panel.cursor_index = Some(index);
                                            panel.toggle_group(&toggle_name);
                                            cx.notify();
                                        });
                                    }),
                                Button::new(("world-group-add", index))
                                    .ghost()
                                    .xsmall()
                                    .tooltip(add_tooltip)
                                    .icon(IconName::Plus)
                                    .on_click(move |_, _, cx| {
                                        add_entity.update(cx, |panel, cx| {
                                            panel.collapsed.remove(&add_name);
                                            panel.rebuild_visible_rows();
                                            cx.emit(CreateNodeRequest(add_name.clone()));
                                            cx.notify();
                                        });
                                    }),
                            ))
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
                            .map(dock_list_row)
                    }
                    WorldRow::Item { name, node_id } => {
                        let is_selected = selected_id == Some(node_id);
                        let select_entity = list_entity.clone();
                        let delete_entity = list_entity.clone();
                        let context_entity = list_entity.clone();
                        let action = if panel.by_group {
                            panel.move_button(&list_entity, index, node_id, &name)
                        } else {
                            Button::new(("world-item-delete", index))
                                .ghost()
                                .xsmall()
                                .tooltip(format!("Delete {name}"))
                                .icon(IconName::Trash)
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    delete_entity.update(cx, |_panel, cx| {
                                        cx.emit(DeleteNodeRequest(node_id));
                                    });
                                })
                        };
                        ListItem::new(("world-item", index))
                            .accessibility_label(name.clone())
                            .selected(is_selected)
                            .aria_selected(is_selected)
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
                            .child(row_with_action(
                                div()
                                    .h(px(24.0))
                                    .text_sm()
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
                                    .when(panel.by_group, |row| {
                                        let snap = panel.snapshot.read();
                                        let node = &snap.nodes[snap.id_to_idx[&node_id]];
                                        row.gap_1()
                                            .child(div().truncate().child(name.clone()))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.colors.text_muted)
                                                    .child(node.object_type.clone()),
                                            )
                                    })
                                    .when(!panel.by_group, |row| {
                                        row.child(div().truncate().child(name))
                                    }),
                                action,
                            ))
                            .map(dock_list_row)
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
                    .min_h(theme.metrics.panel_header_height)
                    .flex_wrap()
                    .justify_between()
                    .px_3()
                    .flex_none()
                    .border_b_1()
                    .border_color(rgb(0x313244))
                    .text_color(rgba(0xcdd6f4ff))
                    .text_base()
                    .child(gpui::component::label::Label::new("Universe"))
                    .child(self.group_toggle(cx)),
            )
            .when(self.by_group, |root| root.child(self.group_form(cx)))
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
        let panel = cx
            .new(|cx| NodePanel::new(snapshot, selection.clone(), Arc::new(graph), dir.path(), cx));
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
        // Group view toggle, type disclosure, add, then the first delete button.
        for _ in 0..4 {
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
        let graph = Arc::new(graph);
        let panel =
            cx.new(|cx| NodePanel::new(snapshot.clone(), selection, graph.clone(), dir.path(), cx));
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
            Section {
                heading: "Location".into(),
                entries: vec![("Alderaan".into(), ObjectId::new_v4())],
            },
            Section {
                heading: "NPC".into(),
                entries: vec![("Bryn".into(), ObjectId::new_v4())],
            },
        ];
        assert_eq!(NodePanel::flatten_rows(&groups, &HashSet::new()).len(), 4);
        let collapsed = HashSet::from(["NPC".to_string()]);
        let rows = NodePanel::flatten_rows(&groups, &collapsed);
        assert_eq!(rows.len(), 3);
        assert!(matches!(rows[0], WorldRow::Group { ref heading, .. } if heading == "Location"));
        assert!(matches!(rows[1], WorldRow::Item { ref name, .. } if name == "Alderaan"));
        assert!(
            matches!(rows[2], WorldRow::Group { ref heading, collapsed: true, .. } if heading == "NPC")
        );
    }
}
