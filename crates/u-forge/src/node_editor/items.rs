//! Object lists are part of the owning tab, not independent graph edits.
use super::*;
mod editor;
pub(super) use editor::ItemForm;
use editor::{Action, Control};
use gpui::{
    Window,
    component::{
        Sizable, button::Button, checkbox::Checkbox, label::Label, scroll::ScrollableElement,
        select::Select,
    },
    div,
};
use serde_json::Value;
use u_forge_core::{EdgeAnchor, EdgeKey, schema::AnchorDefinition};

/// Only keyed items can participate in relationships. A row position lives
/// solely in the open form; the list cannot be changed underneath it.
#[derive(Clone, Debug, PartialEq)]
enum Item {
    Anchored(EdgeAnchor),
    Row { collection: String, index: usize },
    Add(String),
}

impl Item {
    fn collection(&self) -> &str {
        match self {
            Self::Anchored(a) => &a.collection,
            Self::Row { collection, .. } | Self::Add(collection) => collection,
        }
    }

    fn field_label(&self, name: &str) -> String {
        match self {
            Self::Row { .. } => name.replace('_', " "),
            _ => name.to_owned(),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Anchored(a) => a.key.clone(),
            Self::Row { index, .. } => (index + 1).to_string(),
            Self::Add(_) => String::new(),
        }
    }
}

/// Match the form's one-based row numbers without changing schema validation.
pub(super) fn validation_message(
    issue: &u_forge_core::schema::PropertyIssue,
    schema: Option<&u_forge_core::ObjectTypeSchema>,
) -> String {
    if let u_forge_core::schema::PropertyIssue::MissingRequired { key } = issue
        && let Some(index) = key
            .strip_prefix("situations[")
            .and_then(|s| s.strip_suffix("].issue"))
        && let Ok(index) = index.parse::<usize>()
        && schema.is_some_and(|s| s.name == "place" && !s.anchors.contains_key("situations"))
    {
        return format!("Situation {}: Enter a nonempty issue.", index + 1);
    }
    issue.to_string()
}

impl EditorTab {
    pub(super) fn uses_item_form(&self, collection: &str, kind: &PropertyType) -> bool {
        self.anchor(collection).is_some()
            || (self.object_type == "place"
                && collection == "situations"
                && matches!(kind, PropertyType::Object(_)))
    }

    pub(super) fn anchor(&self, collection: &str) -> Option<&AnchorDefinition> {
        self.baseline
            .ontology()
            .object(&self.object_type, self.baseline.node.schema_name.as_deref())?
            .definition
            .anchors
            .get(collection)
    }

