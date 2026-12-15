//! Ordinary desktop retrieval. Discovery can rule out a probe;
//! it cannot establish embedding identity or reserve runtime capacity.

mod targets;
pub use targets::{configured_backend, selection_targets};

use super::{LlamaCppDevice, ModelSelector, QualityTier, SelectedModel, is_gpu_backend};
use crate::{
    AppConfig, EmbeddingLaneConfig, EmbeddingSpace, EmbeddingTarget, KnowledgeGraph,
    config::{BackendSelections, ExactSelection, ExecutionTarget},
    lemonade::{Capability, LemonadeOwnership, LemonadeServerCatalog},
    routing_policy::{
        EligibleRoute, ManualRoutingPreference, RouteClass, RouteDecision, RoutePreferences,
        RoutingRole, resolve_route,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Disabled,
    DeferredGpu,
    NoProfile,
    NoAttestation,
    Incompatible,
}

impl Skip {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::DeferredGpu => "GPU deferred in Power saver",
            Self::NoProfile => "no confirmed model on the permitted device",
            Self::NoAttestation => "requires a verified embedding profile",
            Self::Incompatible => "stored vector space unavailable or incompatible",
        }
    }
}

/// At most one probe per lane. Neither a probe nor a successful load is
/// sufficient for publication: call `confirm_embedding` with the live space.
pub struct RetrievalPlan {
    pub mode: ManualRoutingPreference,
    pub standard: Result<SelectedModel, Skip>,
    /// Cold input only. Independent residency is established on bulk demand.
    pub standard_companion: Option<SelectedModel>,
    pub hq: Result<SelectedModel, Skip>,
    pub rerank: Result<SelectedModel, Skip>,
    selections: BackendSelections,
}

impl RetrievalPlan {
    /// Read lane metadata off the UI thread. No network work, writes or resets.
    pub fn for_startup(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
        graph: &KnowledgeGraph,
    ) -> Option<Self> {
        let mode = config.chat.retrieval_preference()?;
        let selector = ModelSelector::new(catalog, &config.models, &config.embedding);
        let (standard, standard_companion) =
            match selector.embedding_routes(config, EmbeddingTarget::Standard, Some(graph)) {
                Ok((primary, companion)) => (Ok(primary), companion),
                Err(reason) => (Err(reason), None),
            };
        let hq = if config.embedding.high_quality_embedding {
            selector.embedding_candidate(config, EmbeddingTarget::HighQuality, Some(graph))
        } else {
            Err(Skip::Disabled)
        };
        let rerank = if config.chat.rerank {
            selector.routed_reranker(config)
        } else {
            Err(Skip::Disabled)
        };
        Some(Self {
            mode,
            standard,
            standard_companion,
            hq,
            rerank,
            selections: config.selections.clone(),
        })
    }

    /// Explicit Settings probe only. Prefer the ordinary selection, but when
    /// storage alone blocked it, apply the same route/device policy without
    /// filtering candidates by the identity the user intends to replace.
    pub fn for_repair(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
        graph: &KnowledgeGraph,
        target: EmbeddingTarget,
    ) -> Option<Self> {
        let mut plan = Self::for_startup(catalog, config, graph)?;
        let selected = match target {
            EmbeddingTarget::Standard => &mut plan.standard,
            EmbeddingTarget::HighQuality => &mut plan.hq,
        };
        if matches!(selected, Err(Skip::Incompatible)) {
            *selected = ModelSelector::new(catalog, &config.models, &config.embedding)
                .embedding_candidate(config, target, None);
        }
        Some(plan)
    }

    /// Only a fully verified space can participate. Existing transactional
    /// checks still guard each ANN read and vector publication after startup.
    pub fn confirm_embedding(
        &self,
        graph: &KnowledgeGraph,
        target: EmbeddingTarget,
        live: Option<&EmbeddingSpace>,
    ) -> Result<(), Skip> {
        self.confirm_repair_target(target, live)?;
        let space = live.ok_or(Skip::NoAttestation)?;
        if graph.check_embedding_space(target, space).is_err()
            && !(target == EmbeddingTarget::Standard
                && graph.needs_standard_rebuild(space).unwrap_or(false))
        {
            return Err(Skip::Incompatible);
        }
        Ok(())
    }

