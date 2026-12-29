mod group_controls;
mod groups;
mod nesting;
#[cfg(test)]
mod nesting_tests;
#[cfg(test)]
#[path = "ui_driver/universe.rs"]
mod universe_fixture;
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

enum Sections {
    Types(Vec<Section>),
    Groups(Vec<(String, Vec<Section>)>),
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Heading {
    Group(String),
    Type {
        group: Option<String>,
        name: String,
    },
    Affiliation {
        group: Option<String>,
        faction: Option<ObjectId>,
    },
}

impl Heading {
    fn normal(name: &str) -> Self {
        Self::Type {
            group: None,
            name: name.to_owned(),
        }
    }
}

#[derive(Clone)]
enum WorldRow {
    Header {
        heading: Heading,
        count: usize,
        collapsed: bool,
    },
    Item {
        name: String,
        node_id: ObjectId,
        depth: usize,
        branch: bool,
        faction: Option<ObjectId>,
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
    group_name: Entity<crate::editable::TextFieldView>,
    group_error: Option<String>,
    selection: Entity<SelectionModel>,
    snapshot: Arc<RwLock<GraphSnapshot>>,
    sections: Sections,
    links: nesting::Relationships,
    nesting: bool,
    folded: HashSet<(Option<String>, ObjectId)>,
    collapsed: HashSet<Heading>,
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
        let sections = Sections::Types(Self::build_groups(&snapshot.read()));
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
        let links = nesting::Relationships::new(&snapshot.read(), &graph.ontology());
        let mut panel = Self {
            focus: cx.focus_handle(),
            graph,
            directory: directory.to_owned(),
            visibility,
            group_name,
            group_error,
            selection,
            snapshot,
            sections,
            links,
            nesting: true,
            folded: HashSet::new(),
            collapsed: HashSet::new(),
            list_state: ListState::new(0, ListAlignment::Top, px(200.0)),
            visible_rows: Vec::new(),
            cursor_index: None,
            context_menu: None,
        };
        panel.rebuild_visible_rows();
        panel
    }

    /// Rename in the sorted section first. A faction can also label several
    /// branches, and an actor can have more than one visible occurrence.
    pub(crate) fn refresh_metadata(&mut self, ids: &HashSet<ObjectId>, cx: &mut Context<Self>) {
        let snapshot = self.snapshot.read();
        let mut renamed = false;
        for &id in ids {
            let index = snapshot.id_to_idx[&id];
            let node = &snapshot.nodes[index];
            let types = match &mut self.sections {
                Sections::Types(types) => types,
                Sections::Groups(groups) => {
                    let group = self.visibility.groups.group(id);
                    let Some((_, types)) = groups.iter_mut().find(|(name, _)| name == group) else {
                        continue;
                    };
                    types
                }
            };
            let Some(section) = types.iter_mut().find(|s| s.heading == node.object_type) else {
                continue;
            };
            let entries = &mut section.entries;
            let Some(old) = entries.iter().position(|entry| entry.1 == id) else {
                continue;
            };
            if entries[old].0 == node.name {
                continue;
            }
            // Match build_groups' stable ordering even for equal names.
            entries.remove(old);
            let key = (node.name.to_lowercase(), index);
            let new = entries.partition_point(|(name, other)| {
                (name.to_lowercase(), snapshot.id_to_idx[other]) < key
            });
            entries.insert(new, (node.name.clone(), id));
            renamed = true;
        }
        drop(snapshot);
        if renamed {
            self.rebuild_visible_rows();
        }
        cx.notify();
    }

