use super::*;
use gpui::component::menu::PopupMenuItem;
use groups::Groups;

impl NodePanel {
    fn edit_groups(
        &mut self,
        edit: impl FnOnce(&mut Groups) -> anyhow::Result<()>,
        cx: &mut Context<Self>,
    ) -> bool {
        // Update the list and graph together only after the workspace write succeeds.
        let result = (|| {
            // Don't re-resolve every existing member in SQLite for each move.
            // After a read failure, retry rather than overwrite the original.
            let mut next = if self.group_error.is_some() {
                Groups::load(&self.directory, &self.graph)?
            } else {
                (*self.visibility.groups).clone()
            };
            edit(&mut next)?;
            next.save(&self.directory, &self.graph)?;
            anyhow::Ok(next)
        })();
        cx.notify();
        match result {
            Ok(next) => {
                self.group_error = None;
                self.visibility.groups = Arc::new(next);
                // A grouped draft can be saved after returning to the types view.
                if self.by_group() {
                    self.sections = self.named_sections(Self::build_groups(&self.snapshot.read()));
                    self.cursor_index = None;
                    self.rebuild_visible_rows();
                }
                if !self.visibility.all_visible() {
                    cx.emit(self.visibility.clone());
                }
                true
            }
            Err(error) => {
                self.group_error = Some(error.to_string());
                false
            }
        }
    }

    pub(crate) fn assign_saved_groups(
        &mut self,
        assignments: &[(ObjectId, String)],
        cx: &mut Context<Self>,
    ) -> bool {
        let graph = self.graph.clone();
        self.edit_groups(
            |groups| {
                for (id, name) in assignments {
                    groups.move_to(&graph, *id, name)?;
                }
                Ok(())
            },
            cx,
        )
    }

    pub(super) fn create_group(&mut self, cx: &mut Context<Self>) {
        let name = self.group_name.read(cx).value(cx);
        if self.edit_groups(|groups| groups.create(&name), cx) {
            self.group_name
                .update(cx, |field, cx| field.set_content("", cx));
        }
    }

    pub(super) fn group_toggle(&self, cx: &mut Context<Self>) -> Button {
        Button::new("universe-groups")
            .xsmall()
            .label("Groups")
            .icon(IconName::Folder)
            .tooltip("Switch between node types and groups")
            .toggled(self.by_group())
            .selected(self.by_group())
            .on_click(cx.listener(|this, _, _, cx| {
                let types = Self::build_groups(&this.snapshot.read());
                this.sections = if this.by_group() {
                    Sections::Types(types)
                } else {
                    this.named_sections(types)
                };
                this.cursor_index = None;
                this.rebuild_visible_rows();
                this.list_state.scroll_to_reveal_item(0);
                cx.notify();
            }))
    }

