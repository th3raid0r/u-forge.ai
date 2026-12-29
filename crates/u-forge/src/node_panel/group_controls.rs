use super::*;
use gpui::component::menu::PopupMenuItem;
use groups::Groups;

impl NodePanel {
    pub(super) fn named_sections(&self) -> Vec<Section> {
        let snapshot = self.snapshot.read();
        let mut sections: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for node in &snapshot.nodes {
            sections
                .entry(self.visibility.groups.group(node.id))
                .or_default()
                .push((node.name.clone(), node.id));
        }
        self.visibility
            .groups
            .names()
            .map(|name| {
                let mut entries = sections.remove(name).unwrap_or_default();
                entries.sort_by_key(|entry| entry.0.to_lowercase());
                Section {
                    heading: name.to_owned(),
                    entries,
                }
            })
            .collect()
    }

    fn edit_groups(
        &mut self,
        edit: impl FnOnce(&mut Groups) -> anyhow::Result<()>,
        cx: &mut Context<Self>,
    ) -> bool {
        // Update the list and graph together only after the workspace write succeeds.
        let result = (|| {
            let mut next = Groups::load(&self.directory, &self.graph)?;
            edit(&mut next)?;
            next.save(&self.directory, &self.graph)?;
            anyhow::Ok(next)
        })();
        cx.notify();
        match result {
            Ok(next) => {
                self.group_error = None;
                self.visibility.groups = Arc::new(next);
                self.groups = self.named_sections();
                self.cursor_index = None;
                self.rebuild_visible_rows();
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
            .toggled(self.by_group)
            .selected(self.by_group)
            .on_click(cx.listener(|this, _, _, cx| {
                this.by_group = !this.by_group;
                std::mem::swap(&mut this.collapsed, &mut this.other_collapsed);
                this.groups = if this.by_group {
                    this.named_sections()
                } else {
                    Self::build_groups(&this.snapshot.read())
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
        let eye = panel.clone();
        let action = if hidden { "Show" } else { "Hide" };
        dock_list_row(
            ListItem::new(("universe-group", index))
                .accessibility_label(label.clone())
                .secondary_selected(self.cursor_index == Some(index))
                .px_2()
                .child(row_with_action(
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
                                panel.toggle_group(&toggle_name);
                                cx.notify();
                            });
                        }),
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
                )),
        )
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
            .label("Move…")
            .tooltip(format!("Move {name} to group"))
            .accessibility_label(format!("Move {name} to group"))
            .on_click(move |event, window, cx| {
                panel.update(cx, |this, cx| {
                    let groups = this.visibility.groups.clone();
                    let owner = cx.weak_entity();
                    this.context_menu = Some(Popup::open(
                        event.position(),
                        this.focus.clone(),
                        window,
                        cx,
                        |panel| &mut panel.context_menu,
                        |menu| {
                            groups.names().fold(
                                menu.accessibility_label("Move to group"),
                                |menu, group| {
                                    let target = group.to_owned();
                                    let owner = owner.clone();
                                    menu.item(
                                        PopupMenuItem::new(target.clone())
                                            .checked(group == groups.group(id))
                                            .on_click(move |_, _, cx| {
                                                owner
                                                    .update(cx, |panel, cx| {
                                                        let graph = panel.graph.clone();
                                                        panel.edit_groups(
                                                            |groups| {
                                                                groups.move_to(&graph, id, &target)
                                                            },
                                                            cx,
                                                        );
                                                    })
                                                    .ok();
                                            }),
                                    )
                                },
                            )
                        },
                    ));
                });
            })
    }
}
