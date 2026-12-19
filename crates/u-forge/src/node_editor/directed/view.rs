use super::*;
use crate::ui::theme::UiTheme;
use gpui::{
    AnyElement,
    component::{button::ButtonVariants, label::Label, scroll::ScrollableElement},
    div, px,
};
use summary::Fact;

impl Form {
    // Read only the current tab's own draft. Even if the other owner has a
    // dirty Details tab, its choices and preview come from the saved record.
    pub(super) fn facts(&self, tab: &EditorTab, local: bool) -> Vec<Fact> {
        let Some(collection) = (if local {
            &self.route.local
        } else {
            &self.route.remote
        }) else {
            return vec![];
        };
        let owner = if local {
            &tab.baseline.node
        } else if let Some(peer) = &self.peer {
            peer
        } else {
            return vec![];
        };
        let Some(schema) = tab
            .baseline
            .ontology()
            .object(&owner.object_type, owner.schema_name.as_deref())
        else {
            return vec![];
        };
        let Some(def) = schema.definition.anchors.get(collection) else {
            return vec![];
        };
        let rows = if owner.id == tab.node_id {
            tab.edited_values.get(collection)
        } else {
            owner.properties.get(collection)
        };
        summary::facts(rows, def, collection)
    }
}

fn copy_ids(ids: String) -> Button {
    Button::new(format!("copy-{ids}"))
        .xsmall()
        .label("Copy IDs")
        .tooltip("Copy relationship IDs to the clipboard")
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(ids.clone()))
        })
}

fn line(text: impl Into<String>) -> Label {
    Label::new(text.into()).w_full().whitespace_normal()
}

impl EditorTab {
    fn opener(
        &self,
        route: Route,
        original: Option<Edge>,
        origin: String,
        title: &'static str,
        cx: &mut Context<NodeEditorPanel>,
    ) -> Button {
        let handle = self
            .return_focus
            .as_ref()
            .filter(|(name, _)| *name == origin)
            .map(|(_, h)| h.clone())
            .unwrap_or_else(|| cx.focus_handle());
        Button::new(format!("directed-{origin}"))
            .xsmall()
            .label(title)
            .accessibility_label(origin.clone())
            .track_focus(&handle)
            .on_click(cx.listener(move |panel, _, window, cx| {
                if let Some(index) = panel.active_tab {
                    panel.begin_relationship(
                        index,
                        route.clone(),
                        original.clone(),
                        (origin.clone(), handle.clone()),
                        window,
                        cx,
                    );
                }
            }))
    }

    pub(in crate::node_editor) fn item_link(
        &self,
        edge: &Edge,
        item: &EdgeAnchor,
        snapshot: &GraphSnapshot,
        names: &Names,
        cx: &mut Context<NodeEditorPanel>,
    ) -> Option<AnyElement> {
        let key = EdgeKey::from(edge);
        let route = self.route_for(&self.routes(), edge, snapshot, Some(item))?;
        let origin = format!(
            "Open {} [{}] · {}",
            item.collection,
            item.key,
            items::occasion(&key, snapshot)
        );
        let caption = self.edge_summary(&key, snapshot, names);
        let description = self.relationship_description(&route, edge, snapshot, names, cx);
        Some(
            div()
                .id(origin.clone())
                .flex()
                .flex_col()
                .gap_1()
                .child(description)
                .child(
                    self.opener(route, Some(edge.clone()), origin, "Open relationship", cx)
                        .accessibility_label(format!("Open {caption}")),
                )
                .into_any_element(),
        )
    }

