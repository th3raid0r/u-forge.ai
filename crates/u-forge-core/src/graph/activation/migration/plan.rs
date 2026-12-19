use super::*;
use crate::ObjectMetadata;
use crate::schema::{
    PropertySchema, PropertyType,
    package::{Origin, Rule},
    validation::NormalizationPolicy,
};
use serde_json::json;
use std::collections::{BTreeSet, HashMap};

fn deltas(before: Value, after: Value) -> BTreeMap<String, RuleDelta> {
    [&before, &after]
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(|rules| rules.keys())
        .filter(|key| before[*key] != after[*key])
        .map(|key| {
            (
                key.clone(),
                RuleDelta {
                    before: before[key].clone(),
                    after: after[key].clone(),
                },
            )
        })
        .collect()
}

fn constraints(property: &PropertySchema, required: bool) -> Value {
    let mut rules = json!(property.validation);
    rules["required"] = json!(required);
    rules["type"] = match &property.property_type {
        // Enum members are already represented by validation.allowed_values.
        PropertyType::Enum(_) => json!("enum"),
        other => json!(other),
    };
    rules["relationship"] = json!(property.relationship);
    rules["default"] = json!(property.default_value);
    rules["visibility"] = json!(property.visibility);
    rules.sort_all_objects();
    rules
}

fn endpoints(view: &EffectiveOntology, label: &str) -> Value {
    let Some(edge) = view.edge(label).filter(|e| e.schema.name == NAMESPACE) else {
        return Value::Null;
    };
    if let Some(rule) = &edge.definition.rule {
        let mut contract = json!({
            "edgeRules":rule,
            "description":edge.definition.description,
            "properties":edge.definition.properties,
        });
        contract.sort_all_objects();
        return contract;
    }
    if !edge.pairs.is_empty() {
        let mut pairs: Vec<_> = edge.pairs.iter().collect();
        pairs.sort_by_key(|p| (&p.source, &p.field, &p.target, p.single));
        let directed: Vec<_> = pairs
            .into_iter()
            .map(|p| {
                json!({
                    "source": p.source, "field": p.field, "target": p.target, "single": p.single
                })
            })
            .collect();
        return json!({"pairs": directed});
    }
    let allowed = |types: &[String]| {
        if types.is_empty() {
            json!("any")
        } else {
            json!(types.iter().collect::<BTreeSet<_>>())
        }
    };
    let mut result = if edge.definition.anchor_only {
        json!({"nodePairs": false})
    } else {
        json!({
            "sources": allowed(&edge.definition.allowed_source_types),
            "targets": allowed(&edge.definition.allowed_target_types),
        })
    };
    let anchored: BTreeMap<_, Vec<_>> = edge
        .schema
        .object_types
        .iter()
        .filter_map(|(source, object)| {
            let rules: Vec<_> = object
                .anchored_edges
                .iter()
                .filter(|r| r.edge_type == label)
                .collect();
            (!rules.is_empty()).then_some((source, rules))
        })
        .collect();
    if !anchored.is_empty() {
        result["anchoredEdges"] = json!(anchored);
    }
    result
}

fn changed<T: PartialEq>(
    old: Option<&HashMap<String, T>>,
    new: &HashMap<String, T>,
) -> Vec<String> {
    let labels: BTreeSet<_> = old
        .into_iter()
        .flat_map(HashMap::keys)
        .chain(new.keys())
        .collect();
    labels
        .into_iter()
        .filter(|label| old.and_then(|m| m.get(*label)) != new.get(*label))
        .cloned()
        .collect()
}

fn compatible(old: &PropertyType, new: &PropertyType) -> bool {
    match (old, new) {
        (PropertyType::Array(a), PropertyType::Array(b)) => compatible(a, b),
        (PropertyType::Object(a), PropertyType::Object(b)) => a.iter().all(|(key, value)| {
            b.get(key)
                .is_some_and(|next| compatible(&value.property_type, &next.property_type))
        }),
        (PropertyType::Enum(_), PropertyType::Enum(_)) => true,
        _ => old == new,
    }
}

