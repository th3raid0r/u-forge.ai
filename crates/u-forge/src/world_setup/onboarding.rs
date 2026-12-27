//! First launch uses the same form and import pages, but not the Settings editor.
use super::*;
use crate::{
    AppView,
    startup::{StartupMilestone, packaged_defaults_dir},
};
use gpui::component::ActiveTheme;
use gpui::{FocusHandle, WeakEntity};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StartWorld {
    Location(&'static str),
    Explore,
    Open,
}

impl EventEmitter<StartWorld> for WorldSetupModal {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Empty,
    Import,
    Demo,
}

pub(super) struct Welcome {
    owner: WeakEntity<AppView>,
    focus: FocusHandle,
    demo: bool,
}

impl WorldSetupModal {
    pub(crate) fn first_launch(&mut self, owner: WeakEntity<AppView>, cx: &mut Context<Self>) {
        self.welcome = Some(Welcome {
            owner,
            focus: cx.focus_handle().tab_stop(true),
            demo: false,
        });
        self.page = WorldSetupPage::Welcome;
    }

    pub(crate) fn using_bundled_paths(&self) -> bool {
        self.page == WorldSetupPage::Welcome
    }

    pub(crate) fn world_created(
        &mut self,
        graph: &u_forge_core::KnowledgeGraph,
        notice: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(welcome) = &self.welcome else {
            return false;
        };
        let start = if self.page == WorldSetupPage::Handoff {
            StartWorld::Open
        } else if self.using_bundled_paths() && welcome.demo {
            StartWorld::Explore
        } else {
            let ontology = graph.ontology();
            ["location", "place"]
                .into_iter()
                .find(|ty| ontology.object(ty, None).is_some())
                .map_or(StartWorld::Open, StartWorld::Location)
        };
        self.page = WorldSetupPage::Ready(start);
        self.set_busy(false, notice, cx);
        true
    }

    fn choose(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if self.busy || self.page != WorldSetupPage::Welcome {
            return;
        }
        self.status.clear();
        if choice == Choice::Import {
            self.page = WorldSetupPage::Schema;
            cx.notify();
            return;
        }
        let demo = choice == Choice::Demo;
        let defaults = match packaged_defaults_dir() {
            Ok(root) => root,
            Err(error) => return self.set_busy(false, error.to_string(), cx),
        };
        self.welcome.as_mut().unwrap().demo = demo;
        self.set_busy(true, "Creating your world…", cx);
        let request = if demo {
            let starter = defaults.join("example_data/asterion");
            WorldCreateRequested {
                schema_dir: starter.join("ontology"),
                data_file: Some(starter.join("manifest.json")),
            }
        } else {
            WorldCreateRequested {
                schema_dir: u_forge_core::DataConfig::schema_in(&defaults),
                data_file: None,
            }
        };
        cx.emit(request);
    }

    fn focus_action(&mut self, window: &mut Window, cx: &mut Context<Self>) -> &Welcome {
        let welcome = self.welcome.as_ref().unwrap();
        if self.focused_page != Some(self.page) {
            self.focused_page = Some(self.page);
            welcome.focus.focus(window, cx);
        }
        welcome
    }

    pub(super) fn build_welcome(
        &mut self,
        dialog: Dialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Dialog {
        let welcome = self.focus_action(window, cx);
        let focus = welcome.focus.clone();
        let Some(owner) = welcome.owner.upgrade() else {
            return dialog;
        };
        let startup = owner.read(cx).startup.clone();
        let mut choices = div().flex().flex_col().gap_3();
        for (id, label, help, choice) in [
            (
                "world-empty",
                "Empty World",
                "Start from scratch with the default schema.",
                Choice::Empty,
            ),
            (
                "world-import",
                "Import Schema/World",
                "Use your own schema and data or import an exported world.",
                Choice::Import,
            ),
            (
                "world-demo",
                "Demo World",
                "Explore Asterion Station as its air supply fails.",
                Choice::Demo,
            ),
        ] {
            choices = choices.child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        Button::new(id)
                            .label(label)
                            .w(px(190.))
                            .flex_shrink_0()
                            .when(choice == Choice::Empty, |button| {
                                button.primary().track_focus(&focus)
                            })
                            .disabled(self.busy)
                            .on_click(cx.listener(move |form, _, _, cx| form.choose(choice, cx))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(help),
                    ),
            );
        }
        dialog
            .title("Start a world")
            .w(px(580.))
            .child(choices)
            .when(!self.status.is_empty(), |d| {
                d.child(div().text_sm().child(self.status.clone()))
            })
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    move |_, (), _, cx| {
                        if startup.milestone(StartupMilestone::SetupFirstPaint)
                            && startup.should_exit_after(StartupMilestone::SetupFirstPaint)
                        {
                            cx.quit();
                        }
                    },
                )
                .absolute()
                .size(px(1.)),
            )
    }

    pub(super) fn build_ready(
        &mut self,
        dialog: Dialog,
        start: StartWorld,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Dialog {
        let welcome = self.focus_action(window, cx);
        let focus = welcome.focus.clone();
        let owner = welcome.owner.clone();
        let Some(app) = owner.upgrade() else {
            return dialog;
        };
        let ai = app.read(cx).bootstrap_status(cx);
        let label = match start {
            StartWorld::Location(_) => "Create a location",
            StartWorld::Explore => "Start exploring",
            StartWorld::Open => "Open world",
        };
        let muted = cx.theme().muted_foreground;
        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .text_sm()
            .child("Edit, connect and search for items now. You don’t need to wait for AI.")
            .child(div().text_color(muted).child(ai.message));
        if ai.managed {
            let mut downloads = div().flex().flex_col().gap_1();
            for (label, status) in ai.models {
                downloads = downloads.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(div().flex_1().min_w_0().child(label))
                        .child(div().text_color(muted).child(status)),
                );
            }
            let hq_owner = owner.clone();
            body = body
                .child(downloads)
                .when_some(ai.progress, |body, progress| {
                    body.child(div().text_color(muted).child(progress))
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            gpui::component::switch::Switch::new("world-hq")
                                .label("HQ embedding")
                                .checked(ai.hq)
                                .on_change(move |checked, _, cx| {
                                    hq_owner
                                        .update(cx, |app, cx| app.set_onboarding_hq(*checked, cx))
                                        .ok();
                                }),
                        )
                        .child(div().text_color(muted).child(
                            "Adds a second indexing pass. Large worlds can take a long time.",
                        )),
                );
            if !ai.additional.is_empty() {
                let mut list = div()
                    .id("world-more-models")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(px(126.))
                    .overflow_y_scroll();
                for (model, size, queued) in ai.additional {
                    let queue_owner = owner.clone();
                    let title = size.map_or_else(
                        || model.id.clone(),
                        |gb| format!("{} · {gb:.2} GB", model.id),
                    );
                    list = list.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .child(div().min_w_0().flex_1().truncate().child(title))
                            .child(
                                Button::new(gpui::SharedString::from(format!(
                                    "queue-{}",
                                    model.id
                                )))
                                .label(if queued { "Queued" } else { "Queue" })
                                .accessibility_label(format!("Queue {}", model.id))
                                .disabled(queued)
                                .on_click(move |_, _, cx| {
                                    queue_owner
                                        .update(cx, |app, cx| {
                                            app.queue_onboarding_model(model.clone(), cx)
                                        })
                                        .ok();
                                }),
                            ),
                    );
                }
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child("More chat models")
                        .child(list),
                );
            }
        }
        dialog
            .title("Your world is ready")
            .w(px(600.))
            .child(body)
            .when(!self.status.is_empty(), |d| {
                d.child(div().text_sm().child(self.status.clone()))
            })
            .footer(
                DialogFooter::new().child(
                    Button::new("world-start")
                        .label(label)
                        .primary()
                        .track_focus(&focus)
                        .on_click(cx.listener(move |form, _, window, cx| {
                            if form.dialog.close(window, cx) {
                                cx.emit(start);
                            }
                        })),
                ),
            )
    }
}
