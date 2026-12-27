use super::*;
use crate::ui::theme::UiTheme;
use gpui::{
    AnyElement, ClipboardItem, Entity, Task, component::button::Button, div, prelude::*, px,
};
use std::{sync::Arc, time::Duration};
use u_forge_core::lemonade::{EmbeddedLemonade, LemonadeConnection};

pub(super) struct ManagedServer {
    connection: Box<dyn Fn() -> Option<Arc<LemonadeConnection>>>,
    feedback: Option<&'static str>,
    confirming: Option<Task<()>>,
}

#[derive(Clone, Copy)]
enum Key {
    Inference,
    Admin,
}

impl Key {
    fn credential(self, connection: &LemonadeConnection) -> Option<&str> {
        match self {
            Self::Inference => connection.api_credential(),
            Self::Admin => connection.admin_api_credential(),
        }
    }

    fn feedback(self, copied: bool) -> &'static str {
        match (self, copied) {
            (Self::Inference, true) => "Inference API key copied.",
            (Self::Admin, true) => "Admin API key copied.",
            (Self::Inference, false) => "Could not confirm copying the inference API key.",
            (Self::Admin, false) => "Could not confirm copying the admin API key.",
        }
    }
}

impl SetupPanel {
    pub(crate) fn with_managed_server(mut self, server: Option<&Arc<EmbeddedLemonade>>) -> Self {
        // The app replaces the panel on reconnect. Never keep the previous launch alive.
        self.managed = server.map(|server| {
            let server = Arc::downgrade(server);
            ManagedServer {
                connection: Box::new(move || server.upgrade()?.running_connection()),
                feedback: None,
                confirming: None,
            }
        });
        self
    }

    fn managed_connection(&self) -> Option<Arc<LemonadeConnection>> {
        if self.ownership != LemonadeOwnership::Embedded {
            return None;
        }
        (self.managed.as_ref()?.connection)()
    }

    fn copy_key(&mut self, key: Key, cx: &mut Context<Self>) {
        cx.notify();
        let Some(connection) = self.managed_connection() else {
            return;
        };
        let Some(server) = &mut self.managed else {
            return;
        };
        server.confirming = None;
        let Some(value) = key.credential(&connection) else {
            server.feedback = Some(key.feedback(false));
            return;
        };
        server.feedback = None;
        cx.write_to_clipboard(ClipboardItem::new_string(value.to_owned()));
        // GPUI's write has no result. Wayland delivers the new selection asynchronously.
        // Replacing the panel or copying again drops the pending confirmation.
        server.confirming = Some(cx.spawn(async move |panel, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            panel
                .update(cx, |panel, cx| {
                    let Some(connection) = panel.managed_connection() else {
                        return;
                    };
                    let copied = cx
                        .read_from_clipboard()
                        .and_then(|item| item.text())
                        .is_some_and(|text| Some(text.as_str()) == key.credential(&connection));
                    if let Some(server) = &mut panel.managed {
                        server.feedback = Some(key.feedback(copied));
                    }
                    cx.notify();
                })
                .ok();
        }));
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
        let open = service.clone();
        let copy = |id: &'static str, label: &'static str, key| {
            let service = service.clone();
            Button::new(id).label(label).on_click(move |_, _, cx| {
                service.update(cx, |panel, cx| panel.copy_key(key, cx));
            })
        };
        row.child(
            Button::new("lemonade-open-app")
                .label("Open Lemonade management UI")
                .on_click(move |_, _, cx| {
                    open.update(cx, |panel, cx| {
                        if let Some(connection) = panel.managed_connection() {
                            cx.open_url(&format!("{}/app", connection.origin()));
                        }
                        cx.notify();
                    });
                }),
        )
        .child(copy(
            "lemonade-copy-inference",
            "Copy inference API key",
            Key::Inference,
        ))
        .child(copy(
            "lemonade-copy-admin",
            "Copy admin API key",
            Key::Admin,
        ))
        .child(
            div().w_full().child(
                self.managed
                    .as_ref()
                    .and_then(|server| server.feedback)
                    .unwrap_or("Use the admin API key for management."),
            ),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{settings_view::SettingsView, ui::click_control};
    use gpui::{TestAppContext, VisualTestContext};

    fn launch(port: u16) -> SetupPanel {
        let connection = Arc::new(
            LemonadeConnection::with_credentials(
                &format!("http://127.0.0.1:{port}/api/v1"),
                LemonadeOwnership::Embedded,
                Some(format!("inference-{port}")),
                Some(format!("admin-{port}")),
                Default::default(),
            )
            .unwrap(),
        );
        let mut catalog = LemonadeServerCatalog::default();
        catalog.base_url = connection.api_base().to_owned();
        let mut panel = SetupPanel::new(connection.ownership(), &catalog, &AppConfig::default());
        panel.managed = Some(ManagedServer {
            connection: Box::new(move || Some(connection.clone())),
            feedback: None,
            confirming: None,
        });
        panel
    }

    fn confirm(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(Duration::from_millis(150));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn management_actions_follow_the_active_launch_and_confirm_only_matching_clipboard(
        cx: &mut TestAppContext,
    ) {
        cx.update(UiTheme::init);
        let service = cx.new(|_| launch(13306));
        let (_, cx) = cx.add_window_view(|_, cx| {
            let mut settings = SettingsView::new(AppConfig::default(), None, cx);
            settings.bind_service(&service, cx);
            settings
        });
        cx.run_until_parked();
        let feedback = |cx: &VisualTestContext| {
            service.read_with(cx, |panel, _| panel.managed.as_ref().unwrap().feedback)
        };
        click_control(cx, "Open Lemonade management UI");
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("http://127.0.0.1:13306/app")
        );
        click_control(cx, "Copy inference API key");
        assert!(feedback(cx).is_none());
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("inference-13306")
        );
        confirm(cx);
        assert_eq!(feedback(cx), Some("Inference API key copied."));

        // Change the backing service without rerendering the old buttons.
        service.update(cx, |panel, _| *panel = launch(13311));
        click_control(cx, "Copy admin API key");
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("admin-13311")
        );
        confirm(cx);
        assert_eq!(feedback(cx), Some("Admin API key copied."));
        click_control(cx, "Open Lemonade management UI");
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("http://127.0.0.1:13311/app")
        );
        click_control(cx, "Copy inference API key");
        cx.write_to_clipboard(ClipboardItem::new_string("replacement".into()));
        confirm(cx);
        assert_eq!(
            feedback(cx),
            Some("Could not confirm copying the inference API key.")
        );

        service.update(cx, |panel, _| panel.managed = None);
        click_control(cx, "Copy admin API key");
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("replacement")
        );
        service.update(cx, |panel, cx| {
            *panel = launch(13312);
            panel.ownership = LemonadeOwnership::External;
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, _| {
            assert!(
                !gpui::base::test_support::snapshots(window)
                    .iter()
                    .any(|control| {
                        matches!(
                            control.label(),
                            Some(
                                "Open Lemonade management UI"
                                    | "Copy admin API key"
                                    | "Copy inference API key"
                            )
                        )
                    })
            )
        });
    }
}
