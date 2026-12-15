//! Evidence from the serving Lemonade catalog, not from the client host.
//!
//! Physical inventory and possible placement are descriptive. Only an admission
//! claim can authorize overlap. Catalog estimates remain exclusive; resident
//! bindings require independent worker and material memory evidence.

use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::Value;

use super::{
    Capability, LemonadeConnection, LemonadeOwnership, LemonadeServerCatalog,
    catalog::CatalogModel,
    chat_selection::amd_chat_gpu_supported,
    system_info::{AmdDevices, SystemDeviceInfo},
};

pub use super::catalog::BackendState;
mod binding;
pub use binding::{PlacementProbe, ResidentBinding, WorkerPlacement};

const MAX_SNAPSHOT_AGE: Duration = Duration::from_secs(30);

#[cfg(test)]
#[path = "topology_tests.rs"]
mod tests;

/// The normalized serving API endpoint. Not a host fingerprint: different URLs
/// may be aliases or may point to processes sharing the same host.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServerScope(String);

impl ServerScope {
    pub fn api_base(&self) -> &str {
        &self.0
    }
}

/// A physical memory domain as reported/inferred from serving-host inventory.
/// IDs are scoped to the runtime; do not persist them across service restarts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhysicalFabricId {
    pub server: ServerScope,
    pub memory: MemoryFabric,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MemoryFabric {
    HostRam,
    DedicatedVram(AdapterId),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AdapterId {
    PciBus(String),
    AmdUuid(String),
    NvidiaUuid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeviceKind {
    Cpu,
    AmdGpu,
    NvidiaGpu,
    MetalGpu,
    XdnaNpu,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceInstance {
    HostCpu,
    MetalGpu,
    XdnaNpu,
    Adapter(AdapterId),
    Unidentified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryDevice {
    pub kind: DeviceKind,
    pub instance: DeviceInstance,
    pub family: String,
    pub fabric: Option<PhysicalFabricId>,
}

/// Freshness of the *client's observation*. Upstream caches physical device
/// detection without exposing a timestamp; even `Reported` isn't a live probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InventoryStatus {
    Missing,
    Stale,
    Reported,
}

#[derive(Debug, Clone, Default)]
pub struct TopologyObservation {
    ownership: Option<LemonadeOwnership>,
    snapshot_started_at: Option<Instant>,
    devices: Vec<(DeviceKind, SystemDeviceInfo)>,
}

impl TopologyObservation {
    pub(super) fn same_devices(&self, other: &Self) -> bool {
        self.ownership == other.ownership && self.devices == other.devices
    }

    pub(super) fn from_system_info(raw: &Value, amd: &AmdDevices) -> Self {
        let Some(devices) = raw.get("devices").and_then(Value::as_object) else {
            return Self::default();
        };
        let mut result = Self::default();
        result.devices.extend(
            amd.gpus
                .iter()
                .cloned()
                .map(|gpu| (DeviceKind::AmdGpu, gpu)),
        );
        result.devices.extend(
            amd.npu
                .iter()
                .cloned()
                .map(|npu| (DeviceKind::XdnaNpu, npu)),
        );
        for (key, kind) in [
            ("cpu", DeviceKind::Cpu),
            ("nvidia_gpu", DeviceKind::NvidiaGpu),
            ("metal", DeviceKind::MetalGpu),
        ] {
            if let Some(value) = devices.get(key) {
                let rows = value
                    .as_array()
                    .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
                result.devices.extend(rows.iter().filter_map(|row| {
                    SystemDeviceInfo::deserialize(row)
                        .ok()
                        .map(|device| (kind, device))
                }));
            }
        }
        result
    }

    pub(super) fn with_context(
        mut self,
        ownership: LemonadeOwnership,
        started_at: Instant,
    ) -> Self {
        self.ownership = Some(ownership);
        self.snapshot_started_at = Some(started_at);
        self
    }

    #[cfg(feature = "catalog-fixture")]
    pub fn expire_for_test(&mut self) {
        self.snapshot_started_at = Some(Instant::now() - MAX_SNAPSHOT_AGE - Duration::from_secs(1));
    }

    /// Whether discovery began long enough ago that its catalog evidence
    /// must be refreshed, independently of the presence of inventory rows.
    pub fn is_stale(&self) -> bool {
        self.snapshot_started_at
            .is_some_and(|start| start.elapsed() > MAX_SNAPSHOT_AGE)
    }
}

fn pci_bus_id(value: &str) -> Option<AdapterId> {
    let bytes = value.as_bytes();
    (bytes.len() == 12
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b':',
            10 => *byte == b'.',
            _ => byte.is_ascii_hexdigit(),
        }))
    .then(|| AdapterId::PciBus(value.to_ascii_lowercase()))
}

impl SystemDeviceInfo {
    fn physical_device(
        &self,
        kind: DeviceKind,
        server: &ServerScope,
        apple_silicon: bool,
    ) -> Option<InventoryDevice> {
        if !self.available || self.error.as_ref().is_some_and(|error| !error.is_empty()) {
            return None;
        }
        let assigned_uuid = || {
            self.uuid
                .as_ref()
                .filter(|uuid| uuid.starts_with("GPU-") && uuid.len() > 4)
                .cloned()
        };
        let bus = || self.pci_bus_id.as_deref().and_then(pci_bus_id);
        let instance = match kind {
            DeviceKind::Cpu => DeviceInstance::HostCpu,
            DeviceKind::MetalGpu => DeviceInstance::MetalGpu,
            DeviceKind::XdnaNpu if self.is_xdna() => DeviceInstance::XdnaNpu,
            DeviceKind::XdnaNpu => return None,
            DeviceKind::AmdGpu => bus()
                .or_else(|| assigned_uuid().map(AdapterId::AmdUuid))
                .map_or(DeviceInstance::Unidentified, DeviceInstance::Adapter),
            DeviceKind::NvidiaGpu => bus()
                .or_else(|| assigned_uuid().map(AdapterId::NvidiaUuid))
                .map_or(DeviceInstance::Unidentified, DeviceInstance::Adapter),
        };
        let memory = match (kind, &instance, self.integrated) {
            (DeviceKind::Cpu | DeviceKind::XdnaNpu, _, _)
            | (DeviceKind::AmdGpu, _, Some(true)) => Some(MemoryFabric::HostRam),
            (DeviceKind::MetalGpu, _, _) if apple_silicon => Some(MemoryFabric::HostRam),
            (DeviceKind::AmdGpu, DeviceInstance::Adapter(id), Some(false))
            // The pinned API's NVIDIA inventory reports discrete adapters.
            | (DeviceKind::NvidiaGpu, DeviceInstance::Adapter(id), None | Some(false)) => {
                Some(MemoryFabric::DedicatedVram(id.clone()))
            }
            _ => None,
        };
        Some(InventoryDevice {
            kind,
            instance,
            family: self.family.clone(),
            fabric: memory.map(|memory| PhysicalFabricId {
                server: server.clone(),
                memory,
            }),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingLimitation {
    /// Device selection can affect load, but inference only addresses a model
    /// name; the router replaces rather than adds a changed same-name instance.
    ModelNameRouting,
    UnverifiedServerContract,
    UnknownPlacement,
    UnverifiedResidency,
    AmbiguousRegistration,
    VerifiedResident,
}

/// Never a grant of concurrency. Includes host RAM for possible CPU offload,
/// staging, or fallback even when an accelerator has dedicated memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectivePlacement {
    pub possible_fabrics: BTreeSet<PhysicalFabricId>,
    pub evidence: PlacementEvidence,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlacementEvidence {
    #[default]
    Unknown,
    /// Derived from compatible inventory; no effective memory trace.
    InventoryEstimate,
    /// Backend classes match inventory, but compatibility of individual
    /// accelerator adapters is not established.
    DeviceClassOnly,
    /// Candidates include an unidentifiable device or unknown memory type.
    IncompleteInventory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FabricClaim {
    Resident(std::sync::Arc<ResidentBinding>),
    /// The whole set of fabrics that may be on the serving host, including
    /// unobserved ones.
    ServerExclusive {
        server: ServerScope,
        limitation: BindingLimitation,
    },
}

impl FabricClaim {
    /// Before catalog discovery, the normalized route is known but binding is not.
    pub(super) fn for_connection(connection: &LemonadeConnection) -> Self {
        Self::ServerExclusive {
            server: ServerScope(connection.api_base().to_owned()),
            limitation: BindingLimitation::UnverifiedServerContract,
        }
    }

    pub fn server(&self) -> &ServerScope {
        match self {
            Self::Resident(binding) => binding.server(),
            Self::ServerExclusive { server, .. } => server,
        }
    }
    pub fn limitation(&self) -> BindingLimitation {
        match self {
            Self::Resident(_) => BindingLimitation::VerifiedResident,
            Self::ServerExclusive { limitation, .. } => *limitation,
        }
    }

    /// Distinct endpoints do not establish disjoint hosts.
    pub fn conflicts_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Resident(a), Self::Resident(b)) => a.conflicts(b),
            _ => true,
        }
    }

    /// An exclusive claim also blocks any specific pool that may be on this
    /// host; it is not a separate "unknown" fabric ID. Distinct endpoints
    /// cannot prove the fabric is on a different host.
    pub fn conflicts_with_fabric(&self, other: &PhysicalFabricId) -> bool {
        match self {
            Self::Resident(binding) => {
                binding.server() != &other.server || binding.fabrics().contains(other)
            }
            _ => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionTarget<'a> {
    pub recipe: &'a str,
    pub backend: &'a str,
    /// Simultaneous requirements beyond the backend's advertised alternatives.
    pub required_devices: &'static [DeviceKind],
    /// Available inventory matching the advertised classes and known recipe
    /// restrictions, not confirmed compatible or bound instances.
    pub candidate_devices: Vec<InventoryDevice>,
    pub placement: EffectivePlacement,
    /// Health's model-name-scoped, coarse device string and load selector, not
    /// an instance handle or a report of weight/KV/scratch memory placement.
    pub resident_profile: Option<ResidentPlacement<'a>>,
    pub claim: FabricClaim,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResidentPlacement<'a> {
    pub device_classes: &'a str,
    pub requested_device_selector: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ineligibility {
    ModelNotListed,
    CapabilityNotAdvertised,
    WeightsNotDownloaded,
    BackendNotInstalled,
    NoMatchingBackendDevices,
    MissingRequiredDevice(DeviceKind),
}

#[derive(Debug, Clone)]
pub struct TargetEligibility<'a> {
    pub target: Option<ExecutionTarget<'a>>,
    pub downloaded: Option<bool>,
    pub backend_state: BackendState,
    pub reasons: Vec<Ineligibility>,
}

impl TargetEligibility<'_> {
    /// Catalog-level eligibility for serial use, not a guarantee that load
    /// succeeds or that an embedding matches a particular stored vector space.
    pub fn eligible_for_serial(&self) -> bool {
        self.reasons.is_empty()
    }

    /// A multi-device backend may match only the host CPU. Require evidence
    /// for the actual class offered, not just any supported device.
    pub(crate) fn confirms_class(&self, class: crate::routing_policy::RouteClass) -> bool {
        self.eligible_for_serial() && self.has_device_class(class)
    }

    /// Permission to acquire weights, never evidence of serving readiness.
    pub fn can_provision(&self, class: crate::routing_policy::RouteClass) -> bool {
        self.backend_state.is_setup_candidate()
            && self.reasons.iter().all(|r| {
                matches!(
                    r,
                    Ineligibility::WeightsNotDownloaded | Ineligibility::BackendNotInstalled
                )
            })
            && self.has_device_class(class)
    }

    fn has_device_class(&self, class: crate::routing_policy::RouteClass) -> bool {
        use crate::routing_policy::RouteClass;
        self.target.as_ref().is_some_and(|target| {
            target.candidate_devices.iter().any(|d| match class {
                RouteClass::Cpu => d.kind == DeviceKind::Cpu,
                RouteClass::Npu => d.kind == DeviceKind::XdnaNpu,
                RouteClass::Gpu | RouteClass::GpuWithXdna => matches!(
                    d.kind,
                    DeviceKind::AmdGpu | DeviceKind::NvidiaGpu | DeviceKind::MetalGpu
                ),
            })
        })
    }
}

/// Pure read-only view over one catalog. No OS probes and no additional HTTP.
pub struct LemonadeTopology<'a> {
    catalog: &'a LemonadeServerCatalog,
}

impl<'a> LemonadeTopology<'a> {
    pub(super) fn new(catalog: &'a LemonadeServerCatalog) -> Self {
        Self { catalog }
    }

    pub fn server(&self) -> ServerScope {
        ServerScope(self.catalog.base_url.clone())
    }

    pub fn ownership(&self) -> Option<LemonadeOwnership> {
        self.catalog.topology_observation.ownership
    }

    /// Client monotonic start of discovery, before any of the HTTP requests.
    /// Compare observations on the same connection, not response arrival times.
    pub fn snapshot_started_at(&self) -> Option<Instant> {
        self.catalog.topology_observation.snapshot_started_at
    }

    pub fn inventory_status(&self) -> InventoryStatus {
        let observation = &self.catalog.topology_observation;
        if observation.devices.is_empty() {
            InventoryStatus::Missing
        } else if observation.is_stale() {
            InventoryStatus::Stale
        } else {
            InventoryStatus::Reported
        }
    }

    pub fn devices(&self) -> Vec<InventoryDevice> {
        self.device_inventory().map(|(device, _)| device).collect()
    }

    /// Fresh catalog inventory with the original per-device capacity report.
    /// Reported VRAM is not a free-memory measurement or proof of placement.
    pub fn device_inventory(&self) -> impl Iterator<Item = (InventoryDevice, &SystemDeviceInfo)> {
        let fresh = self.inventory_status() == InventoryStatus::Reported;
        let server = self.server();
        let reported = &self.catalog.topology_observation.devices;
        let apple_silicon = reported
            .iter()
            .any(|(kind, cpu)| *kind == DeviceKind::Cpu && cpu.available && cpu.family == "arm64");
        reported
            .iter()
            .filter(move |_| fresh)
            .filter_map(move |(kind, info)| {
                info.physical_device(*kind, &server, apple_silicon)
                    .map(|device| (device, info))
            })
    }

    pub fn exclusive_claim(&self) -> FabricClaim {
        let limitation = if self.catalog.server_version.as_deref() == Some("2026.50.10") {
            BindingLimitation::ModelNameRouting
        } else {
            BindingLimitation::UnverifiedServerContract
        };
        FabricClaim::ServerExclusive {
            server: self.server(),
            limitation,
        }
    }

    /// Explain one exact model/capability/backend candidate. This does not
    /// select a preferred device or load anything on the serving runtime.
    pub fn assess(
        &self,
        model_id: &str,
        capability: Capability,
        backend: &'a str,
    ) -> TargetEligibility<'a> {
        let Some(model) = self
            .catalog
            .models
            .iter()
            .find(|model| model.id == model_id)
        else {
            return TargetEligibility {
                target: None,
                downloaded: None,
                backend_state: BackendState::Missing,
                reasons: vec![Ineligibility::ModelNotListed],
            };
        };
        let advertised = self
            .catalog
            .backends
            .iter()
            .find(|entry| entry.recipe == model.recipe && entry.backend == backend);
        let state = match advertised {
            None => BackendState::Missing,
            Some(_) if self.catalog.topology_observation.is_stale() => BackendState::Stale,
            Some(backend) => backend.lifecycle_state(),
        };
        let mut reasons = Vec::new();
        if !supports(model, capability) {
            reasons.push(Ineligibility::CapabilityNotAdvertised);
        }
        if !model.downloaded {
            reasons.push(Ineligibility::WeightsNotDownloaded);
        }
        if !state.is_ready() {
            reasons.push(Ineligibility::BackendNotInstalled);
        }

        let required_devices: &[_] = if model.recipe == "gufo" {
            &[DeviceKind::AmdGpu, DeviceKind::XdnaNpu]
        } else {
            &[]
        };
        let amd_chat = matches!(model.recipe.as_str(), "gufo" | "loom");
        let mut has_backend_device = false;
        let devices: Vec<_> = self
            .device_inventory()
            .filter_map(|(device, info)| {
                let kind = device.kind;
                let supported = (!amd_chat
                    || (kind == DeviceKind::AmdGpu && amd_chat_gpu_supported(&model.recipe, info)))
                    && advertised.is_some_and(|entry| {
                        entry.devices.iter().any(|key| match (kind, key.as_str()) {
                            (DeviceKind::AmdGpu, "amd_igpu") => info.integrated == Some(true),
                            (DeviceKind::Cpu, "cpu")
                            | (DeviceKind::AmdGpu, "amd_gpu")
                            | (DeviceKind::NvidiaGpu, "nvidia_gpu")
                            | (DeviceKind::MetalGpu, "metal")
                            | (DeviceKind::XdnaNpu, "amd_npu") => true,
                            _ => false,
                        })
                    });
                has_backend_device |= supported;
                // Gufo requires an XDNA device in addition to the supported
                // AMD GPU it advertises; the NPU need not advertise FLM.
                let gufo_npu = model.recipe == "gufo" && kind == DeviceKind::XdnaNpu;
                (supported || gufo_npu).then_some(device)
            })
            .collect();
        if !has_backend_device {
            reasons.push(Ineligibility::NoMatchingBackendDevices);
        }
        for &kind in required_devices {
            if !devices.iter().any(|device| device.kind == kind) {
                reasons.push(Ineligibility::MissingRequiredDevice(kind));
            }
        }

        let claim = self.exclusive_claim();
        let placement = if devices.is_empty() {
            EffectivePlacement::default()
        } else {
            let mut fabrics: BTreeSet<_> = devices
                .iter()
                .filter_map(|device| device.fabric.clone())
                .collect();
            fabrics.insert(PhysicalFabricId {
                server: claim.server().clone(),
                memory: MemoryFabric::HostRam,
            });
            let evidence = if devices.iter().any(|device| device.fabric.is_none()) {
                PlacementEvidence::IncompleteInventory
            } else if !amd_chat && devices.iter().any(|device| device.kind != DeviceKind::Cpu) {
                PlacementEvidence::DeviceClassOnly
            } else {
                PlacementEvidence::InventoryEstimate
            };
            EffectivePlacement {
                possible_fabrics: fabrics,
                evidence,
            }
        };

        TargetEligibility {
            target: Some(ExecutionTarget {
                recipe: &model.recipe,
                backend,
                required_devices,
                candidate_devices: devices,
                placement,
                resident_profile: self.resident_placement(model, backend),
                claim,
            }),
            downloaded: Some(model.downloaded),
            backend_state: state,
            reasons,
        }
    }

    fn resident_placement(
        &self,
        model: &CatalogModel,
        backend: &str,
    ) -> Option<ResidentPlacement<'a>> {
        if self.catalog.topology_observation.is_stale() {
            return None;
        }
        let mut loaded = self
            .catalog
            .loaded
            .iter()
            .filter(|resident| resident.model_name == model.id);
        let resident = loaded.next()?;
        if loaded.next().is_some() || resident.recipe != model.recipe {
            return None;
        }
        let backend_confirmed = match resident.recipe.as_str() {
            "gufo" => backend == "rocm",
            "flm" => backend == "npu",
            "loom" => backend == "hrx",
            recipe => {
                resident
                    .recipe_options
                    .get(format!("{recipe}_backend"))
                    .and_then(Value::as_str)
                    == Some(backend)
            }
        };
        backend_confirmed.then(|| ResidentPlacement {
            device_classes: &resident.device,
            requested_device_selector: resident
                .recipe_options
                .get(format!("{}_device", resident.recipe))
                .and_then(Value::as_str),
        })
    }
}

pub(super) fn supports(model: &CatalogModel, capability: Capability) -> bool {
    let has = |label: &str| model.labels.contains(label);
    match capability {
        Capability::Embedding => has("embeddings"),
        Capability::Transcription => model.supports_transcription(),
        Capability::TextGeneration => has("chat"),
        Capability::TextToSpeech => has("tts") || model.recipe == "kokoro",
        Capability::Reranking => has("reranking"),
    }
}
