use gpui::{Modifiers, TestAppContext};
use u_forge_core::{AppConfig, LlamaCppDevice};

use super::*;
use crate::{
    app_view::routing_activation::{BoundaryRoutes, RouteTarget, RoutingActivation},
    settings_view::SettingsView,
};

fn eligible() -> BoundaryRoutes {
    BoundaryRoutes {
        eligible: vec![
            RouteTarget {
                id: "cpu".into(),
                class: RouteClass::Cpu,
                model: "chat-cpu".into(),
            },
            RouteTarget {
                id: "gpu".into(),
                class: RouteClass::Gpu,
                model: "chat-gpu".into(),
            },
            RouteTarget {
                id: "combined".into(),
                class: RouteClass::GpuWithXdna,
                model: "Qwen4-35B-A3B-Gufo".into(),
            },
        ],
        device: None,
        model_pin: None,
        legacy_target: Some("cpu".into()),
    }
}

#[gpui::test]
fn no_serving_consumer_means_no_settings_selector(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let (_, cx) = cx.add_window_view(|_, cx| SettingsView::new(AppConfig::default(), None, cx));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-inference-routing").is_none());
    for (_, id) in CHOICES {
        assert!(cx.debug_bounds(id).is_none());
    }
}

#[gpui::test]
fn settings_clicks_request_not_apply_and_do_not_change_the_saved_profile(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let consumer = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
    let control = consumer.control();
    consumer.settle(|| Ok(eligible()));
    let (settings, cx) = cx.add_window_view(|_, cx| {
        let mut config = AppConfig::default();
        config.chat.npu.model = Some("saved-npu-pin".into());
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
        config.embedding.gpu_weight = 123;
        SettingsView::new(config, Some(control.clone()), cx)
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-inference-routing").is_some());

    let stream = consumer.try_start().unwrap();
    for id in ["settings-routing-saver", "settings-routing-performance"] {
        let bounds = cx.debug_bounds(id).expect("admitted mode button");
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }
    assert_eq!(control.status().requested, RoutingMode::Performance);
    let pending = status_lines(&control.status());
    assert!(pending.contains(&"Requested: Performance".into()));
    assert!(pending.contains(&"Effective: Existing preference (Legacy)".into()));
    assert!(pending.contains(&"Waiting for the active batch or stream to finish.".into()));
    stream.finish();
    consumer.settle(|| Ok(eligible()));
    cx.run_until_parked();
    let effective = status_lines(&control.status());
    assert!(effective.contains(&"Effective: Performance".into()));
    assert!(effective.contains(&"Selected route: GPU + XDNA NPU · Qwen4-35B-A3B-Gufo".into()));

    let bounds = cx.debug_bounds("settings-routing-saver").unwrap();
    cx.simulate_click(bounds.center(), Modifiers::none());
    consumer.settle(|| Ok(eligible()));
    let saver = status_lines(&control.status());
    assert!(saver.contains(&"Selected route: CPU · chat-cpu".into()));
    assert!(
        saver.contains(&"Using a compatible route; no higher-priority target is eligible.".into())
    );
    settings.read_with(cx, |settings, _| {
        assert!(!settings.is_dirty());
        let config = settings.draft();
        assert_eq!(config.chat.npu.model.as_deref(), Some("saved-npu-pin"));
        assert_eq!(
            config.embedding.standard.llamacpp_device,
            LlamaCppDevice::Disabled
        );
        assert_eq!(config.embedding.gpu_weight, 123);
    });
    drop(consumer);
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-inference-routing").is_none());
}

#[test]
fn unavailable_and_gpu_only_hq_status_are_not_shown_as_ready() {
    for operation in [
        RoutingOperation::HqEmbeddingWrite,
        RoutingOperation::HqEmbeddingQuery,
    ] {
        let consumer = RoutingActivation::for_admitted_operation(operation);
        let control = consumer.control();
        consumer.settle(|| Ok(eligible()));
        consumer.invalidate();
        consumer.settle(|| {
            Ok(BoundaryRoutes {
                eligible: vec![],
                ..eligible()
            })
        });
        let absent = status_lines(&control.status());
        assert!(
            absent.contains(&"Route unavailable: no eligible target for this operation.".into())
        );

        control.request(RoutingMode::PowerSaver);
        consumer.settle(|| {
            Ok(BoundaryRoutes {
                eligible: eligible()
                    .eligible
                    .into_iter()
                    .filter(|route| route.class == RouteClass::Gpu)
                    .collect(),
                ..eligible()
            })
        });
        let paused = status_lines(&control.status()).join(" ");
        assert!(paused.contains(match operation {
            RoutingOperation::HqEmbeddingWrite =>
                "Background HQ indexing deferred in Power saver. Existing HQ vectors are kept.",
            _ => "Foreground HQ search embeddings deferred in Power saver.",
        }));
        assert!(paused.contains("Only GPU-backed routes are eligible"));
        assert!(!paused.contains("Selected route:"));
    }
}
