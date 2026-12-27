use super::*;
use crate::ui::theme::UiTheme;
use gpui::{
    AnyElement, ClipboardItem, Entity, Task, component::button::Button, div, prelude::*, px,
};
use std::{sync::Arc, time::Duration};
use u_forge_core::lemonade::{EmbeddedLemonade, LemonadeConnection};

type ConnectionCheck = Result<Option<Arc<LemonadeConnection>>, tokio::sync::TryLockError>;

pub(super) struct ManagedServer {
    connection: Box<dyn Fn() -> ConnectionCheck>,
    feedback: Option<&'static str>,
    copying: Option<Task<()>>,
    opening: Option<Task<()>>,
}

#[derive(Clone, Copy)]
enum Action {
    Open,
    Copy(Key),
    Confirm(Key),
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
                connection: Box::new(move || {
                    server
                        .upgrade()
                        .map_or(Ok(None), |s| s.try_running_connection())
                }),
                feedback: None,
                copying: None,
                opening: None,
            }
        });
        self
    }

    pub(super) fn managed_connection(&self) -> ConnectionCheck {
        if self.ownership != LemonadeOwnership::Embedded {
            return Ok(None);
        }
        self.managed
            .as_ref()
            .map_or(Ok(None), |server| (server.connection)())
    }

    fn manage(&mut self, action: Action, cx: &mut Context<Self>) {
        cx.notify();
        let check = self.managed_connection();
        let Some(server) = &mut self.managed else {
            return;
        };
        match action {
            Action::Copy(_) => {
                server.feedback = None;
                server.copying = None;
            }
            Action::Open => server.opening = None,
            Action::Confirm(_) => {}
        }
        let connection = match check {
            Err(_) => {
                server.defer(action, Duration::from_millis(16), cx);
                return;
            }
            Ok(None) => return,
            Ok(Some(connection)) => connection,
        };
        match action {
            Action::Open => cx.open_url(&format!("{}/app", connection.origin())),
            Action::Copy(key) => {
                let Some(value) = key.credential(&connection) else {
                    server.feedback = Some(key.feedback(false));
                    return;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(value.to_owned()));
                // Wayland delivers the selection asynchronously. GPUI's write has no result.
                server.defer(Action::Confirm(key), Duration::from_millis(100), cx);
            }
            Action::Confirm(key) => {
                let copied = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .is_some_and(|text| Some(text.as_str()) == key.credential(&connection));
                server.feedback = Some(key.feedback(copied));
            }
        }
    }

    pub(super) fn management_row(&self, service: &Entity<Self>, theme: &UiTheme) -> AnyElement {
        let row = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(theme.metrics.space_2));
        let button = |id: &'static str, label: &'static str, action| {
            let service = service.clone();
            Button::new(id).label(label).on_click(move |_, _, cx| {
                service.update(cx, |panel, cx| panel.manage(action, cx));
            })
        };
        row.child(button(
            "lemonade-open-app",
            "Open Lemonade management UI",
            Action::Open,
        ))
        .child(button(
            "lemonade-copy-inference",
            "Copy inference API key",
            Action::Copy(Key::Inference),
        ))
        .child(button(
            "lemonade-copy-admin",
            "Copy admin API key",
            Action::Copy(Key::Admin),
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

impl ManagedServer {
    // Replacing the panel cancels both tasks. Never carry a connection or key over a wait.
    fn defer(&mut self, action: Action, delay: Duration, cx: &mut Context<SetupPanel>) {
        let task = cx.spawn(async move |panel, cx| {
            cx.background_executor().timer(delay).await;
            panel.update(cx, |panel, cx| panel.manage(action, cx)).ok();
        });
        match action {
            Action::Open => self.opening = Some(task),
            Action::Copy(_) | Action::Confirm(_) => self.copying = Some(task),
        }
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
            connection: Box::new(move || Ok(Some(connection.clone()))),
            feedback: None,
            copying: None,
            opening: None,
        });
        panel
    }

    fn confirm(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(Duration::from_millis(150));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn monitor_contention_retries_clicks_and_confirmation_only_for_that_launch(
        cx: &mut TestAppContext,
    ) {
        cx.update(UiTheme::init);
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let service = cx.new(|_| {
            let mut panel = launch(13306);
            let connection = panel.managed_connection().unwrap();
            let monitor = lock.clone();
            panel.managed.as_mut().unwrap().connection = Box::new(move || {
                let _guard = monitor.try_lock()?;
                Ok(connection.clone())
            });
            panel
        });
        let (_, cx) = cx.add_window_view(|_, cx| {
            let mut settings = SettingsView::new(AppConfig::default(), None, cx);
            settings.bind_service(&service, cx);
            settings
        });
        cx.run_until_parked();
        let feedback = |cx: &VisualTestContext| {
            service.read_with(cx, |panel, _| panel.managed.as_ref().unwrap().feedback)
        };
        click_control(cx, "Copy inference API key");
        let guard = lock.try_lock().unwrap();
        confirm(cx);
        assert!(feedback(cx).is_none());
        drop(guard);
        confirm(cx);
        assert_eq!(feedback(cx), Some("Inference API key copied."));

        let guard = lock.try_lock().unwrap();
        click_control(cx, "Copy admin API key");
        assert!(feedback(cx).is_none());
        click_control(cx, "Open Lemonade management UI");
        assert!(cx.opened_url().is_none());
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("inference-13306")
        );
        drop(guard);
        confirm(cx);
        confirm(cx);
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("http://127.0.0.1:13306/app")
        );
        assert_eq!(feedback(cx), Some("Admin API key copied."));
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("admin-13306")
        );

        let guard = lock.try_lock().unwrap();
        click_control(cx, "Copy inference API key");
        click_control(cx, "Open Lemonade management UI");
        service.update(cx, |panel, _| *panel = launch(13311));
        drop(guard);
        confirm(cx);
        assert!(feedback(cx).is_none());
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("http://127.0.0.1:13306/app")
        );
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("admin-13306")
        );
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