    // Read from the current tab's perspective. The editor and accessible
    // action name still spell out the stored source → relationship → target.
    fn relationship_description(
        &self,
        route: &Route,
        edge: &Edge,
        snapshot: &GraphSnapshot,
        names: &Names,
        cx: &Context<NodeEditorPanel>,
    ) -> gpui::Div {
        let (peer, here, there) = if route.incoming {
            (edge.from, &edge.to_anchor, &edge.from_anchor)
        } else {
            (edge.to, &edge.from_anchor, &edge.to_anchor)
        };
        let mut description = div().min_w_0().flex().flex_col().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x_2()
                .child(route.display_label(self))
                .child(NodeEditorPanel::entity_link(
                    peer,
                    names.get(peer).to_owned(),
                    cx,
                )),
        );
        for (id, anchor, side, kind) in [
            (self.node_id, here, "This", &self.object_type),
            (peer, there, "Other", &route.peer_type),
        ] {
            if let Some(anchor) = anchor {
                let title = self
                    .item_summary(id, anchor, snapshot)
                    .unwrap_or_else(|| "Missing item".into());
                description = description.child(
                    line(format!("{side} {kind} · {}: {title}", anchor.collection))
                        .text_sm()
                        .text_color(UiTheme::get(cx).colors.text_muted),
                );
            }
        }
        description
    }

    fn route_for(
        &self,
        routes: &[Route],
        edge: &Edge,
        snapshot: &GraphSnapshot,
        item: Option<&EdgeAnchor>,
    ) -> Option<Route> {
        let peer = if edge.from == self.node_id {
            edge.to
        } else {
            edge.from
        };
        let kind = if peer == self.node_id {
            &self.object_type
        } else {
            &snapshot.nodes[*snapshot.id_to_idx.get(&peer)?].object_type
        };
        routes
            .iter()
            .find(|r| {
                r.matches(self.node_id, edge)
                    && &r.peer_type == kind
                    && item.is_none_or(|a| {
                        (if r.incoming {
                            edge.to_anchor.as_deref()
                        } else {
                            edge.from_anchor.as_deref()
                        }) == Some(a)
                    })
            })
            .cloned()
    }
}