    /// Proves provider and routing eligibility only. This never authorizes
    /// querying or appending to the old lane, or publishing a queue for search.
    pub fn confirm_repair_target(
        &self,
        target: EmbeddingTarget,
        live: Option<&EmbeddingSpace>,
    ) -> Result<(), Skip> {
        let (probe, roles): (_, &[_]) = match target {
            EmbeddingTarget::Standard => (&self.standard, &[RoutingRole::Ordinary]),
            // The desktop shares one HQ queue for foreground and background.
            // Do not publish it unless both operations are allowed.
            EmbeddingTarget::HighQuality => (
                &self.hq,
                &[RoutingRole::HqEmbeddingWrite, RoutingRole::HqEmbeddingQuery],
            ),
        };
        let model = probe.as_ref().map_err(|skip| *skip)?;
        let space = live.ok_or(Skip::NoAttestation)?;
        let matches = if let Some(expected) = model.registered_space() {
            space == &expected
        } else {
            space.model == model.model_id
        };
        if !matches || !space.is_valid() {
            return Err(Skip::Incompatible);
        }
        for &role in roles {
            resolve(
                self.mode,
                role,
                model,
                embedding_class(model).ok_or(Skip::NoProfile)?,
                self.selections.embedding(target),
            )?;
        }
        Ok(())
    }
}

/// Permission to provision or consider a target, not evidence of a download,
/// a confirmed device, or a serving provider.
pub struct EmbeddingEligibility {
    pub llamacpp: Result<RouteClass, Skip>,
    pub npu: bool,
    owned_cpu: bool,
}

pub fn embedding_eligibility(
    mode: ManualRoutingPreference,
    lane: &EmbeddingLaneConfig,
    target: EmbeddingTarget,
    ownership: Option<LemonadeOwnership>,
) -> EmbeddingEligibility {
    eligible_devices(mode, lane, target, ownership, None)
}

/// Exact choices replace a seeded device, not a disabled lane.
pub fn configured_embedding_eligibility(
    config: &AppConfig,
    target: EmbeddingTarget,
    ownership: Option<LemonadeOwnership>,
) -> EmbeddingEligibility {
    let lane = match target {
        EmbeddingTarget::Standard => &config.embedding.standard,
        EmbeddingTarget::HighQuality => &config.embedding.high_quality,
    };
    eligible_devices(
        config.chat.mode(),
        lane,
        target,
        ownership,
        config.selections.embedding(target),
    )
}

fn eligible_devices(
    mode: ManualRoutingPreference,
    lane: &EmbeddingLaneConfig,
    target: EmbeddingTarget,
    ownership: Option<LemonadeOwnership>,
    exact: Option<&ExactSelection>,
) -> EmbeddingEligibility {
    let standard = target == EmbeddingTarget::Standard;
    let device = match (lane.llamacpp_device, exact.map(|s| s.target)) {
        (LlamaCppDevice::Disabled, _) | (_, Some(ExecutionTarget::Npu)) => LlamaCppDevice::Disabled,
        (_, Some(ExecutionTarget::Cpu)) => LlamaCppDevice::Cpu,
        (_, Some(ExecutionTarget::Gpu)) => LlamaCppDevice::Gpu,
        (device, None) => device,
    };
    let owned_cpu = cfg!(target_os = "linux")
        && ownership == Some(LemonadeOwnership::Embedded)
        && device == LlamaCppDevice::Cpu;
    let llamacpp = match device {
        LlamaCppDevice::Disabled => Err(Skip::Disabled),
        LlamaCppDevice::Gpu if mode.defers_gpu() && exact.is_none() => Err(Skip::DeferredGpu),
        _ if ownership.is_none() => Err(Skip::NoAttestation),
        LlamaCppDevice::Cpu if !standard && !owned_cpu => Err(Skip::NoAttestation),
        LlamaCppDevice::Cpu => Ok(RouteClass::Cpu),
        LlamaCppDevice::Gpu => Ok(RouteClass::Gpu),
    };
    EmbeddingEligibility {
        llamacpp,
        npu: standard
            && lane.npu_enabled
            && ownership.is_some()
            && exact.is_none_or(|s| s.target == ExecutionTarget::Npu),
        owned_cpu,
    }
}