impl Conflict {
    fn new(label: &str, reason: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            field: None,
            node: None,
            edge: None,
            reason: reason.into(),
        }
    }
    fn property(node: &ObjectMetadata, field: &str, reason: impl Into<String>) -> Self {
        Self {
            node: Some(node.id),
            field: Some(field.into()),
            ..Self::new(&node.object_type, reason)
        }
    }
}

impl Step {
    fn describe_fields(
        &mut self,
        old: Option<&SchemaDefinition>,
        new: &SchemaDefinition,
        rules: &[Rule],
    ) {
        for (label, target) in &new.object_types {
            let source = old.and_then(|schema| schema.object_types.get(label));
            for (field, property) in &target.properties {
                let prior = source.and_then(|s| s.properties.get(field));
                let required = target.required_properties.contains(field);
                let mut change = FieldChange {
                    object: label.clone(),
                    field: field.clone(),
                    action: if prior.is_some() { "change" } else { "add" },
                    required,
                    renamed_from: None,
                    default_if_absent: None,
                    constraints: BTreeMap::new(),
                };
                for rule in rules {
                    match rule {
                        Rule::Rename { object, from, to } if object == label && to == field => {
                            change.action = "rename";
                            change.renamed_from = Some(from.clone());
                        }
                        Rule::DefaultIfAbsent {
                            object,
                            field: key,
                            value,
                        } if object == label && key == field => {
                            change.default_if_absent = Some(value.clone());
                        }
                        _ => {}
                    }
                }
                let old_anchor = source.and_then(|s| s.anchors.get(field));
                let new_anchor = target.anchors.get(field);
                if prior != Some(property)
                    || old_anchor != new_anchor
                    || change.default_if_absent.is_some()
                    || source.is_some_and(|s| s.required_properties.contains(field) != required)
                {
                    let from = change.renamed_from.as_ref().unwrap_or(field);
                    let before = source
                        .and_then(|s| {
                            s.properties
                                .get(from)
                                .map(|p| constraints(p, s.required_properties.contains(from)))
                        })
                        .unwrap_or(Value::Null);
                    change.constraints = deltas(before, constraints(property, required));
                    if old_anchor != new_anchor {
                        change.constraints.insert(
                            "anchor".into(),
                            RuleDelta {
                                before: json!(old_anchor),
                                after: json!(new_anchor),
                            },
                        );
                    }
                    self.fields.push(change);
                }
            }
        }
        self.fields
            .sort_by(|a, b| (&a.object, &a.field).cmp(&(&b.object, &b.field)));
    }

