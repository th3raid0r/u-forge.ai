//! Fresh-world schema and optional data selection shown while AI prerequisites
//! continue provisioning in the background.

use gpui::component::button::{Button, ButtonVariants};
use std::path::PathBuf;

use gpui::component::{
    Disableable,
    dialog::{Dialog, DialogFooter},
};
use gpui::{
    Context, Entity, EventEmitter, Focusable, Render, Subscription, Task, Window, div, prelude::*,
    px,
};
use u_forge_core::SchemaIngestion;

use crate::{
    editable::{TextChanged, TextFieldView},
    form_dialog::FormDialog,
    path_picker::path_row,
};

#[derive(Debug, Clone)]
pub(crate) struct WorldCreateRequested {
    pub schema_dir: PathBuf,
    pub data_file: Option<PathBuf>,
}

#[derive(Clone)]
pub(crate) struct WorldSetupClosed;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorldSetupPage {
    Schema,
    Data,
}

pub(crate) struct WorldSetupModal {
    page: WorldSetupPage,
    schema_dir: Entity<TextFieldView>,
    data_file: Entity<TextFieldView>,
    pub(crate) dialog: FormDialog,
    focused_page: Option<WorldSetupPage>,
    status: String,
    busy: bool,
    browse_generation: u64,
    browse_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<WorldCreateRequested> for WorldSetupModal {}
impl EventEmitter<WorldSetupClosed> for WorldSetupModal {}

impl WorldSetupModal {
    pub(crate) fn new(schema_dir: &str, data_file: &str, cx: &mut Context<Self>) -> Self {
        let schema_dir = cx.new(|cx| {
            let mut field = TextFieldView::new(false, "", cx);
            field.set_content(schema_dir, cx);
            field
        });
        let data_file = cx.new(|cx| {
            let mut field = TextFieldView::new(false, "", cx);
            field.set_content(data_file, cx);
            field
        });
        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(&schema_dir, |_this, _, _: &TextChanged, cx| {
            cx.notify();
        }));
        subscriptions.push(cx.subscribe(&data_file, |_this, _, _: &TextChanged, cx| {
            cx.notify();
        }));
        Self {
            page: WorldSetupPage::Schema,
            schema_dir,
            data_file,
            dialog: FormDialog::default(),
            focused_page: None,
            status: "Choose the schema that defines your world.".to_string(),
            busy: false,
            browse_generation: 0,
            browse_task: None,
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

    fn invalidate_browse(&mut self) {
        self.browse_generation = self.browse_generation.wrapping_add(1);
        self.browse_task = None;
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        let schema = self.page == WorldSetupPage::Schema;
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: !schema,
            directories: schema,
            multiple: false,
            prompt: None,
        });
        self.invalidate_browse();
        let generation = self.browse_generation;
        let field = if schema {
            self.schema_dir.clone()
        } else {
            self.data_file.clone()
        };
        self.browse_task = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };

            this.update(cx, |modal, cx| {
                if modal.browse_generation != generation {
                    return;
                }
                field.update(cx, |field, cx| {
                    field.set_content(&path.to_string_lossy(), cx);
                });
            })
            .ok();
        }));
    }

    fn next(&mut self, cx: &mut Context<Self>) {
        let path = PathBuf::from(self.schema_dir.read(cx).value(cx).trim());
        match SchemaIngestion::load_import_directory(&path) {
            Ok(_) => {
                self.invalidate_browse();
                self.page = WorldSetupPage::Data;
                self.status =
                    "Use the Eel Gate manifest, choose a JSONL file, or start with rules only."
                        .to_string();
            }
            Err(error) => self.status = format!("Schema validation failed: {error}"),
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
        self.invalidate_browse();
        self.busy = true;
        cx.notify();
        cx.emit(WorldCreateRequested {
            schema_dir,
            data_file,
        });
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.close(window, cx) {
            self.invalidate_browse();
            cx.emit(WorldSetupClosed);
        }
    }

    fn build(&mut self, dialog: Dialog, window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let schema_page = self.page == WorldSetupPage::Schema;
        let (field, title, label) = if schema_page {
            (
                &self.schema_dir,
                "Create your world · 1 of 2",
                "Schema directory",
            )
        } else {
            (
                &self.data_file,
                "Create your world · 2 of 2",
                "Initial data file (optional)",
            )
        };
        if self.focused_page != Some(self.page) {
            self.focused_page = Some(self.page);
            field.focus_handle(cx).focus(window, cx);
        }

        let mut body = div().flex().flex_col().gap_3().child(label).child(path_row(
            field.clone(),
            cx.listener(|this, _, _, cx| this.browse(cx)),
        ));
        let mut footer = DialogFooter::new();
        if !schema_page {
            body = body.child(
                Button::new("world-setup-skip-data")
                    .label("Start without initial data")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.invalidate_browse();
                        this.data_file
                            .update(cx, |field, cx| field.set_content("", cx));
                    })),
            );
            footer = footer.child(Button::new("world-setup-back").label("Back").on_click(
                cx.listener(|this, _, _, cx| {
                    this.invalidate_browse();
                    this.page = WorldSetupPage::Schema;
                    this.status = "Choose the schema that defines your world.".to_string();
                    cx.notify();
                }),
            ));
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
            .child(body.child(div().text_sm().child(self.status.clone())))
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
            .join("../../defaults/example_data/eel-gate/ontology");
        let setup = cx.new(|cx| WorldSetupModal::new("missing-schema", "missing-data", cx));
        let mut requests = cx.events::<WorldCreateRequested, _>(&setup);
        let mut closed = cx.events::<WorldSetupClosed, _>(&setup);
        let (_, cx) =
            cx.add_window_view(|window, cx| gpui::base::Root::new(setup.clone(), window, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let check_page =
            |cx: &mut VisualTestContext, page| {
                cx.update(|window, cx| {
                    let modal = setup.read(cx);
                    assert_eq!(modal.page, page);
                    let (field, title) = match page {
                        WorldSetupPage::Schema => (&modal.schema_dir, "Create your world · 1 of 2"),
                        WorldSetupPage::Data => (&modal.data_file, "Create your world · 2 of 2"),
                    };
                    assert!(field.focus_handle(cx).is_focused(window));
                    assert!(snapshots(window).iter().any(|el| el.role()
                        == Some(gpui::Role::Dialog)
                        && el.label() == Some(title)));
                });
            };
        check_page(cx, WorldSetupPage::Schema);
        click_control(cx, "Next");
        assert!(setup.read_with(cx, |form, _| {
            form.status.starts_with("Schema validation failed")
        }));
        click_control(cx, "Browse for a path");
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            Some(vec![schema.clone()])
        });
        cx.run_until_parked();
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
        click_control(cx, "Start without initial data");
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