    /// One row per full key, including self-links.
    fn occasions<'a>(
        &self,
        keys: impl Iterator<Item = &'a EdgeKey>,
    ) -> HashMap<&'a EdgeAnchor, Vec<&'a EdgeKey>> {
        let mut result = HashMap::<_, Vec<_>>::new();
        for key in keys {
            for item in local_items(key, self.node_id) {
                result.entry(item).or_default().push(key);
            }
        }
        result
    }

    pub(super) fn editing_collection(&self) -> Option<&str> {
        self.item_forms
            .values()
            .find(|form| form.controls.is_some())
            .map(|form| form.item.collection())
    }

    pub(super) fn render_items(
        &self,
        collection: &str,
        incident: &HashMap<EdgeKey, Edge>,
        snapshot: &RwLock<GraphSnapshot>,
        window: &mut Window,
        cx: &mut Context<NodeEditorPanel>,
    ) -> impl IntoElement {
        let definition = self.anchor(collection);
        let owner = self.node_id;
        let form = self.item_forms.get(collection);
        let add = Item::Add(collection.into());
        let add_focus = trigger(owner, &add, "add", window, cx);
        let occasions = self.occasions(incident.keys());
        let fields = self.fields(collection);
        let mut list = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap_1()
            .when(definition.is_some(), |list| list.gap_2());
        let rows = self
            .edited_values
            .get(collection)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for (index, row) in rows.iter().enumerate() {
            let item = if let Some(definition) = definition {
                let Some(id) = row.get(&definition.key).and_then(Value::as_str) else {
                    list = list.child("Missing item key");
                    continue;
                };
                Item::Anchored(EdgeAnchor::new(collection, id))
            } else {
                Item::Row {
                    collection: collection.into(),
                    index,
                }
            };
            let id = item.label();
            let retired = definition
                .and_then(|a| a.retired.as_ref())
                .is_some_and(|r| row[r] == true);
            let links = match &item {
                Item::Anchored(anchor) => occasions.get(anchor).map_or(&[][..], Vec::as_slice),
                _ => &[],
            };
            let caption = if definition.is_some() {
                let status = if retired { "Retired · " } else { "" };
                format!(
                    "{status}{} · {} · {} links",
                    summary(row, &fields),
                    self.visibility(collection),
                    links.len()
                )
            } else {
                let issue = row["issue"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Missing issue");
                let mut caption = format!("{id}. {issue}");
                if let Some(status) = row["status"].as_str().filter(|s| !s.is_empty()) {
                    caption.push_str(" · ");
                    caption.push_str(status);
                }
                caption
            };
            let mut card = div()
                .flex()
                .flex_col()
                .flex_none()
                .gap_1()
                .min_w_0()
                .child(Label::new(caption).w_full().whitespace_normal());
            let focus = trigger(owner, &item, "inspect", window, cx);
            let edit_focus = trigger(owner, &item, "edit", window, cx);
            if let Some(open) = form.filter(|f| f.item == item) {
                let cancel = item.clone();
                let target = focus.clone();
                let shell = div().on_key_down(cx.listener(
                    move |panel, event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape"
                            && let Some(tab) = panel.item_tab(owner)
                        {
                            tab.item_action(
                                cancel.clone(),
                                Action::Cancel,
                                target.clone(),
                                window,
                                cx,
                            );
                            cx.stop_propagation();
                            cx.notify();
                        }
                    },
                ));
                if let Item::Anchored(anchor) = &item
                    && !links.is_empty()
                {
                    card = card.child("Linked items cannot be deleted. Corrections keep these links; a new item starts unlinked.");
                    let snapshot = snapshot.read();
                    let names = directed::Names::new(self, &snapshot);
                    let mut ordered = links.to_vec();
                    ordered.sort_by_cached_key(|key| occasion(key, &snapshot));
                    for key in ordered {
                        card = card.child(
                            self.item_link(&incident[key], anchor, &snapshot, &names, cx)
                                .unwrap_or_else(|| {
                                    Label::new(self.edge_summary(key, &snapshot, &names))
                                        .w_full()
                                        .whitespace_normal()
                                        .into_any_element()
                                }),
                        );
                    }
                }
                let mut actions = div().flex().flex_wrap().gap_1();
                let button = |label, action| item_button(owner, &item, label, action, &focus, cx);
                if let Some(definition) = definition {
                    let key = id.clone();
                    actions = actions.child(
                        Button::new(format!("copy-{collection}-{id}"))
                            .xsmall()
                            .label("Copy item key")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(key.clone()))
                            }),
                    );
                    if open.controls.is_none() {
                        actions = actions
                            .child(button("Collapse", Action::Done).track_focus(&focus))
                            .child(button("Correct", Action::Correct));
                        if !retired && definition.retired.is_some() {
                            actions = actions.child(button("Retire + new", Action::Replace));
                        }
                        if !retired && links.is_empty() {
                            // After deletion the item's Inspect trigger no longer exists.
                            actions = actions.child(item_button(
                                owner,
                                &item,
                                "Delete",
                                Action::Delete,
                                &add_focus,
                                cx,
                            ));
                        }
                    }
                    if index > 0 {
                        actions = actions.child(button("Up", Action::Move(-1)));
                    }
                    if index + 1 < rows.len() {
                        actions = actions.child(button("Down", Action::Move(1)));
                    }
                    card = card.child(actions);
                }
                let editing = open.controls.is_some();
                let mut inputs = div()
                    .flex()
                    .when(editing, |grid| grid.flex_wrap().gap_2())
                    .when(!editing, |column| column.flex_col().gap_1());
                for &(name, field) in &fields {
                    let value = &row[name];
                    let required = field.validation.as_ref().is_some_and(|v| v.required);
                    let mut label = item.field_label(name);
                    if required {
                        label.push_str(" *");
                    }
                    let control = open.controls.as_ref().and_then(|map| map.get(name));
                    let cell = div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(editing, |cell| {
                            cell.flex_grow(1.)
                                .flex_basis(gpui::px(field_spec::COLUMN_W))
                        });
                    let cell =
                        match control {
                            Some(Control::Text { field, .. }) => cell.child(label).child(
                                div()
                                    .debug_selector(|| format!("item-{collection}-{id}-{name}"))
                                    .min_w_0()
                                    .child(field.clone()),
                            ),
                            Some(Control::Choice((state, _))) => cell
                                .child(label.clone())
                                .child(Select::new(state).accessibility_label(label)),
                            None if editing && field.property_type == PropertyType::Boolean => {
                                let key = name.clone();
                                let item = item.clone();
                                cell.child(
                                    Checkbox::new(gpui::SharedString::from(format!(
                                        "item-{item:?}-{name}"
                                    )))
                                    .label(label)
                                    .checked(value == true)
                                    .on_change(cx.listener(move |panel, checked: &bool, _, cx| {
                                        if let Some(tab) = panel.item_tab(owner) {
                                            tab.set_item_field(&item, &key, Value::Bool(*checked));
                                            cx.notify();
                                        }
                                    })),
                                )
                            }
                            None => {
                                let text = match value {
                                    Value::String(s) => s.clone(),
                                    Value::Null => "—".into(),
                                    _ => value.to_string(),
                                };
                                cell.child(
                                    Label::new(format!("{label}: {text}"))
                                        .w_full()
                                        .whitespace_normal(),
                                )
                            }
                        };
                    inputs = inputs.child(cell);
                }
                if editing {
                    // Start with the inputs, not the (possibly very long) list of
                    // linked occasions. Keep the exit actions outside the viewport.
                    let linked = match links.len() {
                        0 => String::new(),
                        1 => " · Keeps 1 link".into(),
                        n => format!(" · Keeps {n} links"),
                    };
                    let hint = if definition.is_none() {
                        format!("Situation {id} · Tab or scroll · Ctrl+S to save")
                    } else {
                        format!(
                            "{collection}{linked} · {} fields · Tab or scroll · Ctrl+S to save",
                            fields.len()
                        )
                    };
                    let body = div()
                        .id("item-fields")
                        .flex_1()
                        .min_h_0()
                        .relative()
                        .overflow_y_scroll()
                        .track_scroll(&open.scroll)
                        .child(div().px_3().child(inputs).child(card))
                        .vertical_scrollbar(&open.scroll);
                    let footer = div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .child(button("Done", Action::Done).tooltip("Keep changes in the draft"))
                        .child(button("Cancel", Action::Cancel))
                        .child(div().flex_1().min_w_0().truncate().child(hint));
                    return shell
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .child(body)
                        .child(footer);
                }
                card = shell.child(card.child(inputs));
            } else if form.is_none() {
                card = card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            item_button(owner, &item, "Edit", Action::Edit, &edit_focus, cx)
                                .track_focus(&edit_focus),
                        )
                        .child(if definition.is_some() {
                            item_button(owner, &item, "Inspect", Action::Inspect, &focus, cx)
                                .track_focus(&focus)
                        } else {
                            item_button(owner, &item, "Remove", Action::Delete, &add_focus, cx)
                        }),
                );
            }
            list = list.child(card);
        }
        if form.is_none() {
            list = list.child(
                item_button(owner, &add, "Add item", Action::Add, &add_focus, cx)
                    .track_focus(&add_focus),
            );
        }
        list
    }
}