    fn check_definitions(
        &mut self,
        before: &EffectiveOntology,
        after: &EffectiveOntology,
        rules: &[Rule],
    ) {
        let old = before.schema(NAMESPACE);
        let new = after.schema(NAMESPACE).unwrap();
        for label in &self.objects {
            let Some(source) = old.as_ref().and_then(|s| s.object_types.get(label)) else {
                continue;
            };
            let Some(target) = new.object_types.get(label) else {
                self.conflicts
                    .push(Conflict::new(label, "Object removal is unsupported"));
                continue;
            };
            for (field, property) in &source.properties {
                let dest = rules
                    .iter()
                    .find_map(|r| match r {
                        Rule::Rename { object, from, to } if object == label && from == field => {
                            Some(to)
                        }
                        _ => None,
                    })
                    .unwrap_or(field);
                let reason = match target.properties.get(dest) {
                    None => "Property removal needs an explicit rename",
                    Some(p) if !compatible(&property.property_type, &p.property_type) => {
                        "Incompatible property type or nested removal"
                    }
                    _ => continue,
                };
                self.conflicts.push(Conflict {
                    field: Some(field.clone()),
                    ..Conflict::new(label, reason)
                });
            }
        }
        for label in &self.relationships {
            let Some(source) = before.edge(label) else {
                continue;
            };
            let Some(target) = after.edge(label).filter(|s| s.schema.name == NAMESPACE) else {
                self.conflicts
                    .push(Conflict::new(label, "Relationship removal is unsupported"));
                continue;
            };
            if source.schema.name != NAMESPACE {
                self.conflicts.push(Conflict::new(
                    label,
                    "Relationship shadows another namespace",
                ));
                continue;
            }
            // Legacy sets are independent (empty means unrestricted). ID fields
            // instead specify exact directed pairs and outgoing cardinality.
            let narrowed = if let Some(old) = &source.definition.rule {
                old.endpoints.iter().any(|(from, pairs)| {
                    (!source.single_target(from) && target.single_target(from))
                        || pairs.iter().any(|p| {
                            !target.definition.rule.as_ref().is_some_and(|r| {
                                r.allows(
                                    from,
                                    p.source_collection.as_deref(),
                                    &p.target_type,
                                    p.target_collection.as_deref(),
                                )
                            })
                        })
                })
            } else if target.definition.rule.is_some() {
                true
            } else if source.definition.anchor_only {
                false
            } else if target.definition.anchor_only {
                true
            } else if source.pairs.is_empty() {
                let a = source.definition;
                let b = target.definition;
                let restricts = |old: &[String], new: &[String]| {
                    !new.is_empty() && (old.is_empty() || old.iter().any(|s| !new.contains(s)))
                };
                restricts(&a.allowed_source_types, &b.allowed_source_types)
                    || restricts(&a.allowed_target_types, &b.allowed_target_types)
                    || (!target.pairs.is_empty()
                        && (a.allowed_source_types.is_empty()
                            || a.allowed_target_types.is_empty()
                            || a.allowed_source_types.iter().any(|from| {
                                target.single_target(from)
                                    || a.allowed_target_types
                                        .iter()
                                        .any(|to| !target.endpoint_errors(from, to).is_empty())
                            })))
            } else {
                source.pairs.iter().any(|pair| {
                    !target
                        .endpoint_errors(&pair.source, &pair.target)
                        .is_empty()
                        || (!pair.single && target.single_target(&pair.source))
                })
            };
            if narrowed {
                self.conflicts.push(Conflict::new(
                    label,
                    "Narrowed directed endpoints or cardinality",
                ));
            }
        }
    }

    fn plan_node(&mut self, node: &mut ObjectMetadata, rules: &[Rule]) {
        let mut change = NodeChange {
            id: node.id,
            object: node.object_type.clone(),
            before: node.properties.clone(),
            after: Value::Null,
            defaults: vec![],
            preserved: vec![],
            renames: vec![],
        };
        for rule in rules {
            let Some(values) = node.properties.as_object_mut() else {
                break;
            };
            match rule {
                Rule::DefaultIfAbsent {
                    object,
                    field,
                    value,
                } if object == &node.object_type => {
                    if values.contains_key(field) {
                        change.preserved.push(field.clone());
                    } else {
                        values.insert(field.clone(), value.clone());
                        change.defaults.push(field.clone());
                    }
                }
                Rule::Rename { object, from, to } if object == &node.object_type => {
                    if values.contains_key(to) {
                        self.conflicts.push(Conflict::property(
                            node,
                            to,
                            "Rename destination already present",
                        ));
                    } else if let Some(value) = values.remove(from) {
                        values.insert(to.clone(), value);
                        change.renames.push((from.clone(), to.clone()));
                    }
                }
                _ => {}
            }
        }
        change.after = node.properties.clone();
        if self.objects.contains(&node.object_type)
            || !change.preserved.is_empty()
            || change.before != change.after
        {
            self.nodes.push(change);
        }
    }
}

