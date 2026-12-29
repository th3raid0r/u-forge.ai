//! Fresh-world schema and optional data selection shown while AI prerequisites
//! continue provisioning in the background.

use gpui::component::button::{Button, ButtonVariants};
use std::path::{Path, PathBuf};

use gpui::component::{
    Disableable,
    dialog::{Dialog, DialogFooter},
};
use gpui::{
    Context, Entity, EventEmitter, Focusable, Render, Subscription, Window, div, prelude::*, px,
};
use u_forge_core::{SchemaIngestion, schema::SchemaDefinition};

mod onboarding;
pub(crate) use onboarding::{OpenBlank, OpenSaved, StartWorld};

use crate::{
    editable::{TextChanged, TextFieldView},
    form_dialog::FormDialog,
    path_picker::{BrowseRequest, PickerMode, path_row},
};

#[derive(Debug, Clone)]
pub(crate) struct WorldCreateRequested {
    pub schema_dir: PathBuf,
    pub data_file: Option<PathBuf>,
}

pub(crate) struct WorldHandoffRequested(pub PathBuf);

#[derive(Clone)]
pub(crate) struct WorldSetupClosed;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorldSetupPage {
    Welcome,
    Schema,
    Data,
    Handoff,
    Ready(StartWorld),
}

pub(crate) struct WorldSetupModal {
    page: WorldSetupPage,
    welcome: Option<onboarding::Welcome>,
    schema_dir: Entity<TextFieldView>,
    data_file: Entity<TextFieldView>,
    handoff_manifest: Entity<TextFieldView>,
    pub(crate) dialog: FormDialog,
    focused_page: Option<WorldSetupPage>,
    status: String,
    busy: bool,
    browse: BrowseRequest,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<WorldCreateRequested> for WorldSetupModal {}
impl EventEmitter<WorldHandoffRequested> for WorldSetupModal {}
impl EventEmitter<WorldSetupClosed> for WorldSetupModal {}

impl WorldSetupModal {
    pub(crate) fn new(schema_dir: &str, data_file: &str, cx: &mut Context<Self>) -> Self {
        let schema_dir = cx.new(|cx| TextFieldView::new_path(schema_dir, cx));
        let data_file = cx.new(|cx| TextFieldView::new_path(data_file, cx));
        let handoff_manifest = cx.new(|cx| TextFieldView::new_path("", cx));
        let subscriptions = [&schema_dir, &data_file, &handoff_manifest]
            .into_iter()
            .map(|field| cx.subscribe(field, |this, _, _: &TextChanged, cx| this.path_changed(cx)))
            .collect();
        Self {
            page: WorldSetupPage::Schema,
            welcome: None,
            schema_dir,
            data_file,
            handoff_manifest,
            dialog: FormDialog::default(),
            focused_page: None,
            status: String::new(),
            busy: false,
            browse: BrowseRequest::default(),
            _subscriptions: subscriptions,
        }
    }

    #[cfg(test)]
    pub(crate) fn request_initial_import(
        data_file: &std::path::Path,
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext;
        let modal = cx.new(|cx| Self::new("schema", &data_file.display().to_string(), cx));
        let mut requests = cx.events::<WorldCreateRequested, _>(&modal);
        modal.update(cx, |modal, cx| modal.create(cx));
        cx.run_until_parked();
        assert_eq!(
            requests.try_recv().unwrap().data_file.as_deref(),
            Some(data_file)
        );
    }

    pub(crate) fn set_busy(
        &mut self,
        busy: bool,
        status: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.busy = busy;
        self.status = status.into();
        cx.notify();
    }

    fn path_changed(&mut self, cx: &mut Context<Self>) {
        if !self.busy {
            self.status.clear();
        }
        cx.notify();
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        let (mode, field) = match self.page {
            WorldSetupPage::Schema => (PickerMode::Directory, &self.schema_dir),
            WorldSetupPage::Data => (PickerMode::File, &self.data_file),
            WorldSetupPage::Handoff => (PickerMode::File, &self.handoff_manifest),
            _ => return,
        };
        self.browse
            .start(mode, field.clone(), cx, |form| &form.browse);
    }