    pub(super) fn group_form(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .p_1()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().min_w_0().flex_1().child(self.group_name.clone()))
                    .child(
                        Button::new("universe-group-create")
                            .small()
                            .icon(IconName::Plus)
                            .tooltip("Create group")
                            .on_click(cx.listener(|this, _, _, cx| this.create_group(cx))),
                    ),
            )
            .when_some(self.group_error.clone(), |form, error| {
                form.child(
                    div()
                        .text_sm()
                        .text_color(UiTheme::get(cx).colors.danger)
                        .child(error),
                )
            })
    }

    pub(super) fn group_header(
        &self,
        panel: &Entity<Self>,
        index: usize,
        name: String,
        count: usize,
        collapsed: bool,
    ) -> gpui::AnyElement {
        let hidden = self.visibility.hidden.contains(&name);
        let label = format!("{name} ({count})");
        let toggle = panel.clone();
        let toggle_name = name.clone();
        let add = panel.clone();
        let destination = name.clone();
        let eye = panel.clone();
        let action = if hidden { "Show" } else { "Hide" };
        dock_list_row(
            ListItem::new(("universe-group", index))
                .accessibility_label(label.clone())
                .secondary_selected(self.cursor_index == Some(index))
                .px_2()
                .child(
                    row_with_action(
                        Button::new(("universe-group-toggle", index))
                            .ghost()
                            .xsmall()
                            .aria_expanded(!collapsed)
                            .icon(if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .accessibility_label(label.clone())
                            .tooltip(label.clone())
                            .child(div().min_w_0().truncate().text_base().child(label))
                            .on_click(move |_, _, cx| {
                                toggle.update(cx, |panel, cx| {
                                    panel.cursor_index = Some(index);
                                    panel.toggle_group(Heading::Group(toggle_name.clone()));
                                    cx.notify();
                                });
                            }),
                        Button::new(("universe-group-add", index))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip(format!("Add node to {name}"))
                            .on_click(move |event, window, cx| {
                                add.update(cx, |panel, cx| {
                                    panel.open_add_menu(&destination, event.position(), window, cx);
                                });
                            }),
                    )
                    .child(
                        Button::new(("universe-group-eye", index))
                            .ghost()
                            .xsmall()
                            .tooltip(format!("{action} {name} on graph"))
                            .icon(if hidden {
                                IconName::EyeOff
                            } else {
                                IconName::Eye
                            })
                            .on_click(move |_, _, cx| {
                                eye.update(cx, |panel, cx| {
                                    if hidden {
                                        panel.visibility.hidden.remove(&name);
                                    } else {
                                        panel.visibility.hidden.insert(name.clone());
                                    }
                                    cx.emit(panel.visibility.clone());
                                    cx.notify();
                                });
                            }),
                    ),
                ),
        )
    }

    fn open_add_menu(
        &mut self,
        group: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Include declared types even before their first node, and the same
        // existing types available in a universe without schemas.
        let ontology = self.graph.ontology();
        let snapshot = self.snapshot.read();
        let types = ontology
            .object_names()
            .chain(snapshot.legend_types.iter().map(String::as_str))
            .collect::<std::collections::BTreeSet<_>>();
        let items = types
            .into_iter()
            .map(|name| {
                let target = TypeHeading {
                    group: Some(group.to_owned()),
                    name: name.to_owned(),
                };
                PopupMenuItem::new(target.name.clone()).on_click(cx.listener(
                    move |panel, _, _, cx| {
                        panel.request_create(target.clone(), cx);
                    },
                ))
            })
            .collect::<Vec<_>>();
        drop(snapshot);
        self.context_menu = Some(Popup::open(
            position,
            self.focus.clone(),
            window,
            cx,
            |panel| &mut panel.context_menu,
            |menu| {
                items.into_iter().fold(
                    menu.accessibility_label(format!("Add node to {group}")),
                    |menu, item| menu.item(item),
                )
            },
        ));
    }

    pub(super) fn move_button(
        &self,
        panel: &Entity<Self>,
        index: usize,
        id: ObjectId,
        name: &str,
    ) -> Button {
        let panel = panel.clone();
        Button::new(("universe-move", index))
            .ghost()
            .xsmall()
            .icon(IconName::FolderInput)
            .tooltip(format!("Move {name} to another group"))
            .accessibility_label(format!("Move {name} to group"))
            .on_click(move |event, window, cx| {
                panel.update(cx, |this, cx| {
                    this.open_move_menu(id, event.position(), window, cx);
                });
            })
    }

    fn open_move_menu(
        &mut self,
        id: ObjectId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self
            .visibility
            .groups
            .names()
            .map(|name| {
                let target = name.to_owned();
                PopupMenuItem::new(target.clone())
                    .checked(name == self.visibility.groups.group(id))
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        let graph = panel.graph.clone();
                        panel.edit_groups(|groups| groups.move_to(&graph, id, &target), cx);
                    }))
            })
            .collect::<Vec<_>>();
        self.context_menu = Some(Popup::open(
            position,
            self.focus.clone(),
            window,
            cx,
            |panel| &mut panel.context_menu,
            |menu| {
                items
                    .into_iter()
                    .fold(menu.accessibility_label("Move to group"), |menu, item| {
                        menu.item(item)
                    })
            },
        ));
    }
}
