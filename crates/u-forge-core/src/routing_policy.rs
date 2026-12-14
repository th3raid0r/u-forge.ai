//! Manual route preference. No runtime, placement, or admission decisions.

use serde::{Deserialize, Serialize};

use crate::{ChatDevice, lemonade::chat_selection::GUFO};

/// A manual opt-in. Absence means legacy routing, not `Performance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualRoutingPreference {
    Performance,
    PowerSaver,
}

impl ManualRoutingPreference {
    /// Automatic default, not a veto of an exact GPU selection. This
    /// cannot grant eligibility; rank verified targets with resolve_route.
    pub fn defers_gpu(self) -> bool {
        self == Self::PowerSaver
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Performance => "Performance",
            Self::PowerSaver => "Power saver",
        }
    }
}

/// Policy-facing execution class attested by the caller. Not a physical
/// placement, backend label, or memory-fabric claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteClass {
    Cpu,
    Npu,
    Gpu,
    GpuWithXdna,
}

impl RouteClass {
    pub fn execution_target(self) -> crate::config::ExecutionTarget {
        use crate::config::ExecutionTarget;
        match self {
            Self::Gpu | Self::GpuWithXdna => ExecutionTarget::Gpu,
            Self::Cpu => ExecutionTarget::Cpu,
            Self::Npu => ExecutionTarget::Npu,
        }
    }

    fn uses_gpu(self) -> bool {
        matches!(self, Self::Gpu | Self::GpuWithXdna)
    }

    fn matches_device(self, device: &ChatDevice) -> bool {
        match device {
            ChatDevice::Auto => true,
            ChatDevice::Cpu => self == Self::Cpu,
            ChatDevice::Npu => self == Self::Npu,
            ChatDevice::Gpu => self.uses_gpu(),
        }
    }
}

/// The operation whose targets are being ranked. HQ read and write decisions
/// stay distinct; neither role identifies or changes an embedding space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingRole {
    Chat,
    Ordinary,
    HqEmbeddingWrite,
    HqEmbeddingQuery,
}

/// A candidate already eligible for this exact operation. The caller must
/// exclude disabled devices/models, unavailable or unpermitted runtime routes,
/// and targets incompatible with the operation's stored embedding space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EligibleRoute<'a> {
    /// Unique, stable selection key within the operation (not a placement ID).
    pub target_id: &'a str,
    pub model_id: &'a str,
    pub class: RouteClass,
}

