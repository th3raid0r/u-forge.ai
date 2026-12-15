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
        if !selector.can_provision_retrieval(row, capability, &backend, class)
            || (capability == Capability::Embedding
                && !selector.supports_embedding_registration(row, &backend, tier))
        {
            return None;
        }
        select_setup_backend(catalog, &row.recipe, &[backend])
    })
}

/// Resolve one bootstrap registration, without treating its ID as a pin.
/// The caller owns consent for the component, including any alias creation.
pub fn automatic_backend(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    capability: Capability,
    row: &crate::lemonade::CatalogModel,
) -> Option<SetupBackendChoice> {
    let classes = match capability {
        Capability::Embedding
            if config
                .models
                .high_quality_embedding_models
                .contains(&row.id) =>
        {
            return None;
        }
        Capability::Embedding => configured_embedding_eligibility(
            config,
            EmbeddingTarget::Standard,
            catalog.topology().ownership(),
        )
        .classes(&row.recipe),
        Capability::Reranking => {
            ordinary_classes(config.reranking.llamacpp_device, config.chat.mode())
        }
        _ => return None,
    };
    classes.iter().find_map(|class| {
        let choice = ExactSelection {
            model: row.id.clone(),
            target: class.execution_target(),
        };
        registration_backend(catalog, config, capability, &choice)
    })
}

/// Predict a single management target without granting the permissions of
/// an exact pin to a portable selection. None is not permission to bootstrap.
pub fn configured_registration(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    lane: Option<EmbeddingTarget>,
) -> Option<(ExactSelection, SetupBackendChoice)> {
    let (capability, logical, exact, preferences) = match lane {
        Some(target) => (
            Capability::Embedding,
            LogicalRetrieval::from_config(config).embedding(target),
            config.selections.embedding(target),
            &config.models.embedding_model_preferences,
        ),
        None => (
            Capability::Reranking,
            config.logical_reranking.as_ref(),
            config.selections.reranking.as_ref(),
            &config.models.reranker_model_preferences,
        ),
    };
    if let Some(choice) = exact {
        return Some((choice.clone(), configured_backend(catalog, config, lane)?));
    }
    let wanted = logical?;
    let mut candidates = catalog
        .logical_model(capability, wanted.as_str())?
        .candidates;
    candidates.sort_by_key(|c| {
        preferences
            .iter()
            .position(|id| id == &c.model.id)
            .unwrap_or(usize::MAX)
    });
    // Use the lane's existing permission, never a synthetic exact selection:
    // a temporary pin would admit an otherwise deferred GPU in Power saver.
    let mut options = Vec::new();
    for candidate in candidates {
        let row = candidate.model;
        let classes = match lane {
            Some(target) => {
                if config
                    .models
                    .high_quality_embedding_models
                    .contains(&row.id)
                    != (target == EmbeddingTarget::HighQuality)
                {
                    continue;
                }
                if target == EmbeddingTarget::HighQuality && !hq_enabled(catalog, config) {
                    continue;
                }
                let eligible = configured_embedding_eligibility(
                    config,
                    target,
                    catalog.topology().ownership(),
                );
                eligible.classes(&row.recipe)
            }
            None if config.chat.rerank => {
                ordinary_classes(config.reranking.llamacpp_device, config.chat.mode())
            }
            None => continue,
        };
        for &class in classes {
            let choice = ExactSelection {
                model: row.id.clone(),
                target: class.execution_target(),
            };
            if let Some(backend) = registration_backend(catalog, config, capability, &choice) {
                options.push((
                    EligibleRoute {
                        class,
                        model_id: &row.id,
                        target_id: &row.id,
                    },
                    choice,
                    backend,
                ));
            }
        }
    }
    let routes = options
        .iter()
        .map(|(route, _, _)| *route)
        .collect::<Vec<_>>();
    let decision = resolve_route(
        Some(config.chat.mode()),
        RoutingRole::Ordinary,
        RoutePreferences::default(),
        &routes,
    )
    .decision;
    let RouteDecision::Selected { target, .. } = decision else {
        return None;
    };
    options
        .into_iter()
        .find(|(route, _, _)| route.class == target.class)
        .map(|(_, choice, backend)| (choice, backend))
}

fn hq_enabled(catalog: &LemonadeServerCatalog, config: &AppConfig) -> bool {
    let baseline = configured_embedding_eligibility(
        config,
        EmbeddingTarget::Standard,
        catalog.topology().ownership(),
    );
    config.embedding.high_quality_embedding && (baseline.npu || baseline.llamacpp.is_ok())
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
            if target == EmbeddingTarget::HighQuality && !hq_enabled(catalog, config) {
                return None;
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
    let logical = match lane {
        Some(target) => LogicalRetrieval::from_config(config).embedding(target),
        None => config.logical_reranking.as_ref(),
    };
    if logical
        .is_some_and(|id| catalog.logical_id_for(capability, &choice.model).as_ref() != Some(id))
    {
        return None;
    }
    registration_backend(catalog, config, capability, choice)
}