fn trigger(
    owner: ObjectId,
    item: &Item,
    action: &str,
    window: &mut Window,
    cx: &mut Context<NodeEditorPanel>,
) -> FocusHandle {
    window
        .use_keyed_state(
            format!("item-trigger-{owner}-{item:?}-{action}"),
            cx,
            |_, cx| cx.focus_handle(),
        )
        .read(cx)
        .clone()
}

impl NodeEditorPanel {
    fn item_tab(&mut self, owner: ObjectId) -> Option<&mut EditorTab> {
        self.tabs
            .get_mut(self.active_tab?)
            .filter(|tab| tab.node_id == owner)
    }
}

fn item_button(
    owner: ObjectId,
    item: &Item,
    label: &'static str,
    action: Action,
    focus: &FocusHandle,
    cx: &Context<NodeEditorPanel>,
) -> Button {
    let item = item.clone();
    let focus = focus.clone();
    Button::new(format!("item-{owner}-{item:?}-{label}"))
        .xsmall()
        .label(label)
        .accessibility_label(
            format!("{label} {} {}", item.collection(), item.label())
                .trim_end()
                .to_owned(),
        )
        .on_click(cx.listener(move |panel, _, window, cx| {
            if matches!(action, Action::Delete)
                && let Item::Anchored(anchor) = &item
                && let Some(index) = panel.active_tab
                && panel.tabs[index]
                    .occasions(panel.incident(index).keys())
                    .contains_key(anchor)
            {
                return;
            }
            if let Some(tab) = panel.item_tab(owner) {
                tab.item_action(item.clone(), action, focus.clone(), window, cx);
                cx.notify();
            }
        }))
}

