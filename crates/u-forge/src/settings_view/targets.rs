//! Temporary bridge on the immutable #226 stack. Replace this module with
//! lemonade::selector::retrieval::selection_targets when integrating #230.
use u_forge_core::{
    AppConfig,
    config::{ExactSelection, ExecutionTarget},
    lemonade::{Capability, LemonadeServerCatalog},
    routing_policy::RouteClass,
};

pub(crate) fn selection_targets(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    capability: Capability,
) -> Vec<ExactSelection> {
    let mut targets = Vec::new();
    for model in &catalog.models {
        if model.id.trim().is_empty()
            || (!model.downloaded && model.checkpoint.trim().is_empty())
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
            "flm" => vec!["npu".into()],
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
