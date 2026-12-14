//! Profile tuning only. Model overrides and cache actions stay in the picker.
use super::*;
use u_forge_core::config::{AutoChat, BackgroundIndexing, WorkloadPlan};

// Presets are shortcuts for editing a plan, not another setting. Use the
// same values for button selection and Custom detection after manual edits.
const ACTIVITIES: [(&str, &str, WorkloadPlan); 3] = [
    (
        "activity-default",
        "Default",
        WorkloadPlan {
            auto_chat: AutoChat::Recommended,
            indexing: BackgroundIndexing::Throughput,
        },
    ),
    (
        "activity-balanced",
        "Balanced",
        WorkloadPlan {
            auto_chat: AutoChat::PreferReady,
            indexing: BackgroundIndexing::Balanced,
        },
    ),
    (
        "activity-live",
        "Live session",
        WorkloadPlan {
            auto_chat: AutoChat::ReadyOnly,
            indexing: BackgroundIndexing::Responsive,
        },
    ),
];

pub(super) fn activity(plan: WorkloadPlan) -> &'static str {
    ACTIVITIES
        .iter()
        .find(|(_, _, preset)| *preset == plan)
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
                format!("Activity: {}", activity(plan)),
                plan,
                ACTIVITIES,
                |plan, preset| *plan = preset,
                cx,
            ))
            .child("Activity changes only Auto chat and indexing for this power profile. Model and device choices still apply.")
            .child(choice(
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
    }
}

fn choice<T: Copy + Eq + 'static>(
    label: String,
    current: T,
    options: [(&'static str, &'static str, T); 3],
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
