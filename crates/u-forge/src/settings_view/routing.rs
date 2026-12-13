//! Settings presentation for the attached admitted routing operation.

use gpui::{div, prelude::*, px};
use u_forge_core::{
    routing_activation::{
        ActiveRoute, RoutingControl, RoutingMode, RoutingOperation, RoutingPhase, RoutingStatus,
    },
    routing_policy::{DeviceStatus, PinStatus, RouteClass, SaverDeferral, SelectionReason},
};

use crate::ui::{components::Button, theme::UiTheme};

const CHOICES: [(RoutingMode, &str); 3] = [
    (RoutingMode::Legacy, "settings-routing-legacy"),
    (RoutingMode::Performance, "settings-routing-performance"),
    (RoutingMode::PowerSaver, "settings-routing-saver"),
];

pub(super) fn section(control: &RoutingControl, theme: &UiTheme) -> Option<impl IntoElement> {
    let control = control.clone();
    section_for(control.status(), theme, move |mode| control.request(mode))
}

pub(super) fn section_for(
    status: RoutingStatus,
    theme: &UiTheme,
    request: impl Fn(RoutingMode) + Clone + 'static,
) -> Option<impl IntoElement> {
    if status.phase == RoutingPhase::Detached {
        return None;
    }
    let saved_mode = status.saved_mode();
    let persistent = saved_mode.is_some();
    let buttons = CHOICES.map(|(mode, id)| {
        let request = request.clone();
        let label = if persistent && mode == RoutingMode::Legacy {
            "Remove opt-in on restart"
        } else {
            mode_label(mode)
        };
        div().debug_selector(move || id.to_owned()).child(
            Button::new(id, label)
                .selected(status.requested == mode)
                .disabled(!status.accepts_requests())
                .on_click(move |_, _, _| request(mode)),
        )
    });
    Some(
        div()
            .id("settings-inference-routing")
            .debug_selector(|| "settings-inference-routing".to_owned())
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_2))
            .child(
                div()
                    .text_size(theme.typography.body)
                    .child("Inference routing"),
            )
            .child(div().text_color(theme.colors.text_muted).child(if persistent {
                "Chat only · changes save automatically after active work drains. Both modes select the same verified CPU profile. Removing the opt-in restores ordinary routing only after restart.".to_string()
            } else {
                format!("{} only · changes apply for this session, without Save Settings.", operation_label(status.operation))
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(theme.metrics.space_1))
                    .children(buttons),
            )
            .children(
                status_lines(&status, saved_mode)
                    .into_iter()
                    .map(|line| div().child(line)),
            )
            .child(
                div()
                    .text_color(theme.colors.text_muted)
                    .child("A selected route does not mean the model is loaded or ready."),
            ),
    )
}

fn mode_label(mode: RoutingMode) -> &'static str {
    match mode {
        RoutingMode::Legacy => "Existing preference (Legacy)",
        RoutingMode::Performance => "Performance",
        RoutingMode::PowerSaver => "Power saver",
    }
}

fn operation_label(operation: RoutingOperation) -> &'static str {
    match operation {
        RoutingOperation::Chat => "Chat",
        RoutingOperation::StandardEmbedding => "Standard embeddings",
        RoutingOperation::HqEmbeddingWrite => "Background HQ indexing",
        RoutingOperation::HqEmbeddingQuery => "Foreground HQ search embeddings",
    }
}

pub(super) fn route_label(class: RouteClass) -> &'static str {
    match class {
        RouteClass::Cpu => "CPU",
        RouteClass::Npu => "NPU",
        RouteClass::Gpu => "GPU",
        RouteClass::GpuWithXdna => "GPU + XDNA NPU",
    }
}

