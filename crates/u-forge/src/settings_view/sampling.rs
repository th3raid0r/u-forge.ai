//! Expert edits target a canonical catalog identity, independently of routing.
use super::*;
use gpui::component::menu::PopupMenuItem;
use u_forge_core::{
    config::{LegacySampling, SamplingOverrides, SamplingProfiles},
    lemonade::{Capability, catalog::LogicalModelId},
};

pub(super) type Combination = (LogicalModelId, bool);

struct Slot {
    target: Combination,
    view: gpui::WeakEntity<SettingsView>,
}

impl Slot {
    fn row<T: Copy + Default + PartialEq + std::fmt::Display + 'static>(
        &self,
        key: &str,
        field: &str,
        value: Option<T>,
        set: fn(&mut SamplingOverrides, Option<T>),
        steps: impl FnOnce(T) -> (T, T),
    ) -> gpui::Div {
        let title = field.to_string();
        let id = format!("settings-sampling-{key}");
        let button = |suffix: &str, label: &'static str, next: Option<T>| {
            let view = self.view.clone();
            let (model, thinking) = self.target.clone();
            let id = format!("{id}-{suffix}");
            let action = match next {
                Some(number) => format!("Set {title} to {number}"),
                None => format!("Clear {title} override"),
            };
            div().debug_selector(|| id.clone()).child(
                Button::new(id)
                    .small()
                    .label(label)
                    .accessibility_label(action.clone())
                    .tooltip(action)
                    .disabled(next == value)
                    .on_click(move |_, _, cx| {
                        view.update(cx, |view, cx| {
                            let profiles = &mut view.draft.chat.sampling;
                            let mut values = profiles.get(&model, thinking);
                            set(&mut values, next);
                            profiles.set(model.clone(), thinking, values);
                            view.chooser.edit_sampling = Some((model.clone(), thinking));
                            view.mark_dirty(cx);
                        })
                        .ok();
                    }),
            )
        };
        // With no value, the actions explicitly offer zero or one step up.
        // Don't imply we know what number Lemonade would choose.
        let (lower, higher) = steps(value.unwrap_or_default());
        let display = value.map_or_else(|| "Inherited".to_owned(), |v| format!("Override: {v}"));
        div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap_2()
            .child(Label::new(title.clone()).whitespace_normal())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(button(
                        "minus",
                        if value.is_some() { "−" } else { "Set 0" },
                        Some(if value.is_some() { lower } else { T::default() }),
                    ))
                    .child(
                        Label::new(display)
                            .id(format!("{id}-value"))
                            .min_w(px(100.))
                            .text_center(),
                    )
                    .child(button("plus", "+", Some(higher)))
                    .child(button("clear", "Clear", None)),
            )
    }
}

fn decimal(step: f64, min: f64, max: f64) -> impl FnOnce(f32) -> (f32, f32) {
    move |value| {
        // Avoid accumulating binary step error (e.g. 0.3 - 0.1 - 0.1 - 0.1).
        let adjust = |delta: f64| {
            let next = f64::from(value) + delta;
            ((next * 1e6).round() / 1e6).clamp(min, max) as f32
        };
        (adjust(-step), adjust(step))
    }
}

fn describe((model, thinking): &Combination) -> String {
    format!(
        "{} · thinking {}",
        model.as_str(),
        if *thinking { "on" } else { "off" }
    )
}

fn legacy_summary(entry: &LegacySampling) -> String {
    let mut fields = vec![format!("{} · {:?}", entry.mode.label(), entry.device)];
    if let Some(id) = &entry.model {
        fields.push(format!("picker: {}", id.as_str()));
    }
    if let Some(id) = &entry.registration {
        fields.push(format!("pin: {id}"));
    }
    fields.push(override_summary(entry.values));
    fields.join(" · ")
}

