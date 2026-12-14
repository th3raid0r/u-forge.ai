//! Temporary bridge on the immutable #226 stack. Replace this module with
//! lemonade::selector::retrieval::selection_targets when integrating #230.
use u_forge_core::{
    AppConfig, EmbeddingTarget,
    config::{ExactSelection, ExecutionTarget},
    lemonade::{Capability, LemonadeOwnership, LemonadeServerCatalog, ModelSelector},
    routing_policy::RouteClass,
};

pub(crate) fn selection_targets(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    capability: Capability,
) -> Vec<ExactSelection> {
    let mut targets = Vec::new();
    let selector = ModelSelector::new(catalog, &config.models, &config.embedding);
    for model in &catalog.models {
        if model.id.trim().is_empty()
            || model.checkpoint.trim().is_empty()
            || catalog.diagnostics.blocked_acquisitions.contains(&model.id)
            || catalog.models.iter().filter(|m| m.id == model.id).count() != 1
        {
            continue;
        }
        let backends = match model.recipe.as_str() {
            "llamacpp" => {
                let mut backends = config.models.gpu_backend_preference(catalog);
                backends.push("cpu".into());
                backends
            }
            "flm" if capability != Capability::Reranking => vec!["npu".into()],
            "loom" if capability == Capability::TextGeneration => vec!["hrx".into()],
            "gufo" if capability == Capability::TextGeneration => vec!["rocm".into()],
            _ => continue,
        };
        for backend in backends {
            let (target, class) = match backend.as_str() {
                "cpu" => (ExecutionTarget::Cpu, RouteClass::Cpu),
                "npu" => (ExecutionTarget::Npu, RouteClass::Npu),
                _ if model.recipe == "gufo" => (ExecutionTarget::Gpu, RouteClass::GpuWithXdna),
                _ => (ExecutionTarget::Gpu, RouteClass::Gpu),
            };
            if capability == Capability::Embedding {
                let hq = config
                    .models
                    .high_quality_embedding_models
                    .contains(&model.id);
                let lane = if hq {
                    EmbeddingTarget::HighQuality
                } else {
                    EmbeddingTarget::Standard
                };
                if (hq
                    && target == ExecutionTarget::Cpu
                    && catalog.topology().ownership() != Some(LemonadeOwnership::Embedded))
                    || !selector.supports_embedding_registration(model, &backend, lane)
                {
                    continue;
                }
            }
            if catalog
                .topology()
                .assess(&model.id, capability, &backend)
                .can_provision(class)
            {
                let choice = ExactSelection {
                    model: model.id.clone(),
                    target,
                };
                if !targets.contains(&choice) {
                    targets.push(choice);
                }
            }
        }
    }
    targets
}
