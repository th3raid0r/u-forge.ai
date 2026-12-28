//! Stateless Settings row builders. No second view, draft or scroll owner.
use super::*;
use crate::startup::StartupMilestone;
use crate::ui::theme::UiTheme;
use gpui::component::{
    Disableable,
    button::{Button, ButtonVariants},
    label::Label,
    tooltip::Tooltip,
};
use gpui::{AnyElement, Entity, canvas, div, prelude::*, px};

fn capture_status(catalog: &LemonadeServerCatalog) -> Option<String> {
    if catalog.base_url.is_empty() {
        return None;
    }
    let policy = &catalog.diagnostics.capture_policy;
    let traces = match (policy.telemetry, policy.captures.as_deref()) {
        (Some(false), None | Some([])) => "off".into(),
        (Some(true), Some([])) => "on (no content listed)".into(),
        (Some(true), None) => "on (content unknown)".into(),
        (Some(true), Some(parts)) => format!("captures {}", parts.join(", ")),
        _ => "unverified".into(),
    };
    let usage = match policy.usage_log {
        Some(true) => "on (content unknown)",
        Some(false) => "off",
        None => "unverified",
    };
    Some(format!(
        "Server report: telemetry {traces} · usage log {usage}"
    ))
}

#[test]
fn service_capture_status_distinguishes_missing_and_independent_reports() {
    use u_forge_core::lemonade::health::CapturePolicy;

    let mut catalog = LemonadeServerCatalog::default();
    assert!(capture_status(&catalog).is_none());
    catalog.base_url = "http://external.invalid/v1".into();
    assert_eq!(
        capture_status(&catalog).unwrap(),
        "Server report: telemetry unverified · usage log unverified"
    );
    catalog.diagnostics.capture_policy = CapturePolicy {
        telemetry: Some(false),
        captures: None,
        usage_log: Some(true),
    };
    assert_eq!(
        capture_status(&catalog).unwrap(),
        "Server report: telemetry off · usage log on (content unknown)"
    );
    catalog.diagnostics.capture_policy = CapturePolicy {
        telemetry: Some(true),
        captures: Some(vec!["inputs", "thinking"]),
        usage_log: Some(false),
    };
    assert_eq!(
        capture_status(&catalog).unwrap(),
        "Server report: telemetry captures inputs, thinking · usage log off"
    );
}

impl SetupPanel {
    pub(crate) fn feedback(&self) -> Option<String> {
        (!self.status.is_empty()).then(|| self.status.clone())
    }