fn override_summary(v: SamplingOverrides) -> String {
    let mut fields = Vec::new();
    for (name, value) in [
        ("temperature", v.temperature),
        ("top-p", v.top_p),
        ("min-p", v.min_p),
        ("frequency penalty", v.frequency_penalty),
        ("presence penalty", v.presence_penalty),
        ("repetition penalty", v.repetition_penalty),
    ] {
        if let Some(value) = value {
            fields.push(format!("{name}: {value}"));
        }
    }
    if let Some(k) = v.top_k {
        fields.push(format!("top-k: {k}"));
    }
    if let Some(seed) = v.seed {
        fields.push(format!("seed: {seed}"));
    }
    fields.join(" · ")
}

#[derive(Clone)]
enum Previous {
    Device(usize, LegacySampling),
    Registration(Combination, SamplingOverrides),
}

impl Previous {
    fn current(&self, profiles: &SamplingProfiles) -> bool {
        match self {
            Self::Device(i, entry) => profiles.legacy.get(*i) == Some(entry),
            Self::Registration((id, on), values) => profiles.get(id, *on) == *values,
        }
    }

    fn actions(
        self,
        i: usize,
        target: Option<Combination>,
        profiles: &SamplingProfiles,
        cx: &mut Context<SettingsView>,
    ) -> gpui::Div {
        let (prefix, values, copy, occupied) = match &self {
            Self::Device(_, entry) => (
                "sampling",
                entry.values,
                "Copy to selected profile",
                "Selected profile has overrides",
            ),
            Self::Registration(_, values) => (
                "sampling-alias",
                *values,
                "Copy to shared profile",
                "Shared profile has overrides",
            ),
        };
        let mut actions = div().flex().flex_wrap().gap_2();
        if let Some((model, thinking)) = target {
            let empty = profiles.get(&model, thinking) == SamplingOverrides::default();
            let key = format!("{prefix}-copy-{i}");
            let source = self.clone();
            actions = actions.child(
                div().debug_selector(|| key.clone()).child(
                    Button::new(key)
                        .small()
                        .label(if empty { copy } else { occupied })
                        .disabled(!empty)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let profiles = &mut view.draft.chat.sampling;
                            if source.current(profiles)
                                && profiles.get(&model, thinking) == SamplingOverrides::default()
                            {
                                profiles.set(model.clone(), thinking, values);
                                view.chooser.edit_sampling = Some((model.clone(), thinking));
                                view.mark_dirty(cx);
                            }
                        })),
                ),
            );
        }
        let key = format!("{prefix}-remove-{i}");
        actions.child(
            div().debug_selector(|| key.clone()).child(
                Button::new(key)
                    .small()
                    .label("Remove old entry")
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let profiles = &mut view.draft.chat.sampling;
                        if self.current(profiles) {
                            match &self {
                                Self::Device(i, _) => {
                                    profiles.legacy.remove(*i);
                                }
                                Self::Registration((id, on), _) => {
                                    profiles.set(id.clone(), *on, SamplingOverrides::default())
                                }
                            }
                            view.mark_dirty(cx);
                        }
                    })),
            ),
        )
    }
}