/// User constraints are separate from mode ranking. Use `Auto` when this
/// operation has no explicit device preference. Neither can restore a target
/// excluded by eligibility, and the resolver never rewrites saved choices.
#[derive(Debug, Clone, Copy, Default)]
pub struct RoutePreferences<'a> {
    pub device: Option<&'a ChatDevice>,
    pub model_pin: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinStatus {
    Unrequested,
    Honored,
    Ineligible,
    ConflictsWithPreferredDevice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceStatus {
    Auto,
    Honored,
    Ineligible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionReason {
    ExplicitPin,
    PreferredDevice,
    EligibleAutoGufo,
    PreferredClass,
    /// No higher-ranked class was eligible. CPU here is normal, not degraded.
    CompatibleFallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaverDeferral {
    /// Only GPU-backed candidates were eligible for this operation.
    NoOrdinarySaverRoute,
    /// An otherwise honored pin or device preference would use the GPU.
    /// Only one constraint was provided, so there is no exact consent.
    ExplicitGpuRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteDecision<'a> {
    Legacy,
    Selected {
        target: EligibleRoute<'a>,
        reason: SelectionReason,
    },
    NoEligibleRoute,
    /// No permission to activate GPU work. Not a lane compatibility error or
    /// a request to remove or rebuild vectors.
    Deferred {
        role: RoutingRole,
        reason: SaverDeferral,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteResolution<'a> {
    pub decision: RouteDecision<'a>,
    /// Pin and device statuses describe pre-Saver eligibility. Only a
    /// `Selected` decision gives a preferred route.
    pub pin: PinStatus,
    pub device: DeviceStatus,
}

/// Rank one operation's eligible targets. This is not an admission grant or a
/// load directive. The caller owns eligibility diagnostics, activation, and
/// safe policy transitions. A missing preference leaves legacy selection alone.
/// Same-rank candidates are ordered by their stable target ID, not input order.
pub fn resolve_route<'a>(
    mode: Option<ManualRoutingPreference>,
    role: RoutingRole,
    preferences: RoutePreferences<'_>,
    eligible: &[EligibleRoute<'a>],
) -> RouteResolution<'a> {
    let Some(mode) = mode else {
        return RouteResolution {
            decision: RouteDecision::Legacy,
            pin: PinStatus::Unrequested,
            device: DeviceStatus::Auto,
        };
    };
    let requested_device = preferences
        .device
        .filter(|device| **device != ChatDevice::Auto);
    let on_requested_device = |target: &EligibleRoute<'_>| {
        requested_device.is_none_or(|device| target.class.matches_device(device))
    };
    let matches_pin = |target: &EligibleRoute<'_>| preferences.model_pin == Some(target.model_id);
    let device_available = requested_device.is_some() && eligible.iter().any(on_requested_device);
    let pin_available = eligible.iter().any(matches_pin);
    // A model plus a non-Auto device is an exact request. Neither half
    // alone authorizes a GPU override, nor may either half be substituted.
    let exact = requested_device.is_some() && preferences.model_pin.is_some();
    let honor_pin = pin_available
        && (!exact
            || eligible
                .iter()
                .any(|route| on_requested_device(route) && matches_pin(route)));
    let pin = match preferences.model_pin {
        None => PinStatus::Unrequested,
        Some(_) if honor_pin => PinStatus::Honored,
        Some(_) if pin_available => PinStatus::ConflictsWithPreferredDevice,
        Some(_) => PinStatus::Ineligible,
    };
    let device = match requested_device {
        None => DeviceStatus::Auto,
        Some(_) if device_available => DeviceStatus::Honored,
        Some(_) => DeviceStatus::Ineligible,
    };

    let saver = mode.defers_gpu();
    let mut excluded_gpu = false;
    let gufo_auto = !saver
        && role == RoutingRole::Chat
        && requested_device.is_none()
        && preferences.model_pin.is_none();
    let selected = eligible
        .iter()
        .filter(|target| {
            on_requested_device(target) && (!(honor_pin || exact) || matches_pin(target))
        })
        .filter_map(|target| {
            let rank = match (mode, target.class) {
                (ManualRoutingPreference::Performance, RouteClass::GpuWithXdna)
                    if gufo_auto && target.model_id == GUFO =>
                {
                    0
                }
                (
                    ManualRoutingPreference::Performance,
                    RouteClass::Gpu | RouteClass::GpuWithXdna,
                )
                | (ManualRoutingPreference::PowerSaver, RouteClass::Npu) => 1,
                (ManualRoutingPreference::Performance, RouteClass::Npu)
                | (ManualRoutingPreference::PowerSaver, RouteClass::Cpu) => 2,
                (ManualRoutingPreference::Performance, RouteClass::Cpu) => 3,
                (
                    ManualRoutingPreference::PowerSaver,
                    RouteClass::Gpu | RouteClass::GpuWithXdna,
                ) if exact => 1,
                (
                    ManualRoutingPreference::PowerSaver,
                    RouteClass::Gpu | RouteClass::GpuWithXdna,
                ) => {
                    excluded_gpu = true;
                    return None;
                }
            };
            Some((rank, target))
        })
        .min_by_key(|(rank, target)| (*rank, target.target_id));
    let decision = match selected {
        Some((rank, target)) => RouteDecision::Selected {
            target: *target,
            reason: if honor_pin {
                SelectionReason::ExplicitPin
            } else if device_available {
                SelectionReason::PreferredDevice
            } else {
                match rank {
                    0 => SelectionReason::EligibleAutoGufo,
                    1 => SelectionReason::PreferredClass,
                    _ => SelectionReason::CompatibleFallback,
                }
            },
        },
        None if excluded_gpu => RouteDecision::Deferred {
            role,
            reason: if honor_pin || device_available {
                SaverDeferral::ExplicitGpuRequest
            } else {
                SaverDeferral::NoOrdinarySaverRoute
            },
        },
        None => RouteDecision::NoEligibleRoute,
    };
    RouteResolution {
        decision,
        pin,
        device,
    }
}

#[cfg(test)]
#[path = "routing_policy_tests.rs"]
mod tests;
