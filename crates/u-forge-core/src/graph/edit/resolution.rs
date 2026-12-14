//! The text is evidence, never authority. A confirmation names a particular
//! target and is conditional on the same source evidence still being present.
use super::*;
use anyhow::{Context, Result, ensure};
use std::borrow::Cow;

impl GraphEdit {
    /// Stage an explicit choice, not an edge mutation. Submit the desired edge
    /// diff as usual; it must contain this target at commit time.
    pub fn confirm_field(&mut self, label: &str, target: Option<ObjectId>) {
        if let Some(target) = target {
            self.resolutions.insert(label.into(), target);
        } else {
            self.resolutions.remove(label);
        }
    }

    pub fn confirmations(&self) -> &HashMap<String, ObjectId> {
        &self.resolutions
    }

    pub(super) fn prepare_resolutions(&self) -> Result<Cow<'_, Self>> {
        let mut prepared = Cow::Borrowed(self);
        let Some(before) = self.original() else {
            ensure!(
                self.resolutions.is_empty(),
                "A resolution needs an existing source"
            );
            return Ok(prepared);
        };
        let node = before.node();
        let mut confirmed = 0;
        for (label, pair) in self
            .ontology
            .id_fields(&node.object_type, node.schema_name.as_deref())
        {
            for key in std::iter::once(&pair.field).chain(&pair.evidence) {
                ensure!(
                    self.node.properties.get(key) == node.properties.get(key),
                    "{key} is read-only evidence; edit {label} by ID"
                );
            }
            let Some(text) = node.properties.get(&pair.field) else {
                continue;
            };
            if !self.resolutions.contains_key(label) {
                ensure!(
                    !self.edges.iter().any(|op| match op {
                        EdgeEdit::Remove(k) => k.from == node.id && k.edge_type.as_str() == label,
                        EdgeEdit::Put(e) => e.from == node.id && e.edge_type.as_str() == label,
                    }),
                    "Confirm the target ID for {} before replacing its evidence",
                    pair.field
                );
                continue;
            }
            let archive = pair
                .evidence
                .as_ref()
                .context("Declare an evidenceField before resolving text")?;
            ensure!(
                node.properties.get(archive).is_none(),
                "Cannot overwrite {archive} evidence"
            );
            let mut prior: Vec<_> = before
                .edges
                .values()
                .filter(|e| e.from == node.id && e.edge_type.as_str() == label)
                .collect();
            prior.sort_by_key(|e| e.to.to_string());
            let record = serde_json::json!({"text":text,"originalEdges":prior});
            let properties = prepared
                .to_mut()
                .node
                .properties
                .as_object_mut()
                .context("Missing source properties")?;
            properties.remove(&pair.field);
            properties.insert(archive.clone(), record.to_string().into());
            confirmed += 1;
        }
        ensure!(
            confirmed == self.resolutions.len(),
            "Resolution does not match an unresolved field"
        );
        Ok(prepared)
    }

    /// An incoming row belongs to another source. Only that source can
    /// confirm and archive its prior edges. Read it under the writer lock:
    /// the target draft does not carry a revision of the source.
    pub(super) fn check_incoming_evidence(
        &self,
        tx: &Transaction<'_>,
        key: &EdgeKey,
    ) -> Result<(), EditError> {
        let label = key.edge_type.as_str();
        if self
            .ontology
            .edge(label)
            .is_none_or(|edge| edge.pairs.is_empty())
        {
            return Ok(());
        }
        let source = endpoint(tx, key.from)?;
        if let Some((_, pair)) = self
            .ontology
            .id_fields(&source.object_type, source.schema_name.as_deref())
            .find(|(name, _)| *name == label)
            && source.properties.get(&pair.field).is_some()
        {
            return Err(EditError::InvalidEdge {
                key: key.clone(),
                reason: anyhow::anyhow!(
                    "First resolve {} on {} [{}] before changing this relationship",
                    pair.field,
                    source.name,
                    source.id
                ),
            });
        }
        Ok(())
    }

    pub(super) fn check_resolution_baseline(
        &self,
        current: &HashMap<EdgeKey, Edge>,
    ) -> Result<(), EditError> {
        if !self.resolutions.is_empty()
            && let Some(before) = self.original()
        {
            for key in before.edges.keys().chain(current.keys()) {
                if key.from == self.subject
                    && self.resolutions.contains_key(key.edge_type.as_str())
                    && before.edges.get(key) != current.get(key)
                {
                    return Err(EditError::EdgeChanged(key.clone()));
                }
            }
        }
        Ok(())
    }

    pub(super) fn check_resolution_targets(&self, current: &HashMap<EdgeKey, Edge>) -> Result<()> {
        for (label, target) in &self.resolutions {
            ensure!(
                current.contains_key(&EdgeKey {
                    from: self.subject,
                    to: *target,
                    edge_type: EdgeType::new(label)
                }),
                "Confirmed {label} target {target} is not in the final edit"
            );
        }
        Ok(())
    }
}
