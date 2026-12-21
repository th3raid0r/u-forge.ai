//! Typed, editable application settings.
//!
//! Both save paths validate the same draft [`AppConfig`]. The view never
//! renders serialized configuration text.

use gpui::base::StyledExt;
use gpui::component::{
    Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    label::Label,
    scroll::ScrollableElement,
    tooltip::Tooltip,
};
use std::path::PathBuf;

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, Render, Subscription, Window, div,
    prelude::*, px,
};
use u_forge_core::{
    AppConfig, ChatConfig, ChatDevice, ChatDeviceConfig, EmbeddingTarget, GpuRuntimePreference,
    LlamaCppDevice, ReasoningControl,
};

use crate::editable::{TextChanged, TextFieldView};

use crate::ui::components::{power_button, power_help};
use crate::ui::theme::UiTheme;
use u_forge_core::routing_activation::{RoutingControl, RoutingPhase};

mod chat_profiles;
pub(crate) use chat_profiles::{copy_backend_chat_request_options, copy_chat_request_options};
mod routing;
mod workload;

fn help_label(id: &'static str, label: String, help: &'static str) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1()
        .child(Label::new(label).whitespace_normal())
        .child(gpui::component::Icon::new(gpui::assets::IconName::Info).small())
        .tooltip(move |window, cx| Tooltip::new(help).build(window, cx))
}

pub(crate) use chat_profiles::RefreshChatProfiles;

pub(crate) struct SettingsSaveRequested;
use crate::setup_panel::SetupPanel;
use u_forge_core::lemonade::SetupRole;

// Both tabs edit one draft. Publish only the current tab, rebased on the
// latest save (including changes made by the provisioning workflow).
pub(crate) fn copy_application(to: &mut AppConfig, from: &AppConfig) {
    copy_live_application(to, from);
    to.storage = from.storage.clone();
}

pub(crate) fn copy_prompt_and_tool_limits(to: &mut ChatConfig, from: &ChatConfig) {
    to.system_prompt.clone_from(&from.system_prompt);
    to.max_tool_turns = from.max_tool_turns;
    to.agent.repeated_call_limit = from.agent.repeated_call_limit;
}

// The open graph retains its own storage configuration.
pub(crate) fn copy_live_application(to: &mut AppConfig, from: &AppConfig) {
    to.ui = from.ui.clone();
    to.data = from.data.clone();
    copy_prompt_and_tool_limits(&mut to.chat, &from.chat);
    to.chat.force_code_mode = from.chat.force_code_mode;
    to.chat.fts_limit = from.chat.fts_limit;
    to.chat.semantic_limit = from.chat.semantic_limit;
    to.chat.search_limit = from.chat.search_limit;
    to.chat.alpha = from.chat.alpha;
    to.chat.hq_semantic_boost = from.chat.hq_semantic_boost;
}
pub(crate) struct SettingsRebuildRequested(pub(crate) EmbeddingTarget);

