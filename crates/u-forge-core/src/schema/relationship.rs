//! Opt-in ID fields: compile only explicit declarations and check selected
//! directed pairs. No lookup or mutation of legacy text takes place here.
use super::{EdgeTypeSchema, EffectiveOntology, SchemaDefinition, Selected};
use anyhow::{Context, Result};

/// One directed relationship field, compiled from its owning property.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct IdField {
    pub source: String,
    pub field: String,
    pub target: String,
    pub inverse: String,
    pub evidence: Option<String>,
    pub single: bool,
}

impl IdField {
    /// Literal matches are suggestions only. Import identity resolution stays
    /// separate; even a single matching name never authorizes a write.
    pub fn review(
        &self,
        text: Option<&str>,
        targets: &[(crate::ObjectId, &str)],
        candidates: impl Iterator<Item = crate::ObjectId>,
    ) -> String {
        let mut candidates: Vec<_> = candidates.map(|id| id.to_string()).collect();
        candidates.sort();
        let status = match (text, targets, candidates.as_slice()) {
            (None, [], _) => "missing",
            (None, _, _) => "edge-only",
            (Some(_), _, [_, _, ..]) => "ambiguous",
            (Some(_), [], []) => "missing target",
            (Some(_), [], _) => "text-only",
            (Some(_), _, [id]) if targets.iter().any(|(to, _)| to.to_string() == *id) => "matching",
            _ => "conflicting",
        };
        let mut edges = targets
            .iter()
            .map(|(id, name)| format!("{name} [{id}]"))
            .collect::<Vec<_>>();
        edges.sort();
        let mut result = format!(
            "{} · {status} · edge: {}",
            self.field,
            if edges.is_empty() {
                "none".into()
            } else {
                edges.join(", ")
            }
        );
        if let Some(value) = text {
            result.push_str(&format!(
                " · original text: {value:?} · candidate IDs: [{}]",
                candidates.join(", ")
            ));
        }
        result
    }
}

impl Selected<'_, EdgeTypeSchema> {
    pub(crate) fn single_target(&self, source: &str) -> bool {
        self.definition
            .rule
            .as_ref()
            .is_some_and(|r| r.cardinality == super::Outgoing::One)
            || self.pairs.iter().any(|p| p.source == source && p.single)
    }

    /// Type-level discovery uses the same directed-pair policy as validation.
    /// Cardinality still depends on the current source node's relationships.
    pub fn allows_endpoints(&self, source: &str, target: &str) -> bool {
        self.endpoint_errors(source, target).is_empty()
    }

    pub(crate) fn endpoint_errors(
        &self,
        source: &str,
        target: &str,
    ) -> Vec<(&'static str, String)> {
        if self.pairs.is_empty() {
            return self.definition.endpoint_errors(source, target);
        }
        if self
            .pairs
            .iter()
            .any(|p| p.source == source && p.target == target)
        {
            return Vec::new();
        }
        vec![(
            "endpoint_pair",
            format!(
                "Edge type '{}' does not allow directed pair {source} → {target}",
                self.definition.name
            ),
        )]
    }
}

pub(super) fn compile_pairs(schema: &SchemaDefinition, label: &str) -> Result<Vec<IdField>> {
    let mut pairs = Vec::new();
    let mut legacy = false;
    for (source, object) in &schema.object_types {
        for (field, property) in &object.properties {
            let Some(rel) = property
                .relationship
                .as_ref()
                .filter(|r| r.edge_type == label)
            else {
                continue;
            };
            let Some(inverse) = &rel.inverse_label else {
                legacy = true;
                continue;
            };
            let target = rel
                .target_type
                .as_ref()
                .context("ID field requires target type")?;
            anyhow::ensure!(
                schema.object_types.contains_key(target),
                "{label}: unknown target type {target}"
            );
            anyhow::ensure!(
                !pairs.iter().any(|p: &IdField| p.source == *source),
                "{label}: duplicate ID field on {source}"
            );
            anyhow::ensure!(
                field != "name"
                    && !inverse.trim().is_empty()
                    && property.property_type == super::PropertyType::String
                    && !object.required_properties.contains(field)
                    && matches!(
                        rel.cardinality,
                        super::Cardinality::ManyToOne | super::Cardinality::ManyToMany
                    ),
                "{source}.{field}: invalid ID field"
            );
            if let Some(key) = &rel.evidence_field {
                anyhow::ensure!(
                    key != "name"
                        && !object.required_properties.contains(key)
                        && object
                            .properties
                            .get(key)
                            .is_some_and(|p| p.property_type == super::PropertyType::String
                                && p.relationship.is_none())
                        && object
                            .properties
                            .values()
                            .filter_map(|p| p.relationship.as_ref())
                            .filter(|r| r.evidence_field.as_ref() == Some(key))
                            .count()
                            == 1,
                    "{source}.{field}: evidenceField must name a separate optional string used by no other ID field"
                );
            }
            pairs.push(IdField {
                evidence: rel.evidence_field.clone(),
                source: source.clone(),
                field: field.clone(),
                target: target.clone(),
                inverse: inverse.clone(),
                single: rel.cardinality == super::Cardinality::ManyToOne,
            });
        }
    }
    anyhow::ensure!(
        !legacy || pairs.is_empty(),
        "{label}: cannot mix legacy and ID fields"
    );
    pairs.sort_by(|a, b| a.source.cmp(&b.source));
    Ok(pairs)
}

impl EffectiveOntology {
    pub fn id_fields<'a>(
        &'a self,
        source: &'a str,
        binding: Option<&str>,
    ) -> impl Iterator<Item = (&'a str, &'a IdField)> {
        let namespace = self.object(source, binding).map(|s| s.schema.name.as_str());
        self.edge_names().filter_map(move |label| {
            let edge = self.edge(label)?;
            if Some(edge.schema.name.as_str()) != namespace {
                return None;
            }
            Some((label, edge.pairs.iter().find(|p| p.source == source)?))
        })
    }

    pub(crate) fn check_cardinality<'a>(
        &self,
        edge: &crate::Edge,
        source: &str,
        peers: impl Iterator<Item = &'a crate::Edge>,
    ) -> Result<()> {
        let label = edge.edge_type.as_str();
        if self.edge(label).is_some_and(|s| s.single_target(source)) {
            for other in peers {
                anyhow::ensure!(
                    other.from != edge.from
                        || other.edge_type != edge.edge_type
                        || other.from_anchor != edge.from_anchor
                        || (other.to == edge.to && other.to_anchor == edge.to_anchor),
                    "{label}: only one target allowed for {} ({} and {})",
                    edge.from,
                    edge.to,
                    other.to
                );
            }
        }
        Ok(())
    }
}
