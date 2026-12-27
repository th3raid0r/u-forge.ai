use super::*;
use crate::ui::theme::UiTheme;
use gpui::{AnyElement, Entity, component::button::Button, div, prelude::*, px};
use std::sync::Arc;
use u_forge_core::lemonade::{EmbeddedLemonade, LemonadeConnection};

impl SetupPanel {
    pub(crate) fn with_managed_server(mut self, server: Option<&Arc<EmbeddedLemonade>>) -> Self {
        // The app replaces the panel on reconnect. Never keep the previous launch alive.
        self.managed = server.map(Arc::downgrade).unwrap_or_default();
        self
    }

    fn managed_connection(&self) -> Option<Arc<LemonadeConnection>> {
        if self.ownership != LemonadeOwnership::Embedded {
            return None;
        }
        self.managed.upgrade()?.running_connection()
    }

    pub(super) fn management_row(&self, service: &Entity<Self>, theme: &UiTheme) -> AnyElement {
        let row = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(theme.metrics.space_2));
        if self.managed_connection().is_none() {
            let reason = if self.ownership == LemonadeOwnership::External
                && !self.catalog.base_url.is_empty()
            {
                "Management UI and API keys are available only for Lemonade started by u-forge."
            } else {
                "Managed Lemonade is not running. Its management UI and API keys are unavailable."
            };
            return row
                .text_color(theme.colors.text_muted)
                .child(reason)
                .into_any_element();
        }
        let service = service.clone();
        row.child(
            Button::new("lemonade-open-app")
                .label("Open Lemonade management UI")
                .on_click(move |_, _, cx| {
                    service.update(cx, |panel, cx| {
                        if let Some(connection) = panel.managed_connection() {
                            cx.open_url(&format!("{}/app", connection.origin()));
                        }
                        cx.notify();
                    });
                }),
        )
        .into_any_element()
    }
}
