use super::*;
use gpui::component::select::{SelectEvent, SelectState};

/// One expanded item per collection. Inputs write straight through to the
/// normal tab draft. Cancel rolls back this collection (including order and
/// any paired retirement), not changes elsewhere in the tab.
pub(in crate::node_editor) struct ItemForm {
    pub(super) item: Item,
    before: Option<Value>,
    return_to: FocusHandle,
    pub(super) scroll: ScrollHandle,
    pub(super) controls: Option<HashMap<String, Control>>,
}

pub(super) enum Control {
    Text {
        field: Entity<TextFieldView>,
        _change: Subscription,
    },
    Choice(EnumField),
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Inspect,
    Edit,
    Correct,
    Add,
    Replace,
    Delete,
    Move(isize),
    Done,
    Cancel,
}

impl EditorTab {
    fn item_schema(&self, collection: &str) -> &HashMap<String, u_forge_core::PropertySchema> {
        let object = self
            .baseline
            .ontology()
            .object(&self.object_type, self.baseline.node.schema_name.as_deref())
            .unwrap()
            .definition;
        let PropertyType::Array(kind) = &object.properties[collection].property_type else {
            unreachable!()
        };
        let PropertyType::Object(fields) = kind.as_ref() else {
            unreachable!()
        };
        fields
    }

    pub(super) fn fields(&self, collection: &str) -> Vec<(&String, &u_forge_core::PropertySchema)> {
        let anchor = self.anchor(collection);
        let mut fields: Vec<_> = self
            .item_schema(collection)
            .iter()
            .filter(|(k, _)| anchor.is_none_or(|a| **k != a.key && Some(*k) != a.retired.as_ref()))
            .collect();
        fields.sort_by_key(|(name, field)| {
            (
                !field.validation.as_ref().is_some_and(|rule| rule.required),
                *name,
            )
        });
        fields
    }

    fn index(&self, item: &Item, rows: Option<&Value>) -> Option<usize> {
        let rows = rows?.as_array()?;
        match item {
            Item::Anchored(anchor) => {
                let key = &self.anchor(&anchor.collection)?.key;
                rows.iter().position(|row| row[key] == anchor.key)
            }
            Item::Row { index, .. } => rows.get(*index)?.is_object().then_some(*index),
            Item::Add(_) => None,
        }
    }

    pub(super) fn set_item_field(&mut self, item: &Item, name: &str, value: Value) {
        let collection = item.collection();
        let Some(form) = self.item_forms.get(collection) else {
            return;
        };
        if form.item != *item || form.controls.is_none() {
            return;
        }
        let Some(index) = self.index(item, self.edited_values.get(collection)) else {
            return;
        };
        let original = form
            .before
            .as_ref()
            .and_then(|before| before[self.index(item, Some(before))?].get(name));
        let value = match original {
            Some(Value::Number(n)) if value == n.to_string() => Value::Number(n.clone()),
            _ => value,
        };
        let row = self.edited_values.get_mut(collection).unwrap()[index]
            .as_object_mut()
            .unwrap();
        if value == "" && !original.is_some_and(|v| v == "") {
            row.remove(name);
        } else {
            row.insert(name.into(), value);
        }
        self.recompute_dirty();
    }

    pub(super) fn item_action(
        &mut self,
        mut item: Item,
        action: Action,
        trigger: FocusHandle,
        window: &mut Window,
        cx: &mut Context<NodeEditorPanel>,
    ) {
        let collection = item.collection().to_owned();
        let definition = self.anchor(&collection).cloned();
        let index = self.index(&item, self.edited_values.get(&collection));
        let current = self.item_forms.get(&collection);
        let direct_remove = matches!(action, Action::Delete) && matches!(item, Item::Row { .. });
        if direct_remove || matches!(action, Action::Add | Action::Inspect | Action::Edit) {
            if current.is_some() || (matches!(action, Action::Edit) && index.is_none()) {
                return;
            }
        } else if current.is_none_or(|f| f.item != item) {
            return;
        }
        match action {
            Action::Inspect | Action::Add | Action::Edit => {
                self.item_forms.insert(
                    collection.clone(),
                    ItemForm {
                        item: item.clone(),
                        before: self.edited_values.get(&collection).cloned(),
                        return_to: trigger,
                        scroll: ScrollHandle::new(),
                        controls: None,
                    },
                );
                if matches!(action, Action::Inspect) {
                    self.item_forms[&collection].return_to.focus(window, cx);
                    return;
                }
            }
            Action::Delete => {
                let Some(index) = index else { return };
                let rows = self
                    .edited_values
                    .get_mut(&collection)
                    .unwrap()
                    .as_array_mut()
                    .unwrap();
                rows.remove(index);
                if direct_remove
                    && rows.is_empty()
                    && self.baseline.node.properties.get(&collection).is_none()
                {
                    self.edited_values.remove(&collection);
                }
                self.item_forms.remove(&collection);
                self.recompute_dirty();
                trigger.focus(window, cx);
                return;
            }
            Action::Done | Action::Cancel => {
                let form = self.item_forms.remove(&collection).unwrap();
                if matches!(action, Action::Cancel) {
                    if let Some(snapshot) = form.before {
                        self.edited_values.insert(collection, snapshot);
                    } else {
                        self.edited_values.remove(&collection);
                    }
                    self.recompute_dirty();
                }
                form.return_to.focus(window, cx);
                return;
            }
            Action::Move(delta) => {
                let Some(index) = index else { return };
                let rows = self
                    .edited_values
                    .get_mut(&collection)
                    .unwrap()
                    .as_array_mut()
                    .unwrap();
                if let Some(to) = index
                    .checked_add_signed(delta)
                    .filter(|to| *to < rows.len())
                {
                    rows.swap(index, to);
                    self.recompute_dirty();
                }
                return;
            }
            Action::Replace => {
                let (Some(index), Some(flag)) =
                    (index, definition.as_ref().and_then(|a| a.retired.as_ref()))
                else {
                    return;
                };
                self.edited_values.get_mut(&collection).unwrap()[index][flag] = true.into();
            }
            Action::Correct => {}
        }
        if matches!(action, Action::Add | Action::Replace) {
            let mut row = serde_json::json!({});
            if let Some(definition) = definition {
                let key = uuid::Uuid::new_v4().to_string();
                row[definition.key] = key.clone().into();
                item = Item::Anchored(EdgeAnchor::new(&collection, key));
                if let Some(flag) = definition.retired
                    && self.item_schema(&collection)[&flag]
                        .validation
                        .as_ref()
                        .is_some_and(|v| v.required)
                {
                    row[flag] = false.into();
                }
            }
            let rows = self
                .edited_values
                .entry(collection.clone())
                .or_insert_with(|| Value::Array(vec![]))
                .as_array_mut()
                .unwrap();
            let position = index.map_or(rows.len(), |i| i + 1);
            if matches!(item, Item::Add(_)) {
                item = Item::Row {
                    collection: collection.clone(),
                    index: position,
                };
            }
            rows.insert(position, row);
            self.recompute_dirty();
        }
        let Some(index) = self.index(&item, self.edited_values.get(&collection)) else {
            return;
        };
        self.mount_item_fields(item, index, window, cx);
    }