fn local_items(key: &EdgeKey, owner: ObjectId) -> impl Iterator<Item = &EdgeAnchor> {
    let source = key.from_anchor.as_deref().filter(|_| key.from == owner);
    let target = key.to_anchor.as_deref().filter(|_| key.to == owner);
    source
        .into_iter()
        .chain(target.filter(|item| Some(*item) != source))
}

pub(super) fn occasion(key: &EdgeKey, snapshot: &GraphSnapshot) -> String {
    let endpoint = |id: ObjectId, anchor: Option<&EdgeAnchor>| {
        let name = snapshot
            .id_to_idx
            .get(&id)
            .map(|i| snapshot.nodes[*i].name.as_str())
            .unwrap_or_default();
        match anchor {
            Some(a) => format!("{name} [{id}] · {} [{}]", a.collection, a.key),
            None => format!("{name} [{id}]"),
        }
    };
    format!(
        "{} → {} → {}",
        endpoint(key.from, key.from_anchor.as_deref()),
        key.edge_type.as_str(),
        endpoint(key.to, key.to_anchor.as_deref())
    )
}

fn summary(row: &Value, fields: &[(&String, &u_forge_core::PropertySchema)]) -> String {
    // Prefer a display title, then the schema's required prose over optional notes.
    let first = fields
        .iter()
        .filter_map(|(name, _)| Some((name.as_str(), row[*name].as_str()?.trim())))
        .filter(|(_, v)| !v.is_empty())
        .min_by_key(|(name, _)| !matches!(*name, "title" | "name"));
    first.map_or_else(
        || "Untitled".into(),
        |(_, text)| {
            text.lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(48)
                .collect()
        },
    )
}

#[test]
fn same_item_key_is_scoped_to_its_owner_collection_and_side() {
    let (a, b) = (ObjectId::new_v4(), ObjectId::new_v4());
    let secret = EdgeAnchor::new("secrets", "one");
    let claim = EdgeAnchor::new("claims", "one");
    let mut key = EdgeKey::plain(a, b, u_forge_core::EdgeType::new("supports"));
    key.from_anchor = Some(Box::new(secret.clone()));
    key.to_anchor = Some(Box::new(claim.clone()));
    assert!(local_items(&key, a).eq([&secret]));
    assert!(local_items(&key, b).eq([&claim]));
    key.to = a;
    assert!(local_items(&key, a).eq([&secret, &claim]));
    key.to_anchor = key.from_anchor.clone();
    assert!(local_items(&key, a).eq([&secret]));
}
