//! Guard against duplicate llamacpp model names across CPU and GPU backends.
//!
//! Lemonade Server cannot load two models with the same name on different
//! llamacpp backends simultaneously.  This is a known server-side limitation:
//! if `embed-gemma.gguf` is loaded on `rocm` and the client requests it again
//! on `cpu`, the server returns an error.
//!
//! FLM models (`*-FLM`) are never in conflict because their names are distinct
//! from their llamacpp GGUF counterparts.  This guard only needs to examine
//! `llamacpp` recipe selections.
//!
//! When Lemonade fixes this upstream, delete this file and remove the one call
//! site in the discovery flow.

use anyhow::{Result, bail};

use super::selector::SelectedModel;

/// Detects and resolves duplicate llamacpp model names across backends.
pub struct DuplicateGuard;

/// Priority order for llamacpp backends: higher wins.
fn backend_priority(backend: Option<&str>) -> u8 {
    match backend {
        Some("cuda") => 4,
        Some("rocm") => 3,
        Some("vulkan") => 2,
        Some("metal") => 1,
        _ => 0, // "cpu" or None
    }
}

impl DuplicateGuard {
    /// Returns `Err` if any `model_id` appears more than once across different
    /// llamacpp backends in `selections`.
    ///
    /// Non-llamacpp recipes are ignored — FLM, whispercpp, and kokoro models
    /// can never conflict with each other or with llamacpp models.
    pub fn check(selections: &[SelectedModel]) -> Result<()> {
        use std::collections::HashMap;

        let mut seen: HashMap<&str, &str> = HashMap::new();

        for sel in selections {
            if sel.recipe != "llamacpp" {
                continue;
            }
            let backend = sel.backend.as_deref().unwrap_or("cpu");
            if let Some(existing_backend) = seen.insert(&sel.model_id, backend)
                && existing_backend != backend
            {
                bail!(
                    "Duplicate llamacpp model '{}' selected for both '{}' and '{}' backends. \
                     Call DuplicateGuard::deduplicate() to resolve.",
                    sel.model_id,
                    existing_backend,
                    backend
                );
            }
        }

        Ok(())
    }

    /// Remove lower-priority duplicates in-place.
    ///
    /// For each set of llamacpp selections with the same `model_id`, keeps the
    /// entry with the highest-priority backend (`rocm` > `vulkan` > `metal` >
    /// `cpu`) and removes all others.
    ///
    /// Non-llamacpp entries are never removed.
    pub fn deduplicate(selections: &mut Vec<SelectedModel>) {
        use std::collections::HashMap;

        // For each conflicting model_id, find the index of the entry to keep
        // (highest priority backend).
        let mut best: HashMap<String, usize> = HashMap::new();

        for (i, sel) in selections.iter().enumerate() {
            if sel.recipe != "llamacpp" {
                continue;
            }
            let priority = backend_priority(sel.backend.as_deref());
            best.entry(sel.model_id.clone())
                .and_modify(|best_idx| {
                    let current_best_priority =
                        backend_priority(selections[*best_idx].backend.as_deref());
                    if priority > current_best_priority {
                        *best_idx = i;
                    }
                })
                .or_insert(i);
        }

        // Collect indices to remove: llamacpp entries that lost their conflict.
        let mut remove: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for (i, sel) in selections.iter().enumerate() {
            if sel.recipe != "llamacpp" {
                continue;
            }
            if best.get(&sel.model_id) != Some(&i) {
                remove.insert(i);
            }
        }

        if !remove.is_empty() {
            let mut idx = 0;
            selections.retain(|_| {
                let keep = !remove.contains(&idx);
                idx += 1;
                keep
            });
        }
    }
}
