//! Workspace status readouts. Interactive controls live in Component.
use super::theme::UiTheme;
use gpui::component::{label::Label, tooltip::Tooltip};
use gpui::{
    App, ElementId, IntoElement, ParentElement, RenderOnce, SharedString, Window, div, prelude::*,
    px,
};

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
            .h(theme.metrics.control_height_small)
            .max_w(px(360.0))
            .px(px(theme.metrics.space_2))
            .rounded(px(theme.metrics.radius_small))
            .truncate()
            .text_size(theme.typography.chrome)
            .text_color(color)
            .child(Label::new(self.label));
        if let Some(tooltip) = self.tooltip {
            item = item.tooltip({
                let text = tooltip;
                move |window, cx| Tooltip::new(text.clone()).build(window, cx)
            });
        }
        item
    }
}
