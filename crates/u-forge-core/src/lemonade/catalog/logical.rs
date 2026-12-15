//! A read-only, capability-scoped projection. Neither grouping nor discovery
//! grants permission to load, download, share a vector space or run in parallel.

use std::collections::{BTreeMap, HashSet};

use super::{CatalogModel, LemonadeServerCatalog};
use crate::lemonade::Capability;

/// Persist this string independently of the display label and exact route constraints.
/// Unknown saved IDs can be retained even when discovery returns no match.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct LogicalModelId(String);

impl LogicalModelId {
    pub fn as_str(&self) -> &str {
        &self.0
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

#[derive(Debug)]
pub struct LogicalCandidate<'a> {
    /// Original server row. Only `model.id` is the wire registration.
    pub model: &'a CatalogModel,
    pub evidence: IdentityEvidence,
}

// Pinned Lemonade server_models.json. Never infer equivalence by splitting a
// registration name. A conflicting checkpoint overrides even a built-in name.
struct Equivalent {
    logical: &'static str,
    recipe: &'static str,
    registration: &'static str,
    checkpoint: &'static str,
}

const QWEN: &str = "Qwen4-35B-A3B";
const GEMMA: &str = "gemma-4-E4B-it";
const QWEN_GGUF: &str = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL";
const CHAT: &[Equivalent] = &[
    Equivalent {
        logical: QWEN,
        recipe: "gufo",
        registration: "Qwen4-35B-A3B-Gufo",
        checkpoint: QWEN_GGUF,
    },
    Equivalent {
        logical: QWEN,
        recipe: "llamacpp",
        registration: "Qwen4-35B-A3B-GGUF",
        checkpoint: QWEN_GGUF,
    },
    Equivalent {
        logical: QWEN,
        recipe: "loom",
        registration: "Qwen4-35B-A3B-Loom",
        checkpoint: "loom-fun/Qwen-Qwen4-35B-A3B-loom",
    },
    Equivalent {
        logical: GEMMA,
        recipe: "loom",
        registration: "gemma-4-E4B-it-Loom",
        checkpoint: "loom-fun/unsloth-gemma-4-E4B-it-loom",
    },
    Equivalent {
        logical: GEMMA,
        recipe: "llamacpp",
        registration: "Gemma-4-E4B-it-GGUF",
        checkpoint: "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M",
    },
];

fn identity(
    model: &CatalogModel,
    capability: Capability,
) -> (LogicalModelId, &str, IdentityEvidence) {
    let equivalents = match capability {
        Capability::TextGeneration => CHAT,
        _ => &[],
    };
    for entry in equivalents
        .iter()
        .filter(|entry| entry.recipe == model.recipe)
    {
        let evidence = if model.checkpoint == entry.checkpoint {
            IdentityEvidence::KnownCheckpoint
        } else if model.checkpoint.is_empty() && model.id == entry.registration {
            IdentityEvidence::KnownRegistration
        } else {
            continue;
        };
        return (
            LogicalModelId(entry.logical.into()),
            entry.logical,
            evidence,
        );
    }
    (
        LogicalModelId(format!("registration:{}", model.id)),
        &model.id,
        IdentityEvidence::RegistrationOnly,
    )
}

impl LemonadeServerCatalog {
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
            if model.id.is_empty()
                || duplicates.contains(&model.id)
                || self.diagnostics.blocked_acquisitions.contains(&model.id)
                || matches!(
                    model.recipe.as_str(),
                    "router" | "omni" | "collection" | "cloud"
                )
                || !crate::lemonade::topology::supports(model, capability)
            {
                continue;
            }
            let (id, display_name, evidence) = identity(model, capability);
            let choice = choices.entry(id.clone()).or_insert_with(|| LogicalModel {
                id,
                display_name,
                candidates: Vec::new(),
            });
            choice.candidates.push(LogicalCandidate { model, evidence });
        }
        for choice in choices.values_mut() {
            choice
                .candidates
                .sort_by_key(|candidate| &candidate.model.id);
        }
        choices.into_values().collect()
    }

    /// Missing is not Auto. Keep the saved ID for later discovery.
    pub fn logical_model(&self, capability: Capability, id: &str) -> Option<LogicalModel<'_>> {
        self.logical_models(capability)
            .into_iter()
            .find(|choice| choice.id.as_str() == id)
    }

    /// Reverse lookup by exact, case-sensitive wire registration only.
    pub fn logical_id_for(
        &self,
        capability: Capability,
        registration: &str,
    ) -> Option<LogicalModelId> {
        self.logical_models(capability)
            .into_iter()
            .find(|choice| {
                choice
                    .candidates
                    .iter()
                    .any(|candidate| candidate.model.id == registration)
            })
            .map(|choice| choice.id)
    }
}