    pub(crate) fn refresh_groups(&mut self, groups: Vec<Section>, cx: &mut Context<Self>) {
        if self.visibility.forget_removed(&self.snapshot.read()) && !self.visibility.all_visible() {
            cx.emit(self.visibility.clone());
        }
        self.collapsed.retain(|heading| match heading {
            Heading::Type { name, .. } => groups.iter().any(|s| &s.heading == name),
            Heading::Group(_) => true,
            Heading::Affiliation { faction, .. } => {
                faction.is_none_or(|id| self.snapshot.read().id_to_idx.contains_key(&id))
            }
        });
        {
            let snapshot = self.snapshot.read();
            self.links = nesting::Relationships::new(&snapshot, &self.graph.ontology());
            self.folded
                .retain(|(_, id)| snapshot.id_to_idx.contains_key(id));
        }
        self.sections = if self.by_group() {
            self.named_sections(groups)
        } else {
            Sections::Types(groups)
        };
        self.rebuild_visible_rows();
        cx.notify();
    }

    fn by_group(&self) -> bool {
        matches!(self.sections, Sections::Groups(_))
    }

    // Partition the usual sorted type sections without re-sorting or emitting
    // empty types. Every group still gets a header, even with no members.
    fn named_sections(&self, types: Vec<Section>) -> Sections {
        let groups = &self.visibility.groups;
        let mut grouped: BTreeMap<_, Vec<Section>> = BTreeMap::new();
        for section in types {
            for (name, id) in section.entries {
                let types = grouped.entry(groups.group(id)).or_default();
                if types.last().is_none_or(|t| t.heading != section.heading) {
                    types.push(Section {
                        heading: section.heading.clone(),
                        entries: Vec::new(),
                    });
                }
                types.last_mut().unwrap().entries.push((name, id));
            }
        }
        Sections::Groups(
            groups
                .names()
                .map(|name| (name.to_owned(), grouped.remove(name).unwrap_or_default()))
                .collect(),
        )
    }

