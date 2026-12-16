//! Ordinary desktop retrieval. Discovery can rule out a probe;
//! it cannot establish embedding identity or reserve runtime capacity.

mod targets;
pub use targets::{
    automatic_backend, configured_backend, configured_registration, selection_targets,
};

use super::{LlamaCppDevice, ModelSelector, QualityTier, SelectedModel, is_gpu_backend};
use crate::{
    AppConfig, EmbeddingLaneConfig, EmbeddingSpace, EmbeddingTarget, KnowledgeGraph,
    config::{BackendSelections, ExactSelection, ExecutionTarget},
    lemonade::{Capability, LemonadeOwnership, LemonadeServerCatalog, catalog::LogicalModelId},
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

/// Borrowed portable constraints. They never synthesize an exact target,
/// which would also authorize GPU execution under Power saver.
#[derive(Clone, Copy, Default)]
pub struct LogicalRetrieval<'a> {
    pub standard: Option<&'a LogicalModelId>,
    pub high_quality: Option<&'a LogicalModelId>,
    pub reranking: Option<&'a LogicalModelId>,
}

impl<'a> LogicalRetrieval<'a> {
    fn from_config(config: &'a AppConfig) -> Self {
        Self {
            standard: config.logical_standard.as_ref(),
            high_quality: config.logical_high_quality.as_ref(),
            reranking: config.logical_reranking.as_ref(),
        }
    }