fn status_lines(status: &RoutingStatus, saved_mode: Option<RoutingMode>) -> Vec<String> {
    let persistent = saved_mode.is_some();
    let requested = if persistent && status.requested == RoutingMode::Legacy {
        "Remove opt-in on restart"
    } else {
        mode_label(status.requested)
    };
    let mut lines = vec![format!("Requested: {requested}")];
    if saved_mode == Some(RoutingMode::Legacy) {
        lines.push("Saved for restart: ordinary routing (opt-in removed).".into());
    } else if let Some(saved) = saved_mode.filter(|_| status.effective().is_none()) {
        lines.push(format!("Saved for restart: {}.", mode_label(saved)));
    }
    if let Some(effective) = status.effective() {
        if persistent && effective.mode == RoutingMode::Legacy {
            lines.push("Current session: admitted CPU chat.".into());
        } else {
            lines.push(format!("Effective: {}", mode_label(effective.mode)));
        }
        match &effective.route {
            ActiveRoute::Available { target, reason } => {
                lines.push(format!(
                    "Selected route: {} · {}",
                    route_label(target.class),
                    target.model
                ));
                if *reason == Some(SelectionReason::CompatibleFallback) {
                    lines.push(
                        "Using a compatible route; no higher-priority target is eligible.".into(),
                    );
                }
            }
            ActiveRoute::LegacyPerDispatch => {
                lines.push("Legacy chooses an eligible worker for each dispatch.".into());
            }
            ActiveRoute::LegacyNoSelection => {
                lines.push("Route unavailable: Legacy has no eligible selection.".into());
            }
            ActiveRoute::NoEligibleRoute => {
                lines.push("Route unavailable: no eligible target for this operation.".into());
            }
            ActiveRoute::Deferred(reason) => {
                lines.push(match status.operation {
                    RoutingOperation::HqEmbeddingWrite => "Background HQ indexing deferred in Power saver. Existing HQ vectors are kept.",
                    RoutingOperation::HqEmbeddingQuery => "Foreground HQ search embeddings deferred in Power saver. Other eligible search stages can still run.",
                    _ => "This operation is deferred in Power saver.",
                }.into());
                lines.push(match reason {
                    SaverDeferral::NoOrdinarySaverRoute => "Only GPU-backed routes are eligible; Power saver does not start them.",
                    SaverDeferral::ExplicitGpuRequest => "The saved choice requires a GPU and is unchanged; Power saver does not start it.",
                }.into());
            }
        }
        match effective.pin {
            PinStatus::Ineligible => {
                lines.push("The pinned model is not eligible. The saved pin is unchanged.".into())
            }
            PinStatus::ConflictsWithPreferredDevice => lines.push(
                "The pinned model conflicts with the preferred device. The saved pin is unchanged."
                    .into(),
            ),
            PinStatus::Honored | PinStatus::Unrequested => {}
        }
        if effective.device == DeviceStatus::Ineligible {
            lines.push(
                "The preferred device is not eligible. The saved choice is unchanged.".into(),
            );
        }
    } else if let Some(previous) = status.previous() {
        let (mode, route) = if status.phase == RoutingPhase::Draining {
            ("Draining policy", "Draining route")
        } else {
            ("Previous policy", "Previous route")
        };
        let previous_label = if persistent && previous.mode == RoutingMode::Legacy {
            "Admitted CPU chat"
        } else {
            mode_label(previous.mode)
        };
        lines.push(format!("{mode}: {previous_label}"));
        if let ActiveRoute::Available { target, .. } = &previous.route {
            lines.push(format!(
                "{route}: {} · {}",
                route_label(target.class),
                target.model
            ));
        }
    } else {
        lines.push("Effective: no confirmed route policy".into());
    }
    let transition = match status.phase {
        RoutingPhase::Effective | RoutingPhase::Detached => None,
        RoutingPhase::Draining => Some("Waiting for the active batch or stream to finish."),
        RoutingPhase::Pending => Some("Waiting to revalidate and switch routes."),
        RoutingPhase::RevalidationFailed if persistent => Some(
            "Native CPU routing is unavailable. No route will start. Select a mode to retry or restart to requalify.",
        ),
        RoutingPhase::RevalidationFailed => {
            Some("Could not revalidate routing. No route will start. Select a mode to retry.")
        }
        RoutingPhase::RecoveryRequired => {
            Some("Routing is blocked: the serving boundary could not confirm that work ended.")
        }
    };
    lines.extend(transition.map(str::to_owned));
    lines.extend(status.save_error.clone());
    lines
}

#[cfg(test)]
mod tests;
