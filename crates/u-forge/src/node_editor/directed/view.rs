use super::*;
use gpui::{AnyElement, component::label::Label, div, px};
use serde_json::Value;

pub(super) struct Fact {
    pub(super) anchor: EdgeAnchor,
    pub(super) retired: bool,
    description: String,
}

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
        rows.and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let key = row.get(&def.key)?.as_str()?;
                let mut values = row
                    .as_object()?
                    .iter()
                    .filter(|(k, _)| *k != &def.key && Some(*k) != def.retired.as_ref())
                    .filter_map(|(k, v)| {
                        let text = match v {
                            Value::String(s) => s.clone(),
                            Value::Bool(_) | Value::Number(_) => v.to_string(),
                            _ => return None,
                        };
                        Some(format!("{k}: {text}"))
                    })
                    .collect::<Vec<_>>();
                values.sort();
                Some(Fact {
                    anchor: EdgeAnchor::new(collection, key),
                    retired: def.retired.as_ref().is_some_and(|r| row[r] == true),
                    description: values.join(" · "),
                })
            })
            .collect()
    }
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
        cx: &mut Context<NodeEditorPanel>,
    ) -> Option<Button> {
        let key = EdgeKey::from(edge);
        let route = self.route_for(&self.routes(), edge, snapshot, Some(item))?;
        Some(self.opener(
            route,
            Some(edge.clone()),
            format!(
                "Open {} [{}] · {}",
                item.collection,
                item.key,
                items::occasion(&key, snapshot)
            ),
            "Open relationship",
            cx,
        ))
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
        &self,
        index: usize,
        incident: HashMap<EdgeKey, Edge>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = &self.tabs[index];
        let snapshot = self.snapshot.read();
        let mut rows = div().flex().flex_col().flex_none().min_w_0().gap_1();
        let choices = tab.routes();
        let mut existing = incident
            .into_iter()
            .filter(|(k, _)| k.is_anchored() || exact(&tab.baseline, k.edge_type.as_str()))
            .collect::<Vec<_>>();
        existing.sort_by_cached_key(|(k, _)| items::occasion(k, &snapshot));
        for (key, edge) in existing {
            let sentence = items::occasion(&key, &snapshot);
            if let Some(route) = tab.route_for(&choices, &edge, &snapshot, None) {
                let (direction, peer, local_item, remote_item) = if route.incoming {
                    ("Incoming", key.from, &key.to_anchor, &key.from_anchor)
                } else {
                    ("Outgoing", key.to, &key.from_anchor, &key.to_anchor)
                };
                let name = snapshot
                    .id_to_idx
                    .get(&peer)
                    .map(|i| snapshot.nodes[*i].name.as_str())
                    .unwrap_or(&tab.name);
                let item = |anchor: &Option<Box<EdgeAnchor>>| {
                    anchor
                        .as_ref()
                        .map(|a| format!(" · {} [{}]", a.collection, a.key))
                        .unwrap_or_default()
                };
                let arrow = if route.incoming { "←" } else { "→" };
                let caption = format!(
                    "{direction} · {}{} {arrow} {} {arrow} {name} [{peer}]{}",
                    tab.name,
                    item(local_item),
                    route.display_label(tab),
                    item(remote_item)
                );
                rows = rows.child(line(caption)).child(tab.opener(
                    route,
                    Some(edge),
                    format!("Edit {sentence}"),
                    "Edit relationship",
                    cx,
                ));
            } else {
                rows = rows.child(line(format!("{sentence} · retained")));
            }
        }
        for incoming in [false, true] {
            let heading = if incoming { "Incoming" } else { "Outgoing" };
            let mut routes = choices.iter().filter(|r| r.incoming == incoming).peekable();
            if routes.peek().is_none() {
                continue;
            }
            rows = rows.child(format!("Add · {heading}"));
            for route in routes {
                let caption = route.caption(tab);
                rows = rows.child(line(&caption)).child(tab.opener(
                    route.clone(),
                    None,
                    format!("{heading} {caption}"),
                    "Add",
                    cx,
                ));
            }
        }
        rows.into_any_element()
    }

    pub(in crate::node_editor) fn relationship_panel(
        &self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = &self.tabs[index];
        let form = tab.relationship.as_ref().unwrap();
        let route = &form.route;
        let snapshot = self.snapshot.read();
        let root = div()
            .id("relationship-panel")
            .flex()
            .flex_col()
            .min_w_0()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .track_focus(&form.focus)
            .on_key_down(
                cx.listener(move |panel, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        panel.finish_relationship(index, Finish::Cancel, window, cx);
                        cx.stop_propagation();
                    }
                }),
            );
        let local = format!("{} [{}]", tab.name, tab.node_id);
        let peer = form
            .peer
            .as_ref()
            .map(|p| format!("{} [{}]", p.name, p.id))
            .unwrap_or_else(|| format!("Choose {}", route.peer_type));
        let (from, to) = if route.incoming {
            (&peer, &local)
        } else {
            (&local, &peer)
        };
        let mut body = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .p_2()
            .gap_1()
            .child(line(format!("{} › Stage in {local}", form.origin)))
            .child(line(format!(
                "From {from} → {} → To {to}",
                route.label.replace('_', " ")
            )));
        let mut actions = div().flex().flex_wrap().gap_1();
        let action = |name: &'static str, action: Finish| {
            Button::new(name).xsmall().label(name).on_click(cx.listener(
                move |panel, _, window, cx| panel.finish_relationship(index, action, window, cx),
            ))
        };
        actions = actions.child(action("Cancel", Finish::Cancel));
        if form.original.is_some() {
            actions = actions.child(action("Unlink", Finish::Unlink));
        }
        body = body.child(actions);
        for alternative in tab.routes().into_iter().filter(|other| {
            other.label == route.label && other.incoming == route.incoming && other != route
        }) {
            let caption = alternative.caption(tab);
            body = body.child(line(&caption)).child(
                Button::new(format!("route-{alternative:?}"))
                    .xsmall()
                    .label("Switch endpoint")
                    .accessibility_label(format!("Switch to {caption}"))
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        let form = panel.tabs[index].relationship.as_mut().unwrap();
                        if form.route.local != alternative.local {
                            form.local = None;
                        }
                        if form.route.peer_type != alternative.peer_type {
                            form.peer = None;
                        }
                        form.remote = None;
                        form.route = alternative.clone();
                        form.review = None;
                        form.error = None;
                        form.search
                            .update(cx, |input, cx| input.set_content("", cx));
                        cx.notify();
                    })),
            );
        }
        let query = form.search.read(cx).value(cx).to_lowercase();
        let mut owners = snapshot
            .nodes
            .iter()
            .filter(|n| {
                n.object_type == route.peer_type
                    && n.id != tab.node_id
                    && form.eligible.as_ref().is_none_or(|ids| ids.contains(&n.id))
            })
            .map(|n| (n.id, n.name.clone()))
            .collect::<Vec<_>>();
        if route.peer_type == tab.object_type {
            owners.push((tab.node_id, tab.name.clone()));
        }
        owners.retain(|(id, name)| {
            name.to_lowercase().contains(&query) || id.to_string().contains(&query)
        });
        owners.sort_by_cached_key(|(id, name)| (name.to_lowercase(), id.to_string()));
        body = body
            .child(line(format!(
                "Choose {} · other tabs use saved values only",
                route.peer_type
            )))
            .child(
                div()
                    .debug_selector(|| "relationship-search".to_string())
                    .child(form.search.clone()),
            );
        let mut list = div()
            .id("relationship-owners")
            .flex()
            .flex_col()
            .min_w_0()
            .max_h(px(172.))
            .overflow_y_scroll();
        if owners.is_empty() {
            list = list.child(line("No compatible owner matches this search."));
        }
        if owners.len() > 40 {
            list = list.child(line(
                "Showing 40 owners. Search by name or ID to narrow the list.",
            ));
        }
        for (id, name) in owners.into_iter().take(40) {
            let label = format!("{name} [{id}]");
            list = list.child(
                div().flex_none().child(line(&label)).child(
                    Button::new(format!("pick-{id}"))
                        .xsmall()
                        .label("Choose")
                        .accessibility_label(format!("Choose {label}"))
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            let tab = &mut panel.tabs[index];
                            let f = tab.relationship.as_mut().unwrap();
                            if f.peer.as_ref().map(|p| p.id) != Some(id) {
                                f.remote = None;
                            }
                            f.peer = if id == tab.node_id {
                                Some(tab.baseline.node.clone())
                            } else {
                                panel.graph.get_object(id).ok().flatten()
                            };
                            f.error = f.peer.is_none().then(|| "Owner no longer available".into());
                            f.review = None;
                            cx.notify();
                        })),
                ),
            );
        }
        body = body.child(list);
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
            let facts = form.facts(tab, local);
            if !facts.iter().any(|f| !f.retired) {
                body = body.child(line(format!(
                    "No active {collection} item. Add one on its owner first."
                )));
            }
            if let Some(anchor) = chosen
                && !facts.iter().any(|f| f.anchor == **anchor)
            {
                body = body.child(line(format!("Missing item [{}]", anchor.key)));
            }
            for fact in facts {
                let selected = chosen.as_deref() == Some(&fact.anchor);
                if fact.retired && !selected {
                    continue;
                }
                let id = &fact.anchor.key;
                let summary = fact.description.chars().take(64).collect::<String>();
                if selected {
                    let status = if fact.retired { "Retired" } else { "Selected" };
                    previews.push(line(format!(
                        "{side} · {collection} · {status} [{id}]\n{}",
                        fact.description
                    )));
                } else {
                    body = body.child(line(format!("{summary} [{id}]"))).child(
                        Button::new(format!("fact-{side}-{id}"))
                            .xsmall()
                            .label("Select item")
                            .accessibility_label(format!("{side} {collection} {id}"))
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                let f = panel.tabs[index].relationship.as_mut().unwrap();
                                let slot = if local { &mut f.local } else { &mut f.remote };
                                *slot = Some(Box::new(fact.anchor.clone()));
                                f.review = None;
                                f.error = None;
                                cx.notify();
                            })),
                    );
                }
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
        if let (Some(edge), Some(old)) = (&form.review, &form.original) {
            body = body.child(line(format!(
                "Replace {}\nwith {}? Review the text to carry over:",
                items::occasion(&old.into(), &snapshot),
                items::occasion(&edge.into(), &snapshot)
            )));
            for (name, text) in &edge.metadata {
                body = body.child(line(format!("{name}: {text}")));
            }
        }
        if let Some(error) = &form.error {
            body = body.child(line(error));
        }
        body = body.child(action(
            if form.review.is_some() {
                "Confirm replacement"
            } else {
                "Stage"
            },
            Finish::Stage,
        ));
        root.child(body).into_any_element()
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
