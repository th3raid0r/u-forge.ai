//! Registration evidence for the picker and configured acquisition. This is
//! not a serving claim: a backend or weights may still need installation.
use super::*;
use crate::lemonade::{SetupBackendChoice, chat_selection::ChatProfiles, select_setup_backend};

/// All supported targets, independent of the viewed mode and enabled lanes.
/// An unavailable saved choice stays in config, not in this evidence set.
pub fn selection_targets(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    capability: Capability,
) -> Vec<ExactSelection> {
    let mut targets = Vec::new();
    if capability == Capability::TextGeneration {
        let ready = ChatProfiles::from_catalog(catalog, config);
        let pending = ChatProfiles::provisionable(catalog, config);
        // A server may omit the checkpoint for a downloaded registration.
        // Never require acquisition metadata to keep an existing route.
        for profile in ready.choices().iter().chain(pending.choices()) {
            let choice = ExactSelection {
                model: profile.model.clone(),
                target: profile.class.execution_target(),
            };
            if !targets.contains(&choice) {
                targets.push(choice);
            }
        }
    } else if matches!(capability, Capability::Embedding | Capability::Reranking) {
        for row in &catalog.models {
            for target in [
                ExecutionTarget::Cpu,
                ExecutionTarget::Gpu,
                ExecutionTarget::Npu,
            ] {
                let choice = ExactSelection {
                    model: row.id.clone(),
                    target,
                };
                if registration_backend(catalog, config, capability, &choice).is_some() {
                    targets.push(choice);
                }
            }
        }
    }
    targets
}

/// Resolve a pending registration without turning a missing or ambiguous ID
/// into permission to create a new registration (including a built-in alias).
fn registration_backend(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    capability: Capability,
    choice: &ExactSelection,
) -> Option<SetupBackendChoice> {
    let mut rows = catalog.models.iter().filter(|m| m.id == choice.model);
    let row = rows.next()?;
    if rows.next().is_some()
        || row.id.trim().is_empty()
        || row.checkpoint.trim().is_empty()
        || catalog.diagnostics.blocked_acquisitions.contains(&row.id)
    {
        return None;
    }
    let hq = config
        .models
        .high_quality_embedding_models
        .contains(&row.id);
    let (class, backends) = match (choice.target, row.recipe.as_str()) {
        (ExecutionTarget::Cpu, "llamacpp") => (RouteClass::Cpu, vec!["cpu".into()]),
        (ExecutionTarget::Gpu, "llamacpp") => (
            RouteClass::Gpu,
            config.models.gpu_backend_preference(catalog),
        ),
        (ExecutionTarget::Npu, "flm") if capability == Capability::Embedding && !hq => {
            (RouteClass::Npu, vec!["npu".into()])
        }
        _ => return None,
    };
    let tier = if hq {
        EmbeddingTarget::HighQuality
    } else {
        EmbeddingTarget::Standard
    };
    if capability == Capability::Embedding
        && hq
        && class == RouteClass::Cpu
        && catalog.topology().ownership() != Some(LemonadeOwnership::Embedded)
    {
        return None;
    }
    let selector = ModelSelector::new(catalog, &config.models, &config.embedding);
    backends.into_iter().find_map(|backend| {
        if !catalog
            .topology()
            .assess(&row.id, capability, &backend)
            .can_provision(class)
            || (capability == Capability::Embedding
                && !selector.supports_embedding_registration(row, &backend, tier))
        {
            return None;
        }
        select_setup_backend(catalog, &row.recipe, &[backend])
    })
}

/// Same preflight as the picker, additionally enforcing active lane vetoes
/// and the standard/HQ boundary. Pass `None` for reranking.
pub fn configured_backend(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    lane: Option<EmbeddingTarget>,
) -> Option<SetupBackendChoice> {
    let (capability, choice) = match lane {
        Some(target) => {
            if target == EmbeddingTarget::HighQuality {
                let baseline = configured_embedding_eligibility(
                    config,
                    EmbeddingTarget::Standard,
                    catalog.topology().ownership(),
                );
                if !config.embedding.high_quality_embedding
                    || (!baseline.npu && baseline.llamacpp.is_err())
                {
                    return None;
                }
            }
            let choice = config.selections.embedding(target)?;
            if config
                .models
                .high_quality_embedding_models
                .contains(&choice.model)
                != (target == EmbeddingTarget::HighQuality)
            {
                return None;
            }
            let eligible =
                configured_embedding_eligibility(config, target, catalog.topology().ownership());
            if !eligible.npu && eligible.llamacpp.is_err() {
                return None;
            }
            (Capability::Embedding, choice)
        }
        None if config.chat.rerank
            && config.reranking.llamacpp_device != LlamaCppDevice::Disabled =>
        {
            (Capability::Reranking, config.selections.reranking.as_ref()?)
        }
        None => return None,
    };
    registration_backend(catalog, config, capability, choice)
}