    fn embedding(self, target: EmbeddingTarget) -> Option<&'a LogicalModelId> {
        match target {
            EmbeddingTarget::Standard => self.standard,
            EmbeddingTarget::HighQuality => self.high_quality,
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

#[derive(Clone, Copy)]
enum SpacePolicy<'a> {
    Compatible(&'a KnowledgeGraph),
    Indexing(&'a KnowledgeGraph),
    Unbound,
}

impl RetrievalPlan {
    /// Plan writes against the requested profiles, not the existing indexes.
    /// Confirm each live provider with `confirm_repair_target` before indexing.
    pub fn for_indexing(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
        graph: &KnowledgeGraph,
    ) -> Option<Self> {
        Self::plan(
            catalog,
            config,
            SpacePolicy::Indexing(graph),
            LogicalRetrieval::from_config(config),
        )
    }

    /// Read lane metadata off the UI thread. No network work, writes or resets.
    pub fn for_startup(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
        graph: &KnowledgeGraph,
    ) -> Option<Self> {
        Self::for_logical(
            catalog,
            config,
            graph,
            LogicalRetrieval::from_config(config),
        )
    }

    pub fn for_logical(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
        graph: &KnowledgeGraph,
        logical: LogicalRetrieval<'_>,
    ) -> Option<Self> {
        Self::plan(catalog, config, SpacePolicy::Compatible(graph), logical)
    }

    fn plan(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
        policy: SpacePolicy<'_>,
        logical: LogicalRetrieval<'_>,
    ) -> Option<Self> {
        let mode = config.chat.retrieval_preference()?;
        let selector = ModelSelector::new(catalog, &config.models, &config.embedding);
        let (standard, standard_companion) = match selector.embedding_routes(
            config,
            EmbeddingTarget::Standard,
            policy,
            logical.standard,
        ) {
            Ok((primary, companion)) => (Ok(primary), companion),
            Err(reason) => (Err(reason), None),
        };
        let hq = if config.embedding.high_quality_embedding {
            selector.embedding_candidate(
                config,
                EmbeddingTarget::HighQuality,
                policy,
                logical.high_quality,
            )
        } else {
            Err(Skip::Disabled)
        };
        let rerank = if config.chat.rerank {
            selector.routed_reranker(config, logical.reranking)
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
        Self::for_logical_repair(
            catalog,
            config,
            graph,
            target,
            LogicalRetrieval::from_config(config),
        )
    }

    pub fn for_logical_repair(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
        graph: &KnowledgeGraph,
        target: EmbeddingTarget,
        logical: LogicalRetrieval<'_>,
    ) -> Option<Self> {
        let mut plan = Self::for_logical(catalog, config, graph, logical)?;
        let selected = match target {
            EmbeddingTarget::Standard => &mut plan.standard,
            EmbeddingTarget::HighQuality => &mut plan.hq,
        };
        if matches!(selected, Err(Skip::Incompatible)) {
            *selected = ModelSelector::new(catalog, &config.models, &config.embedding)
                .embedding_candidate(
                    config,
                    target,
                    SpacePolicy::Unbound,
                    logical.embedding(target),
                );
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
    pub llamacpp: Result<&'static [RouteClass], Skip>,
    pub npu: bool,
    owned_cpu: bool,
}

impl EmbeddingEligibility {
    fn classes(&self, recipe: &str) -> &'static [RouteClass] {
        match recipe {
            "flm" if self.npu => &[RouteClass::Npu],
            "llamacpp" => self.llamacpp.unwrap_or_default(),
            _ => &[],
        }
    }
}

fn ordinary_classes(
    device: LlamaCppDevice,
    mode: ManualRoutingPreference,
) -> &'static [RouteClass] {
    use RouteClass::{Cpu, Gpu};
    match device {
        LlamaCppDevice::Disabled => &[],
        LlamaCppDevice::Cpu => &[Cpu],
        LlamaCppDevice::Gpu => &[Gpu],
        LlamaCppDevice::Auto if mode.defers_gpu() => &[Cpu],
        LlamaCppDevice::Auto => &[Gpu, Cpu],
    }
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
        // HQ remains GPU-only by default; CPU HQ requires explicit configuration.
        (LlamaCppDevice::Auto, None) if !standard => LlamaCppDevice::Gpu,
        (device, None) => device,
    };
    let owned_cpu = cfg!(target_os = "linux")
        && ownership == Some(LemonadeOwnership::Embedded)
        && matches!(device, LlamaCppDevice::Auto | LlamaCppDevice::Cpu);
    let llamacpp = match device {
        LlamaCppDevice::Disabled => Err(Skip::Disabled),
        LlamaCppDevice::Gpu if mode.defers_gpu() && exact.is_none() => Err(Skip::DeferredGpu),
        _ if ownership.is_none() => Err(Skip::NoAttestation),
        LlamaCppDevice::Cpu if !standard && !owned_cpu => Err(Skip::NoAttestation),
        _ => Ok(ordinary_classes(device, mode)),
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
        let hq = self.config.is_high_quality_embedding(&row.id);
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
        self.embedding_candidate(
            config,
            EmbeddingTarget::HighQuality,
            SpacePolicy::Unbound,
            config.logical_high_quality.as_ref(),
        )
    }

    fn embedding_candidate(
        &self,
        config: &AppConfig,
        target: EmbeddingTarget,
        policy: SpacePolicy<'_>,
        logical: Option<&LogicalModelId>,
    ) -> Result<SelectedModel, Skip> {
        self.embedding_routes(config, target, policy, logical)
            .map(|(primary, _)| primary)
    }

    fn embedding_routes(
        &self,
        config: &AppConfig,
        target: EmbeddingTarget,
        policy: SpacePolicy<'_>,
        logical: Option<&LogicalModelId>,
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
        let mut stored = match policy {
            SpacePolicy::Compatible(graph) => stored_space(graph, target)?,
            SpacePolicy::Indexing(_) | SpacePolicy::Unbound => None,
        };
        // Keep catalog preferences within each eligible class, then let
        // ordinary policy rank the actual candidates across classes.
        let mut candidates = Vec::new();
        let models = if exact.is_some() {
            vec![self.exact_model(config, Some(target), tier)?]
        } else {
            self.embedding_candidates(logical.is_some())
                .filter(|m| m.quality_tier == tier)
                .collect()
        };
        let mut preferred = None;
        if let SpacePolicy::Indexing(graph) = policy
            && exact.is_none()
            && logical.is_none()
            // An unbound lane has no existing model to protect. Preserve
            // ordinary fallback across viable candidates on first activation.
            && !matches!(stored_space(graph, target), Ok(None))
        {
            // Resolve intent from the saved order, not the subset downloaded
            // today. A missing preferred registration is not a model change.
            let hq = &self.config.high_quality_embedding_models;
            let requested = self
                .config
                .embedding_model_preferences
                .iter()
                .find(|id| match target {
                    EmbeddingTarget::Standard => !self.config.is_high_quality_embedding(id),
                    EmbeddingTarget::HighQuality => hq.contains(id),
                })
                .or_else(|| match (target, hq.as_slice()) {
                    (EmbeddingTarget::HighQuality, [only]) => Some(only),
                    _ => None,
                });
            if let Some(id) = requested {
                preferred = self.catalog.logical_id_for(Capability::Embedding, id);
                if preferred.is_none()
                    && target == EmbeddingTarget::Standard
                    && crate::config::STANDARD_GEMMA_REGISTRATIONS.contains(&id.as_str())
                {
                    // A machine may advertise only one of the approved Gemma
                    // implementations. Require checkpoint evidence, not an alias.
                    preferred = models
                        .iter()
                        .find(|model| {
                            model
                                .registered_space()
                                .is_some_and(|space| space == EmbeddingSpace::standard_gemma())
                        })
                        .and_then(|model| {
                            self.catalog
                                .logical_id_for(Capability::Embedding, &model.model_id)
                        });
                }
            }
            if preferred.is_none() {
                // Catalog order alone cannot authorize a replacement.
                stored = stored_space(graph, target)?;
            }
        }
        let logical = logical.or(preferred.as_ref());
        for model in models {
            for &class in eligible.classes(&model.recipe) {
                let Some(model) =
                    self.ready_retrieval(model.clone(), Capability::Embedding, class, logical)
                else {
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

    /// The generic picker can fall back to CPU or choose an installed
    /// backend with no matching device. Resolve again inside the permitted
    /// class, before checking the concrete embedding profile.
    fn ready_retrieval(
        &self,
        mut model: SelectedModel,
        capability: Capability,
        class: RouteClass,
        logical: Option<&LogicalModelId>,
    ) -> Option<SelectedModel> {
        let id = self.catalog.logical_id_for(capability, &model.model_id)?;
        if logical.is_some_and(|wanted| wanted != &id) || model.model_id.trim().is_empty() {
            return None;
        }
        let row = self
            .catalog
            .models
            .iter()
            .find(|row| row.id == model.model_id)?;
        let backends = match (model.recipe.as_str(), class) {
            ("flm", RouteClass::Npu) if capability == Capability::Embedding => vec!["npu".into()],
            ("llamacpp", RouteClass::Cpu) => vec!["cpu".into()],
            ("llamacpp", RouteClass::Gpu) => self.config.gpu_backend_preference(self.catalog),
            _ => return None,
        };
        let backend = backends.into_iter().find(|backend| {
            let report = self.catalog.topology().assess(&row.id, capability, backend);
            report.confirms_class(class)
                && super::assess_fit(
                    self.catalog,
                    row,
                    capability,
                    model.load_opts.ctx_size,
                    class,
                    &report,
                )
                .possible()
        })?;
        model.backend = (model.recipe == "llamacpp").then_some(backend);
        model.diagnostics = if class == RouteClass::Gpu {
            self.backend_diagnostics(&row.recipe, model.backend.as_deref())
        } else {
            vec![]
        };
        Some(model)
    }

    /// Management preflight, not ready evidence or permission to create a registration.
    pub fn can_provision_retrieval(
        &self,
        row: &crate::lemonade::CatalogModel,
        capability: Capability,
        backend: &str,
        class: RouteClass,
    ) -> bool {
        let report = self.catalog.topology().assess(&row.id, capability, backend);
        self.catalog.logical_id_for(capability, &row.id).is_some()
            && report.can_provision(class)
            && super::assess_fit(
                self.catalog,
                row,
                capability,
                self.load_options_for(row).ctx_size,
                class,
                &report,
            )
            .possible()
    }

    fn routed_reranker(
        &self,
        config: &AppConfig,
        logical: Option<&LogicalModelId>,
    ) -> Result<SelectedModel, Skip> {
        let mode = config.chat.mode();
        let device = config.reranking.llamacpp_device;
        if let Some(choice) = &config.selections.reranking {
            let model = self.exact_model(config, None, QualityTier::NotApplicable)?;
            let class = embedding_class(&model).ok_or(Skip::NoProfile)?;
            let model = self
                .ready_retrieval(model, Capability::Reranking, class, logical)
                .ok_or(Skip::NoProfile)?;
            resolve(mode, RoutingRole::Ordinary, &model, class, Some(choice))?;
            return Ok(model);
        }
        if device == LlamaCppDevice::Disabled {
            return Err(Skip::Disabled);
        }
        for &class in ordinary_classes(device, mode) {
            if let Some(model) = self.reranker_candidates(device).find_map(|model| {
                self.ready_retrieval(model, Capability::Reranking, class, logical)
            }) {
                resolve(mode, RoutingRole::Ordinary, &model, class, None)?;
                return Ok(model);
            }
        }
        Err(Skip::NoProfile)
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
