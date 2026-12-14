//! Typed, editable application settings.
//!
//! Both save paths validate the same draft [`AppConfig`]. The view never
//! renders serialized configuration text.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, Render, Subscription, Window, div,
    prelude::*, px,
};
use u_forge_core::{
    AppConfig, ChatDevice, ChatDeviceConfig, EmbeddingTarget, GpuRuntimePreference, LlamaCppDevice,
    ReasoningControl,
};

use crate::text_field::{TextChanged, TextFieldView};
use crate::ui::components::{Button, ButtonStyle};
use crate::ui::theme::UiTheme;
use u_forge_core::routing_activation::{RoutingControl, RoutingPhase};

mod chat_profiles;
mod routing;
pub(crate) use chat_profiles::RefreshChatProfiles;

type DeviceMutator = Rc<dyn Fn(&mut SettingsView, LlamaCppDevice)>;

pub(crate) struct SettingsSaveRequested;
use crate::setup_panel::SetupPanel;
use u_forge_core::lemonade::SetupRole;

// Both tabs edit one draft. Publish only the current tab, rebased on the
// latest save (including changes made by the provisioning workflow).
pub(crate) fn copy_application(to: &mut AppConfig, from: &AppConfig) {
    copy_live_application(to, from);
    to.storage = from.storage.clone();
    to.chat.system_prompt.clone_from(&from.chat.system_prompt);
    to.chat.max_tool_turns = from.chat.max_tool_turns;
    to.chat.agent.repeated_call_limit = from.chat.agent.repeated_call_limit;
}