    // An empty directory parses as an empty definition. A new world needs
    // actual types, both at Next and when re-reading the directory at Create.
    pub(crate) fn load_schema(path: &Path) -> anyhow::Result<SchemaDefinition> {
        let schema = SchemaIngestion::load_import_directory(path)?;
        anyhow::ensure!(
            !schema.object_types.is_empty(),
            "This directory defines no object types. Choose a schema directory or go back and select Empty Universe."
        );
        Ok(schema)
    }

    fn next(&mut self, cx: &mut Context<Self>) {
        let path = PathBuf::from(self.schema_dir.read(cx).value(cx).trim());
        match Self::load_schema(&path).and_then(u_forge_core::schema::EffectiveOntology::try_from) {
            Ok(_) => {
                self.browse.invalidate();
                self.page = WorldSetupPage::Data;
                self.status.clear();
            }
            Err(error) => self.status = format!("Schema validation failed: {error:#}"),
        }
        cx.notify();
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let schema_dir = PathBuf::from(self.schema_dir.read(cx).value(cx).trim());
        let data_text = self.data_file.read(cx).value(cx).trim().to_string();
        let data_file = (!data_text.is_empty()).then(|| PathBuf::from(data_text));
        if let Some(path) = &data_file
            && !path.is_file()
        {
            self.status = format!("Initial data file does not exist: {}", path.display());
            cx.notify();
            return;
        }
        self.browse.invalidate();
        self.busy = true;
        cx.notify();
        cx.emit(WorldCreateRequested {
            schema_dir,
            data_file,
        });
    }

    fn build_handoff(
        &mut self,
        dialog: Dialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Dialog {
        if self.focused_page != Some(self.page) {
            self.focused_page = Some(self.page);
            self.handoff_manifest.focus_handle(cx).focus(window, cx);
        }
        let empty = self.handoff_manifest.read(cx).value(cx).trim().is_empty();
        let help = if self.status.is_empty() {
            "Select manifest.json in the exported directory to load its rules and facts."
        } else {
            &self.status
        };
        dialog
            .title("Import Universe Handoff")
            .w(px(600.))
            .close_button(!self.busy)
            .child(path_row(
                self.handoff_manifest.clone(),
                cx.listener(|this, _, _, cx| this.browse(cx)),
            ))
            .child(div().text_sm().child(help.to_owned()))
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("world-handoff-back")
                            .label("Back")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.busy {
                                    this.browse.invalidate();
                                    this.page = WorldSetupPage::Schema;
                                    this.status.clear();
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("world-handoff-confirm")
                            .label("Import Universe")
                            .primary()
                            .disabled(self.busy || empty)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let text = this.handoff_manifest.read(cx).value(cx);
                                if !this.busy && !text.trim().is_empty() {
                                    this.browse.invalidate();
                                    this.set_busy(true, "Importing universe…", cx);
                                    cx.emit(WorldHandoffRequested(PathBuf::from(text.trim())));
                                }
                            })),
                    ),
            )
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cancel_picker(cx) || self.busy && self.page == WorldSetupPage::Handoff {
            return;
        }
        if self.dialog.close(window, cx) {
            self.browse.invalidate();
            cx.emit(WorldSetupClosed);
        }
    }

    fn build(&mut self, dialog: Dialog, window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        match self.page {
            WorldSetupPage::Welcome => return self.build_welcome(dialog, window, cx),
            WorldSetupPage::Ready(start) => return self.build_ready(dialog, start, window, cx),
            WorldSetupPage::Handoff => return self.build_handoff(dialog, window, cx),
            WorldSetupPage::Schema | WorldSetupPage::Data => {}
        }
        let schema_page = self.page == WorldSetupPage::Schema;
        let (field, title, label) = if schema_page {
            (
                &self.schema_dir,
                "Create your universe · 1 of 2",
                "Schema directory",
            )
        } else {
            (
                &self.data_file,
                "Create your universe · 2 of 2",
                "Initial data file (optional)",
            )
        };
        if self.focused_page != Some(self.page) {
            self.focused_page = Some(self.page);
            field.focus_handle(cx).focus(window, cx);
        }

        let empty = field.read(cx).value(cx).trim().is_empty();
        let help = if !self.status.is_empty() {
            self.status.as_str()
        } else if schema_page {
            "The schema defines the kinds of items and relationships in your universe."
        } else if empty {
            "Your universe will start with rules but no items."
        } else {
            "Use a bundled demo manifest or a JSONL file.\nLeave blank to start with rules only."
        };
        let mut hint = div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().flex_1().min_w_0().text_sm().child(help.to_owned()));
        let mut footer = DialogFooter::new();
        if schema_page {
            hint = hint.child(
                Button::new("world-import-handoff")
                    .label("Import Universe Handoff…")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.browse.invalidate();
                        this.page = WorldSetupPage::Handoff;
                        this.status.clear();
                        cx.notify();
                    })),
            );
        } else {
            hint = hint.child(
                Button::new("world-setup-skip-data")
                    .label("Clear file path")
                    .disabled(empty)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.browse.invalidate();
                        this.data_file
                            .update(cx, |field, cx| field.set_content("", cx));
                        this.data_file.focus_handle(cx).focus(window, cx);
                        this.path_changed(cx);
                    })),
            );
        }
        if !schema_page || self.welcome.is_some() {
            footer = footer.child(
                Button::new("world-setup-back")
                    .label("Back")
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.browse.invalidate();
                        this.page = if schema_page {
                            WorldSetupPage::Welcome
                        } else {
                            WorldSetupPage::Schema
                        };
                        this.status.clear();
                        cx.notify();
                    })),
            );
        }
        let primary_label = if self.busy {
            "Creating…"
        } else if schema_page {
            "Next"
        } else {
            "Create"
        };
        dialog
            .title(title)
            .w(px(600.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label)
                    .child(path_row(
                        field.clone(),
                        cx.listener(|this, _, _, cx| this.browse(cx)),
                    ))
                    .child(hint),
            )
            .footer(
                footer.child(
                    Button::new("world-setup-primary")
                        .label(primary_label)
                        .primary()
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.busy || schema_page != (this.page == WorldSetupPage::Schema) {
                                return;
                            }
                            if schema_page {
                                this.next(cx);
                            } else {
                                this.create(cx);
                            }
                        })),
                ),
            )
    }
}