    fn mount_item_fields(
        &mut self,
        item: Item,
        index: usize,
        window: &mut Window,
        cx: &mut Context<NodeEditorPanel>,
    ) {
        let collection = item.collection().to_owned();
        let row = &self.edited_values[&collection][index];
        let mut controls = HashMap::new();
        let mut first = None;
        for (name, field) in self.fields(&collection) {
            let value = &row[name];
            let input = match &field.property_type {
                PropertyType::Enum(choices) => {
                    let selected = choices
                        .iter()
                        .position(|v| value == v)
                        .map(|i| gpui::component::IndexPath::default().row(i));
                    let state =
                        cx.new(|cx| SelectState::new(choices.clone(), selected, window, cx));
                    first.get_or_insert_with(|| state.focus_handle(cx));
                    let item = item.clone();
                    let name = name.clone();
                    let sub = cx.subscribe(&state, move |panel, source, event, cx| {
                        if let SelectEvent::Confirm(Some(choice)) = event {
                            panel.input_changed(
                                &item,
                                &name,
                                source.entity_id(),
                                choice.clone().into(),
                                cx,
                            );
                        }
                    });
                    Control::Choice((state, sub))
                }
                PropertyType::String
                | PropertyType::Text
                | PropertyType::Number
                | PropertyType::Reference(_) => {
                    let text = match value {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        _ => String::new(),
                    };
                    let multiline = matches!(field.property_type, PropertyType::Text)
                        || text.contains(['\n', '\r', '\t']);
                    let entity = cx.new(|cx| {
                        // Keep the caret inside the shallow dock as prose grows.
                        // Base scrolls within the text area after the second line.
                        let mut field = TextFieldView::new(multiline, &item.field_label(name), cx)
                            .with_rows(2, 2);
                        field.set_content(&text, cx);
                        field
                    });
                    first.get_or_insert_with(|| entity.focus_handle(cx));
                    let item = item.clone();
                    let name = name.clone();
                    let sub =
                        cx.subscribe(&entity, move |panel, source, event: &TextChanged, cx| {
                            panel.input_changed(
                                &item,
                                &name,
                                source.entity_id(),
                                event.0.clone().into(),
                                cx,
                            );
                        });
                    Control::Text {
                        field: entity,
                        _change: sub,
                    }
                }
                _ => continue,
            };
            controls.insert(name.clone(), input);
        }
        let form = self.item_forms.get_mut(&collection).unwrap();
        form.item = item;
        form.controls = Some(controls);
        if let Some(first) = first {
            first.focus(window, cx)
        }
    }
}

impl NodeEditorPanel {
    fn input_changed(
        &mut self,
        item: &Item,
        name: &str,
        source: gpui::EntityId,
        value: Value,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab.and_then(|i| self.tabs.get_mut(i)) else {
            return;
        };
        // Ignore events from a closed form or a different tab with the same keys.
        let Some(control) = tab
            .item_forms
            .get(item.collection())
            .and_then(|form| form.controls.as_ref())
            .and_then(|controls| controls.get(name))
        else {
            return;
        };
        let current = match control {
            Control::Text { field, .. } => field.entity_id(),
            Control::Choice((state, _)) => state.entity_id(),
        };
        if current == source {
            tab.set_item_field(item, name, value);
            cx.notify();
        }
    }
}