pub(crate) struct SettingsView {
    service: Option<gpui::Entity<SetupPanel>>,
    focus: FocusHandle,
    form_scroll: gpui::ScrollHandle,
    draft: AppConfig,
    chooser: chat_profiles::Chooser,
    dirty: bool,
    pub(crate) backend: bool,
    application_dirty: bool,
    show_expert: bool,
    status: Option<String>,
    retrieval_status: Option<String>,
    routing: Option<RoutingControl>,
    cpu_status: Option<String>,
    cpu_routing: Option<(
        std::sync::Arc<u_forge_core::lemonade::cpu_chat::CpuChat>,
        tokio::sync::watch::Receiver<u_forge_core::routing_activation::RoutingStatus>,
    )>,
    _routing_updates: Option<gpui::Task<()>>,
    system_prompt: gpui::Entity<TextFieldView>,
    import_file: gpui::Entity<TextFieldView>,
    schema_dir: gpui::Entity<TextFieldView>,
    db_path: gpui::Entity<TextFieldView>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsSaveRequested> for SettingsView {}
impl EventEmitter<SettingsRebuildRequested> for SettingsView {}

impl Focusable for SettingsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SettingsView {
    pub(crate) fn new(
        config: AppConfig,
        routing: Option<RoutingControl>,
        cx: &mut Context<Self>,
    ) -> Self {
        fn field(
            value: &str,
            multiline: bool,
            cx: &mut Context<SettingsView>,
        ) -> gpui::Entity<TextFieldView> {
            cx.new(|cx| {
                let mut field = TextFieldView::new(multiline, "", cx);
                field.set_content(value, cx);
                field
            })
        }

        let system_prompt = field(&config.chat.system_prompt, true, cx);
        let import_file = field(&config.data.import_file.display().to_string(), false, cx);
        let schema_dir = field(&config.data.schema_dir.display().to_string(), false, cx);
        let db_path = field(&config.storage.db_path.display().to_string(), false, cx);
        let mut subscriptions = Vec::new();
        subscriptions.push(
            cx.subscribe(&system_prompt, |this, _, event: &TextChanged, cx| {
                this.draft.chat.system_prompt = event.0.clone();
                this.mark_dirty(cx);
            }),
        );
        subscriptions.push(
            cx.subscribe(&import_file, |this, _, event: &TextChanged, cx| {
                this.draft.data.import_file = PathBuf::from(&event.0);
                this.mark_dirty(cx);
            }),
        );
        subscriptions.push(
            cx.subscribe(&schema_dir, |this, _, event: &TextChanged, cx| {
                this.draft.data.schema_dir = PathBuf::from(&event.0);
                this.mark_dirty(cx);
            }),
        );
        subscriptions.push(cx.subscribe(&db_path, |this, _, event: &TextChanged, cx| {
            this.draft.storage.db_path = PathBuf::from(&event.0);
            this.mark_dirty(cx);
        }));
        let routing_updates = routing.as_ref().map(|control| {
            let mut changes = control.changes();
            cx.spawn(async move |this, cx| {
                while changes.changed().await.is_ok() {
                    let detached = changes.borrow_and_update().phase == RoutingPhase::Detached;
                    if this.update(cx, |_, cx| cx.notify()).is_err() || detached {
                        break;
                    }
                }
            })
        });

        Self {
            service: None,
            focus: cx.focus_handle(),
            form_scroll: gpui::ScrollHandle::default(),
            chooser: chat_profiles::Chooser::new(&config, cx),
            draft: config,
            dirty: false,
            backend: true,
            application_dirty: false,
            show_expert: false,
            status: None,
            retrieval_status: None,
            routing,
            cpu_status: None,
            cpu_routing: None,
            _routing_updates: routing_updates,
            system_prompt,
            import_file,
            schema_dir,
            db_path,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn set_retrieval_status(&mut self, status: Option<String>, cx: &mut Context<Self>) {
        self.retrieval_status = status;
        cx.notify();
    }

    pub(crate) fn set_cpu_routing(
        &mut self,
        session: Option<std::sync::Arc<u_forge_core::lemonade::cpu_chat::CpuChat>>,
        status: String,
        cx: &mut Context<Self>,
    ) {
        self.cpu_status = Some(status);
        self.cpu_routing = session.and_then(|session| Some((session.clone(), session.changes()?)));
        self._routing_updates = self.cpu_routing.as_ref().map(|(_, changes)| {
            let mut changes = changes.clone();
            cx.spawn(async move |this, cx| {
                while changes.changed().await.is_ok() {
                    let detached = changes.borrow_and_update().phase == RoutingPhase::Detached;
                    if this.update(cx, |_, cx| cx.notify()).is_err() || detached {
                        break;
                    }
                }
            })
        });
        cx.notify();
    }

    fn switch_profile(
        &mut self,
        mode: u_forge_core::routing_policy::ManualRoutingPreference,
        cx: &mut Context<Self>,
    ) {
        // AppConfig carries the other draft alongside its editable projection.
        // Capture before switching so even advanced, unrendered fields round-trip.
        let mut profiles = self.draft.backend_profiles();
        profiles.active = mode;
        self.draft = profiles.project(&self.draft);
        self.rebuild_chat_choices();
        self.mark_dirty(cx);
    }

    fn mark_dirty(&mut self, cx: &mut Context<Self>) {
        if self.backend {
            self.dirty = true;
            self.project_profile(cx);
        } else {
            self.application_dirty = true;
        }
        self.status = None;
        cx.notify();
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.dirty_for(self.backend)
    }

    pub(crate) fn status_for_navigation(&mut self, backend: bool, cx: &mut Context<Self>) {
        self.status = None;
        self.backend = backend;
        self.show_expert = false;
        cx.notify();
    }

    pub(crate) fn dirty_for(&self, backend: bool) -> bool {
        if backend {
            self.dirty
        } else {
            self.application_dirty
        }
    }

    pub(crate) fn candidate(&self, saved: &AppConfig, backend: bool) -> AppConfig {
        if backend {
            self.draft.backend_profiles().project(saved)
        } else {
            let mut next = saved.clone();
            copy_application(&mut next, &self.draft);
            next
        }
    }

    pub(crate) fn world_paths_conflict(&self, saved: &AppConfig, next: &AppConfig) -> bool {
        let draft = &self.draft.data;
        let old = &saved.data;
        let new = &next.data;
        (old.schema_dir != new.schema_dir
            && draft.schema_dir != old.schema_dir
            && draft.schema_dir != new.schema_dir)
            || (old.import_file != new.import_file
                && draft.import_file != old.import_file
                && draft.import_file != new.import_file)
    }

    // Called only after conflict checking and a successful world save. Leave
    // unrelated edits (including an omitted import path) and dirty flags alone.
    pub(crate) fn rebase_world_paths(
        &mut self,
        saved: &AppConfig,
        next: &AppConfig,
        cx: &mut Context<Self>,
    ) {
        for (draft, old, new, field) in [
            (
                &mut self.draft.data.schema_dir,
                &saved.data.schema_dir,
                &next.data.schema_dir,
                &self.schema_dir,
            ),
            (
                &mut self.draft.data.import_file,
                &saved.data.import_file,
                &next.data.import_file,
                &self.import_file,
            ),
        ] {
            if old != new {
                draft.clone_from(new);
                field.update(cx, |field, cx| {
                    field.set_content(&new.to_string_lossy(), cx)
                });
            }
        }
        cx.notify();
    }

    pub(crate) fn rebase_backend(&mut self, saved: &AppConfig, cx: &mut Context<Self>) {
        self.draft = self.candidate(saved, false);
        self.chooser.mark_saved(saved);
        self.rebuild_chat_choices();
        self.project_profile(cx);
        self.dirty = false;
        cx.notify();
    }

    pub(crate) fn discard(&mut self, saved: &AppConfig, cx: &mut Context<Self>) {
        if self.backend {
            self.rebase_backend(saved, cx);
        } else {
            copy_application(&mut self.draft, saved);
            for (field, value) in [
                (&self.system_prompt, saved.chat.system_prompt.clone()),
                (&self.db_path, saved.storage.db_path.display().to_string()),
                (
                    &self.import_file,
                    saved.data.import_file.display().to_string(),
                ),
                (
                    &self.schema_dir,
                    saved.data.schema_dir.display().to_string(),
                ),
            ] {
                field.update(cx, |field, cx| field.set_content(&value, cx));
            }
            self.application_dirty = false;
        }
        self.status = None;
        cx.notify();
    }

    pub(crate) fn bind_service(
        &mut self,
        service: &gpui::Entity<SetupPanel>,
        cx: &mut Context<Self>,
    ) {
        self._subscriptions
            .push(cx.observe(service, |_, _, cx| cx.notify()));
        self.service = Some(service.clone());
        self.project_profile(cx);
    }

    fn project_profile(&mut self, cx: &mut Context<Self>) {
        // Keep the setup controls on the current draft (including a reverted
        // route edit) without turning request-only edits into inventory reads.
        self.recheck_route_draft_catalog(cx);
        if let Some(service) = &self.service {
            service.update(cx, |state, _| state.set_profile(self.draft.clone()));
        }
    }

    pub(crate) fn mark_saved(
        &mut self,
        config: AppConfig,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if self.backend {
            let request_only = self.request_only_backend_edit();
            self.chooser.mark_saved(&config);
            self.draft = if self.application_dirty {
                self.candidate(&config, false)
            } else {
                config
            };
            self.dirty = false;
            if !request_only {
                self.rebuild_chat_choices();
                self.project_profile(cx);
            }
        } else {
            copy_application(&mut self.draft, &config);
            self.application_dirty = false;
        }
        self.status = Some(message);
        cx.notify();
    }

    pub(crate) fn set_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.status = Some(message);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn draft(&self) -> AppConfig {
        self.draft.clone()
    }

    fn active_device(&self) -> &ChatDeviceConfig {
        self.draft.chat.active_device_config()
    }

    fn active_device_mut(&mut self) -> &mut ChatDeviceConfig {
        self.draft.chat.active_device_config_mut()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        if let Some(status) = &self.cpu_status {
            let section = self.cpu_routing.as_ref().and_then(|(session, changes)| {
                let session = session.clone();
                let current = changes.borrow().clone();
                routing::section_for(current, &theme, move |mode| session.request_mode(mode))
            });
            let no_session = self.cpu_routing.is_none();
            let requested = self.draft.manual_routing_preference.map(|mode| match mode {
                u_forge_core::routing_policy::ManualRoutingPreference::Performance => {
                    "Requested: Performance"
                }
                u_forge_core::routing_policy::ManualRoutingPreference::PowerSaver => {
                    "Requested: Power saver"
                }
            });
            return div()
                .id("settings-view")
                .track_focus(&self.focus)
                .size_full().p_4().flex().flex_col().gap(px(theme.metrics.space_4))
                .overflow_y_scroll().bg(theme.colors.app_surface)
                .text_size(theme.typography.label).text_color(theme.colors.text)
                .child(Label::new("Native CPU routing pilot").text_size(theme.typography.body))
                .when(no_session, |el| el.child(status.clone()).children(requested).child("Effective: no qualified route"))
                .child(crate::app_view::CPU_ROUTING_LIMITATIONS)
                .child("Ordinary Settings and index rebuild are disabled in this launch. Close the app before editing the profile.")
                .when_some(section, |el, section| el.child(section))
                .into_any_element();
        }
        let handle = cx.weak_entity();
        let active_device = self.active_device().clone();

        let heading = |title: &'static str| {
            Label::new(title)
                .text_size(theme.typography.body)
                .font_semibold()
        };
        let row = |id: &'static str, label: &'static str, control: gpui::AnyElement| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme.metrics.space_4))
                .child(
                    Label::new(label)
                        .id(format!("settings-label-{id}"))
                        .min_w_0()
                        .whitespace_normal()
                        .flex_grow(1.),
                )
                .child(control)
        };
        let stepper = |title: &'static str,
                       id: &'static str,
                       value: String,
                       minus: Box<dyn Fn(&mut SettingsView)>,
                       plus: Box<dyn Fn(&mut SettingsView)>| {
            let decrease = handle.clone();
            let increase = handle.clone();
            row(
                id,
                title,
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.metrics.space_2))
                    .child(
                        Button::new(format!("{id}-minus"))
                            .small()
                            .label("−")
                            .accessibility_label(format!("Decrease {title}"))
                            .on_click(move |_, _, cx| {
                                decrease
                                    .update(cx, |view, cx| {
                                        minus(view);
                                        view.mark_dirty(cx);
                                    })
                                    .ok();
                            }),
                    )
                    .child(div().min_w(px(72.0)).text_center().child(value))
                    .child(
                        div().debug_selector(move || format!("{id}-plus")).child(
                            Button::new(format!("{id}-plus"))
                                .small()
                                .label("+")
                                .accessibility_label(format!("Increase {title}"))
                                .on_click(move |_, _, cx| {
                                    increase
                                        .update(cx, |view, cx| {
                                            plus(view);
                                            view.mark_dirty(cx);
                                        })
                                        .ok();
                                }),
                        ),
                    )
                    .into_any_element(),
            )
        };
        let toggle = |title: &'static str,
                      id: &'static str,
                      label: String,
                      selected: bool,
                      mutate: Box<dyn Fn(&mut SettingsView)>| {
            let target = handle.clone();
            row(
                id,
                title,
                div()
                    .debug_selector(move || id.into())
                    .child(
                        gpui::component::switch::Switch::new(id)
                            .accessibility_label(format!("{title}: {label}"))
                            .label(label)
                            .checked(selected)
                            .on_change(move |_, _, cx| {
                                target
                                    .update(cx, |view, cx| {
                                        mutate(view);
                                        view.rebuild_chat_choices();
                                        view.mark_dirty(cx);
                                    })
                                    .ok();
                            }),
                    )
                    .into_any_element(),
            )
        };
        let appearance = div()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_3))
            .child(heading("Appearance"))
            .child(stepper(
                "Text size",
                "settings-font",
                format!("{:.0} px", self.draft.ui.font_size),
                Box::new(|v| v.draft.ui.font_size = (v.draft.ui.font_size - 1.0).max(10.0)),
                Box::new(|v| v.draft.ui.font_size = (v.draft.ui.font_size + 1.0).min(28.0)),
            ))
            .child(stepper(
                "Interface size",
                "settings-interface",
                format!("{:.0} px", self.draft.ui.interface_size),
                Box::new(|v| {
                    v.draft.ui.interface_size = (v.draft.ui.interface_size - 1.0).max(14.0)
                }),
                Box::new(|v| {
                    v.draft.ui.interface_size = (v.draft.ui.interface_size + 1.0).min(32.0)
                }),
            ))
            .child(toggle(
                "Window controls",
                "settings-controls",
                if self.draft.ui.window_controls_left {
                    "Left"
                } else {
                    "Right"
                }
                .to_string(),
                self.draft.ui.window_controls_left,
                Box::new(|v| v.draft.ui.window_controls_left = !v.draft.ui.window_controls_left),
            ))
            .child(toggle(
                "Diagnostics",
                "settings-diagnostics",
                if self.draft.ui.show_advanced_controls {
                    "Shown"
                } else {
                    "Hidden"
                }
                .to_string(),
                self.draft.ui.show_advanced_controls,
                Box::new(|v| {
                    v.draft.ui.show_advanced_controls = !v.draft.ui.show_advanced_controls
                }),
            ));

        let placement = |id: &'static str, label: &'static str, apply: fn(&mut AppConfig)| {
            let target = handle.clone();
            div()
                .debug_selector(move || id.into())
                .child(Button::new(id).label(label).on_click(move |_, _, cx| {
                    target
                        .update(cx, |view, cx| {
                            apply(&mut view.draft);
                            view.rebuild_chat_choices();
                            view.mark_dirty(cx);
                        })
                        .ok();
                }))
        };
        let standard = &self.draft.embedding.standard;
        let standard_auto =
            standard.npu_enabled && standard.llamacpp_device == LlamaCppDevice::Auto;
        let standard_off =
            !standard.npu_enabled && standard.llamacpp_device == LlamaCppDevice::Disabled;
        let pin_notice = "An exact override controls placement until you release the pin.";
        let limits_notice =
            "Device limits apply. Replace them here or disable engines in Advanced.";
        let embedding = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_3))
            .child(
                div()
                    .debug_selector(|| "standard-heading".into())
                    .text_size(theme.typography.body)
                    .child(Label::new("Standard embeddings")),
            )
            .when(self.chooser.advanced_details, |section| {
                section
                    .child(toggle(
                        "Standard NPU (FLM)",
                        "settings-standard-npu",
                        if self.draft.embedding.standard.npu_enabled {
                            "Enabled"
                        } else {
                            "Disabled"
                        }
                        .to_string(),
                        self.draft.embedding.standard.npu_enabled,
                        Box::new(|v| {
                            v.draft.embedding.standard.npu_enabled =
                                !v.draft.embedding.standard.npu_enabled
                        }),
                    ))
                    .child(
                        toggle(
                            "Standard llama.cpp",
                            "settings-standard-llama",
                            if self.draft.embedding.standard.llamacpp_device
                                == LlamaCppDevice::Disabled
                            {
                                "Disabled"
                            } else {
                                "Enabled"
                            }
                            .into(),
                            self.draft.embedding.standard.llamacpp_device
                                != LlamaCppDevice::Disabled,
                            Box::new(|view| {
                                let lane = &mut view.draft.embedding.standard.llamacpp_device;
                                *lane = if *lane == LlamaCppDevice::Disabled {
                                    LlamaCppDevice::Auto
                                } else {
                                    LlamaCppDevice::Disabled
                                };
                            }),
                        ),
                    )
            })
            .when(!self.chooser.advanced_details, |section| {
                let section = if self.draft.selections.standard.is_some() {
                    section.child(pin_notice)
                } else {
                    section
                };
                if standard_auto {
                    section.child(placement(
                        "standard-disable",
                        "Disable Standard embeddings",
                        |draft| {
                            draft.embedding.standard.npu_enabled = false;
                            draft.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
                        },
                    ))
                } else {
                    // Only Auto can round-trip through Disabled without losing a restriction.
                    let (id, label) = if standard_off {
                        ("standard-enable", "Enable automatic placement")
                    } else {
                        ("standard-follow", "Follow power profile")
                    };
                    section
                        .when(!standard_off, |section| section.child(limits_notice))
                        .child(placement(id, label, |draft| {
                            draft.embedding.standard.npu_enabled = true;
                            draft.embedding.standard.llamacpp_device = LlamaCppDevice::Auto;
                        }))
                }
            })
            .child(self.inventory(SetupRole::StandardEmbedding, &theme, cx))
            .child(
                div()
                    .debug_selector(|| "hq-heading".into())
                    .text_size(theme.typography.body)
                    .child(Label::new("High-quality embeddings")),
            )
            .child(toggle(
                "High-quality lane",
                "settings-hq",
                if self.draft.embedding.high_quality_embedding {
                    "Enabled"
                } else {
                    "Disabled"
                }
                .to_string(),
                self.draft.embedding.high_quality_embedding,
                Box::new(|v| {
                    v.draft.embedding.high_quality_embedding =
                        !v.draft.embedding.high_quality_embedding;
                    if v.draft.embedding.high_quality_embedding {
                        crate::app_view::enable_hq_device(&mut v.draft, v.chooser.catalog.as_ref());
                    }
                }),
            ))
            .child(self.inventory(SetupRole::HighQualityEmbedding, &theme, cx))
            .child(
                div()
                    .debug_selector(|| "rerank-heading".into())
                    .text_size(theme.typography.body)
                    .child(Label::new("Reranking")),
            )
            .child(
                if !self.chooser.advanced_details
                    && self.draft.reranking.llamacpp_device == LlamaCppDevice::Disabled
                {
                    placement("rerank-enable", "Enable automatic placement", |draft| {
                        draft.chat.rerank = true;
                        draft.reranking.llamacpp_device = LlamaCppDevice::Auto;
                    })
                } else {
                    toggle(
                        "Rerank results",
                        "settings-rerank",
                        if self.draft.chat.rerank {
                            "Enabled"
                        } else {
                            "Disabled"
                        }
                        .to_string(),
                        self.draft.chat.rerank,
                        Box::new(|v| {
                            v.draft.chat.rerank = !v.draft.chat.rerank;
                            if v.draft.chat.rerank
                                && v.draft.reranking.llamacpp_device == LlamaCppDevice::Disabled
                            {
                                v.draft.reranking.llamacpp_device = LlamaCppDevice::Auto;
                            }
                        }),
                    )
                },
            )
            .when(!self.chooser.advanced_details, |section| {
                let device = self.draft.reranking.llamacpp_device;
                section
                    .when(self.draft.selections.reranking.is_some(), |section| {
                        section.child(pin_notice)
                    })
                    .when(
                        matches!(device, LlamaCppDevice::Cpu | LlamaCppDevice::Gpu),
                        |section| {
                            section
                                .child("Replace the reranking device limit for this profile only.")
                                .child(placement(
                                    "rerank-follow",
                                    "Follow power profile",
                                    |draft| {
                                        draft.reranking.llamacpp_device = LlamaCppDevice::Auto;
                                    },
                                ))
                        },
                    )
            })
            .child(self.inventory(SetupRole::Reranking, &theme, cx));
        let search = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Search results"))
            .child(stepper(
                "Word candidates",
                "settings-fts",
                self.draft.chat.fts_limit.to_string(),
                Box::new(|v| {
                    v.draft.chat.fts_limit = v.draft.chat.fts_limit.saturating_sub(5).max(1)
                }),
                Box::new(|v| v.draft.chat.fts_limit = (v.draft.chat.fts_limit + 5).min(1_000)),
            ))
            .child(stepper(
                "Meaning candidates",
                "settings-semantic",
                self.draft.chat.semantic_limit.to_string(),
                Box::new(|v| {
                    v.draft.chat.semantic_limit =
                        v.draft.chat.semantic_limit.saturating_sub(5).max(1)
                }),
                Box::new(|v| {
                    v.draft.chat.semantic_limit = (v.draft.chat.semantic_limit + 5).min(1_000)
                }),
            ))
            .child(stepper(
                "Results shown",
                "settings-search-limit",
                self.draft.chat.search_limit.to_string(),
                Box::new(|v| {
                    v.draft.chat.search_limit = v.draft.chat.search_limit.saturating_sub(1).max(1)
                }),
                Box::new(|v| v.draft.chat.search_limit = (v.draft.chat.search_limit + 1).min(100)),
            ))
            .child(stepper(
                "Best Match · meaning weight",
                "settings-alpha",
                format!("{:.1}", self.draft.chat.alpha),
                Box::new(|v| v.draft.chat.alpha = (v.draft.chat.alpha - 0.1).max(0.0)),
                Box::new(|v| v.draft.chat.alpha = (v.draft.chat.alpha + 0.1).min(1.0)),
            ))
            .child(stepper(
                "HQ boost",
                "settings-hq-boost",
                format!("{:.1}", self.draft.chat.hq_semantic_boost),
                Box::new(|v| {
                    v.draft.chat.hq_semantic_boost =
                        (v.draft.chat.hq_semantic_boost - 0.25).max(0.0)
                }),
                Box::new(|v| {
                    v.draft.chat.hq_semantic_boost =
                        (v.draft.chat.hq_semantic_boost + 0.25).min(20.0)
                }),
            ));
        let runtime = div()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_3))
            .child(heading("Runtime"))
            .child(stepper(
                "Managed model limit",
                "settings-max-loaded-models",
                self.draft.lemonade.max_loaded_models.to_string(),
                Box::new(|v| {
                    v.draft.lemonade.max_loaded_models =
                        v.draft.lemonade.max_loaded_models.saturating_sub(1).max(1)
                }),
                Box::new(|v| {
                    v.draft.lemonade.max_loaded_models =
                        v.draft.lemonade.max_loaded_models.saturating_add(1)
                }),
            ));

        let assistant = div()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_3))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(heading("Assistant"))
                    .child(
                        Label::new("Save to apply prompt and tool limits on the next turn.")
                            .min_w_0()
                            .whitespace_normal()
                            .text_sm()
                            .text_color(theme.colors.text_muted),
                    ),
            )
            .child(
                div()
                    .text_color(theme.colors.text_muted)
                    .child(Label::new("System prompt")),
            )
            .child(self.system_prompt.clone());
        let reasoning = div().child(toggle(
            "Reasoning control",
            "settings-reasoning",
            format!("{:?}", self.draft.chat.reasoning_control),
            true,
            Box::new(|v| {
                v.draft.chat.reasoning_control = match v.draft.chat.reasoning_control {
                    ReasoningControl::Request => ReasoningControl::Reload,
                    ReasoningControl::Reload => ReasoningControl::Request,
                }
            }),
        ));
        let assistant = assistant
            .child(toggle(
                "Force Code Mode",
                "settings-force-code-mode",
                if self.draft.chat.force_code_mode {
                    "Required"
                } else {
                    "Optional"
                }
                .into(),
                self.draft.chat.force_code_mode,
                Box::new(|v| v.draft.chat.force_code_mode = !v.draft.chat.force_code_mode),
            ))
            .child(
                Label::new("Save to apply Force Code Mode on your next Assistant turn.")
                    .whitespace_normal()
                    .text_sm()
                    .text_color(theme.colors.text_muted),
            )
            .child(stepper(
                "Tool turns",
                "settings-tool-turns",
                self.draft.chat.max_tool_turns.to_string(),
                Box::new(|v| {
                    v.draft.chat.max_tool_turns =
                        v.draft.chat.max_tool_turns.saturating_sub(1).max(1)
                }),
                Box::new(|v| {
                    v.draft.chat.max_tool_turns = (v.draft.chat.max_tool_turns + 1).min(32)
                }),
            ))
            .child(stepper(
                "Repeated tool calls",
                "settings-repeat",
                self.draft.chat.agent.repeated_call_limit.to_string(),
                Box::new(|v| {
                    v.draft.chat.agent.repeated_call_limit =
                        v.draft.chat.agent.repeated_call_limit.saturating_sub(1)
                }),
                Box::new(|v| {
                    v.draft.chat.agent.repeated_call_limit =
                        (v.draft.chat.agent.repeated_call_limit + 1).min(10)
                }),
            ));

        let expert_toggle = {
            let target = handle.clone();
            let (icon, label) = if self.show_expert {
                (gpui::assets::IconName::ChevronDown, "Hide expert settings")
            } else {
                (gpui::assets::IconName::ChevronRight, "Show expert settings")
            };
            Button::new("settings-expert")
                .small()
                .icon(icon)
                .label(label)
                .aria_expanded(self.show_expert)
                .selected(self.show_expert)
                .on_click(move |_, _, cx| {
                    target
                        .update(cx, |view, cx| {
                            view.show_expert = !view.show_expert;
                            cx.notify();
                        })
                        .ok();
                })
        };
        let save = {
            let target = handle.clone();
            Button::new("settings-save")
                .label(if self.is_dirty() { "Save" } else { "Saved" })
                .primary()
                .disabled(!self.is_dirty())
                .on_click(move |_, _, cx| {
                    target
                        .update(cx, |_, cx| cx.emit(SettingsSaveRequested))
                        .ok();
                })
        };
        let rebuild_standard = {
            let target = handle.clone();
            Button::new("settings-rebuild-standard")
                .label("Rebuild standard semantic index")
                .on_click(move |_, _, cx| {
                    target
                        .update(cx, |_view, cx| {
                            cx.emit(SettingsRebuildRequested(EmbeddingTarget::Standard))
                        })
                        .ok();
                })
        };
        let rebuild_hq = {
            let target = handle.clone();
            Button::new("settings-rebuild-hq")
                .label("Rebuild HQ semantic index")
                .on_click(move |_, _, cx| {
                    target
                        .update(cx, |_view, cx| {
                            cx.emit(SettingsRebuildRequested(EmbeddingTarget::HighQuality))
                        })
                        .ok();
                })
        };

        let body = div()
            .id(if self.backend {
                "backend-body"
            } else {
                "settings-body"
            })
            .pr(px(theme.metrics.space_2))
            .size_full()
            .min_w(gpui::rems(if self.backend { 25. } else { 20. }))
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_4))
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .child(heading(if self.backend {
                        "Backend Settings"
                    } else {
                        "Application Settings"
                    }))
                    .child(
                        div()
                            .debug_selector(|| "settings-expert".into())
                            .child(expert_toggle),
                    ),
            )
            .when(!self.backend, |settings| {
                settings
                    .child(appearance)
                    .child(assistant)
                    .child(search)
                    .when(self.show_expert, |s| {
                        s.child(Label::new("Default import file"))
                            .child(self.import_file.clone())
                            .child(Label::new("Schema directory"))
                            .child(self.schema_dir.clone())
                            .child(Label::new("Database directory (restart required)"))
                            .child(self.db_path.clone())
                    })
            })
            .when(self.backend, |settings| {
                settings
                    .when_some(
                        self.routing
                            .as_ref()
                            .and_then(|control| routing::section(control, &theme)),
                        |settings, routing| settings.child(routing),
                    )
                    .when_some(self.service.as_ref(), |s, service| {
                        s.child(service.read(cx).header(service, &theme))
                    })
                    .child(self.chat_profile_section(&theme, cx))
                    .child(self.workload_controls(cx))
                    .child(embedding)
                    .when_some(self.retrieval_status.as_ref(), |s, status| {
                        s.child(
                            div()
                                .text_color(theme.colors.text_muted)
                                .child(status.clone()),
                        )
                    })
                    .when_some(self.service.as_ref(), |s, service| {
                        s.child(service.read(cx).engines(
                            service,
                            &theme,
                            self.show_expert,
                            self.is_dirty(),
                        ))
                    })
            })
            .when(self.backend && self.show_expert, |settings| {
                settings.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(theme.metrics.space_3))
                        .flex_none()
                        .child(runtime)
                        .child(reasoning)
                        .child(stepper(
                            "GPU temperature",
                            "settings-gpu-temp",
                            format!("{:.1}", self.draft.chat.gpu.temperature.unwrap_or(0.3)),
                            Box::new(|v| {
                                v.draft.chat.gpu.temperature = Some(
                                    (v.draft.chat.gpu.temperature.unwrap_or(0.3) - 0.1).max(0.0),
                                )
                            }),
                            Box::new(|v| {
                                v.draft.chat.gpu.temperature = Some(
                                    (v.draft.chat.gpu.temperature.unwrap_or(0.3) + 0.1).min(2.0),
                                )
                            }),
                        ))
                        .child(stepper(
                            "NPU temperature",
                            "settings-npu-temp",
                            format!("{:.1}", self.draft.chat.npu.temperature.unwrap_or(0.3)),
                            Box::new(|v| {
                                v.draft.chat.npu.temperature = Some(
                                    (v.draft.chat.npu.temperature.unwrap_or(0.3) - 0.1).max(0.0),
                                )
                            }),
                            Box::new(|v| {
                                v.draft.chat.npu.temperature = Some(
                                    (v.draft.chat.npu.temperature.unwrap_or(0.3) + 0.1).min(2.0),
                                )
                            }),
                        ))
                        .child(stepper(
                            "CPU temperature",
                            "settings-cpu-temp",
                            format!("{:.1}", self.draft.chat.cpu.temperature.unwrap_or(0.3)),
                            Box::new(|v| {
                                v.draft.chat.cpu.temperature = Some(
                                    (v.draft.chat.cpu.temperature.unwrap_or(0.3) - 0.1).max(0.0),
                                )
                            }),
                            Box::new(|v| {
                                v.draft.chat.cpu.temperature = Some(
                                    (v.draft.chat.cpu.temperature.unwrap_or(0.3) + 0.1).min(2.0),
                                )
                            }),
                        ))
                        .child(div().text_size(theme.typography.body).child(
                            if self.draft.chat.preferred_device == ChatDevice::Auto {
                                "GPU slot sampling (Auto does not force GPU)"
                            } else {
                                "Selected-device sampling"
                            },
                        ))
                        .child(stepper(
                            "Generation maximum",
                            "settings-active-max-tokens",
                            active_device
                                .max_tokens
                                .map_or_else(|| "Auto".to_string(), |value| value.to_string()),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.max_tokens = device
                                    .max_tokens
                                    .and_then(|value| value.checked_sub(256))
                                    .filter(|value| *value > 0);
                            }),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.max_tokens =
                                    Some(device.max_tokens.unwrap_or(768).saturating_add(256));
                            }),
                        ))
                        .child(stepper(
                            "Top-p",
                            "settings-active-top-p",
                            format!("{:.2}", active_device.top_p.unwrap_or(0.9)),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.top_p = Some((device.top_p.unwrap_or(0.9) - 0.05).max(0.0));
                            }),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.top_p = Some((device.top_p.unwrap_or(0.9) + 0.05).min(1.0));
                            }),
                        ))
                        .child(stepper(
                            "Top-k",
                            "settings-active-top-k",
                            active_device.top_k.unwrap_or(0).to_string(),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.top_k = Some(device.top_k.unwrap_or(0).saturating_sub(5));
                            }),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.top_k = Some(device.top_k.unwrap_or(0).saturating_add(5));
                            }),
                        ))
                        .child(stepper(
                            "Min-p",
                            "settings-active-min-p",
                            format!("{:.2}", active_device.min_p.unwrap_or(0.05)),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.min_p = Some((device.min_p.unwrap_or(0.05) - 0.01).max(0.0));
                            }),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.min_p = Some((device.min_p.unwrap_or(0.05) + 0.01).min(1.0));
                            }),
                        ))
                        .child(stepper(
                            "Frequency penalty",
                            "settings-active-frequency",
                            format!("{:.1}", active_device.frequency_penalty.unwrap_or(0.0)),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.frequency_penalty =
                                    Some((device.frequency_penalty.unwrap_or(0.0) - 0.1).max(-2.0));
                            }),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.frequency_penalty =
                                    Some((device.frequency_penalty.unwrap_or(0.0) + 0.1).min(2.0));
                            }),
                        ))
                        .child(stepper(
                            "Presence penalty",
                            "settings-active-presence",
                            format!("{:.1}", active_device.presence_penalty.unwrap_or(0.0)),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.presence_penalty =
                                    Some((device.presence_penalty.unwrap_or(0.0) - 0.1).max(-2.0));
                            }),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.presence_penalty =
                                    Some((device.presence_penalty.unwrap_or(0.0) + 0.1).min(2.0));
                            }),
                        ))
                        .child(stepper(
                            "Repetition penalty",
                            "settings-active-repetition",
                            format!("{:.1}", active_device.repetition_penalty.unwrap_or(1.0)),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.repetition_penalty =
                                    Some((device.repetition_penalty.unwrap_or(1.0) - 0.1).max(0.0));
                            }),
                            Box::new(|v| {
                                let device = v.active_device_mut();
                                device.repetition_penalty =
                                    Some((device.repetition_penalty.unwrap_or(1.0) + 0.1).min(3.0));
                            }),
                        ))
                        .child(
                            div()
                                .flex()
                                .gap(px(theme.metrics.space_3))
                                .flex_wrap()
                                .child(rebuild_standard)
                                .child(rebuild_hq),
                        ),
                )
            });
        // Keep Save and validation feedback in reach even with a long catalog.
        div()
            .id("settings-view")
            .track_focus(&self.focus)
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_2))
            .overflow_hidden()
            .bg(theme.colors.app_surface)
            .text_size(theme.typography.label)
            .text_color(theme.colors.text)
            // Both side docks can leave less than one row of controls.
            // Pan the form, not the Save button or the other docks.
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("settings-viewport")
                            .debug_selector(|| "settings-viewport".into())
                            .size_full()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .track_scroll(&self.form_scroll)
                            .child(body),
                    )
                    .horizontal_scrollbar(&self.form_scroll),
            )
            .children(
                self.chooser
                    .backend_menu
                    .as_ref()
                    .map(|menu| menu.layer(window)),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .when_some(
                        [
                            self.status.clone(),
                            self.service
                                .as_ref()
                                .filter(|_| self.backend)
                                .and_then(|s| s.read(cx).feedback()),
                        ]
                        .into_iter()
                        .flatten()
                        .reduce(|a, b| format!("{a} · {b}")),
                        |footer, status| {
                            footer.child(
                                div()
                                    .id("settings-feedback")
                                    .min_w_0()
                                    .max_h(px(theme.metrics.space_4 * 5.))
                                    .overflow_y_scroll()
                                    .text_color(theme.colors.text_muted)
                                    .child(status),
                            )
                        },
                    )
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| "settings-save".into())
                            .child(save),
                    ),
            )
            .into_any_element()
    }
}