    pub(crate) fn build_groups(snapshot: &GraphSnapshot) -> Vec<Section> {
        let mut sections: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for node in &snapshot.nodes {
            sections
                .entry(&node.object_type)
                .or_default()
                .push((node.name.clone(), node.id));
        }
        snapshot
            .legend_types
            .iter()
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

    fn flatten_rows(&self) -> Vec<WorldRow> {
        let mut rows = Vec::new();
        let push_header = |rows: &mut Vec<WorldRow>, heading, count| {
            let is_collapsed = self.collapsed.contains(&heading);
            rows.push(WorldRow::Header {
                heading,
                count,
                collapsed: is_collapsed,
            });
            !is_collapsed
        };
        let append_types = |rows: &mut Vec<WorldRow>, group: Option<&str>, types: &[Section]| {
            for section in types {
                let heading = Heading::Type {
                    group: group.map(str::to_owned),
                    name: section.heading.clone(),
                };
                if push_header(rows, heading, section.entries.len()) {
                    self.append_entries(rows, group, section);
                }
            }
        };
        match &self.sections {
            Sections::Types(types) => append_types(&mut rows, None, types),
            Sections::Groups(groups) => {
                for (name, types) in groups {
                    let count = types.iter().map(|s| s.entries.len()).sum();
                    if push_header(&mut rows, Heading::Group(name.clone()), count) {
                        append_types(&mut rows, Some(name), types);
                    }
                }
            }
        }
        rows
    }

    fn rebuild_visible_rows(&mut self) {
        let rows = self.flatten_rows();
        self.cursor_index = self.cursor_index.and_then(|index| {
            let current = self.visible_rows.get(index)?;
            rows.iter().position(|row| row.same_target(current))
        });
        // A disclosure below the fold must not jump back to the beginning.
        let mut top = self.list_state.logical_scroll_top();
        self.list_state.reset(rows.len());
        if !rows.is_empty() {
            top.item_ix = top.item_ix.min(rows.len() - 1);
            self.list_state.scroll_to(top);
        }
        self.visible_rows = rows;
    }

    fn toggle_branch(&mut self, id: ObjectId) {
        let group = self
            .by_group()
            .then(|| self.visibility.groups.group(id).to_owned());
        let key = (group, id);
        if !self.folded.remove(&key) {
            self.folded.insert(key);
        }
        self.rebuild_visible_rows();
    }

    fn toggle_group(&mut self, heading: Heading) {
        if !self.collapsed.remove(&heading) {
            self.collapsed.insert(heading);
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
            Some(WorldRow::Header { heading, .. }) => self.toggle_group(heading),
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
            Some(WorldRow::Header {
                heading: Heading::Type { group: None, name },
                ..
            }) => WorldContextTarget::Group(name.clone()),
            Some(WorldRow::Header { .. }) => return,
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
                                    ) => panel.toggle_group(Heading::normal(name)),
                                    (
                                        WorldContextTarget::Group(name),
                                        ContextActionId::NewWorldItem,
                                    ) => {
                                        panel.collapsed.remove(&Heading::normal(name));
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
                    WorldRow::Header {
                        heading: Heading::Group(name),
                        count,
                        collapsed,
                    } => panel.group_header(&list_entity, index, name, count, collapsed),
                    WorldRow::Header {
                        heading:
                            Heading::Type {
                                group,
                                name: heading,
                            },
                        count,
                        collapsed,
                    } => {
                        let nested = group.is_some();
                        let title = format!("{heading} ({count})");
                        let label = match &group {
                            Some(group) => format!("{group}: {title}"),
                            None => title.clone(),
                        };
                        let toggle_entity = list_entity.clone();
                        let toggle_name = Heading::Type {
                            group,
                            name: heading.clone(),
                        };
                        let toggle_tooltip = if collapsed {
                            format!("Expand {heading}")
                        } else {
                            format!("Collapse {heading}")
                        };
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
                        let toggle = Button::new(("world-group-toggle", index))
                            .ghost()
                            .xsmall()
                            .tooltip(toggle_tooltip)
                            .aria_expanded(!collapsed)
                            .icon(if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .accessibility_label(label.clone())
                            .child(symbol)
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_base()
                                    .text_color(rgb(marker.color))
                                    .child(title),
                            )
                            .on_click(move |_, _, cx| {
                                toggle_entity.update(cx, |panel, cx| {
                                    panel.cursor_index = Some(index);
                                    panel.toggle_group(toggle_name.clone());
                                    cx.notify();
                                });
                            });
                        let row = ListItem::new(("world-group", index))
                            .accessibility_label(label)
                            .secondary_selected(cursor_index == Some(index))
                            .h(px(24.0))
                            .px_2();
                        if nested {
                            return dock_list_row(row.pl(px(20.)).child(toggle.min_w_0()));
                        }
                        let add_entity = list_entity.clone();
                        let add_name = heading.clone();
                        let cursor_entity = list_entity.clone();
                        let context_entity = list_entity.clone();
                        let context_name = heading.clone();
                        row.child(row_with_action(
                            toggle,
                            Button::new(("world-group-add", index))
                                .ghost()
                                .xsmall()
                                .tooltip(format!("Add {heading}"))
                                .icon(IconName::Plus)
                                .on_click(move |_, _, cx| {
                                    add_entity.update(cx, |panel, cx| {
                                        panel.collapsed.remove(&Heading::normal(&add_name));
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
                    WorldRow::Header {
                        heading: Heading::Affiliation { group, faction },
                        count,
                        collapsed,
                    } => panel.affiliation_header(
                        &list_entity,
                        index,
                        group,
                        faction,
                        count,
                        collapsed,
                    ),
                    WorldRow::Item {
                        name,
                        node_id,
                        depth,
                        branch,
                        ..
                    } => {
                        let is_selected = selected_id == Some(node_id);
                        let indent = if panel.nesting {
                            panel.branch_indent()
                        } else if panel.by_group() {
                            36.
                        } else {
                            20.
                        };
                        let disclosure = branch
                            .then(|| panel.branch_button(&list_entity, index, node_id, &name));
                        let select_entity = list_entity.clone();
                        let delete_entity = list_entity.clone();
                        let context_entity = list_entity.clone();
                        let move_button = panel
                            .by_group()
                            .then(|| panel.move_button(&list_entity, index, node_id, &name));
                        let delete = Button::new(("world-item-delete", index))
                            .ghost()
                            .xsmall()
                            .tooltip(format!("Delete {name}"))
                            .icon(IconName::Trash)
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                delete_entity.update(cx, |_panel, cx| {
                                    cx.emit(DeleteNodeRequest(node_id));
                                });
                            });
                        // Keep the row actions reachable in a narrow dock. Once
                        // indentation runs out of room, show the full level.
                        const INDENT_STEPS: usize = 5;
                        let label = if depth > INDENT_STEPS {
                            format!("Level {}: {name}", depth + 1)
                        } else {
                            name
                        };
                        let title = div()
                            // Reserve the same five-unit gutter as the xsmall
                            // disclosure, so sibling names share a left edge.
                            .when(panel.nesting && !branch, |title| title.pl_5())
                            .min_w_0()
                            .flex_1()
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
                            .child(div().truncate().child(label.clone()));
                        let content = div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .children(disclosure)
                            .child(title);
                        // Neither a disclosure nor a suffix press opens the item.
                        let row = match move_button {
                            Some(button) => row_with_action(content, button).child(delete),
                            None => row_with_action(content, delete),
                        };
                        ListItem::new(("world-item", index))
                            .accessibility_label(label)
                            .selected(is_selected)
                            .aria_selected(is_selected)
                            .pl(px(indent + depth.min(INDENT_STEPS) as f32 * 14.))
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
                            .child(row)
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
            .when(self.by_group(), |root| root.child(self.group_form(cx)))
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
        assert!(panel.read_with(cx, |panel, _| {
            panel.collapsed.contains(&Heading::normal("NPC"))
        }));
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
            panel.toggle_group(Heading::normal("Location"));
            panel.cursor_index = Some(2);
            first.name = "Zoe".into();
            hidden.name = "Harbor".into();
            let ids = HashSet::from([first.id, hidden.id]);
            graph.update_object(first.clone()).unwrap();
            graph.update_object(hidden).unwrap();
            assert!(snapshot.write().refresh_node_metadata(&graph, &ids).unwrap());
            panel.refresh_metadata(&ids, cx);
            assert_eq!(panel.cursor_index, Some(3));
            assert!(matches!(&panel.visible_rows[3], WorldRow::Item { name, node_id, .. } if name == "Zoe" && *node_id == first.id));
            assert_eq!(panel.visible_rows.len(), 4);
            panel.toggle_group(Heading::normal("Location"));
            assert!(matches!(&panel.visible_rows[1], WorldRow::Item { name, .. } if name == "Harbor"));
        });
    }

    #[gpui::test]
    fn grouped_types_expand_independently_and_follow_moves(cx: &mut gpui::TestAppContext) {
        use crate::ui::click_control;
        use u_forge_core::ObjectBuilder;
        cx.update(|cx| {
            UiTheme::init(cx);
            cx.bind_keys(crate::actions::action_key_bindings(cx));
        });
        let dir = tempfile::tempdir().unwrap();
        let graph = Arc::new(u_forge_core::KnowledgeGraph::new(dir.path()).unwrap());
        let add = |kind: &str, name: &str| {
            ObjectBuilder::custom(kind.into(), name.into())
                .add_to_graph(&graph)
                .unwrap()
        };
        let mara = add("actor", "Mara");
        add("place", "Salt Pier");
        add("place", "Flood Shrine");
        let snapshot = Arc::new(RwLock::new(
            u_forge_graph_view::build_snapshot(&graph).unwrap(),
        ));
        let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
        let panel = cx.new(|cx| NodePanel::new(snapshot, selection.clone(), graph, dir.path(), cx));
        let (_, cx) =
            cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
        cx.run_until_parked();
        let rows = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| {
                let mut items = gpui::base::test_support::snapshots(window)
                    .into_iter()
                    .filter(|el| el.role() == Some(gpui::Role::ListItem))
                    .collect::<Vec<_>>();
                items.sort_by_key(|el| el.bounds().origin.y);
                items
                    .iter()
                    .filter_map(|el| el.label().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
        };
        click_control(cx, "place (2)");
        click_control(cx, "Groups");
        click_control(cx, "New group name");
        cx.simulate_input("Ferry strike");
        click_control(cx, "Create group");
        for name in ["Mara", "Salt Pier"] {
            click_control(cx, &format!("Move {name} to group"));
            click_control(cx, "Ferry strike");
        }
        cx.update(|window, _| {
            let buttons = gpui::base::test_support::snapshots(window);
            for name in ["Ferry strike: place (1)", "Default: place (1)"] {
                assert!(
                    buttons.iter().any(|el| {
                        el.role() == Some(gpui::Role::Button) && el.label() == Some(name)
                    }),
                    "missing disclosure: {name}"
                );
            }
        });
        assert_eq!(
            rows(cx),
            [
                "Ferry strike (2)",
                "Ferry strike: actor (1)",
                "Ferry strike: actor: Unaffiliated (1)",
                "Mara",
                "Ferry strike: place (1)",
                "Salt Pier",
                "Default (1)",
                "Default: place (1)",
                "Flood Shrine"
            ]
        );
        click_control(cx, "Mara");
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(
            selection.read_with(cx, |s, _| s.selected_node_id),
            Some(mara)
        );
        assert_eq!(
            rows(cx),
            [
                "Ferry strike (2)",
                "Ferry strike: actor (1)",
                "Ferry strike: actor: Unaffiliated (1)",
                "Mara",
                "Ferry strike: place (1)",
                "Default (1)",
                "Default: place (1)",
                "Flood Shrine"
            ]
        );
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(rows(cx).last().unwrap(), "Default (1)");
        cx.simulate_keystrokes("enter up enter");
        cx.run_until_parked();
        for name in ["Mara", "Salt Pier"] {
            click_control(cx, &format!("Move {name} to group"));
            click_control(cx, "Default");
        }
        assert_eq!(
            rows(cx),
            [
                "Ferry strike (0)",
                "Default (3)",
                "Default: actor (1)",
                "Default: actor: Unaffiliated (1)",
                "Mara",
                "Default: place (2)",
                "Flood Shrine",
                "Salt Pier"
            ]
        );
        click_control(cx, "Hide Ferry strike on graph");
        click_control(cx, "Groups");
        assert_eq!(
            rows(cx),
            ["actor (1)", "actor: Unaffiliated (1)", "Mara", "place (2)"]
        );
        click_control(cx, "Add place");
        assert_eq!(rows(cx).last().unwrap(), "Salt Pier");
    }

    #[gpui::test]
    fn flattened_rows_preserve_group_and_item_order(cx: &mut gpui::TestAppContext) {
        let (panel, _, _, cx) = world_window(cx);
        let rows = panel.update(cx, |panel, _| {
            panel.sections = Sections::Types(vec![
                Section {
                    heading: "Location".into(),
                    entries: vec![("Alderaan".into(), ObjectId::new_v4())],
                },
                Section {
                    heading: "NPC".into(),
                    entries: vec![("Bryn".into(), ObjectId::new_v4())],
                },
            ]);
            panel.set_nesting(false);
            assert_eq!(panel.visible_rows.len(), 4);
            panel.toggle_group(Heading::normal("NPC"));
            panel.visible_rows.clone()
        });
        assert_eq!(rows.len(), 3);
        assert!(
            matches!(rows[0], WorldRow::Header { ref heading, .. } if *heading == Heading::normal("Location"))
        );
        assert!(matches!(rows[1], WorldRow::Item { ref name, .. } if name == "Alderaan"));
        assert!(
            matches!(rows[2], WorldRow::Header { ref heading, collapsed: true, .. } if *heading == Heading::normal("NPC"))
        );
    }
}