impl NodeEditorPanel {
    pub(in crate::node_editor) fn directed_rows(
        &mut self,
        index: usize,
        incident: HashMap<EdgeKey, Edge>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = &mut self.tabs[index];
        let snapshot = self.snapshot.read();
        let mut rows = div().flex().flex_col().flex_none().min_w_0().gap_1();
        let choices = tab.routes();
        let names = Names::new(tab, &snapshot);
        let mut existing = incident
            .into_iter()
            .filter(|(k, _)| k.is_anchored() || exact(&tab.baseline, k.edge_type.as_str()))
            .collect::<Vec<_>>();
        existing.sort_by_cached_key(|(k, _)| items::occasion(k, &snapshot));
        let mut tools = div().flex().flex_wrap().items_center().gap_2();
        let query = if existing.len() > 3 {
            let (input, _) = tab.browser.filter.get_or_insert_with(|| {
                let input = cx.new(|cx| TextFieldView::new(false, "Filter relationships", cx));
                let change = cx.subscribe(&input, |_, _, _: &TextChanged, cx| cx.notify());
                (input, change)
            });
            tools = tools.child(
                div()
                    .flex_1()
                    .flex_basis(gpui::rems(11.))
                    .min_w_0()
                    .debug_selector(|| "filter-relationships".to_string())
                    .child(input.clone()),
            );
            input.read(cx).value(cx).trim().to_lowercase()
        } else {
            tab.browser.filter = None;
            String::new()
        };
        if !choices.is_empty() {
            let routes = choices.iter().map(|route| route.choice(tab)).collect();
            let add = Picker::render(
                &mut tab.browser.add,
                "Add relationship",
                routes,
                None,
                window,
                cx,
                |panel, route, trigger, window, cx| {
                    if let Some(index) = panel.active_tab {
                        panel.begin_relationship(
                            index,
                            route,
                            None,
                            ("Add relationship".into(), trigger),
                            window,
                            cx,
                        );
                    }
                },
            );
            tools = tools.child(
                div()
                    .flex_1()
                    .flex_basis(gpui::rems(11.))
                    .min_w_0()
                    .child(add.with_size(gpui::component::Size::Medium)),
            );
        }
        rows = rows.child(tools);
        let mut links = div()
            .id("directed-links")
            .flex()
            .flex_col()
            .min_w_0()
            .flex_none();
        let mut count = 0;
        for (key, edge) in existing {
            let sentence = items::occasion(&key, &snapshot);
            let route = tab.route_for(&choices, &edge, &snapshot, None);
            let direction = match &route {
                Some(r) if r.incoming => "Incoming",
                Some(_) => "Outgoing",
                None => "retained",
            };
            let caption = tab.edge_summary(&key, &snapshot, &names);
            if !query.is_empty() {
                let verb = route
                    .as_ref()
                    .map(|r| r.display_label(tab))
                    .unwrap_or_default();
                if !format!("{direction} {caption} {verb} {sentence}")
                    .to_lowercase()
                    .contains(&query)
                {
                    continue;
                }
            }
            count += 1;
            let mut row = div()
                .id(format!("relationship-{sentence}"))
                .flex()
                .items_center()
                .gap_2()
                .py_1()
                .flex_none()
                .min_w_0();
            if let Some(route) = route {
                let description =
                    tab.relationship_description(&route, &edge, &snapshot, &names, cx);
                row = row.child(description.flex_1()).child(
                    tab.opener(route, Some(edge), format!("Edit {sentence}"), "Edit", cx)
                        .small()
                        .accessibility_label(format!("Edit {caption}")),
                );
            } else {
                row = row
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(line(format!("{direction} · {caption}"))),
                    )
                    .child(copy_ids(sentence));
            }
            links = links.child(row);
        }
        if count > 0 {
            rows = rows.child(links);
        } else if !choices.is_empty() {
            rows = rows.child(line(if query.is_empty() {
                "No relationships yet"
            } else {
                "No matching relationships"
            }));
        }
        rows.into_any_element()
    }

    fn owner_picker(
        &mut self,
        names: &Names,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = &mut self.tabs[index];
        let form = tab.relationship.as_mut().unwrap();
        let kind = &form.route.peer_type;
        let mut owners = self
            .snapshot
            .read()
            .nodes
            .iter()
            .filter(|n| {
                &n.object_type == kind
                    && n.id != tab.node_id
                    && form.eligible.as_ref().is_none_or(|ids| ids.contains(&n.id))
            })
            .map(|n| (n.id, n.name.clone()))
            .collect::<Vec<_>>();
        if kind == &tab.object_type {
            owners.push((tab.node_id, tab.name.clone()));
        }
        owners.sort_by_cached_key(|(id, name)| (name.to_lowercase(), id.to_string()));
        let choices = owners
            .into_iter()
            .map(|(id, name)| Choice {
                value: id,
                title: names.get(id).to_owned(),
                search: format!("{name} {id}"),
            })
            .collect();
        Picker::render(
            &mut form.owners,
            "Choose owner",
            choices,
            form.peer.as_ref().map(|p| &p.id),
            window,
            cx,
            |panel, id, _, _, _| {
                let tab = &mut panel.tabs[panel.active_tab.unwrap()];
                let f = tab.relationship.as_mut().unwrap();
                if f.peer.as_ref().map(|p| p.id) != Some(id) {
                    f.remote = None;
                }
                f.peer = if id == tab.node_id {
                    Some(tab.baseline.node.clone())
                } else {
                    panel.graph.get_object(id).ok().flatten()
                };
                f.error = f.peer.is_none().then(|| "Item no longer available".into());
                f.review = None;
            },
        )
        .placeholder(format!("Choose {kind}"))
        .into_any_element()
    }

    pub(in crate::node_editor) fn relationship_panel(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let names = Names::new(&self.tabs[index], &self.snapshot.read());
        let owners = self.owner_picker(&names, index, window, cx);
        let tab = &mut self.tabs[index];
        let form = tab.relationship.as_ref().unwrap();
        let mut local_facts = form.facts(tab, true);
        let mut remote_facts = form.facts(tab, false);
        let alternatives = tab
            .routes()
            .into_iter()
            .filter(|r| r.label == form.route.label && r.incoming == form.route.incoming)
            .map(|r| r.choice(tab))
            .collect::<Vec<_>>();
        let snapshot = self.snapshot.read();
        let replacement = form
            .review
            .as_ref()
            .zip(form.original.as_ref())
            .map(|(edge, old)| {
                (
                    tab.edge_summary(&old.into(), &snapshot, &names),
                    tab.edge_summary(&edge.into(), &snapshot, &names),
                )
            });
        let form = tab.relationship.as_mut().unwrap();
        let route = &form.route;
        let root = div()
            .id("relationship-panel")
            .flex()
            .flex_col()
            .min_w_0()
            .min_h_0()
            .flex_1()
            .track_focus(&form.focus)
            .on_key_down(
                cx.listener(move |panel, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        panel.finish_relationship(index, Finish::Cancel, window, cx);
                        cx.stop_propagation();
                    }
                }),
            );
        let local = names.get(tab.node_id);
        let peer = if let Some(peer) = &form.peer {
            Self::entity_link(peer.id, names.get(peer.id).to_owned(), cx).into_any_element()
        } else {
            div()
                .child(format!("Choose {}", route.peer_type))
                .into_any_element()
        };
        let local = div().child(local.to_owned()).into_any_element();
        let (from, to) = if route.incoming {
            (peer, local)
        } else {
            (local, peer)
        };
        let mut body = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .p_2()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_1()
                    .child(from)
                    .child(format!("→ {} →", route.label.replace('_', " ")))
                    .child(to),
            );
        let mut actions = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_2()
            .p_2();
        let action = |name: &'static str, action: Finish| {
            Button::new(name).small().label(name).on_click(cx.listener(
                move |panel, _, window, cx| panel.finish_relationship(index, action, window, cx),
            ))
        };
        actions = actions.child(action("Cancel", Finish::Cancel));
        if form.original.is_some() {
            actions = actions.child(action("Unlink", Finish::Unlink));
        }
        let endpoint = |id: ObjectId, anchor: Option<&EdgeAnchor>| match anchor {
            Some(a) => format!("{id} · {} [{}]", a.collection, a.key),
            None => id.to_string(),
        };
        let here = endpoint(tab.node_id, form.local.as_deref());
        let there = form
            .peer
            .as_ref()
            .map(|p| endpoint(p.id, form.remote.as_deref()))
            .unwrap_or_default();
        let (source, target) = if route.incoming {
            (there, here)
        } else {
            (here, there)
        };
        actions = actions.child(copy_ids(format!("{source} → {} → {target}", route.label)));
        let stage = action(
            if form.review.is_some() {
                "Confirm replacement"
            } else {
                "Stage"
            },
            Finish::Stage,
        )
        .primary();
        if alternatives.len() > 1 {
            body = body.child(Picker::render(
                &mut form.endpoints,
                "Change endpoint",
                alternatives,
                Some(route),
                window,
                cx,
                |panel, alternative, _, _, _| {
                    let form = panel.tabs[panel.active_tab.unwrap()]
                        .relationship
                        .as_mut()
                        .unwrap();
                    if form.route.local != alternative.local {
                        form.local = None;
                    }
                    if form.route.peer_type != alternative.peer_type {
                        form.peer = None;
                        form.remote = None;
                    } else if form.route.remote != alternative.remote {
                        form.remote = None;
                    }
                    form.route = alternative;
                    form.review = None;
                    form.error = None;
                },
            ));
        }
        body = body
            .child(
                line(format!(
                    "{} · uses saved values from other tabs",
                    if route.incoming { "From" } else { "To" }
                ))
                .text_sm()
                .text_color(UiTheme::get(cx).colors.text_muted),
            )
            .child(owners);
        let mut previews = Vec::new();
        for local in [!route.incoming, route.incoming] {
            let (collection, chosen) = if local {
                (&route.local, &form.local)
            } else {
                (&route.remote, &form.remote)
            };
            let Some(collection) = collection else {
                continue;
            };
            if !local && form.peer.is_none() {
                continue;
            }
            let side = if local == route.incoming {
                "To"
            } else {
                "From"
            };
            body = body.child(line(format!("{side} · {collection}")));
            let facts = std::mem::take(if local {
                &mut local_facts
            } else {
                &mut remote_facts
            });
            if !facts.iter().any(|f| !f.retired) {
                body = body.child(line(format!(
                    "No active {collection} item. Add one on its owner first."
                )));
            }
            if let Some(anchor) = chosen
                && !facts.iter().any(|f| f.anchor == **anchor)
            {
                body = body.child(line("Missing item"));
            }
            let mut choices = Vec::new();
            for fact in facts {
                let selected = chosen.as_deref() == Some(&fact.anchor);
                if selected {
                    let status = if fact.retired { "Retired · " } else { "" };
                    previews.push(line(format!(
                        "{side} · {collection} · {status}{}",
                        fact.description
                    )));
                }
                if !fact.retired {
                    choices.push(Choice {
                        search: format!("#{} {}", fact.anchor.key, fact.description),
                        title: fact.title,
                        value: fact.anchor,
                    });
                }
            }
            if !choices.is_empty() {
                let slot = if local {
                    &mut form.local_items
                } else {
                    &mut form.remote_items
                };
                body = body.child(Picker::render(
                    slot,
                    &format!("{side} {collection}"),
                    choices,
                    chosen.as_deref(),
                    window,
                    cx,
                    move |panel, anchor, _, _, _| {
                        let f = panel.tabs[panel.active_tab.unwrap()]
                            .relationship
                            .as_mut()
                            .unwrap();
                        let slot = if local { &mut f.local } else { &mut f.remote };
                        *slot = Some(Box::new(anchor));
                        f.review = None;
                        f.error = None;
                    },
                ));
            }
        }
        let fields = form.payload_fields(index, cx);
        if previews.is_empty() {
            body = body.child(fields);
        } else {
            let wide = self.panel_size.width >= px(super::super::field_spec::COLUMN_W * 2.)
                && !form.fields.is_empty();
            let facts = div().flex().flex_col().min_w_0().gap_1().children(previews);
            body = body.child(if wide {
                div()
                    .flex()
                    .gap_3()
                    .child(facts.flex_1())
                    .child(fields.flex_1())
            } else {
                div().flex().flex_col().gap_2().child(facts).child(fields)
            });
        }
        if let (Some(edge), Some((old, new))) = (&form.review, replacement) {
            body = body.child(line(format!(
                "Replace {old}\nwith {new}? Review the text to carry over:"
            )));
            for (name, text) in &edge.metadata {
                body = body.child(line(format!("{name}: {text}")));
            }
        }
        if let Some(error) = &form.error {
            body = body.child(line(error).text_color(UiTheme::get(cx).colors.danger));
        }
        let help = if form.original.is_some() {
            "Stage or unlink, then save."
        } else {
            "Stage, then save this tab."
        };
        actions = actions
            .child(
                div().flex_1().min_w(gpui::rems(8.)).child(
                    line(help)
                        .text_sm()
                        .text_color(UiTheme::get(cx).colors.text_muted),
                ),
            )
            .child(stage);
        root.child(
            div()
                .id("relationship-fields")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&form.scroll)
                .child(body.pr_3())
                .vertical_scrollbar(&form.scroll),
        )
        .child(actions)
        .into_any_element()
    }
}

