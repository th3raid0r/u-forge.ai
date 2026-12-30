//! A resident is a read-only dispatch candidate, never permission to load.
use super::{
    AdapterId, BindingLimitation as Limit, FabricClaim, MemoryFabric, PhysicalFabricId,
    ServerScope, pci_bus_id,
};
use crate::{
    lemonade::{
        Capability, LemonadeConnection, LemonadeHealth, LemonadeHttpClient, LoadedModelEntry,
        load::local_model,
        runtime::{LoadedProfileKey, health_matches},
    },
    queue::{InferenceError, InferenceResult},
};
use std::{
    collections::BTreeSet,
    sync::{Arc, atomic::Ordering},
};

/// Serving-host evidence, not model metadata. Implementations must identify the
/// *current* worker incarnation (including restarts on the same port), verify
/// capability for this recipe and report **all** material memory traffic.
/// Return None for incomplete, stale or ambiguous measurements. Nonblocking.
pub trait PlacementProbe: Send + Sync {
    fn observe(&self, registration: &str, resident: &LoadedModelEntry) -> Option<WorkerPlacement>;
}

/// Use canonical PCI domain:bus:device.function for dedicated memory; never
/// ordinals or a mixture of PCI and UUID namespaces. Integrated devices can
/// report HostRam. Split routes list every adapter. Include staging/offload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerPlacement {
    pub incarnation: String,
    pub gpu: Vec<MemoryFabric>,
    pub npu: Vec<MemoryFabric>,
    pub host_staging: bool,
}

impl LemonadeConnection {
    // A different authority is not evidence of independence, even for two
    // connections spelling the same route with matching discovery counts.
    pub(in crate::lemonade) fn next_binding_epoch() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    /// Supply trusted local deployment evidence. Stock Lemonade health alone
    /// cannot identify complete physical placement; no probe means exclusive.
    pub fn with_placement_probe(mut self, probe: Arc<dyn PlacementProbe>) -> Self {
        self.discovery = Arc::new(std::sync::atomic::AtomicU64::new(Self::next_binding_epoch()));
        self.placement = Some(probe);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResidentBinding {
    server: ServerScope,
    discovery: u64,
    operation: Capability,
    key: LoadedProfileKey,
    registration: String,
    public: String,
    worker: String,
    backend_url: String,
    options: serde_json::Value,
    // Include the effective window in warm-only revalidation, even when
    // recipe options are unchanged and only the parallel report moves.
    loaded_context: Option<usize>,
    kind: String,
    slots: usize,
    fabrics: BTreeSet<PhysicalFabricId>,
}

impl ResidentBinding {
    pub fn server(&self) -> &ServerScope {
        &self.server
    }
    pub fn fabrics(&self) -> &BTreeSet<PhysicalFabricId> {
        &self.fabrics
    }
    pub fn profile(&self) -> &LoadedProfileKey {
        &self.key
    }

    pub(in crate::lemonade) fn public_name(&self) -> &str {
        &self.public
    }

    pub(in crate::lemonade) fn loaded_context(&self) -> Option<usize> {
        self.loaded_context
    }

    pub fn registration(&self) -> &str {
        &self.registration
    }

    pub(super) fn conflicts(&self, other: &Self) -> bool {
        self.server != other.server
            || self.discovery != other.discovery
            || self.registration == other.registration
            || self.public == other.public
            || self.worker == other.worker
            || self.backend_url == other.backend_url
            || (self.kind == other.kind
                && (self.slots.min(other.slots) < 2
                    || (self.key.recipe == "flm" && other.key.recipe == "flm")))
            || !self.fabrics.is_disjoint(&other.fabrics)
    }

    /// Check again *after* queue wait. Never repair a stale partial grant by
    /// activating anything; a retry must go back through ordinary admission.
    pub(crate) async fn verify(&self, client: &LemonadeHttpClient) -> InferenceResult<()> {
        if Self::observe(client, &self.key, self.operation)
            .await
            .as_ref()
            != Ok(self)
        {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "unchanged resident Lemonade worker and placement",
            });
        }
        Ok(())
    }

