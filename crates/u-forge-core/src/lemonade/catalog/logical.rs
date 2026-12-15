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
pub struct LogicalModelId(String);

impl LogicalModelId {
    pub fn as_str(&self) -> &str {
        &self.0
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
const GEMMA_FLM: &str = "gemma4-it-e4b-FLM";
const REGISTRATION: &str = "registration:";
const QWEN_GGUF: &str = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL";
const EMBEDDING: &[Equivalent] = &[
    Equivalent {
        logical: "embeddinggemma-300M",
        recipe: "flm",
        registration: "embed-gemma-300m-FLM",
        checkpoint: "embed-gemma:300m",
    },
    Equivalent {
        logical: "embeddinggemma-300M",
        recipe: "llamacpp",
        registration: "ggml-org/embeddinggemma-300M-GGUF",
        checkpoint: "ggml-org/embeddinggemma-300M-GGUF:Q8_0",
    },
];
const CHAT: &[Equivalent] = &[
    // Identity also applies to registrations the current app cannot activate.
    // Recipe support is independently checked at resolution and load.
    Equivalent {
        logical: QWEN,
        recipe: "halogen",
        registration: "Qwen4-35B-A3B-Halogen",
        checkpoint: "peonist-ai/halogen-qwen4-35b-a3b-ht4:qwen4-35b-a3b-ht4.hgn",
    },
    Equivalent {
        logical: GEMMA,
        recipe: "ryzenai-llm",
        registration: "Gemma-4-E4B-it-NPU",
        checkpoint: "amd/gemma-4-e4b-it-mobius-int4_rai_1.9.0_npu",
    },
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
        logical: QWEN,
        recipe: "loom",
        registration: "Qwen4-35B-A3B-UD-Q4_K_XL-Loom",
        checkpoint: "loom-fun/Qwen4-35B-A3B-UD-Q4_K_XL-loom",
    },
    Equivalent {
        logical: QWEN,
        recipe: "loom",
        registration: "Qwen4-35B-A3B-UD-Q6_K_XL-Loom",
        checkpoint: "loom-fun/Qwen4-35B-A3B-UD-Q6_K_XL-loom",
    },
    Equivalent {
        logical: QWEN,
        recipe: "loom",
        registration: "Qwen4-35B-A3B-UD-Q8_K_XL-Loom",
        checkpoint: "loom-fun/unsloth-Qwen4-35B-A3B-UD-Q8_K_XL-loom",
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
    // Dynamic FLM keys aren't pinned built-in names. Require the exact
    // registration and artifact together (see docs/logical-catalog.md).
    if capability == Capability::TextGeneration
        && !conflicting
        && model.id == GEMMA_FLM
        && model.recipe == "flm"
        && checkpoint == "gemma4-it:e4b"
        && model
            .registry_source
            .as_deref()
            .is_none_or(|s| matches!(s, "huggingface" | "modelscope"))
    {
        return (
            LogicalModelId(GEMMA.into()),
            GEMMA,
            IdentityEvidence::KnownCheckpoint,
        );
    }
    let equivalents = match capability {
        _ if conflicting => &[],
        Capability::Embedding => EMBEDDING,
        Capability::TextGeneration => CHAT,
        _ => &[],
    };
    for entry in equivalents
        .iter()
        .filter(|entry| entry.recipe == model.recipe)
    {
        let evidence = if checkpoint == entry.checkpoint {
            IdentityEvidence::KnownCheckpoint
        } else if checkpoint.is_empty()
            && capability == Capability::TextGeneration
            && model.id == entry.registration
        {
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
