//! A read-only, capability-scoped projection. Neither grouping nor discovery
//! grants permission to load, download, share a vector space or run in parallel.

use std::collections::{BTreeMap, HashSet};

use super::{CatalogModel, InstalledBackend, LemonadeServerCatalog};
use crate::lemonade::Capability;
use crate::lemonade::topology::TargetEligibility;

/// Persist this string independently of the display label and exact route constraints.
/// Unknown saved IDs can be retained even when discovery returns no match.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct LogicalModelId(pub(crate) String);

impl LogicalModelId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Keep an enabled exact registration separate when newer evidence
    /// joins its siblings. The canonical identity still validates execution.
    pub(crate) fn picker_id<'a>(&'a self, enabled: &'a [Self], model: &CatalogModel) -> &'a Self {
        enabled
            .iter()
            .find(|id| {
                id.as_str().starts_with(REGISTRATION)
                    && self.matches_chat_choice(id.as_str(), &model.id, &model.recipe)
            })
            .unwrap_or(self)
    }

    /// Match only previously validated candidates. A registration-scoped
    /// choice stays exact even if discovery now groups it with siblings.
    pub(crate) fn matches_chat_choice(&self, saved: &str, wire: &str, recipe: &str) -> bool {
        let Some(exact) = saved.strip_prefix(REGISTRATION) else {
            return saved == self.as_str();
        };
        // Compare the entire opaque registration. Never construct a wire
        // request from the persisted string. For the dynamic FLM key we
        // also know the expected artifact and can reject a reused name.
        exact == wire && (wire != GEMMA_FLM || (self.as_str() == GEMMA && recipe == "flm"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityEvidence {
    /// An explicitly recognized recipe and main artifact, including custom registrations.
    KnownCheckpoint,
    /// An exact built-in registration and recipe, without checkpoint metadata.
    KnownRegistration,
    /// No equivalence asserted. The wire ID is namespaced to avoid display collisions.
    RegistrationOnly,
}

#[derive(Debug)]
pub struct LogicalModel<'a> {
    pub id: LogicalModelId,
    pub display_name: &'a str,
    pub candidates: Vec<LogicalCandidate<'a>>,
}

impl LogicalModel<'_> {
    /// An older exact favorite can belong to this row without authorizing
    /// its other files for execution.
    pub fn represents(&self, saved: &LogicalModelId) -> bool {
        self.id == *saved || self.exact_file(saved).is_some()
    }

    /// Match a saved registration to the file that still owns its override.
    pub fn exact_file(&self, saved: &LogicalModelId) -> Option<&str> {
        if self.id == *saved {
            return None;
        }
        self.candidates
            .iter()
            .find(|file| {
                file.capability == Capability::TextGeneration
                    && self.id.matches_chat_choice(
                        saved.as_str(),
                        &file.model.id,
                        &file.model.recipe,
                    )
            })
            .map(|file| file.model.id.as_str())
    }
}

#[derive(Debug)]
pub struct LogicalCandidate<'a> {
    /// Original server row. Only `model.id` is the wire registration.
    pub model: &'a CatalogModel,
    pub evidence: IdentityEvidence,
    pub capability: Capability,
    catalog: &'a LemonadeServerCatalog,
}

impl<'a> LogicalCandidate<'a> {
    /// Alternative loads of this registration, not distinct workers.
    pub fn backends(&self) -> impl Iterator<Item = &'a InstalledBackend> {
        self.catalog
            .backends
            .iter()
            .filter(|backend| backend.recipe == self.model.recipe)
    }

    /// Delegate device requirements, availability and placement to the same
    /// topology view as execution. No backend is chosen by the projection.
    pub fn assess(&self, backend: &'a str) -> TargetEligibility<'a> {
        self.catalog
            .topology()
            .assess(&self.model.id, self.capability, backend)
    }
}

mod chat;

const GEMMA: &str = "gemma-4-E4B-it";
const GEMMA_FLM: &str = "gemma4-it-e4b-FLM";
const REGISTRATION: &str = "registration:";

const EMBEDDING: &[(&str, &str)] = &[
    ("flm", "embed-gemma:300m"),
    ("llamacpp", "ggml-org/embeddinggemma-300M-GGUF:Q8_0"),
];