fn embedding_class(model: &SelectedModel) -> Option<RouteClass> {
    match (model.recipe.as_str(), model.backend.as_deref()) {
        ("flm", None) => Some(RouteClass::Npu),
        ("llamacpp", Some("cpu")) => Some(RouteClass::Cpu),
        ("llamacpp", backend) if is_gpu_backend(backend) => Some(RouteClass::Gpu),
        _ => None,
    }
}

impl ModelSelector<'_> {
    /// Preflight only. Use the same per-registration identity contract as
    /// activation, without adding missing weights to the downloaded picker.
    /// Generic CPU models still need live process attestation after download.
    pub fn supports_embedding_registration(
        &self,
        row: &crate::lemonade::CatalogModel,
        backend: &str,
        target: EmbeddingTarget,
    ) -> bool {
        let hq = self.config.high_quality_embedding_models.contains(&row.id);
        if hq != (target == EmbeddingTarget::HighQuality) {
            return false;
        }
        let tier = if hq {
            QualityTier::High
        } else {
            QualityTier::Standard
        };
        let model = self.materialize(
            row,
            (row.recipe == "llamacpp").then(|| backend.to_owned()),
            tier,
            vec![],
        );
        model.registered_space().is_some()
            || (cfg!(target_os = "linux")
                && row.recipe == "llamacpp"
                && backend == "cpu"
                && self.catalog.topology().ownership() == Some(LemonadeOwnership::Embedded))
    }

    /// Queue activation must apply the same policy before device deduplication.
    pub(crate) fn hq_candidate(&self, config: &AppConfig) -> Result<SelectedModel, Skip> {
        self.embedding_candidate(config, EmbeddingTarget::HighQuality, None)
    }

    fn embedding_candidate(
        &self,
        config: &AppConfig,
        target: EmbeddingTarget,
        graph: Option<&KnowledgeGraph>,
    ) -> Result<SelectedModel, Skip> {
        self.embedding_routes(config, target, graph)
            .map(|(primary, _)| primary)
    }

    fn embedding_routes(
        &self,
        config: &AppConfig,
        target: EmbeddingTarget,
        graph: Option<&KnowledgeGraph>,
    ) -> Result<(SelectedModel, Option<SelectedModel>), Skip> {
        let mode = config.chat.mode();
        let exact = config.selections.embedding(target);
        let tier = match target {
            EmbeddingTarget::Standard => QualityTier::Standard,
            EmbeddingTarget::HighQuality => QualityTier::High,
        };
        let eligible =
            configured_embedding_eligibility(config, target, self.catalog.topology().ownership());
        if !eligible.npu {
            eligible.llamacpp?;
        }
        let stored = match graph {
            Some(graph) => stored_space(graph, target)?,
            None => None,
        };
        // Keep catalog preferences within each eligible class, then let
        // ordinary policy rank the actual candidates across classes.
        let mut candidates = Vec::new();
        let models = if exact.is_some() {
            vec![self.exact_model(config, Some(target), tier)?]
        } else {
            self.embedding_candidates()
                .filter(|m| m.quality_tier == tier)
                .collect()
        };
        for model in models {
            if self
                .catalog
                .diagnostics
                .blocked_acquisitions
                .contains(&model.model_id)
            {
                continue;
            }
            let Some(class) = embedding_class(&model) else {
                continue;
            };
            if let Some(expected) = model.registered_space() {
                if stored.as_ref().is_some_and(|space| {
                    space != &expected
                        && !(target == EmbeddingTarget::Standard && space.legacy_cpu_gemma())
                }) {
                    continue;
                }
            } else if !eligible.owned_cpu
                || class != RouteClass::Cpu
                || stored
                    .as_ref()
                    .is_some_and(|space| space.model != model.model_id)
            {
                continue;
            }
            let confirmed = match class {
                RouteClass::Npu => {
                    eligible.npu
                        && self
                            .catalog
                            .models
                            .iter()
                            .filter(|m| m.id == model.model_id)
                            .count()
                            == 1
                        && self
                            .catalog
                            .topology()
                            .assess(&model.model_id, Capability::Embedding, "npu")
                            .confirms_class(class)
                }
                RouteClass::Cpu | RouteClass::Gpu => eligible.llamacpp == Ok(class),
                _ => false,
            };
            if confirmed
                && (class == RouteClass::Npu
                    || self.confirms_llama(&model, Capability::Embedding, class))
            {
                candidates.push((class, model));
            }
        }
        let routes: Vec<_> = candidates
            .iter()
            .map(|(class, model)| EligibleRoute {
                class: *class,
                target_id: &model.model_id,
                model_id: &model.model_id,
            })
            .collect();
        match resolve_route(
            Some(mode),
            RoutingRole::Ordinary,
            preferences(exact),
            &routes,
        )
        .decision
        {
            RouteDecision::Selected { target: route, .. } => {
                let (_, primary) = candidates
                    .iter()
                    .find(|(class, _)| *class == route.class)
                    .ok_or(Skip::NoProfile)?;
                let companion = if target == EmbeddingTarget::Standard
                    && exact.is_none()
                    && self.catalog.capacity_for("embedding") >= 2
                {
                    self.standard_companion(primary, &candidates, mode)
                } else {
                    None
                };
                Ok((primary.clone(), companion))
            }
            RouteDecision::Deferred { .. } => Err(Skip::DeferredGpu),
            _ if eligible.llamacpp == Err(Skip::DeferredGpu) => Err(Skip::DeferredGpu),
            _ if stored.is_some() => Err(Skip::Incompatible),
            _ => Err(Skip::NoProfile),
        }
    }

    fn standard_companion(
        &self,
        primary: &SelectedModel,
        candidates: &[(RouteClass, SelectedModel)],
        mode: ManualRoutingPreference,
    ) -> Option<SelectedModel> {
        let logical = |model: &SelectedModel| {
            self.catalog
                .logical_id_for(Capability::Embedding, &model.model_id)
        };
        let identity = logical(primary)?;
        let space = primary.registered_space()?;
        let first = embedding_class(primary)?;
        candidates
            .iter()
            .find(|(class, model)| {
                *class != first
                    && model.model_id != primary.model_id
                    && model.registered_space().as_ref() == Some(&space)
                    && logical(model).as_ref() == Some(&identity)
                    && resolve(mode, RoutingRole::Ordinary, model, *class, None).is_ok()
            })
            .map(|(_, model)| model.clone())
    }

    fn exact_model(
        &self,
        config: &AppConfig,
        lane: Option<EmbeddingTarget>,
        tier: QualityTier,
    ) -> Result<SelectedModel, Skip> {
        let backend = configured_backend(self.catalog, config, lane).ok_or(Skip::NoProfile)?;
        let choice = match lane {
            Some(target) => config.selections.embedding(target),
            None => config.selections.reranking.as_ref(),
        }
        .ok_or(Skip::NoProfile)?;
        let row = self
            .catalog
            .models
            .iter()
            .find(|m| m.id == choice.model && m.downloaded)
            .ok_or(Skip::NoProfile)?;
        Ok(self.materialize(
            row,
            (row.recipe == "llamacpp").then_some(backend.backend),
            tier,
            vec![],
        ))
    }

    fn routed_reranker(&self, config: &AppConfig) -> Result<SelectedModel, Skip> {
        let mode = config.chat.mode();
        let device = config.reranking.llamacpp_device;
        if let Some(choice) = &config.selections.reranking {
            let model = self.exact_model(config, None, QualityTier::NotApplicable)?;
            let class = embedding_class(&model).ok_or(Skip::NoProfile)?;
            if !self.confirms_llama(&model, Capability::Reranking, class) {
                return Err(Skip::NoProfile);
            }
            resolve(mode, RoutingRole::Ordinary, &model, class, Some(choice))?;
            return Ok(model);
        }
        let class = match device {
            LlamaCppDevice::Disabled => return Err(Skip::Disabled),
            LlamaCppDevice::Gpu => RouteClass::Gpu,
            LlamaCppDevice::Cpu => RouteClass::Cpu,
        };
        let model = self
            .reranker_candidates(device)
            .find(|model| self.confirms_llama(model, Capability::Reranking, class))
            .ok_or(Skip::NoProfile)?;
        resolve(mode, RoutingRole::Ordinary, &model, class, None)?;
        Ok(model)
    }

    fn confirms_llama(
        &self,
        model: &SelectedModel,
        capability: Capability,
        class: RouteClass,
    ) -> bool {
        let Some(backend) = model.backend.as_deref() else {
            return false;
        };
        // Legacy selection can fall back to CPU when a GPU backend is missing.
        // Here the device picker is a restriction, not fallback permission.
        model.recipe == "llamacpp"
            && !self
                .catalog
                .diagnostics
                .blocked_acquisitions
                .contains(&model.model_id)
            && !model.model_id.trim().is_empty()
            && self
                .catalog
                .models
                .iter()
                .filter(|m| m.id == model.model_id)
                .count()
                == 1
            && match class {
                RouteClass::Cpu => backend == "cpu",
                RouteClass::Gpu => is_gpu_backend(Some(backend)),
                _ => false,
            }
            && self
                .catalog
                .topology()
                .assess(&model.model_id, capability, backend)
                .confirms_class(class)
    }
}

