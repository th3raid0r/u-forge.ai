//! Profile tuning only. Model overrides and cache actions stay in the picker.
use super::*;
use u_forge_core::config::{AutoChat, BackgroundIndexing, SearchAdmission, WorkloadPlan};

// Presets are shortcuts for editing a plan, not another setting. Use the
// same values for button selection and Custom detection after manual edits.
type Activity = (AutoChat, BackgroundIndexing);
const ACTIVITIES: [(&str, &str, Activity); 3] = [
    (
        "activity-default",
        "Default",
        (AutoChat::Recommended, BackgroundIndexing::Throughput),
    ),
    (
        "activity-balanced",
        "Balanced",
        (AutoChat::PreferReady, BackgroundIndexing::Balanced),
    ),
    (
        "activity-live",
        "Live session",
        (AutoChat::ReadyOnly, BackgroundIndexing::Responsive),
    ),
];

pub(super) fn activity(plan: WorkloadPlan) -> &'static str {
    ACTIVITIES
        .iter()
        .find(|(_, _, preset)| *preset == (plan.auto_chat, plan.indexing))
        .map_or("Custom", |(_, label, _)| label)
}

impl SettingsView {
    pub(super) fn workload_controls(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let plan = self.draft.workload;
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .child(choice(
                "activity",
                format!("Activity: {}", activity(plan)),
                (plan.auto_chat, plan.indexing),
                ACTIVITIES,
                |plan, preset| (plan.auto_chat, plan.indexing) = preset,
                cx,
            ))
            .child("Activity changes only Auto chat and indexing for this power profile. Model and device choices still apply.")
            .child(choice(
                "chat",
                "Auto chat".into(),
                plan.auto_chat,
                [
                    ("chat-recommended", "Recommended", AutoChat::Recommended),
                    ("chat-prefer-ready", "Prefer ready", AutoChat::PreferReady),
                    ("chat-ready-only", "Ready only", AutoChat::ReadyOnly),
                ],
                |plan, value| plan.auto_chat = value,
                cx,
            ))
            .child("Prefer ready tries downloaded models first. Ready only skips automatic chat downloads and engine installs.")
            .child(choice(
                "indexing",
                "Background indexing".into(),
                plan.indexing,
                [
                    ("index-throughput", "Throughput · 32", BackgroundIndexing::Throughput),
                    ("index-balanced", "Balanced · 16", BackgroundIndexing::Balanced),
                    ("index-responsive", "Responsive · 8", BackgroundIndexing::Responsive),
                ],
                |plan, value| plan.indexing = value,
                cx,
            ))
            .child("Maximum texts per standard or HQ batch. Smaller batches give chat more chances to run.")
            .child(choice(
                "search",
                "Search inference".into(),
                plan.search_admission,
                [
                    ("search-bounded", "Wait up to 250 ms", SearchAdmission::Bounded),
                    ("search-immediate", "Only if available", SearchAdmission::Immediate),
                ],
                |plan, value| plan.search_admission = value,
                cx,
            ))
            .child("If busy, keep available results. This limits waiting for each stage to start, not running inference or Assistant tools.")
    }
}

fn choice<T: Copy + Eq + 'static, const N: usize>(
    group: &'static str,
    label: String,
    current: T,
    options: [(&'static str, &'static str, T); N],
    apply: fn(&mut WorkloadPlan, T),
    cx: &mut Context<SettingsView>,
) -> impl IntoElement + use<T, N> {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(Label::new(label).id(format!("workload-label-{group}")))
        .children(options.into_iter().map(|(id, title, value)| {
            div().debug_selector(move || id.into()).child(
                gpui::component::radio::Radio::new(id)
                    .label(title)
                    .checked(current == value)
                    .on_change(cx.listener(move |view, _, _, cx| {
                        if current != value {
                            apply(&mut view.draft.workload, value);
                            view.rebuild_chat_choices();
                            view.mark_dirty(cx);
                        }
                    })),
            )
        }))
}
