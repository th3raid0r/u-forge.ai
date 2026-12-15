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

/// One exact artifact at the requested or estimated context. Reserve
/// 1 GiB scratch plus 256 KiB/token for chat KV and 10% of the device. The
/// server's minimum (if present) is a floor, not another copy of the weights.
fn estimate(row: &CatalogModel, capability: Capability, configured: Option<usize>) -> Option<f64> {
    let minimum = row
        .min_resident_gb
        .filter(|v| positive(*v))
        .unwrap_or_default();
    let context = if capability == Capability::TextGeneration {
        chat_context(row, configured)
    } else {
        0
    };
    row.size_gb
        .filter(|v| positive(*v))
        .map(|size| (size + 1. + context as f64 / 4096.).max(minimum))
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
    let Some(target) = &report.target else {
        return Fit::WrongDevice;
    };
    let required = estimate(row, capability, configured);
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
        if let Some(need) = required.or(row.min_resident_gb)
            && need > total * 0.9
        {
            tracing::debug!(
                model = %row.id,
                backend = target.backend,
                estimated_gib = need,
                budget_gib = total * 0.9,
                "Capacity estimate exceeded before load; reduce context or choose another device"
            );
            return Fit::Insufficient;
        }
        if required.is_none() {
            result = Fit::Unknown;
        } else if result == Fit::WrongDevice {
            result = Fit::Estimated;
        }
    }
    result
}
