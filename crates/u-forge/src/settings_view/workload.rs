//! Profile tuning only. Model overrides and cache actions stay in the picker.
use super::*;
use u_forge_core::config::{AutoChat, BackgroundIndexing, WorkloadPlan};

impl SettingsView {
    pub(super) fn workload_controls(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let plan = self.draft.workload;
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .child(choice(
                "Auto chat",
                plan.auto_chat,
                [
                    ("chat-recommended", "Recommended", AutoChat::Recommended),
                    ("chat-prefer-ready", "Prefer ready", AutoChat::PreferReady),
                ],
                |plan, value| plan.auto_chat = value,
                cx,
            ))
            .child("Prefer ready tries a downloaded, compatible model first. Exact choices still apply.")
            .child(choice(
                "Background indexing",
                plan.indexing,
                [
                    ("index-throughput", "Throughput", BackgroundIndexing::Throughput),
                    ("index-responsive", "Responsive", BackgroundIndexing::Responsive),
                ],
                |plan, value| plan.indexing = value,
                cx,
            ))
            .child("Responsive offers more frequent pauses between batches of 8 texts instead of 32.")
    }
}

fn choice<T: Copy + Eq + 'static>(
    label: &'static str,
    current: T,
    options: [(&'static str, &'static str, T); 2],
    apply: fn(&mut WorkloadPlan, T),
    cx: &mut Context<SettingsView>,
) -> impl IntoElement + use<T> {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(label)
        .children(options.into_iter().map(|(id, title, value)| {
            div().debug_selector(move || id.into()).child(
                Button::new(id, title)
                    .selected(current == value)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if current != value {
                            apply(&mut view.draft.workload, value);
                            view.rebuild_chat_choices();
                            view.mark_dirty(cx);
                        }
                    })),
            )
        }))
}
