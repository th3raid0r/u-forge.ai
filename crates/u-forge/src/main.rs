use std::sync::Arc;

use gpui::{App, prelude::*};
use u_forge::{
    ActionContext, Assets, UiTheme, action_key_bindings,
    app_view::Desktop,
    native_menus,
    startup::{StartupTimeline, packaged_defaults_dir},
    window_chrome::{APPLICATION_ID, APPLICATION_NAME, main_window_options},
};
use u_forge_core::AppConfig;

fn main() {
    let startup = StartupTimeline::from_env();
    let tracing_phase = startup.phase("tracing_subscriber_init");
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
        .init();
    drop(tracing_phase);

    let cfg = {
        let _phase = startup.phase("config_load");
        let defaults = packaged_defaults_dir().expect("failed to locate packaged defaults");
        Arc::new(AppConfig::load_user(&defaults).expect("failed to initialize user profile"))
    };

    let rt = {
        let _phase = startup.phase("tokio_runtime_create");
        Arc::new(tokio::runtime::Runtime::new().expect("failed to create tokio runtime"))
    };

    let application = gpui::application().with_assets(Assets);
    application.run(move |cx: &mut App| {
        let launch_phase = startup.phase("gpui_application_start");
        UiTheme::init(cx);
        cx.bind_keys(action_key_bindings(cx));

        // Register native application menu (macOS menu bar; no-op on Linux).
        cx.set_menus(native_menus(&ActionContext {
            show_advanced_controls: cfg.ui.show_advanced_controls,
            ..ActionContext::default()
        }));

        let window_options = main_window_options(cx);
        let opening = gpui::open_window(window_options, cx, move |window, cx| {
            window.set_window_title(APPLICATION_NAME);
            window.set_app_id(APPLICATION_ID);
            Desktop::open(cfg, rt, startup, window, cx).expect("loading saved worlds")
        });
        // Keep startup timing and failure reporting tied to the first window,
        // not just to enqueueing the asynchronous request.
        cx.spawn(async move |_| {
            opening.await.expect("failed to open the main window");
            drop(launch_phase);
        })
        .detach();
    });
}