    pub(crate) fn header(
        &self,
        service: &Entity<Self>,
        theme: &UiTheme,
        window: &gpui::Window,
    ) -> AnyElement {
        let recheck = service.clone();
        let offline = service.clone();
        let check = self.managed_connection();
        if check.is_err() {
            // Keep the controls in place while the monitor is inspecting the child.
            window.request_animation_frame();
        }
        let (label, unavailable) = if !matches!(check, Ok(None)) {
            ("Lemonade · Managed", None)
        } else if self.ownership == LemonadeOwnership::External && !self.catalog.base_url.is_empty()
        {
            (
                "Lemonade · External",
                Some(
                    "Management UI and API keys are available only for Lemonade started by u-forge.",
                ),
            )
        } else {
            (
                "Lemonade · Offline",
                Some(
                    "Managed Lemonade is not running. Its management UI and API keys are unavailable.",
                ),
            )
        };
        div()
            .debug_selector(|| "backend-service".into())
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(theme.metrics.space_2))
            .child(Label::new(label).flex_1())
            .when(!self.has_schema, |row| {
                row.child(
                    div().debug_selector(|| "setup-offline".into()).child(
                        Button::new("setup-offline")
                            .label("Continue offline")
                            .on_click(move |_, _, cx| {
                                offline.update(cx, |_, cx| cx.emit(SetupClosed::ContinueOffline))
                            }),
                    ),
                )
            })
            .child(
                div().debug_selector(|| "service-recheck".into()).child(
                    Button::new("service-recheck")
                        .label("Recheck")
                        .on_click(move |_, _, cx| {
                            recheck.update(cx, |_, cx| cx.emit(SetupRecheck))
                        }),
                ),
            )
            .child(match unavailable {
                Some(reason) => Label::new(reason)
                    .w_full()
                    .whitespace_normal()
                    .text_color(theme.colors.text_muted)
                    .into_any_element(),
                None => self.management_row(service, theme),
            })
            .when_some(
                self.chat_diagnostic.clone().filter(|_| !self.has_schema),
                |row, status| row.child(div().w_full().child(status)),
            )
            .when_some(capture_status(&self.catalog), |row, status| {
                row.child(div().w_full().child(status))
            })
            .when_some(self.startup.clone(), |row, startup| {
                row.child(
                    canvas(
                        |_, _, _| {},
                        move |_, (), _, cx| {
                            if startup.milestone(StartupMilestone::SetupFirstPaint)
                                && startup.should_exit_after(StartupMilestone::SetupFirstPaint)
                            {
                                cx.quit();
                            }
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size(px(1.)),
                )
            })
            .into_any_element()
    }

    pub(crate) fn component_control(
        &self,
        service: &Entity<Self>,
        role: SetupRole,
        theme: &UiTheme,
    ) -> AnyElement {
        let component = initial_setup_components()
            .into_iter()
            .find(|c| c.role == role)
            .unwrap();
        let model = self
            .catalog
            .models
            .iter()
            .find(|m| component.matches_model_id(&m.id));
        let observed = match model {
            Some(model) => match SetupChatTarget::listed(&self.catalog, &model.id) {
                Ok(target) => Some(target),
                Err(reason) => return div().child(reason.to_string()).into_any_element(),
            },
            None => None,
        };
        let state = component_state(&self.catalog, &component);
        let enabled = self.roles.includes(role, self.high_quality_embedding);
        let label = component.model_id;
        let hint = if let SetupComponentState::Conflict(reason) = &state {
            Some(reason.clone())
        } else if role == SetupRole::HighQualityEmbedding
            && self.high_quality_embedding
            && self.roles.validate_hq_request(true).is_err()
        {
            Some("Enable a standard lane and choose an HQ device.".into())
        } else if !enabled {
            let config = &self.config;
            let mode = config.chat.mode();
            let reason = match role {
                SetupRole::HighQualityEmbedding if self.high_quality_embedding => {
                    configured_embedding_eligibility(
                        config,
                        EmbeddingTarget::HighQuality,
                        Some(self.ownership),
                    )
                    .llamacpp
                    .err()
                    .map(|reason| reason.label())
                    .unwrap_or("Standard embeddings deferred")
                }
                SetupRole::StandardEmbedding
                    if config.embedding.standard.llamacpp_device == LlamaCppDevice::Gpu
                        && mode.defers_gpu() =>
                {
                    "GPU deferred in Power saver"
                }
                SetupRole::Reranking
                    if config.chat.rerank
                        && config.reranking.llamacpp_device == LlamaCppDevice::Gpu
                        && mode.defers_gpu() =>
                {
                    "GPU deferred in Power saver"
                }
                _ => "Disabled",
            };
            Some(reason.to_owned())
        } else {
            self.component_rows
                .iter()
                .find(|row| row.label.ends_with(label) && !row.backend_ready)
                .map(|row| row.status.clone())
        };
        let cached = state == SetupComponentState::Ready;
        let target = CacheTarget::Component(component, observed);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_1))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.metrics.space_2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if cached {
                                theme.colors.text
                            } else {
                                theme.colors.text_muted
                            })
                            .child(label),
                    )
                    .when(!matches!(state, SetupComponentState::Conflict(_)), |row| {
                        row.child(self.cache_control(
                            service,
                            format!("cache-{role:?}"),
                            target,
                            cached,
                            theme,
                        ))
                    }),
            )
            .when_some(hint, |row, hint| {
                row.child(
                    div()
                        .text_size(theme.typography.caption)
                        .text_color(theme.colors.text_muted)
                        .child(hint),
                )
            })
            .into_any_element()
    }

    pub(crate) fn cache_control(
        &self,
        service: &Entity<Self>,
        id: String,
        target: CacheTarget,
        cached: bool,
        theme: &UiTheme,
    ) -> AnyElement {
        let name = target.name().to_owned();
        let job_id = format!("model:{name}");
        let job = self.downloads.iter().find(|j| j.id == job_id);
        let retry = job.is_some_and(DownloadJob::retryable);
        let show_retry = retry || self.failed_target.as_ref() == Some(&name);
        let active = self.progress.get(&name);
        let pending = self.manual_target.as_ref() == Some(&name);
        let wrapper = div()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme.metrics.space_1));
        let hit = div().flex_none().debug_selector({
            let id = id.clone();
            move || id.clone()
        });
        if cached {
            return wrapper
                .child(
                    hit.child(
                        Button::new(id)
                            .ghost()
                            .label("Downloaded")
                            .accessibility_label(format!("Downloaded · {name}"))
                            .tooltip(format!("Downloaded · {name}"))
                            .disabled(true),
                    ),
                )
                .into_any_element();
        }
        let service = service.clone();
        if active.is_some() || job.is_some_and(|j| j.allows(DownloadAction::Cancel)) {
            let progress = active
                .cloned()
                .filter(|p| !p.trim().is_empty())
                .or_else(|| job?.progress.map(|p| format!("{p:.0}%")))
                .unwrap_or_else(|| "Downloading…".into());
            return wrapper
                .child(div().max_w(px(120.)).truncate().child(progress))
                .child(
                    hit.child(
                        Button::new(id)
                            .ghost()
                            .label("Cancel")
                            .accessibility_label(format!("Cancel download · {name}"))
                            .tooltip(format!("Cancel download · {name}"))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                service.update(cx, |p, cx| {
                                    p.request_download_operation(
                                        job_id.clone(),
                                        SetupDownloadOperation::Control(DownloadAction::Cancel),
                                        cx,
                                    )
                                });
                            }),
                    ),
                )
                .into_any_element();
        }
        if pending {
            return wrapper.child("Checking…").into_any_element();
        }
        let confirm = self.pending_confirmation.as_ref()
            == Some(&ExternalAction::Cache(target.clone(), retry));
        let action = if confirm {
            "Confirm"
        } else if show_retry {
            "Retry"
        } else {
            "Download"
        };
        wrapper
            .child(
                hit.child(
                    Button::new(id)
                        .ghost()
                        .label(action)
                        .accessibility_label(format!("{action} · {name}"))
                        .tooltip(format!("{action} · {}", target.description()))
                        .disabled(
                            self.busy
                                || self.manual_target.is_some()
                                || self.catalog.base_url.is_empty(),
                        )
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            service.update(cx, |panel, cx| {
                                panel.request_cache(target.clone(), retry, cx)
                            });
                        }),
                ),
            )
            .into_any_element()
    }

    pub(crate) fn engines(
        &self,
        service: &Entity<Self>,
        theme: &UiTheme,
        expert: bool,
        dirty: bool,
    ) -> AnyElement {
        let toggle = service.clone();
        let provision = service.clone();
        let mut section = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_3))
            .child(
                div()
                    .debug_selector(|| "engine-heading".into())
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(Label::new("Engines").text_size(theme.typography.body))
                    .when(expert, |header| header.child(
                        div().debug_selector(|| "install-components".into()).child(
                            Button::new("install-components")
                                .label("Install components")
                                .disabled(self.busy || dirty)
                                .tooltip("Install chat and automatic components for the saved profile. Save pending edits first.")
                                .on_click(move |_, _, cx| provision.update(cx, |p, cx| p.request_setup(cx)))
                        )
                    ))
                    .child(
                        gpui::component::switch::Switch::new("all-engines")
                            .label("Show all engines")
                            .checked(self.show_all_backends)
                            .on_change(move |checked, _, cx| {
                                toggle.update(cx, |p, cx| {
                                    p.show_all_backends = *checked;
                                    cx.notify();
                                })
                            }),
                    ),
            );
        for group in &self.backend_groups {
            for row in group.rows.iter().filter(|row| {
                self.show_all_backends
                    || group.relevant && row.relevant
                    || row.operator_steps(self.ownership).is_some()
            }) {
                let id = format!("engine-{}-{}", row.recipe, row.backend);
                let install = service.clone();
                let target = row.clone();
                let details = row
                    .tags
                    .iter()
                    .map(|tag| tag.label.as_str())
                    .collect::<Vec<_>>()
                    .join(" · ");
                let color = match row.tags[0].tone {
                    BackendTagTone::Warning => theme.colors.warning,
                    BackendTagTone::Success => theme.colors.success,
                    _ => theme.colors.text_muted,
                };
                section = section.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme.metrics.space_2))
                        .child(
                            div()
                                .id(format!("{id}-label"))
                                .min_w_0()
                                .flex_1()
                                .tooltip({
                                    let text = format!(
                                        "{} · {} · {details}",
                                        group.summary, row.description
                                    );
                                    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                                })
                                .child(format!(
                                    "{} · {}",
                                    group.title,
                                    backend_display_name(&row.backend)
                                )),
                        )
                        .when(row.can_install(), |r| {
                            r.child(
                                div()
                                    .debug_selector({
                                        let id = id.clone();
                                        move || id.clone()
                                    })
                                    .child(
                                        Button::new(id)
                                            .label(row.control_label())
                                            .disabled(self.busy)
                                            .on_click(move |_, _, cx| {
                                                install.update(cx, |panel, cx| {
                                                    panel
                                                        .request_backend_install(target.clone(), cx)
                                                })
                                            }),
                                    ),
                            )
                        })
                        .when(!row.can_install(), |r| {
                            r.child(div().text_color(color).child(row.tags[0].label.clone()))
                        }),
                );
                if let Some(steps) = row.operator_steps(self.ownership) {
                    let hint = if self.ownership == LemonadeOwnership::External {
                        "Ask the server operator, then Recheck."
                    } else if row.container {
                        "Check rootless Podman, crun and render access, then Recheck."
                    } else {
                        "Resolve the prerequisite, then Recheck."
                    };
                    section = section.child(
                        div()
                            .text_color(theme.colors.text_muted)
                            .text_size(theme.typography.caption)
                            .id(format!("help-{}-{}", row.recipe, row.backend))
                            .tooltip(move |window, cx| Tooltip::new(steps).build(window, cx))
                            .child(format!("{} {hint}", row.message)),
                    );
                }
            }
        }
        if let Some(error) = &self.download_error {
            section = section.child(error.clone());
        }
        for job in &self.downloads {
            let mut row = div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.space_2))
                .child(
                    div()
                        .id(format!("job-{}", job.id))
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .tooltip({
                            let text = format!(
                                "{} · {} / {} bytes",
                                job.file.as_deref().unwrap_or(&job.label),
                                job.bytes_downloaded.unwrap_or_default(),
                                job.bytes_total.unwrap_or_default()
                            );
                            move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                        })
                        .child(format!("{} · {}", job.label, job.status)),
                );
            for operation in [
                job.operation(),
                job.allows(DownloadAction::Cancel)
                    .then_some(SetupDownloadOperation::Control(DownloadAction::Cancel)),
            ]
            .into_iter()
            .flatten()
            {
                let label = match operation {
                    SetupDownloadOperation::Retry => "Retry",
                    SetupDownloadOperation::Control(DownloadAction::Cancel) => "Cancel",
                    SetupDownloadOperation::Control(DownloadAction::Pause) => "Pause",
                    SetupDownloadOperation::Control(DownloadAction::Remove) => "Clear",
                };
                let target = service.clone();
                let job_id = job.id.clone();
                row = row.child(
                    Button::new(format!("job-{label}-{job_id}"))
                        .label(label)
                        .on_click(move |_, _, cx| {
                            target.update(cx, |panel, cx| {
                                panel.request_download_operation(job_id.clone(), operation, cx)
                            })
                        }),
                );
            }
            section = section.child(row);
            if let Some(error) = &job.error {
                section =
                    section.child(div().text_color(theme.colors.warning).child(error.clone()));
            }
        }
        if let Some(choice) = self.selected_model()
            && let Ok(target) = SetupChatTarget::listed(&self.catalog, &choice.id)
        {
            section = section.child(format!(
                "Setup chat artifact: {}",
                CacheTarget::Chat(target).description()
            ));
        }
        section.into_any_element()
    }
}
