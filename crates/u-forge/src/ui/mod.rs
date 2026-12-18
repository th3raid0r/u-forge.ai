//! Shared visual language and reusable GPUI components.

pub mod components;
pub(crate) mod graph_colors;
pub(crate) mod graph_icon;
pub mod icons;
pub(crate) mod popup;
pub mod theme;

#[cfg(test)]
pub(crate) fn click_control(cx: &mut gpui::VisualTestContext, name: &str) {
    let bounds = cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .find(|el| el.label() == Some(name))
            .unwrap_or_else(|| panic!("missing {name}"))
            .bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}
