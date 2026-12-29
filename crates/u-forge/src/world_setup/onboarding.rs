//! First launch uses the same form and import pages, but not the Settings editor.
use super::*;
use crate::startup::{
    StartupTimeline,
    worlds::{SavedWorld, Worlds},
};
use crate::{
    AppView,
    startup::{StartupMilestone, packaged_defaults_dir},
};
use gpui::component::ActiveTheme;
use gpui::{FocusHandle, WeakEntity};
use std::rc::Rc;

pub(crate) struct OpenBlank;
impl EventEmitter<OpenBlank> for WorldSetupModal {}

pub(crate) struct OpenSaved(pub SavedWorld);
impl EventEmitter<OpenSaved> for WorldSetupModal {}

struct Picker {
    worlds: Rc<Worlds>,
    saved: Vec<SavedWorld>,
    path: Option<PathBuf>,
    name: Entity<TextFieldView>,
}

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
    owner: Option<WeakEntity<AppView>>,
    startup: StartupTimeline,
    picker: Option<Picker>,
    focus: FocusHandle,
    demo: bool,
}

impl WorldSetupModal {
    pub(crate) fn picker(
        &mut self,
        startup: StartupTimeline,
        worlds: Rc<Worlds>,
        saved: Vec<SavedWorld>,
        cx: &mut Context<Self>,
    ) {
        self.welcome = Some(Welcome {
            owner: None,
            startup,
            picker: Some(Picker {
                worlds,
                saved,
                path: None,
                name: cx.new(|cx| TextFieldView::new(false, "Universe name", cx)),
            }),
            focus: cx.focus_handle().tab_stop(true),
            demo: false,
        });
        self.page = WorldSetupPage::Welcome;
    }

    pub(crate) fn attach(&mut self, owner: WeakEntity<AppView>, path: PathBuf) {
        let welcome = self.welcome.as_mut().unwrap();
        welcome.owner = Some(owner);
        welcome.picker.as_mut().unwrap().path = Some(path);
    }

    pub(crate) fn first_launch(
        &mut self,
        owner: WeakEntity<AppView>,
        startup: StartupTimeline,
        cx: &mut Context<Self>,
    ) {
        self.welcome = Some(Welcome {
            owner: Some(owner),
            startup,
            picker: None,
            focus: cx.focus_handle().tab_stop(true),
            demo: false,
        });
        self.page = WorldSetupPage::Welcome;
    }

    pub(super) fn cancel_picker(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(picker) = self.welcome.as_ref().and_then(|w| w.picker.as_ref()) else {
            return false;
        };
        if self.busy {
            return true;
        }
        match self.page {
            WorldSetupPage::Welcome if !picker.saved.is_empty() => true,
            WorldSetupPage::Welcome if picker.path.is_none() => {
                // Keep the dialog mounted until both allocation and bookmarking succeed.
                self.set_busy(true, "Starting a universe…", cx);
                cx.emit(OpenBlank);
                true
            }
            WorldSetupPage::Welcome | WorldSetupPage::Ready(_) => !self.remember(cx),
            _ => {
                self.browse.invalidate();
                self.page = WorldSetupPage::Welcome;
                self.set_busy(false, "", cx);
                true
            }
        }
    }

    pub(crate) fn remember(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(picker) = self.welcome.as_ref().and_then(|w| w.picker.as_ref()) else {
            return true;
        };
        let Some(path) = picker.path.clone() else {
            return false;
        };
        let mut name = picker.name.read(cx).value(cx).trim().to_owned();
        if name.is_empty() {
            name = format!("Universe {}", picker.saved.len() + 1);
        }
        if let Err(error) = picker.worlds.remember(&SavedWorld {
            name,
            path: path.clone(),
        }) {
            self.set_busy(
                false,
                format!("Could not remember universe at {}: {error}", path.display()),
                cx,
            );
            return false;
        }
        true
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
        if let Some(picker) = &welcome.picker {
            let name = if start == StartWorld::Explore {
                "Asterion Station".to_owned()
            } else {
                format!("Universe {}", picker.saved.len() + 1)
            };
            picker
                .name
                .update(cx, |field, cx| field.set_content(&name, cx));
        }
        self.page = WorldSetupPage::Ready(start);
        self.set_busy(false, notice, cx);
        // Publish on activation, even if the window closes before Start.
        self.remember(cx);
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
        self.set_busy(true, "Creating your universe…", cx);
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
        let busy = self.busy;
        let welcome = self.focus_action(window, cx);
        let focus = welcome.focus.clone();
        let startup = welcome.startup.clone();
        let saved = welcome
            .picker
            .as_ref()
            .map_or(&[][..], |p| p.saved.as_slice());
        let mut choices = div().flex().flex_col().gap_3();
        for (id, label, help, choice) in [
            (
                "world-empty",
                "Empty Universe",
                "Start from scratch with the default schema.",
                Choice::Empty,
            ),
            (
                "world-import",
                "Import Schema/Universe",
                "Use your own schema and data or import an exported universe.",
                Choice::Import,
            ),
            (
                "world-demo",
                "Demo Universe",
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
                            .w(gpui::rems(12.))
                            .flex_shrink_0()
                            .when(choice == Choice::Empty, |button| {
                                button.primary().track_focus(&focus)
                            })
                            .disabled(busy)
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
        if !saved.is_empty() {
            choices = choices.child(div().pt_2().child("Saved universes"));
            let mut rows = div()
                .id("saved-worlds")
                .flex()
                .flex_col()
                .gap_2()
                .max_h(px(240.))
                .overflow_y_scroll();
            for (i, world) in saved.iter().enumerate() {
                let world = world.clone();
                let location = world.path.display().to_string();
                rows = rows.child(
                    Button::new(("world-open", i))
                        .w_full()
                        .h_auto()
                        .py_2()
                        .flex_shrink_0()
                        .accessibility_label(format!("Open {} at {}", world.name, location))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .min_w_0()
                                .child(div().truncate().child(world.name.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(location),
                                ),
                        )
                        .disabled(busy)
                        .on_click(cx.listener(move |form, _, _, cx| {
                            if !form.busy && form.page == WorldSetupPage::Welcome {
                                form.set_busy(true, "Opening universe…", cx);
                                cx.emit(OpenSaved(world.clone()));
                            }
                        })),
                );
            }
            choices = choices.child(rows);
        }
        dialog
            .close_button(saved.is_empty() && !self.busy)
            .title("Start a universe")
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
        let owner = welcome.owner.clone().unwrap();
        let name = welcome.picker.as_ref().map(|picker| picker.name.clone());
        let Some(app) = owner.upgrade() else {
            return dialog;
        };
        let ai = app.read(cx).bootstrap_status(cx);
        let label = match start {
            StartWorld::Location(_) => "Create a location",
            StartWorld::Explore => "Start exploring",
            StartWorld::Open => "Open universe",
        };
        let muted = cx.theme().muted_foreground;
        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .text_sm()
            .when_some(name, |body, name| body.child("Universe name").child(name))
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
                            "Adds a second indexing pass. Large universes can take a long time.",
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
            .title("Your universe is ready")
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
                            if form.remember(cx) && form.dialog.close(window, cx) {
                                cx.emit(start);
                            }
                        })),
                ),
            )
    }
}