    async fn observe(
        client: &LemonadeHttpClient,
        key: &LoadedProfileKey,
        operation: Capability,
    ) -> Result<Self, Limit> {
        let connection = client.connection();
        let probe = connection
            .placement
            .as_ref()
            .ok_or(Limit::UnknownPlacement)?;
        let discovery = connection.discovery.load(Ordering::Acquire);
        let kind = match operation {
            Capability::TextGeneration => "llm",
            Capability::Embedding => "embedding",
            Capability::Reranking => "reranking",
            _ => return Err(Limit::UnverifiedServerContract),
        };
        let checkpoint = key
            .checkpoint
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or(Limit::AmbiguousRegistration)?;
        let target = local_model(
            client,
            &key.model_id,
            operation,
            &key.recipe,
            Some(checkpoint),
        )
        .await
        .map_err(|_| Limit::AmbiguousRegistration)?;
        // Do not promote an alias that can be remapped independently of the
        // selected registration (including aliases resolving to one worker).
        if target.names.wire != key.model_id {
            return Err(Limit::AmbiguousRegistration);
        }
        let health = LemonadeHealth::fetch_with_client(client)
            .await
            .map_err(|_| Limit::UnverifiedResidency)?;
        if health.version.as_deref() != Some("2026.52.0") {
            return Err(Limit::UnverifiedServerContract);
        }
        let mut expected = key.clone();
        expected.model_id.clone_from(&target.names.public);
        let rows = &health.all_models_loaded;
        if !health_matches(rows, &expected) {
            return Err(Limit::UnverifiedResidency);
        }
        let row = rows
            .iter()
            .find(|r| r.model_name == expected.model_id)
            .ok_or(Limit::UnverifiedResidency)?;
        let slots = health.max_models.get(kind).copied().unwrap_or(0);
        if row.model_type != kind
            || row.backend_url.trim().is_empty()
            || rows.iter().filter(|r| r.model_type == kind).count() > slots
            || rows
                .iter()
                .filter(|r| r.backend_url == row.backend_url)
                .count()
                != 1
        {
            return Err(Limit::UnverifiedResidency);
        }
        let placement = probe
            .observe(&target.names.release, row)
            .ok_or(Limit::UnknownPlacement)?;
        let server = ServerScope(connection.api_base().to_owned());
        let fabrics = placement.fabrics(&server, row, key)?;
        if discovery != connection.discovery.load(Ordering::Acquire) {
            return Err(Limit::UnverifiedResidency);
        }
        Ok(Self {
            server,
            discovery,
            operation,
            key: key.clone(),
            registration: target.names.release,
            public: target.names.public,
            worker: placement.incarnation,
            backend_url: row.backend_url.clone(),
            options: row.recipe_options.clone(),
            loaded_context: if operation == Capability::TextGeneration {
                row.chat_context()
            } else {
                None
            },
            kind: kind.into(),
            slots,
            fabrics,
        })
    }
}

#[cfg(test)]
mod tests;

impl WorkerPlacement {
    fn fabrics(
        &self,
        server: &ServerScope,
        row: &LoadedModelEntry,
        key: &LoadedProfileKey,
    ) -> Result<BTreeSet<PhysicalFabricId>, Limit> {
        let classes = row.device_classes().ok_or(Limit::UnknownPlacement)?;
        let supported = match key.recipe.as_str() {
            "llamacpp" => match key.backend.as_deref() {
                Some("cpu") => classes.cpu && !classes.gpu && !classes.npu,
                Some("cuda" | "rocm" | "vulkan" | "metal") => classes.gpu && !classes.npu,
                _ => false,
            },
            // Pinned Gufo can label the worker GPU-only. Our route still
            // needs independent positive XDNA evidence from the probe.
            "gufo" => classes.gpu,
            "loom" => classes.gpu,
            "flm" => classes.npu,
            _ => false,
        };
        if !supported
            || self.incarnation.trim().is_empty()
            || classes.gpu == self.gpu.is_empty()
            || (classes.npu || key.recipe == "gufo") == self.npu.is_empty()
        {
            return Err(Limit::UnknownPlacement);
        }
        let mut fabrics = BTreeSet::new();
        for memory in self
            .gpu
            .iter()
            .chain(&self.npu)
            .cloned()
            .chain((classes.cpu || self.host_staging).then_some(MemoryFabric::HostRam))
        {
            let memory = match memory {
                MemoryFabric::HostRam => MemoryFabric::HostRam,
                MemoryFabric::DedicatedVram(AdapterId::PciBus(bus)) => {
                    MemoryFabric::DedicatedVram(pci_bus_id(&bus).ok_or(Limit::UnknownPlacement)?)
                }
                _ => return Err(Limit::UnknownPlacement),
            };
            fabrics.insert(PhysicalFabricId {
                server: server.clone(),
                memory,
            });
        }
        Ok(fabrics)
    }
}

impl FabricClaim {
    pub(in crate::lemonade) async fn resident(
        client: &LemonadeHttpClient,
        key: &LoadedProfileKey,
        operation: Capability,
    ) -> Self {
        match ResidentBinding::observe(client, key, operation).await {
            Ok(binding) => Self::Resident(Arc::new(binding)),
            Err(limitation) => Self::ServerExclusive {
                server: ServerScope(client.connection().api_base().to_owned()),
                limitation,
            },
        }
    }
}