// The direct panel and GraphAgent retain their launch prompt and budgets,
// and the open graph retains its own storage configuration.
pub(crate) fn copy_live_application(to: &mut AppConfig, from: &AppConfig) {
    to.ui = from.ui.clone();
    to.data = from.data.clone();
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
    gpu_model: gpui::Entity<TextFieldView>,
    npu_model: gpui::Entity<TextFieldView>,
    cpu_model: gpui::Entity<TextFieldView>,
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
        let gpu_model = field(config.chat.gpu.model.as_deref().unwrap_or(""), false, cx);
        let npu_model = field(config.chat.npu.model.as_deref().unwrap_or(""), false, cx);
        let cpu_model = field(config.chat.cpu.model.as_deref().unwrap_or(""), false, cx);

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
        subscriptions.push(
            cx.subscribe(&gpu_model, |this, _, event: &TextChanged, cx| {
                this.chooser.untrack(ChatDevice::Gpu);
                this.draft.chat.gpu.model = non_empty(&event.0);
                this.mark_dirty(cx);
            }),
        );
        subscriptions.push(
            cx.subscribe(&npu_model, |this, _, event: &TextChanged, cx| {
                this.chooser.untrack(ChatDevice::Npu);
                this.draft.chat.npu.model = non_empty(&event.0);
                this.mark_dirty(cx);
            }),
        );
        subscriptions.push(
            cx.subscribe(&cpu_model, |this, _, event: &TextChanged, cx| {
                this.chooser.untrack(ChatDevice::Cpu);
                this.draft.chat.cpu.model = non_empty(&event.0);
                this.mark_dirty(cx);
            }),
        );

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
            chooser: chat_profiles::Chooser::new(&config.chat),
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
            gpu_model,
            npu_model,
            cpu_model,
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

    pub(crate) fn discard(&mut self, saved: &AppConfig, cx: &mut Context<Self>) {
        if self.backend {
            self.draft = self.candidate(saved, false);
            self.chooser.mark_saved(&saved.chat);
            self.sync_pin_fields(cx);
            self.rebuild_chat_choices();
            self.project_profile(cx);
            self.dirty = false;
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

    fn project_profile(&self, cx: &mut Context<Self>) {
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
            self.chooser.mark_saved(&config.chat);
            self.draft = if self.application_dirty {
                self.candidate(&config, false)
            } else {
                config
            };
            self.dirty = false;
            self.rebuild_chat_choices();
            self.project_profile(cx);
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

fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                .child(div().text_size(theme.typography.body).child("Native CPU routing pilot"))
                .when(no_session, |el| el.child(status.clone()).children(requested).child("Effective: no qualified route"))
                .child(crate::app_view::CPU_ROUTING_LIMITATIONS)
                .child("Ordinary Settings and index rebuild are disabled in this launch. Close the app before editing the profile.")
                .when_some(section, |el, section| el.child(section))
                .into_any_element();
        }
        let handle = cx.weak_entity();
        let active_device = self.active_device().clone();

        let row = |label: &'static str, control: gpui::AnyElement| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme.metrics.space_4))
                .child(div().flex_grow(1.).child(label))
                .child(control)
        };
        let stepper = |id: &'static str,
                       value: String,
                       minus: Box<dyn Fn(&mut SettingsView)>,
                       plus: Box<dyn Fn(&mut SettingsView)>| {
            let decrease = handle.clone();
            let increase = handle.clone();
            div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.space_2))
                .child(
                    Button::new(format!("{id}-minus"), "−").on_click(move |_, _, cx| {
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
                    Button::new(format!("{id}-plus"), "+").on_click(move |_, _, cx| {
                        increase
                            .update(cx, |view, cx| {
                                plus(view);
                                view.mark_dirty(cx);
                            })
                            .ok();
                    }),
                )
                .into_any_element()
        };
        let toggle = |id: &'static str,
                      label: String,
                      selected: bool,
                      mutate: Box<dyn Fn(&mut SettingsView)>| {
            let target = handle.clone();
            div()
                .debug_selector(move || id.into())
                .child(
                    Button::new(id, label)
                        .selected(selected)
                        .on_click(move |_, _, cx| {
                            target
                                .update(cx, |view, cx| {
                                    mutate(view);
                                    view.mark_dirty(cx);
                                })
                                .ok();
                        }),
                )
                .into_any_element()
        };
        let device_picker = |cpu_id: &'static str,
                             gpu_id: &'static str,
                             off_id: &'static str,
                             selected: LlamaCppDevice,
                             mutate: DeviceMutator| {
            let button = |id: &'static str, label: &'static str, device: LlamaCppDevice| {
                let target = handle.clone();
                let mutate = mutate.clone();
                Button::new(id, label)
                    .selected(selected == device)
                    .on_click(move |_, _, cx| {
                        target
                            .update(cx, |view, cx| {
                                mutate(view, device);
                                view.mark_dirty(cx);
                            })
                            .ok();
                    })
            };
            div()
                .flex()
                .gap(px(theme.metrics.space_1))
                .child(button(cpu_id, "CPU", LlamaCppDevice::Cpu))
                .child(button(gpu_id, "GPU", LlamaCppDevice::Gpu))
                .child(button(off_id, "Off", LlamaCppDevice::Disabled))
                .into_any_element()
        };

        let appearance = div()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_3))
            .child(div().text_size(theme.typography.body).child("Appearance"))
            .child(row(
                "Text size",
                stepper(
                    "settings-font",
                    format!("{:.0} px", self.draft.ui.font_size),
                    Box::new(|v| v.draft.ui.font_size = (v.draft.ui.font_size - 1.0).max(10.0)),
                    Box::new(|v| v.draft.ui.font_size = (v.draft.ui.font_size + 1.0).min(28.0)),
                ),
            ))
            .child(row(
                "Interface size",
                stepper(
                    "settings-interface",
                    format!("{:.0} px", self.draft.ui.interface_size),
                    Box::new(|v| {
                        v.draft.ui.interface_size = (v.draft.ui.interface_size - 1.0).max(14.0)
                    }),
                    Box::new(|v| {
                        v.draft.ui.interface_size = (v.draft.ui.interface_size + 1.0).min(32.0)
                    }),
                ),
            ))
            .child(row(
                "Window controls",
                toggle(
                    "settings-controls",
                    if self.draft.ui.window_controls_left {
                        "Left"
                    } else {
                        "Right"
                    }
                    .to_string(),
                    self.draft.ui.window_controls_left,
                    Box::new(|v| {
                        v.draft.ui.window_controls_left = !v.draft.ui.window_controls_left
                    }),
                ),
            ))
            .child(row(
                "Diagnostic controls elsewhere",
                toggle(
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
                ),
            ));

        let models = |role| {
            self.service
                .as_ref()
                .map(|service| service.read(cx).component_control(service, role, &theme))
        };
        let embedding = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_3))
            .child(
                div()
                    .debug_selector(|| "standard-heading".into())
                    .text_size(theme.typography.body)
                    .child("Standard embeddings"),
            )
            .child(row(
                "Standard NPU (FLM)",
                toggle(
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
                ),
            ))
            .child(row(
                "Standard llama.cpp device",
                device_picker(
                    "settings-standard-cpu",
                    "settings-standard-gpu",
                    "settings-standard-off",
                    self.draft.embedding.standard.llamacpp_device,
                    Rc::new(|view, device| view.draft.embedding.standard.llamacpp_device = device),
                ),
            ))
            .children(models(SetupRole::StandardEmbedding))
            .children(models(SetupRole::NpuEmbedding))
            .child(
                div()
                    .debug_selector(|| "hq-heading".into())
                    .text_size(theme.typography.body)
                    .child("High-quality embeddings"),
            )
            .child(row(
                "High-quality lane",
                toggle(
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
                            crate::app_view::enable_hq_device(
                                &mut v.draft,
                                v.chooser.catalog.as_ref(),
                            );
                        }
                    }),
                ),
            ))
            .child(row(
                "HQ llama.cpp device",
                device_picker(
                    "settings-hq-cpu",
                    "settings-hq-gpu",
                    "settings-hq-off",
                    self.draft.embedding.high_quality.llamacpp_device,
                    Rc::new(|view, device| {
                        view.draft.embedding.high_quality.llamacpp_device = device
                    }),
                ),
            ))
            .children(models(SetupRole::HighQualityEmbedding))
            .child(
                div()
                    .debug_selector(|| "rerank-heading".into())
                    .text_size(theme.typography.body)
                    .child("Reranking"),
            )
            .child(row(
                "Rerank results",
                toggle(
                    "settings-rerank",
                    if self.draft.chat.rerank {
                        "Enabled"
                    } else {
                        "Disabled"
                    }
                    .to_string(),
                    self.draft.chat.rerank,
                    Box::new(|v| v.draft.chat.rerank = !v.draft.chat.rerank),
                ),
            ))
            .child(row(
                "Reranking llama.cpp device",
                device_picker(
                    "settings-rerank-cpu",
                    "settings-rerank-gpu",
                    "settings-rerank-off",
                    self.draft.reranking.llamacpp_device,
                    Rc::new(|view, device| view.draft.reranking.llamacpp_device = device),
                ),
            ))
            .children(models(SetupRole::Reranking));
        let search = div()
            .flex()
            .flex_col()
            .gap_3()
            .child("Search results")
            .child(row(
                "FTS candidates",
                stepper(
                    "settings-fts",
                    self.draft.chat.fts_limit.to_string(),
                    Box::new(|v| {
                        v.draft.chat.fts_limit = v.draft.chat.fts_limit.saturating_sub(5).max(1)
                    }),
                    Box::new(|v| v.draft.chat.fts_limit = (v.draft.chat.fts_limit + 5).min(1_000)),
                ),
            ))
            .child(row(
                "Semantic candidates",
                stepper(
                    "settings-semantic",
                    self.draft.chat.semantic_limit.to_string(),
                    Box::new(|v| {
                        v.draft.chat.semantic_limit =
                            v.draft.chat.semantic_limit.saturating_sub(5).max(1)
                    }),
                    Box::new(|v| {
                        v.draft.chat.semantic_limit = (v.draft.chat.semantic_limit + 5).min(1_000)
                    }),
                ),
            ))
            .child(row(
                "Returned nodes",
                stepper(
                    "settings-search-limit",
                    self.draft.chat.search_limit.to_string(),
                    Box::new(|v| {
                        v.draft.chat.search_limit =
                            v.draft.chat.search_limit.saturating_sub(1).max(1)
                    }),
                    Box::new(|v| {
                        v.draft.chat.search_limit = (v.draft.chat.search_limit + 1).min(100)
                    }),
                ),
            ))
            .child(row(
                "Hybrid semantic weight",
                stepper(
                    "settings-alpha",
                    format!("{:.1}", self.draft.chat.alpha),
                    Box::new(|v| v.draft.chat.alpha = (v.draft.chat.alpha - 0.1).max(0.0)),
                    Box::new(|v| v.draft.chat.alpha = (v.draft.chat.alpha + 0.1).min(1.0)),
                ),
            ))
            .child(row(
                "HQ semantic boost",
                stepper(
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
                ),
            ));
        let runtime = div()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_3))
            .child(div().text_size(theme.typography.body).child("Runtime"))
            .child(row(
                "Managed model limit (restart)",
                stepper(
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
                ),
            ))
            .child(row(
                "GPU runtime",
                toggle(
                    "settings-gpu-runtime",
                    format!("{:?}", self.draft.models.default_gpu_runtime),
                    true,
                    Box::new(|v| {
                        v.draft.models.default_gpu_runtime =
                            match v.draft.models.default_gpu_runtime {
                                GpuRuntimePreference::Vendor => GpuRuntimePreference::Vulkan,
                                GpuRuntimePreference::Vulkan => GpuRuntimePreference::Vendor,
                            };
                        v.rebuild_chat_choices();
                    }),
                ),
            ));

        let assistant = div()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_3))
            .child(div().text_size(theme.typography.body).child("Assistant"))
            .child(
                div()
                    .text_color(theme.colors.text_muted)
                    .child("System prompt"),
            )
            .child(self.system_prompt.clone());
        let reasoning = div().child(row(
            "Reasoning control",
            toggle(
                "settings-reasoning",
                format!("{:?}", self.draft.chat.reasoning_control),
                true,
                Box::new(|v| {
                    v.draft.chat.reasoning_control = match v.draft.chat.reasoning_control {
                        ReasoningControl::Request => ReasoningControl::Reload,
                        ReasoningControl::Reload => ReasoningControl::Request,
                    }
                }),
            ),
        ));
        let assistant = assistant
            .child(row(
                "Tool turns",
                stepper(
                    "settings-tool-turns",
                    self.draft.chat.max_tool_turns.to_string(),
                    Box::new(|v| {
                        v.draft.chat.max_tool_turns =
                            v.draft.chat.max_tool_turns.saturating_sub(1).max(1)
                    }),
                    Box::new(|v| {
                        v.draft.chat.max_tool_turns = (v.draft.chat.max_tool_turns + 1).min(32)
                    }),
                ),
            ))
            .child(row(
                "Unchanged-call repeats",
                stepper(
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
                ),
            ));

        let expert_toggle = {
            let target = handle.clone();
            Button::new(
                "settings-expert",
                if self.show_expert {
                    "Hide expert settings"
                } else {
                    "Show expert settings"
                },
            )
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
            Button::new(
                "settings-save",
                if self.is_dirty() { "Save" } else { "Saved" },
            )
            .style(ButtonStyle::Filled)
            .disabled(!self.is_dirty())
            .on_click(move |_, _, cx| {
                target
                    .update(cx, |_, cx| cx.emit(SettingsSaveRequested))
                    .ok();
            })
        };
        let rebuild_standard = {
            let target = handle.clone();
            Button::new(
                "settings-rebuild-standard",
                "Rebuild standard semantic index",
            )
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
            Button::new("settings-rebuild-hq", "Rebuild HQ semantic index").on_click(
                move |_, _, cx| {
                    target
                        .update(cx, |_view, cx| {
                            cx.emit(SettingsRebuildRequested(EmbeddingTarget::HighQuality))
                        })
                        .ok();
                },
            )
        };

        let body = div()
            .id(if self.backend {
                "backend-body"
            } else {
                "settings-body"
            })
            .debug_selector(|| "settings-viewport".into())
            .pr(px(theme.metrics.space_2))
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.space_4))
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(if self.backend {
                        "Backend Settings"
                    } else {
                        "Application Settings"
                    })
                    .child(expert_toggle),
            )
            .when(!self.backend, |settings| {
                settings
                    .child(appearance)
                    .child(assistant)
                    .child(search)
                    .when(self.show_expert, |s| {
                        s.child("Default import file")
                            .child(self.import_file.clone())
                            .child("Schema directory")
                            .child(self.schema_dir.clone())
                            .child("Database directory (restart required)")
                            .child(self.db_path.clone())
                            .child(div().text_color(theme.colors.warning).child(
                                "Vector dimension changes require restart and index rebuild.",
                            ))
                            .child(row(
                                "Standard vector dimensions",
                                stepper(
                                    "settings-standard-dims",
                                    self.draft.storage.embedding_dimensions.to_string(),
                                    Box::new(|v| {
                                        v.draft.storage.embedding_dimensions = v
                                            .draft
                                            .storage
                                            .embedding_dimensions
                                            .saturating_sub(128)
                                            .max(128)
                                    }),
                                    Box::new(|v| {
                                        v.draft.storage.embedding_dimensions =
                                            v.draft.storage.embedding_dimensions.saturating_add(128)
                                    }),
                                ),
                            ))
                            .child(row(
                                "HQ vector dimensions",
                                stepper(
                                    "settings-hq-dims",
                                    self.draft
                                        .storage
                                        .high_quality_embedding_dimensions
                                        .to_string(),
                                    Box::new(|v| {
                                        v.draft.storage.high_quality_embedding_dimensions = v
                                            .draft
                                            .storage
                                            .high_quality_embedding_dimensions
                                            .saturating_sub(512)
                                            .max(512)
                                    }),
                                    Box::new(|v| {
                                        v.draft.storage.high_quality_embedding_dimensions = v
                                            .draft
                                            .storage
                                            .high_quality_embedding_dimensions
                                            .saturating_add(512)
                                    }),
                                ),
                            ))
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
                    .child(embedding)
                    .when_some(self.retrieval_status.as_ref(), |s, status| {
                        s.child(
                            div()
                                .text_color(theme.colors.text_muted)
                                .child(status.clone()),
                        )
                    })
                    .when_some(self.service.as_ref(), |s, service| {
                        s.child(service.read(cx).engines(service, &theme))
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
                        .child(div().child("GPU model (blank = automatic)"))
                        .child(self.gpu_model.clone())
                        .child(div().child("NPU model (blank = automatic)"))
                        .child(self.npu_model.clone())
                        .child(div().child("CPU model (blank = automatic)"))
                        .child(self.cpu_model.clone())
                        .child(row(
                            "GPU temperature",
                            stepper(
                                "settings-gpu-temp",
                                format!("{:.1}", self.draft.chat.gpu.temperature.unwrap_or(0.3)),
                                Box::new(|v| {
                                    v.draft.chat.gpu.temperature = Some(
                                        (v.draft.chat.gpu.temperature.unwrap_or(0.3) - 0.1)
                                            .max(0.0),
                                    )
                                }),
                                Box::new(|v| {
                                    v.draft.chat.gpu.temperature = Some(
                                        (v.draft.chat.gpu.temperature.unwrap_or(0.3) + 0.1)
                                            .min(2.0),
                                    )
                                }),
                            ),
                        ))
                        .child(row(
                            "NPU temperature",
                            stepper(
                                "settings-npu-temp",
                                format!("{:.1}", self.draft.chat.npu.temperature.unwrap_or(0.3)),
                                Box::new(|v| {
                                    v.draft.chat.npu.temperature = Some(
                                        (v.draft.chat.npu.temperature.unwrap_or(0.3) - 0.1)
                                            .max(0.0),
                                    )
                                }),
                                Box::new(|v| {
                                    v.draft.chat.npu.temperature = Some(
                                        (v.draft.chat.npu.temperature.unwrap_or(0.3) + 0.1)
                                            .min(2.0),
                                    )
                                }),
                            ),
                        ))
                        .child(row(
                            "CPU temperature",
                            stepper(
                                "settings-cpu-temp",
                                format!("{:.1}", self.draft.chat.cpu.temperature.unwrap_or(0.3)),
                                Box::new(|v| {
                                    v.draft.chat.cpu.temperature = Some(
                                        (v.draft.chat.cpu.temperature.unwrap_or(0.3) - 0.1)
                                            .max(0.0),
                                    )
                                }),
                                Box::new(|v| {
                                    v.draft.chat.cpu.temperature = Some(
                                        (v.draft.chat.cpu.temperature.unwrap_or(0.3) + 0.1)
                                            .min(2.0),
                                    )
                                }),
                            ),
                        ))
                        .child(div().text_size(theme.typography.body).child(
                            if self.draft.chat.preferred_device == ChatDevice::Auto {
                                "GPU slot sampling (Auto does not force GPU)"
                            } else {
                                "Selected-device sampling"
                            },
                        ))
                        .child(row(
                            "Generation maximum",
                            stepper(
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
                            ),
                        ))
                        .child(row(
                            "Top-p",
                            stepper(
                                "settings-active-top-p",
                                format!("{:.2}", active_device.top_p.unwrap_or(0.9)),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.top_p =
                                        Some((device.top_p.unwrap_or(0.9) - 0.05).max(0.0));
                                }),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.top_p =
                                        Some((device.top_p.unwrap_or(0.9) + 0.05).min(1.0));
                                }),
                            ),
                        ))
                        .child(row(
                            "Top-k",
                            stepper(
                                "settings-active-top-k",
                                active_device.top_k.unwrap_or(0).to_string(),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.top_k =
                                        Some(device.top_k.unwrap_or(0).saturating_sub(5));
                                }),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.top_k =
                                        Some(device.top_k.unwrap_or(0).saturating_add(5));
                                }),
                            ),
                        ))
                        .child(row(
                            "Min-p",
                            stepper(
                                "settings-active-min-p",
                                format!("{:.2}", active_device.min_p.unwrap_or(0.05)),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.min_p =
                                        Some((device.min_p.unwrap_or(0.05) - 0.01).max(0.0));
                                }),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.min_p =
                                        Some((device.min_p.unwrap_or(0.05) + 0.01).min(1.0));
                                }),
                            ),
                        ))
                        .child(row(
                            "Frequency penalty",
                            stepper(
                                "settings-active-frequency",
                                format!("{:.1}", active_device.frequency_penalty.unwrap_or(0.0)),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.frequency_penalty = Some(
                                        (device.frequency_penalty.unwrap_or(0.0) - 0.1).max(-2.0),
                                    );
                                }),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.frequency_penalty = Some(
                                        (device.frequency_penalty.unwrap_or(0.0) + 0.1).min(2.0),
                                    );
                                }),
                            ),
                        ))
                        .child(row(
                            "Presence penalty",
                            stepper(
                                "settings-active-presence",
                                format!("{:.1}", active_device.presence_penalty.unwrap_or(0.0)),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.presence_penalty = Some(
                                        (device.presence_penalty.unwrap_or(0.0) - 0.1).max(-2.0),
                                    );
                                }),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.presence_penalty = Some(
                                        (device.presence_penalty.unwrap_or(0.0) + 0.1).min(2.0),
                                    );
                                }),
                            ),
                        ))
                        .child(row(
                            "Repetition penalty",
                            stepper(
                                "settings-active-repetition",
                                format!("{:.1}", active_device.repetition_penalty.unwrap_or(1.0)),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.repetition_penalty = Some(
                                        (device.repetition_penalty.unwrap_or(1.0) - 0.1).max(0.0),
                                    );
                                }),
                                Box::new(|v| {
                                    let device = v.active_device_mut();
                                    device.repetition_penalty = Some(
                                        (device.repetition_penalty.unwrap_or(1.0) + 0.1).min(3.0),
                                    );
                                }),
                            ),
                        ))
                        .child(
                            div()
                                .flex()
                                .gap(px(theme.metrics.space_3))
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
            .child(body)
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
