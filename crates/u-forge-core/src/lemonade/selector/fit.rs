//! Admission to a recommendation, not a claim about free memory or residency.
use super::super::{
    Capability, CatalogModel, LemonadeServerCatalog,
    topology::{DeviceKind, MemoryFabric, TargetEligibility},
};
use crate::routing_policy::RouteClass;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Estimated,
    Unknown,
    Insufficient,
    WrongDevice,
}

impl Fit {
    pub(crate) fn possible(self) -> bool {
        matches!(self, Self::Estimated | Self::Unknown)
    }
}

fn positive(value: f64) -> bool {
    value.is_finite() && value > 0.
}

// Lemonade's ModelJson::resolve_context_length falls back to the model
// ceiling. A matching value alone doesn't establish a KV allocation.
fn chat_context(row: &CatalogModel, configured: Option<usize>) -> usize {
    let ceiling = row.max_context_window.filter(|n| *n > 0);
    let effective = row.context_length.filter(|n| *n > 0 && Some(*n) != ceiling);
    let recipe = row.recipe_options["ctx_size"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0);
    configured
        .filter(|n| *n > 0 && row.recipe != "loom")
        .or(effective)
        .or(recipe)
        .unwrap_or(8192)
        .min(ceiling.unwrap_or(usize::MAX))
}

/// Without an adapter selector an optimistic choice of the biggest matching
/// GPU isn't justified. Check every possible device; never sum their budgets.
pub(crate) fn assess_fit(
    catalog: &LemonadeServerCatalog,
    row: &CatalogModel,
    capability: Capability,
    configured: Option<usize>,
    class: RouteClass,
    report: &TargetEligibility<'_>,
) -> Fit {
    assess(catalog, row, capability, configured, class, report).0
}

/// Use the same conservative headroom as ranking. This only scales the
/// optional parallelism request; a single conversation remains eligible.
pub(super) fn chat_budget(
    catalog: &LemonadeServerCatalog,
    row: &CatalogModel,
    backend: Option<&str>,
) -> Option<usize> {
    let (backend, class) = match row.recipe.as_str() {
        "gufo" => ("rocm", RouteClass::GpuWithXdna),
        "loom" => ("hrx", RouteClass::Gpu),
        "llamacpp" if backend == Some("cpu") => ("cpu", RouteClass::Cpu),
        "llamacpp" => (backend?, RouteClass::Gpu),
        _ => return None,
    };
    let capability = Capability::TextGeneration;
    let report = catalog.topology().assess(&row.id, capability, backend);
    assess(catalog, row, capability, None, class, &report).1
}

fn assess(
    catalog: &LemonadeServerCatalog,
    row: &CatalogModel,
    capability: Capability,
    configured: Option<usize>,
    class: RouteClass,
    report: &TargetEligibility<'_>,
) -> (Fit, Option<usize>) {
    let mut context_budget = None;
    let Some(target) = &report.target else {
        return (Fit::WrongDevice, None);
    };
    let size = row.size_gb.filter(|v| positive(*v));
    let minimum = row
        .min_resident_gb
        .filter(|v| positive(*v))
        .unwrap_or_default();
    let chat = capability == Capability::TextGeneration;
    // The server minimum is a floor, not another copy of the weights.
    // Preserve the existing non-chat scratch reservation.
    let floor = size.map_or(minimum, |gb| minimum.max(if chat { gb } else { gb + 1. }));
    let mut result = Fit::WrongDevice;
    for (device, info) in catalog.topology().device_inventory() {
        if !target.candidate_devices.contains(&device) {
            continue;
        }
        let budget = match (class, device.kind) {
            (RouteClass::Cpu, DeviceKind::Cpu) | (RouteClass::Npu, DeviceKind::XdnaNpu) => {
                Some(catalog.memory_gb)
            }
            (
                RouteClass::Gpu | RouteClass::GpuWithXdna,
                DeviceKind::AmdGpu | DeviceKind::NvidiaGpu | DeviceKind::MetalGpu,
            ) => {
                let expected = match target.backend {
                    "cuda" => DeviceKind::NvidiaGpu,
                    "rocm" | "hrx" => DeviceKind::AmdGpu,
                    "metal" => DeviceKind::MetalGpu,
                    "vulkan" => device.kind,
                    _ => continue,
                };
                if device.kind != expected {
                    continue;
                }
                if device
                    .fabric
                    .is_some_and(|f| f.memory == MemoryFabric::HostRam)
                {
                    // GTT limits access to host RAM; it is not extra RAM.
                    // A small aperture can rule out a route even when host
                    // capacity is unknown, but cannot prove it fits alone.
                    match info.virtual_mem_gb.filter(|v| positive(*v)) {
                        Some(shared) if positive(catalog.memory_gb) => {
                            Some(shared.min(catalog.memory_gb))
                        }
                        Some(shared) => {
                            result = Fit::Unknown;
                            Some(shared)
                        }
                        None => Some(catalog.memory_gb),
                    }
                } else {
                    info.vram_gb
                }
            }
            _ => continue,
        };
        let Some(total) = budget.filter(|v| positive(*v)) else {
            result = Fit::Unknown;
            continue;
        };
        let budget = total * 0.9;
        if floor > budget {
            tracing::debug!(
                model = %row.id,
                backend = target.backend,
                required_gib = floor,
                budget_gib = budget,
                "Artifact exceeds capacity budget before load; choose another model or device"
            );
            return (Fit::Insufficient, Some(0));
        }
        let Some(size) = size else {
            result = Fit::Unknown;
            continue;
        };
        let tokens = ((budget - size - 1.) * 4096.) as usize;
        context_budget = Some(tokens.min(context_budget.unwrap_or(usize::MAX)));
        // Ranking only: discovery doesn't describe attention layers, KV
        // heads, cache precision or allocation strategy. Low headroom isn't
        // proof of insufficient memory, even for an explicit context.
        if chat && size + 1. + chat_context(row, configured) as f64 / 4096. > budget {
            result = Fit::Unknown;
        } else if result == Fit::WrongDevice {
            result = Fit::Estimated;
        }
    }
    (result, context_budget)
}
