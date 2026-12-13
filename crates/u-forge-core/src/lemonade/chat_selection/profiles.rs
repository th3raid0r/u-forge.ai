//! Ordinary chat preferences. These are catalog choices, not admitted routes.

use super::{ChatPhase, recommend_chat};
use crate::{
    AppConfig, ChatConfig, ChatDevice,
    lemonade::{
        Capability, LemonadeServerCatalog, ModelSelector, selector::is_gpu_backend,
        topology::DeviceKind,
    },
    routing_policy::{
        EligibleRoute, ManualRoutingPreference, RouteClass, RouteDecision, RoutePreferences,
        RoutingRole, resolve_route,
    },
};

/// Keep the evidence identity for revalidation even though only device and
/// model are written to the profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatProfile {
    pub class: RouteClass,
    pub model: String,
    recipe: String,
    backend: String,
    checkpoint: String,
}

impl ChatProfile {
    pub fn device(&self) -> ChatDevice {
        match self.class {
            RouteClass::Cpu => ChatDevice::Cpu,
            RouteClass::Npu => ChatDevice::Npu,
            RouteClass::Gpu | RouteClass::GpuWithXdna => ChatDevice::Gpu,
        }
    }
}

#[derive(Default)]
pub struct ChatProfiles(Vec<ChatProfile>);

impl ChatProfiles {
    pub fn from_catalog(catalog: &LemonadeServerCatalog, config: &AppConfig) -> Self {
        // A refresh can be the first successful system-info observation.
        // Match startup's one-time GPU policy for both preview and Save
        // without initializing the draft or persisting anything here.
        let mut effective = config.clone();
        effective.initialize_hardware_profile(catalog);
        let selector = ModelSelector::new(catalog, &effective.models, &effective.embedding);
        let topology = catalog.topology();
        let mut profiles = Vec::new();
        // Resolve both ways, as at startup. An installed GPU must not hide
        // a GGUF's explicit CPU option, nor imply the CPU engine exists.
        for device in [ChatDevice::Auto, ChatDevice::Cpu] {
            for model in selector.chat_picker_models(&device) {
                let (class, backend) = match (model.recipe.as_str(), model.backend.as_deref()) {
                    ("llamacpp", Some("cpu")) => (RouteClass::Cpu, "cpu"),
                    ("llamacpp", Some(gpu)) if is_gpu_backend(Some(gpu)) => (RouteClass::Gpu, gpu),
                    ("flm", _) => (RouteClass::Npu, "npu"),
                    (recipe, _) => {
                        let Some(backend) = super::amd_chat_backend(recipe) else {
                            continue;
                        };
                        let class = if recipe == "gufo" {
                            RouteClass::GpuWithXdna
                        } else {
                            RouteClass::Gpu
                        };
                        (class, backend)
                    }
                };
                if (device == ChatDevice::Cpu) != (class == RouteClass::Cpu)
                    || model.model_id.trim().is_empty()
                    || catalog
                        .models
                        .iter()
                        .filter(|m| m.id == model.model_id)
                        .count()
                        != 1
                {
                    continue;
                }
                let report = topology.assess(&model.model_id, Capability::TextGeneration, backend);
                // Topology accepts optional updates, never required ones.
                // Only assess the backend the picker actually resolved above:
                // optional CPU updates cannot force GGUF off an installed GPU.
                if !report.eligible_for_serial() {
                    continue;
                }
                // A multi-device backend can match just the host CPU. Require
                // evidence for the class we actually offer, not any match.
                let Some(target) = report.target else {
                    continue;
                };
                if !target.candidate_devices.iter().any(|d| match class {
                    RouteClass::Cpu => d.kind == DeviceKind::Cpu,
                    RouteClass::Npu => d.kind == DeviceKind::XdnaNpu,
                    RouteClass::Gpu | RouteClass::GpuWithXdna => matches!(
                        d.kind,
                        DeviceKind::AmdGpu | DeviceKind::NvidiaGpu | DeviceKind::MetalGpu
                    ),
                }) {
                    continue;
                }
                let profile = ChatProfile {
                    class,
                    model: model.model_id,
                    recipe: model.recipe,
                    backend: backend.to_owned(),
                    checkpoint: model.checkpoint,
                };
                if !profiles.contains(&profile) {
                    profiles.push(profile);
                }
            }
        }
        let preferred = recommend_chat(catalog, ChatPhase::Activation, &ChatDevice::Gpu, None);
        profiles.sort_by_key(|profile| Some(profile.model.as_str()) != preferred.model);
        Self(profiles)
    }

    pub fn choices(&self) -> &[ChatProfile] {
        &self.0
    }

    /// Compare devices independently of the current preference. Keep an
    /// eligible per-device pin first, then use the selector's model order.
    pub fn recommend(
        &self,
        mode: ManualRoutingPreference,
        chat: &ChatConfig,
    ) -> Option<&ChatProfile> {
        let mut candidates = Vec::new();
        for (device, key, pin) in [
            (ChatDevice::Gpu, "gpu", &chat.gpu.model),
            (ChatDevice::Npu, "npu", &chat.npu.model),
            (ChatDevice::Cpu, "cpu", &chat.cpu.model),
        ] {
            if let Some(profile) = self
                .0
                .iter()
                .filter(|p| p.device() == device)
                .min_by_key(|p| Some(&p.model) != pin.as_ref())
            {
                candidates.push(EligibleRoute {
                    target_id: key,
                    model_id: &profile.model,
                    class: profile.class,
                });
            }
        }
        match resolve_route(
            Some(mode),
            RoutingRole::Chat,
            RoutePreferences::default(),
            &candidates,
        )
        .decision
        {
            RouteDecision::Selected { target, .. } => self
                .0
                .iter()
                .find(|p| p.class == target.class && p.model == target.model_id),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
