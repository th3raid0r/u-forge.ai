//! AMD chat defaults. Discovery and recommendation never install or load anything.

use super::{
    catalog::{BackendState, CatalogModel, LemonadeServerCatalog},
    system_info::SystemDeviceInfo,
};
use crate::ChatDevice;

mod profiles;
pub use profiles::{ChatProfile, ChatProfiles, ChatSelection};

pub(crate) const GUFO: &str = "Qwen4-35B-A3B-Gufo";
const LOOM: &str = "gemma-4-E4B-it-Loom";

/// Recipe-level compatibility before Setup resolves a specific backend.
pub fn recipe_supports_device(recipe: &str, device: &ChatDevice) -> bool {
    match device {
        ChatDevice::Auto => true,
        ChatDevice::Cpu => recipe == "llamacpp",
        ChatDevice::Gpu => matches!(recipe, "llamacpp" | "gufo" | "loom"),
        ChatDevice::Npu => recipe == "flm",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ChatPhase {
    Setup,
    Activation,
}

/// The pinned AMD chat engines have narrower hardware support than the
/// generic device class advertised in `/system-info`.
pub(super) fn amd_chat_gpu_supported(recipe: &str, gpu: &SystemDeviceInfo) -> bool {
    if !gpu.available {
        return false;
    }
    if gpu.family == "gfx1151" {
        return matches!(recipe, "gufo" | "loom");
    }
    // The backend support table groups Navi 48 under gfx120X; the tagged
    // Loom loader has no bundle for gfx1200 or GPUs with under 14 GiB.
    recipe == "loom"
        && gpu.vram_gb.is_some_and(|gb| gb >= 14.0)
        && (gpu.family == "gfx1201"
            || (gpu.family.eq_ignore_ascii_case("gfx120x")
                && ["9070", "R9700"]
                    .iter()
                    .any(|part| gpu.name.to_ascii_uppercase().contains(part))))
}

fn amd_chat_backend(recipe: &str) -> Option<&'static str> {
    match recipe {
        "gufo" => Some("rocm"),
        "loom" => Some("hrx"),
        _ => None,
    }
}

impl ChatPhase {
    fn accepts_backend(self, state: BackendState) -> bool {
        match self {
            Self::Setup => state.is_setup_candidate(),
            Self::Activation => state.is_ready(),
        }
    }

    /// Keep other recipes on their existing selection paths. For these two
    /// engines the actual GPU family and exact backend must both match.
    /// Gufo also needs XDNA hardware, independently of the FLM backend.
    pub fn amd_recipe_ready(self, catalog: &LemonadeServerCatalog, recipe: &str) -> bool {
        let Some(backend) = amd_chat_backend(recipe) else {
            return true;
        };
        if recipe == "gufo" && !catalog.amd_devices.has_xdna() {
            return false;
        }
        catalog
            .amd_devices
            .gpus
            .iter()
            .any(|gpu| amd_chat_gpu_supported(recipe, gpu))
            && catalog.backends.iter().any(|b| {
                b.recipe == recipe
                    && b.backend == backend
                    && self.accepts_backend(b.lifecycle_state())
            })
    }

    pub fn allows(self, catalog: &LemonadeServerCatalog, model: &CatalogModel) -> bool {
        model.labels.contains("chat")
            && (self == Self::Setup || model.downloaded)
            && self.amd_recipe_ready(catalog, &model.recipe)
    }
}

#[derive(Default)]
pub struct ChatRecommendation {
    pub model: Option<&'static str>,
    pub diagnostic: Option<String>,
}

pub fn recommend_chat(
    catalog: &LemonadeServerCatalog,
    phase: ChatPhase,
    device: &ChatDevice,
    explicit: Option<&str>,
) -> ChatRecommendation {
    let mut result = ChatRecommendation::default();
    if explicit.is_some()
        || !matches!(device, ChatDevice::Auto | ChatDevice::Gpu)
        || !catalog.amd_devices.gpus.iter().any(|g| g.available)
    {
        return result;
    }
    let mut missing = Vec::new();
    for (recipe, id) in [("gufo", GUFO), ("loom", LOOM)] {
        if recipe == "gufo" && !catalog.amd_devices.has_xdna() {
            continue;
        }
        if !phase.amd_recipe_ready(catalog, recipe) {
            missing.push(format!("{recipe} backend unavailable for this GPU"));
        } else if let Some(model) = catalog
            .models
            .iter()
            .find(|m| m.id == id && m.recipe == recipe && m.labels.contains("chat"))
        {
            if phase == ChatPhase::Setup || model.downloaded {
                result.model = Some(id);
                break;
            }
            missing.push(format!("{id} is not downloaded"));
        } else {
            let install_hint = if phase == ChatPhase::Setup
                && recipe == "gufo"
                && catalog.backends.iter().any(|b| {
                    b.recipe == "gufo"
                        && b.backend == "rocm"
                        && b.lifecycle_state() == BackendState::Installable
                }) {
                ". Install gufo:rocm on the Backends page to expose its guest catalog (model download is separate)"
            } else {
                ""
            };
            missing.push(format!("{id} is not in the chat catalog{install_hint}"));
        }
    }
    if !missing.is_empty() {
        result.diagnostic = Some(format!(
            "{}; falling back to {}",
            missing.join("; "),
            result.model.unwrap_or("available chat choices")
        ));
    }
    result
}