impl SettingsView {
    fn sampling_picker(
        &self,
        models: Vec<LogicalModelId>,
        target: &Combination,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let (model, thinking) = target.clone();
        let selected = model.clone();
        let picker = Button::new("settings-sampling-model")
            .small()
            .label("Choose model ▾")
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    let items = models
                        .iter()
                        .cloned()
                        .map(|id| {
                            PopupMenuItem::new(id.as_str().to_owned())
                                .checked(id == selected)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.chooser.edit_sampling = Some((id.clone(), thinking));
                                    cx.notify();
                                }))
                        })
                        .collect::<Vec<_>>();
                    let focus = window.focused(cx).unwrap_or_else(|| view.focus.clone());
                    view.chooser.backend_menu = Some(crate::ui::popup::Popup::open(
                        event.position(),
                        focus,
                        window,
                        cx,
                        |view| &mut view.chooser.backend_menu,
                        |menu| {
                            items
                                .into_iter()
                                .fold(menu.scrollable(true), |menu, item| menu.item(item))
                        },
                    ));
                }),
            );
        let mut buttons = div().flex().items_center().flex_wrap().gap_2().child(
            div()
                .debug_selector(|| "settings-sampling-model".into())
                .child(picker),
        );
        for (enabled, name, id) in [
            (false, "Thinking off", "settings-sampling-off"),
            (true, "Thinking on", "settings-sampling-on"),
        ] {
            let model = model.clone();
            buttons = buttons.child(
                div().debug_selector(move || id.into()).child(
                    Button::new(id)
                        .small()
                        .label(name)
                        .selected(enabled == thinking)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.chooser.edit_sampling = Some((model.clone(), enabled));
                            cx.notify();
                        })),
                ),
            );
        }
        buttons
    }

    // Older overrides written before grouping are not dispatched. Keep them
    // recoverable without making the exact routing key an editable profile.
    fn registration_overrides(
        &self,
        mut section: gpui::Div,
        aliases: Vec<(LogicalModelId, LogicalModelId)>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let profiles = &self.draft.chat.sampling;
        let mut i = 0;
        for (alias, canonical) in aliases {
            for thinking in [false, true] {
                let values = profiles.get(&alias, thinking);
                if values == SamplingOverrides::default() {
                    continue;
                }
                if i == 0 {
                    section = section.child(Label::new("Previous registration overrides").font_semibold())
                        .child(Label::new("Not sent with this catalog. Copy to an empty shared profile or keep the current values, then remove the old entry when finished.").whitespace_normal());
                }
                let target = (canonical.clone(), thinking);
                let source = Previous::Registration((alias.clone(), thinking), values);
                section = section
                    .child(
                        Label::new(format!(
                            "{} → {} · {}",
                            alias.as_str(),
                            describe(&target),
                            override_summary(values)
                        ))
                        .whitespace_normal(),
                    )
                    .child(source.actions(i, Some(target), profiles, cx));
                i += 1;
            }
        }
        section
    }

    fn legacy_sampling(
        &self,
        mut section: gpui::Div,
        target: Option<&Combination>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let profiles = &self.draft.chat.sampling;
        if profiles.legacy.is_empty() {
            return section;
        }
        section = section.child(Label::new("Previous device overrides").font_semibold())
            .child(Label::new("Not sent: old slots did not record a thinking state. Copy to an empty profile above, then remove the old entry when finished.").whitespace_normal());
        for (i, entry) in profiles.legacy.iter().enumerate() {
            let source = Previous::Device(i, entry.clone());
            section = section
                .child(Label::new(legacy_summary(entry)).whitespace_normal())
                .child(source.actions(i, target.cloned(), profiles, cx));
        }
        section
    }

    pub(super) fn sampling_section(&self, cx: &mut Context<Self>) -> gpui::Div {
        // A read-only refresh can group a registration without reactivating
        // the session. Its dispatch key remains editable until the panel changes.
        let active = &self.chooser.active_sampling;
        let rows = self
            .chooser
            .catalog
            .as_ref()
            .map(|c| c.logical_models(Capability::TextGeneration))
            .unwrap_or_default();
        let catalog_id = |id: &LogicalModelId| {
            rows.iter()
                .find(|row| row.represents(id))
                .map_or_else(|| id.clone(), |row| row.id.clone())
        };
        let edit_id = |id: &LogicalModelId| {
            if active.as_ref().is_some_and(|(current, _)| current == id) {
                id.clone()
            } else {
                catalog_id(id)
            }
        };
        let sampling = &self.draft.chat.sampling;
        let picker = self.draft.chat_picker();
        let saved = sampling.models().collect::<std::collections::BTreeSet<_>>();
        let aliases = saved
            .iter()
            .filter_map(|&id| {
                let shared = edit_id(id);
                (shared != *id).then(|| (id.clone(), shared))
            })
            .collect();
        let models = saved
            .into_iter()
            .chain(sampling.legacy.iter().filter_map(|e| e.model.as_ref()))
            .chain(picker.chat.iter())
            .chain(&picker.lineup)
            .chain(active.as_ref().map(|(id, _)| id))
            .map(edit_id)
            .chain(rows.iter().map(|row| row.id.clone()))
            .collect::<std::collections::BTreeSet<_>>();
        let mut section = div()
            .flex_none()
            .max_w(gpui::rems(34.))
            .flex()
            .flex_col()
            .gap_2()
            .child(Label::new("Sampling · shared across power modes").font_semibold())
            .child(
                Label::new(active.as_ref().map_or_else(
                    || "No active local chat model".into(),
                    |combination| format!("Active: {}", describe(combination)),
                ))
                .whitespace_normal(),
            );
        if let Some((id, _)) = active {
            let shared = catalog_id(id);
            if shared != *id {
                section = section.child(
                    Label::new(format!(
                        "The refreshed catalog groups this model under {}. Reconnect to use that profile.",
                        shared.as_str()
                    ))
                    .whitespace_normal(),
                );
            }
        }
        let target = self
            .chooser
            .edit_sampling
            .clone()
            .or_else(|| active.clone())
            .or_else(|| {
                self.draft
                    .chat
                    .logical_model
                    .clone()
                    .or_else(|| models.first().cloned())
                    .map(|id| (id, false))
            })
            .map(|(id, on)| (edit_id(&id), on));
        let Some(target) = target else {
            return self.legacy_sampling(
                section.child(Label::new("Refresh the catalog to choose a model.")),
                None,
                cx,
            );
        };
        let (model, thinking) = target.clone();
        let values = self.draft.chat.sampling.get(&model, thinking);
        let inherited = values == SamplingOverrides::default();
        let defaults = Button::new("settings-sampling-defaults")
            .small()
            .label("Use Lemonade defaults")
            .selected(inherited)
            .disabled(inherited)
            .tooltip("Clear only the selected model and thinking state")
            .on_click(cx.listener(move |view, _, _, cx| {
                view.draft
                    .chat
                    .sampling
                    .set(model.clone(), thinking, SamplingOverrides::default());
                view.chooser.edit_sampling = Some((model.clone(), thinking));
                view.mark_dirty(cx);
            }));
        section = section
            .child(
                Label::new(format!("Editing: {}", describe(&target)))
                    .font_semibold()
                    .whitespace_normal(),
            )
            .child(self.sampling_picker(models.into_iter().collect(), &target, cx))
            .child(
                div()
                    .debug_selector(|| "settings-sampling-defaults".into())
                    .child(defaults),
            )
            .child(
                Label::new("Inherited values are omitted. Lemonade supplies the defaults.")
                    .whitespace_normal(),
            );
        let slot = Slot {
            target: target.clone(),
            view: cx.weak_entity(),
        };
        let section = section
            .child(slot.row(
                "temp",
                "temperature",
                values.temperature,
                |s, v| s.temperature = v,
                decimal(0.1, 0., 2.),
            ))
            .child(slot.row(
                "top-p",
                "top-p",
                values.top_p,
                |s, v| s.top_p = v,
                decimal(0.05, 0., 1.),
            ))
            .child(slot.row(
                "top-k",
                "top-k",
                values.top_k,
                |s, v| s.top_k = v,
                |v| (v.saturating_sub(5), v.saturating_add(5)),
            ))
            .child(slot.row(
                "min-p",
                "min-p",
                values.min_p,
                |s, v| s.min_p = v,
                decimal(0.01, 0., 1.),
            ))
            .child(slot.row(
                "frequency",
                "frequency penalty",
                values.frequency_penalty,
                |s, v| s.frequency_penalty = v,
                decimal(0.1, -2., 2.),
            ))
            .child(slot.row(
                "presence",
                "presence penalty",
                values.presence_penalty,
                |s, v| s.presence_penalty = v,
                decimal(0.1, -2., 2.),
            ))
            .child(slot.row(
                "repetition",
                "repetition penalty",
                values.repetition_penalty,
                |s, v| s.repetition_penalty = v,
                decimal(0.1, 0., 3.),
            ))
            .child(slot.row(
                "seed",
                "seed",
                values.seed,
                |s, v| s.seed = v,
                |v| (v.saturating_sub(1), v.saturating_add(1)),
            ));
        let section = self.registration_overrides(section, aliases, cx);
        self.legacy_sampling(section, Some(&target), cx)
    }
}