impl Form {
    fn payload_fields(&self, index: usize, cx: &Context<NodeEditorPanel>) -> gpui::Div {
        let mut body = div().flex().flex_col().min_w_0().gap_1();
        for (i, field) in self.fields.iter().enumerate() {
            let name = &field.name;
            body = body.child(line(if field.required {
                format!("{name} *")
            } else {
                name.clone()
            }));
            match &field.input {
                Input::Prose(input) => {
                    body = body.child(
                        div()
                            .min_w_0()
                            .debug_selector(|| format!("relationship-{name}"))
                            .child(input.clone()),
                    )
                }
                Input::Choice(values, current) => {
                    body = body.child(line(format!("Selected: {current}")));
                    for value in values
                        .iter()
                        .chain((!field.required).then_some(&String::new()))
                    {
                        let value = value.clone();
                        let title = if value.is_empty() {
                            "Clear".into()
                        } else {
                            value.clone()
                        };
                        body = body.child(
                            Button::new(format!("choice-{i}-{value}"))
                                .xsmall()
                                .label(title)
                                .on_click(cx.listener(move |panel, _, _, cx| {
                                    let f = panel.tabs[index].relationship.as_mut().unwrap();
                                    if let Input::Choice(_, selection) = &mut f.fields[i].input {
                                        selection.clone_from(&value);
                                    }
                                    f.review = None;
                                    cx.notify();
                                })),
                        );
                    }
                }
            }
        }
        body
    }
}