impl Render for WorldSetupModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.dialog.mount(
            window,
            cx,
            |this| &mut this.dialog,
            Self::build,
            Self::cancel,
        );
        gpui::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{click_control, theme::UiTheme};
    use gpui::{TestAppContext, VisualTestContext, base::test_support::snapshots};

    #[gpui::test]
    fn setup_validates_and_keeps_creation_explicit_across_pages(cx: &mut TestAppContext) {
        cx.update(UiTheme::init);
        let schema = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../defaults/example_data/asterion/ontology");
        let setup = cx.new(|cx| WorldSetupModal::new("missing-schema", "missing-data", cx));
        let mut requests = cx.events::<WorldCreateRequested, _>(&setup);
        let mut closed = cx.events::<WorldSetupClosed, _>(&setup);
        let (_, cx) =
            cx.add_window_view(|window, cx| gpui::base::Root::new(setup.clone(), window, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let check_page = |cx: &mut VisualTestContext, page| {
            cx.update(|window, cx| {
                let modal = setup.read(cx);
                assert_eq!(modal.page, page);
                let (field, title) = match page {
                    WorldSetupPage::Schema => (&modal.schema_dir, "Create your universe · 1 of 2"),
                    WorldSetupPage::Data => (&modal.data_file, "Create your universe · 2 of 2"),
                    _ => panic!("expected an import page"),
                };
                assert!(field.focus_handle(cx).is_focused(window));
                assert!(
                    snapshots(window).iter().any(
                        |el| el.role() == Some(gpui::Role::Dialog) && el.label() == Some(title)
                    )
                );
            });
        };
        check_page(cx, WorldSetupPage::Schema);
        click_control(cx, "Next");
        assert!(setup.read_with(cx, |form, _| {
            form.status.starts_with("Schema validation failed")
        }));
        assert!(requests.try_recv().is_err());
        let empty = tempfile::tempdir().unwrap();
        click_control(cx, "Browse for a path");
        cx.simulate_path_prompt_response(|_| Some(vec![empty.path().to_path_buf()]));
        cx.run_until_parked();
        click_control(cx, "Next");
        assert!(setup.read_with(cx, |form, _| {
            form.page == WorldSetupPage::Schema && form.status.contains("no object types")
        }));
        // A parseable relationship can still reference a type not in this schema.
        std::fs::write(
            empty.path().join("person.json"),
            r#"{
            "name":"add_person", "description":"Person",
            "properties":{"home":{"type":"string","relationship":{
                "edgeType":"lives_in","targetType":"town",
                "idField":{"inverseLabel":"residents","cardinality":"one"}
            }}}
        }"#,
        )
        .unwrap();
        click_control(cx, "Next");
        assert!(setup.read_with(cx, |form, _| {
            form.page == WorldSetupPage::Schema && form.status.contains("unknown target type town")
        }));
        assert!(requests.try_recv().is_err());
        click_control(cx, "Browse for a path");
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            Some(vec![schema.clone()])
        });
        cx.run_until_parked();
        assert!(setup.read_with(cx, |form, _| form.status.is_empty()));
        click_control(cx, "Next");
        check_page(cx, WorldSetupPage::Data);
        for key in ["tab", "shift-tab"] {
            for step in 1..=6 {
                cx.simulate_keystrokes(key);
                cx.update(|window, cx| {
                    let form = setup.read(cx);
                    assert!(
                        form.dialog
                            .scope
                            .as_ref()
                            .unwrap()
                            .contains_focused(window, cx)
                    );
                    assert_eq!(
                        form.data_file.focus_handle(cx).is_focused(window),
                        step == 6
                    );
                });
            }
        }
        cx.simulate_keystrokes("enter");
        assert!(requests.try_recv().is_err());
        click_control(cx, "Create");
        assert!(setup.read_with(cx, |form, _| {
            form.status.starts_with("Initial data file does not exist")
        }));
        click_control(cx, "Clear file path");
        check_page(cx, WorldSetupPage::Data);
        assert!(setup.read_with(cx, |form, cx| {
            form.status.is_empty() && form.data_file.read(cx).value(cx).is_empty()
        }));
        assert!(requests.try_recv().is_err());
        cx.simulate_input("missing-data");
        click_control(cx, "Browse for a path");
        click_control(cx, "Back");
        check_page(cx, WorldSetupPage::Schema);
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories);
            Some(vec!["stale".into()])
        });
        cx.run_until_parked();
        click_control(cx, "Next");
        check_page(cx, WorldSetupPage::Data);
        assert_eq!(
            setup.read_with(cx, |form, cx| form.data_file.read(cx).value(cx).to_string()),
            "missing-data"
        );
        click_control(cx, "Browse for a path");
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            Some(vec!["selected.jsonl".into()])
        });
        cx.run_until_parked();
        assert_eq!(
            setup.read_with(cx, |form, cx| form.data_file.read(cx).value(cx).to_string()),
            "selected.jsonl"
        );
        assert!(requests.try_recv().is_err());
        click_control(cx, "Browse for a path");
        click_control(cx, "Clear file path");
        cx.simulate_path_prompt_response(|_| Some(vec!["late.jsonl".into()]));
        cx.run_until_parked();
        assert!(requests.try_recv().is_err());
        click_control(cx, "Create");
        let request = requests.try_recv().unwrap();
        assert_eq!(request.schema_dir, schema);
        assert!(request.data_file.is_none());
        cx.update(|window, _| {
            assert!(
                snapshots(window)
                    .iter()
                    .any(|el| el.label() == Some("Creating…") && el.disabled() == Some(true))
            )
        });
        click_control(cx, "Creating…");
        assert!(requests.try_recv().is_err());
        setup.update(cx, |form, cx| form.set_busy(false, "Try again", cx));
        cx.run_until_parked();
        click_control(cx, "Close");
        assert!(closed.try_recv().is_ok());
        assert!(closed.try_recv().is_err());
        assert!(requests.try_recv().is_err());
    }
}
