//! Sampling edits belong to a power profile and a device slot, not the active model.
use super::*;
use u_forge_core::ChatConfig;

fn has_overrides(slot: &ChatDeviceConfig) -> bool {
    slot.temperature.is_some()
        || slot.top_p.is_some()
        || slot.top_k.is_some()
        || slot.min_p.is_some()
        || slot.frequency_penalty.is_some()
        || slot.presence_penalty.is_some()
        || slot.repetition_penalty.is_some()
        || slot.seed.is_some()
}

fn clear_overrides(slot: &mut ChatDeviceConfig) {
    slot.temperature = None;
    slot.top_p = None;
    slot.top_k = None;
    slot.min_p = None;
    slot.frequency_penalty = None;
    slot.presence_penalty = None;
    slot.repetition_penalty = None;
    slot.seed = None;
}

type EditSlot = fn(&mut ChatConfig) -> &mut ChatDeviceConfig;

struct Slot {
    name: &'static str,
    edit: EditSlot,
    view: gpui::WeakEntity<SettingsView>,
}

impl Slot {
    fn row<T: Copy + Default + PartialEq + std::fmt::Display + 'static>(
        &self,
        key: &str,
        field: &str,
        value: Option<T>,
        set: fn(&mut ChatDeviceConfig, Option<T>),
        steps: impl FnOnce(T) -> (T, T),
    ) -> gpui::Div {
        let title = format!("{} {field}", self.name);
        let id = format!("settings-{}-{key}", self.name.to_ascii_lowercase());
        let button = |suffix: &str, label: &'static str, next: Option<T>| {
            let view = self.view.clone();
            let edit = self.edit;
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
                            set(edit(&mut view.draft.chat), next);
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

impl SettingsView {
    pub(super) fn sampling_section(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let chat = &self.draft.chat;
        let inherited = ![&chat.gpu, &chat.npu, &chat.cpu]
            .into_iter()
            .any(has_overrides);
        let defaults = Button::new("settings-sampling-defaults")
            .small()
            .label("Use Lemonade defaults")
            .selected(inherited)
            .disabled(inherited)
            .tooltip("Clear sampling overrides for all three slots in this power profile")
            .on_click(cx.listener(|view, _, _, cx| {
                let chat = &mut view.draft.chat;
                for slot in [&mut chat.gpu, &mut chat.npu, &mut chat.cpu] {
                    clear_overrides(slot);
                }
                view.mark_dirty(cx);
            }));
        let status = if inherited {
            "All slots inherit Lemonade defaults. No sampling overrides are sent."
        } else {
            "Only overrides for the slot in use are sent. Resetting clears all three slots in this power profile."
        };
        let mut section = div()
            .flex_none()
            .max_w(gpui::rems(34.))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        Label::new(format!("Sampling · {}", chat.mode().label())).font_semibold(),
                    )
                    .child(
                        div()
                            .debug_selector(|| "settings-sampling-defaults".into())
                            .child(defaults),
                    ),
            )
            .child(Label::new(status).whitespace_normal());

        let slots: [(&'static str, &ChatDeviceConfig, EditSlot); 3] = [
            ("GPU", &chat.gpu, |c| &mut c.gpu),
            ("NPU", &chat.npu, |c| &mut c.npu),
            ("CPU", &chat.cpu, |c| &mut c.cpu),
        ];
        for (name, device, edit) in slots {
            let slot = Slot {
                name,
                edit,
                view: cx.weak_entity(),
            };
            section = section
                .child(Label::new(format!("{name} slot")).mt_2().font_semibold())
                .child(slot.row(
                    "temp",
                    "temperature",
                    device.temperature,
                    |s, v| s.temperature = v,
                    decimal(0.1, 0., 2.),
                ))
                .child(slot.row(
                    "top-p",
                    "top-p",
                    device.top_p,
                    |s, v| s.top_p = v,
                    decimal(0.05, 0., 1.),
                ))
                .child(slot.row(
                    "top-k",
                    "top-k",
                    device.top_k,
                    |s, v| s.top_k = v,
                    |v| (v.saturating_sub(5), v.saturating_add(5)),
                ))
                .child(slot.row(
                    "min-p",
                    "min-p",
                    device.min_p,
                    |s, v| s.min_p = v,
                    decimal(0.01, 0., 1.),
                ))
                .child(slot.row(
                    "frequency",
                    "frequency penalty",
                    device.frequency_penalty,
                    |s, v| s.frequency_penalty = v,
                    decimal(0.1, -2., 2.),
                ))
                .child(slot.row(
                    "presence",
                    "presence penalty",
                    device.presence_penalty,
                    |s, v| s.presence_penalty = v,
                    decimal(0.1, -2., 2.),
                ))
                .child(slot.row(
                    "repetition",
                    "repetition penalty",
                    device.repetition_penalty,
                    |s, v| s.repetition_penalty = v,
                    decimal(0.1, 0., 3.),
                ))
                .child(slot.row(
                    "seed",
                    "seed",
                    device.seed,
                    |s, v| s.seed = v,
                    |v| (v.saturating_sub(1), v.saturating_add(1)),
                ));
        }
        section
    }
}
