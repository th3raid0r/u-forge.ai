//! Shared workspace rows and status readouts.
use super::theme::UiTheme;
use gpui::assets::IconName as Glyph;
use gpui::component::{
    ActiveTheme, Selectable,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    h_flex,
    label::Label,
    list::ListItem,
    tooltip::Tooltip,
};
use gpui::{
    App, ElementId, IntoElement, ParentElement, RenderOnce, SharedString, Window, div, prelude::*,
    px,
};
use u_forge_core::routing_policy::ManualRoutingPreference as PowerMode;

pub(crate) fn power_icon(mode: PowerMode) -> Glyph {
    match mode {
        PowerMode::Performance => Glyph::Zap,
        PowerMode::PowerSaver => Glyph::Leaf,
    }
}

pub(crate) fn power_button(id: &'static str, mode: PowerMode, selected: bool, cx: &App) -> Button {
    Button::new(id)
        .icon(power_icon(mode))
        .selected(selected)
        .when(selected, |button| {
            let fill = match mode {
                PowerMode::Performance => cx.theme().danger,
                PowerMode::PowerSaver => cx.theme().success,
            };
            button.custom(
                ButtonCustomVariant::new(cx)
                    .color(fill)
                    .active(fill)
                    .hover(fill)
                    .foreground(UiTheme::get(cx).colors.text_inverse.into()),
            )
        })
}

pub(crate) fn power_help(mode: PowerMode) -> &'static str {
    match mode {
        PowerMode::Performance => "Performance · Auto prefers GPU, then NPU, then CPU.",
        PowerMode::PowerSaver => "Power saver · Auto prefers NPU, then CPU, and avoids GPU.",
    }
}

/// Give the virtual list a full-width layout root, but keep short rows
/// and their hit targets at their natural width.
pub(crate) fn dock_list_row(item: ListItem) -> gpui::AnyElement {
    h_flex()
        .w_full()
        .child(item.min_w_0().py_0().role(gpui::Role::ListItem))
        .into_any_element()
}

/// Component 1.0's ListItem content can push its suffix out of the dock.
/// Keep the action a sibling, with only the title allowed to shrink.
pub(crate) fn row_with_action(title: impl IntoElement + Styled, action: Button) -> gpui::Div {
    h_flex()
        .gap_1()
        .child(title.min_w_0().flex_shrink_1())
        .child(action)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    Muted,
    Normal,
    Success,
    Warning,
    Danger,
}

#[derive(IntoElement)]
pub struct StatusItem {
    id: ElementId,
    label: SharedString,
    tone: StatusTone,
    tooltip: Option<SharedString>,
}

impl StatusItem {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            tone: StatusTone::Normal,
            tooltip: None,
        }
    }

    pub fn tone(mut self, tone: StatusTone) -> Self {
        self.tone = tone;
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }
}
impl RenderOnce for StatusItem {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = *UiTheme::get(cx);
        let color = match self.tone {
            StatusTone::Muted => theme.colors.text_muted,
            StatusTone::Normal => theme.colors.text,
            StatusTone::Success => theme.colors.success,
            StatusTone::Warning => theme.colors.warning,
            StatusTone::Danger => theme.colors.danger,
        };
        let mut item = div()
            .id(self.id)
            .flex()
            .items_center()
            .gap(px(theme.metrics.space_2))
            .min_h(theme.metrics.control_height_small)
            .max_w(px(360.0))
            .px(px(theme.metrics.space_2))
            .rounded(px(theme.metrics.radius_small))
            .truncate()
            .text_size(theme.typography.chrome);
        if let Some(tooltip) = self.tooltip {
            if tooltip != self.label {
                item = item
                    .role(gpui::Role::Status)
                    .aria_description(tooltip.clone());
            }
            item = item.tooltip(move |window, cx| {
                Tooltip::new(tooltip.clone())
                    .max_w(px(420.0))
                    .build(window, cx)
            });
        }
        item.child(
            Label::new(self.label)
                .min_w_0()
                .truncate()
                .text_color(color),
        )
    }
}