impl KnowledgeGraph {
    pub(super) fn plan_step(
        &self,
        before: &EffectiveOntology,
        after: &EffectiveOntology,
        release: &Release,
        facts: &mut Facts,
    ) -> Result<Step> {
        let old = before.schema(NAMESPACE);
        let new = release.definition();
        let rules = match &release.source().origin {
            Origin::Upgrade { rules, .. } if old.is_some() => rules.as_slice(),
            _ => &[],
        };
        let mut step = Step {
            release: release.identity().clone(),
            objects: changed(old.as_ref().map(|s| &s.object_types), &new.object_types),
            relationships: changed(old.as_ref().map(|s| &s.edge_types), &new.edge_types),
            fields: vec![],
            endpoints: BTreeMap::new(),
            nodes: vec![],
            edges: vec![],
            conflicts: vec![],
        };
        // Pair mappings can change without changing the two endpoint sets.
        for label in new.edge_types.keys() {
            if !step.relationships.contains(label)
                && (before.edge(label).map(|s| s.pairs) != after.edge(label).map(|s| s.pairs)
                    || endpoints(before, label) != endpoints(after, label))
            {
                step.relationships.push(label.clone());
            }
        }
        step.relationships.sort();
        for label in &step.relationships {
            let changes = deltas(endpoints(before, label), endpoints(after, label));
            if !changes.is_empty() {
                step.endpoints.insert(label.clone(), changes);
            }
        }
        step.describe_fields(old.as_deref(), new, rules);
        step.check_definitions(before, after, rules);
        for node in facts.nodes.values_mut() {
            let owns = |view: &EffectiveOntology| {
                view.object(&node.object_type, node.schema_name.as_deref())
                    .is_some_and(|s| s.schema.name == NAMESPACE)
            };
            match (owns(before), owns(after)) {
                (false, false) => continue,
                (true, true) => {}
                (was_owned, _) => {
                    let reason = if was_owned {
                        "Object would lose its package definition"
                    } else {
                        "Would capture an existing object outside the package"
                    };
                    step.conflicts.push(Conflict {
                        node: Some(node.id),
                        ..Conflict::new(&node.object_type, reason)
                    });
                    // Show the affected row, but never run rules across bindings.
                    step.plan_node(node, &[]);
                    continue;
                }
            }
            step.plan_node(node, rules);
        }
        for edge in facts.edges.values() {
            if step.relationships.contains(&edge.edge_type.0) {
                step.edges.push(EdgeKey::from(edge));
            }
        }
        let mut edge_errors = Vec::new();
        self.check_activation(
            before,
            after,
            facts,
            |node, reason| {
                if let (Some(selected), Some(values)) = (
                    after.object(&node.object_type, node.schema_name.as_deref()),
                    node.properties.as_object(),
                ) {
                    // A rename can strand a local choice even on an absent
                    // value. Property normalization alone won't report it.
                    for key in node.visibility_overrides.keys() {
                        if !selected.definition.properties.contains_key(key) {
                            step.conflicts.push(Conflict::property(
                                node,
                                key,
                                "Reset the local visibility override before removing this field",
                            ));
                        }
                    }
                    for error in selected
                        .normalize(values, NormalizationPolicy::STRICT)
                        .errors
                    {
                        step.conflicts.push(Conflict::property(
                            node,
                            error.key(),
                            error.to_string(),
                        ));
                    }
                } else {
                    step.conflicts.push(Conflict {
                        node: Some(node.id),
                        ..Conflict::new(&node.object_type, reason)
                    });
                }
            },
            |edge, reason| {
                edge_errors.push(Conflict {
                    edge: Some(EdgeKey::from(edge)),
                    ..Conflict::new(edge.edge_type.as_str(), reason)
                })
            },
        )?;
        step.conflicts.extend(edge_errors);
        step.nodes.sort_by_key(|n| n.id.0);
        step.edges.sort_by_key(|e| {
            (
                e.from.0,
                e.to.0,
                e.edge_type.0.clone(),
                e.from_anchor.clone(),
                e.to_anchor.clone(),
            )
        });
        step.conflicts.sort_by_cached_key(|c| {
            (
                c.label.clone(),
                c.field.clone(),
                c.node.map(|n| n.0),
                c.edge
                    .as_ref()
                    .map(|e| (e.from.0, e.to.0, e.from_anchor.clone(), e.to_anchor.clone())),
                c.reason.clone(),
            )
        });
        Ok(step)
    }
}
