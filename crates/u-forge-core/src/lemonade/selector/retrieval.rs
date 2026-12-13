//! Ordinary desktop retrieval, opt-in only. Discovery can rule out a probe;
//! it cannot establish embedding identity or reserve runtime capacity.

use super::{LlamaCppDevice, ModelSelector, QualityTier, SelectedModel, is_gpu_backend};
use crate::{
    AppConfig, EmbeddingLaneConfig, EmbeddingSpace, EmbeddingTarget, KnowledgeGraph,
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
            Self::NoAttestation => "requires a verifiable owned Linux CPU llama.cpp profile",
            Self::Incompatible => "stored vector space unavailable or incompatible",
        }
    }
}

/// At most one probe per lane. Neither a probe nor a successful load is
/// sufficient for publication: call `confirm_embedding` with the live space.
pub struct RetrievalPlan {
    pub mode: ManualRoutingPreference,
    pub standard: Result<SelectedModel, Skip>,
    pub hq: Result<SelectedModel, Skip>,
    pub rerank: Result<SelectedModel, Skip>,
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
        let standard = selector.embedding_probe(mode, graph, EmbeddingTarget::Standard);
        let hq = if config.embedding.high_quality_embedding {
            selector.embedding_probe(mode, graph, EmbeddingTarget::HighQuality)
        } else {
            Err(Skip::Disabled)
        };
        let rerank = if config.chat.rerank {
            selector.routed_reranker(mode, config.reranking.llamacpp_device)
        } else {
            Err(Skip::Disabled)
        };
        Some(Self {
            mode,
            standard,
            hq,
            rerank,
        })
    }

    /// Only a fully verified space can participate. Existing transactional
    /// checks still guard each ANN read and vector publication after startup.
    pub fn confirm_embedding(
        &self,
        graph: &KnowledgeGraph,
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
        if space.model != model.model_id || graph.check_embedding_space(target, space).is_err() {
            return Err(Skip::Incompatible);
        }
        for &role in roles {
            resolve(self.mode, role, model, RouteClass::Cpu)?;
        }
        Ok(())
    }
}

/// Static opt-in restrictions shared with Setup. A missing download may be
/// provisionable; a device with no supported identity proof is not.
pub fn embedding_preflight(
    mode: ManualRoutingPreference,
    lane: &EmbeddingLaneConfig,
    ownership: Option<LemonadeOwnership>,
) -> Result<(), Skip> {
    // embedding_identity::matching_backend currently proves only this
    // class. FLM and GPU are not alternative implementations of its space.
    // Expand this preflight when the adapter can attest another profile.
    match lane.llamacpp_device {
        LlamaCppDevice::Disabled if !lane.npu_enabled => Err(Skip::Disabled),
        LlamaCppDevice::Gpu if mode.defers_gpu() => Err(Skip::DeferredGpu),
        LlamaCppDevice::Cpu
            if cfg!(target_os = "linux") && ownership == Some(LemonadeOwnership::Embedded) =>
        {
            Ok(())
        }
        _ => Err(Skip::NoAttestation),
    }
}

impl ModelSelector<'_> {
    fn embedding_probe(
        &self,
        mode: ManualRoutingPreference,
        graph: &KnowledgeGraph,
        target: EmbeddingTarget,
    ) -> Result<SelectedModel, Skip> {
        let (lane, tier) = match target {
            EmbeddingTarget::Standard => (&self.embedding.standard, QualityTier::Standard),
            EmbeddingTarget::HighQuality => (&self.embedding.high_quality, QualityTier::High),
        };
        embedding_preflight(mode, lane, self.catalog.topology().ownership())?;
        let stored = stored_space(graph, target)?;
        self.embedding_candidates()
            .find(|model| {
                model.quality_tier == tier
                    && stored
                        .as_ref()
                        .is_none_or(|space| model.model_id == space.model)
                    && self.confirms_llama(model, Capability::Embedding, RouteClass::Cpu)
            })
            .ok_or(if stored.is_some() {
                Skip::Incompatible
            } else {
                Skip::NoProfile
            })
    }

    fn routed_reranker(
        &self,
        mode: ManualRoutingPreference,
        device: LlamaCppDevice,
    ) -> Result<SelectedModel, Skip> {
        let class = match device {
            LlamaCppDevice::Disabled => return Err(Skip::Disabled),
            LlamaCppDevice::Gpu => RouteClass::Gpu,
            LlamaCppDevice::Cpu => RouteClass::Cpu,
        };
        let model = self
            .reranker_candidates(device)
            .find(|model| self.confirms_llama(model, Capability::Reranking, class))
            .ok_or(Skip::NoProfile)?;
        resolve(mode, RoutingRole::Ordinary, &model, class)?;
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

#[cfg(target_os = "linux")]
fn stored_space(
    graph: &KnowledgeGraph,
    target: EmbeddingTarget,
) -> Result<Option<EmbeddingSpace>, Skip> {
    graph
        .storage
        .stored_embedding_space(target)
        .map_err(|_| Skip::Incompatible)
}

#[cfg(not(target_os = "linux"))]
fn stored_space(_: &KnowledgeGraph, _: EmbeddingTarget) -> Result<Option<EmbeddingSpace>, Skip> {
    Err(Skip::NoAttestation)
}

// Today the device restriction plus space contract leaves at most one class
// per operation. Neither a saved weight nor a chat pin can re-admit a device.
fn resolve(
    mode: ManualRoutingPreference,
    role: RoutingRole,
    model: &SelectedModel,
    class: RouteClass,
) -> Result<(), Skip> {
    let route = EligibleRoute {
        target_id: &model.model_id,
        model_id: &model.model_id,
        class,
    };
    match resolve_route(Some(mode), role, RoutePreferences::default(), &[route]).decision {
        RouteDecision::Selected { .. } => Ok(()),
        RouteDecision::Deferred { .. } => Err(Skip::DeferredGpu),
        _ => Err(Skip::NoProfile),
    }
}

#[cfg(test)]
mod tests;