fn identity(
    model: &CatalogModel,
    capability: Capability,
) -> (LogicalModelId, &str, IdentityEvidence) {
    let main = model.checkpoints.get("main").map(String::as_str);
    let checkpoint = if model.checkpoint.is_empty() {
        main.unwrap_or_default()
    } else {
        &model.checkpoint
    };
    let conflicting = main.is_some_and(|value| value != checkpoint)
        || model
            .source
            .as_deref()
            .is_some_and(|s| !matches!(s, "huggingface" | "modelscope"));
    if !conflicting {
        match capability {
            Capability::Embedding if EMBEDDING.contains(&(model.recipe.as_str(), checkpoint)) => {
                let id = "embeddinggemma-300M";
                return (
                    LogicalModelId(id.into()),
                    id,
                    IdentityEvidence::KnownCheckpoint,
                );
            }
            Capability::TextGeneration => {
                if let Some(identity) = chat::identify(model, checkpoint) {
                    return identity;
                }
            }
            _ => {}
        }
    }
    (
        LogicalModelId(format!("{REGISTRATION}{}", model.id)),
        &model.id,
        IdentityEvidence::RegistrationOnly,
    )
}

impl LemonadeServerCatalog {
    fn direct_candidate(&self, model: &CatalogModel, capability: Capability) -> bool {
        !model.id.is_empty()
            && !self.diagnostics.blocked_acquisitions.contains(&model.id)
            && !model.recipe.starts_with("collection.")
            && !["router", "collection", "classifier", "cloud"]
                .iter()
                .any(|label| model.labels.contains(*label))
            && !matches!(
                model.recipe.as_str(),
                "router" | "omni" | "collection" | "cloud"
            )
            && crate::lemonade::topology::supports(model, capability)
    }

    /// One choice per logical identity, including unavailable weights. Sorting
    /// is for reproducibility, not a recommendation or fallback order.
    pub fn logical_models(&self, capability: Capability) -> Vec<LogicalModel<'_>> {
        let mut seen = HashSet::new();
        let duplicates: HashSet<_> = self
            .models
            .iter()
            .filter_map(|m| (!seen.insert(&m.id)).then_some(&m.id))
            .collect();
        let mut choices = BTreeMap::new();
        for model in &self.models {
            if duplicates.contains(&model.id) || !self.direct_candidate(model, capability) {
                continue;
            }
            let (id, display_name, evidence) = identity(model, capability);
            let choice = choices.entry(id.clone()).or_insert_with(|| LogicalModel {
                id,
                display_name,
                candidates: Vec::new(),
            });
            // New packages may spell the same model differently. Keep the
            // display independent of discovery order, just like the ID.
            // Prefer a plain spelling over a longer draft-tagged alias.
            if (display_name.len(), display_name) < (choice.display_name.len(), choice.display_name)
            {
                choice.display_name = display_name;
            }
            choice.candidates.push(LogicalCandidate {
                model,
                evidence,
                capability,
                catalog: self,
            });
        }
        for choice in choices.values_mut() {
            choice
                .candidates
                .sort_by_key(|candidate| &candidate.model.id);
        }
        choices.into_values().collect()
    }

    /// Keep grouping independent of selection and disk inventory. Checked
    /// rows lead in profile order, then downloaded groups, then the catalog.
    pub fn picker_models(
        &self,
        capability: Capability,
        enabled: &[LogicalModelId],
    ) -> Vec<LogicalModel<'_>> {
        let mut rows = self.logical_models(capability);
        rows.sort_by_cached_key(|row| {
            let rank = enabled.iter().position(|id| row.represents(id));
            (
                rank.unwrap_or(usize::MAX),
                !row.candidates.iter().any(|file| file.model.downloaded),
            )
        });
        rows
    }

    /// Missing is not Auto. Keep the saved ID for later discovery.
    pub fn logical_model(&self, capability: Capability, id: &str) -> Option<LogicalModel<'_>> {
        let choices = self.logical_models(capability);
        if capability == Capability::TextGeneration && id.starts_with(REGISTRATION) {
            let candidate = choices.into_iter().find_map(|choice| {
                choice.candidates.into_iter().find(|c| {
                    choice
                        .id
                        .matches_chat_choice(id, &c.model.id, &c.model.recipe)
                })
            })?;
            return Some(LogicalModel {
                id: LogicalModelId(id.into()),
                display_name: &candidate.model.id,
                candidates: vec![candidate],
            });
        }
        choices.into_iter().find(|choice| choice.id.as_str() == id)
    }

    /// Reverse lookup by exact, case-sensitive wire registration only.
    pub fn logical_id_for(
        &self,
        capability: Capability,
        registration: &str,
    ) -> Option<LogicalModelId> {
        let mut matches = self.models.iter().filter(|model| model.id == registration);
        let model = matches.next()?;
        (matches.next().is_none() && self.direct_candidate(model, capability))
            .then(|| identity(model, capability).0)
    }
}