fn stored_space(
    graph: &KnowledgeGraph,
    target: EmbeddingTarget,
) -> Result<Option<EmbeddingSpace>, Skip> {
    graph
        .storage
        .stored_embedding_space(target)
        .map_err(|_| Skip::Incompatible)
}

impl BackendSelections {
    fn embedding(&self, target: EmbeddingTarget) -> Option<&ExactSelection> {
        match target {
            EmbeddingTarget::Standard => self.standard.as_ref(),
            EmbeddingTarget::HighQuality => self.high_quality.as_ref(),
        }
    }
}

fn preferences(exact: Option<&ExactSelection>) -> RoutePreferences<'_> {
    use crate::ChatDevice;
    let Some(choice) = exact else {
        return RoutePreferences::default();
    };
    RoutePreferences {
        model_pin: Some(&choice.model),
        device: Some(match choice.target {
            ExecutionTarget::Cpu => &ChatDevice::Cpu,
            ExecutionTarget::Gpu => &ChatDevice::Gpu,
            ExecutionTarget::Npu => &ChatDevice::Npu,
        }),
    }
}

fn resolve(
    mode: ManualRoutingPreference,
    role: RoutingRole,
    model: &SelectedModel,
    class: RouteClass,
    exact: Option<&ExactSelection>,
) -> Result<(), Skip> {
    let route = EligibleRoute {
        target_id: &model.model_id,
        model_id: &model.model_id,
        class,
    };
    match resolve_route(Some(mode), role, preferences(exact), &[route]).decision {
        RouteDecision::Selected { .. } => Ok(()),
        RouteDecision::Deferred { .. } => Err(Skip::DeferredGpu),
        _ => Err(Skip::NoProfile),
    }
}

#[cfg(test)]
mod tests;
