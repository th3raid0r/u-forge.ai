use super::*;
use crate::editable::TextFieldView;
use gpui::{Entity, component::checkbox::Checkbox};
use u_forge_documents::LibraryError;

pub(super) struct Editor {
    pub id: Option<i64>,
    name: Entity<TextFieldView>,
}

enum Change {
    Name(Option<i64>, String),
    Move(uuid::Uuid, i64),
    Subscribe(i64, bool),
}

impl LibraryView {
    pub(super) fn busy(&self) -> bool {
        self.job.is_some() || self.saving.is_some()
    }

    fn save_group(&mut self, change: Change, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let data_dir = self.data_dir.clone();
        let world = self.world;
        let editing = matches!(change, Change::Name(..));
        let owner = self.owner.clone();
        // Management replaces the search pane. Retire its task and preview
        // even if a click from the previous frame is still being dispatched.
        self.search = None;
        self.status.clear();
        let worker = self.runtime.spawn_blocking(move || {
            let db = Library::open_in(&data_dir)?;
            match change {
                Change::Name(None, name) => {
                    db.create_group(&name)?;
                }
                Change::Name(Some(id), name) => db.rename_group(id, &name)?,
                Change::Move(document, id) => db.move_document(document, id)?,
                Change::Subscribe(id, checked) => db.set_subscription(world, id, checked)?,
            }
            Ok::<_, LibraryError>((db.groups(world)?, db.editions()?))
        });
        self.saving = Some(cx.spawn(async move |this, cx| {
            let result = worker.await.map_err(LibraryError::Worker).and_then(|r| r);
            // A close detaches this save. Invalidate even if the management
            // tab is gone, including searches started while the write ran.
            if !editing && let Some(owner) = owner {
                owner
                    .update(cx, |app, cx| {
                        if let Some(panel) = &app.document_search {
                            panel.update(cx, |view, cx| view.invalidate_scope(cx));
                        }
                    })
                    .ok();
            }
            this.update(cx, |this, cx| {
                this.saving = None;
                match result {
                    Ok((groups, editions)) => {
                        this.groups = groups;
                        this.editions = editions;
                        this.moving = None;
                        if editing {
                            this.editor = None;
                        }
                        this.refresh_search(cx);
                    }
                    Err(error) => this.status = format!("Could not save group: {error}"),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn edit_group(
        &mut self,
        id: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = cx.new(|cx| {
            let mut field = TextFieldView::new(false, "Group name", cx);
            if let Some(group) = self.groups.iter().find(|group| Some(group.id) == id) {
                field.set_content(&group.name, cx);
            }
            field
        });
        name.focus_handle(cx).focus(window, cx);
        self.editor = Some(Editor { id, name });
        cx.notify();
    }

    pub(super) fn group_editor(
        &self,
        editor: &Editor,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(gpui::rems(7.))
                    .child(editor.name.clone()),
            )
            .child(
                Button::new("save-group")
                    .label("Save group")
                    .primary()
                    .disabled(self.busy())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(editor) = &this.editor {
                            let name = editor.name.read(cx).value(cx).to_string();
                            if this
                                .groups
                                .iter()
                                .any(|g| g.name == name.trim() && Some(g.id) != editor.id)
                            {
                                this.status = "That group name is already in use.".into();
                                cx.notify();
                                return;
                            }
                            this.save_group(Change::Name(editor.id, name), cx);
                        }
                    })),
            )
            .child(
                Button::new("cancel-group")
                    .label("Cancel")
                    .disabled(self.busy())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.editor = None;
                        this.status.clear();
                        cx.notify();
                    })),
            )
    }

    pub(super) fn group(&self, group: &Group, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = group.id;
        let books = self
            .editions
            .iter()
            .enumerate()
            .filter(|(_, e)| e.group_id == id);
        let count = books.clone().filter(|(_, e)| e.current).count();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Checkbox::new(format!("library-subscribe-{id}"))
                            .label(group.name.clone())
                            .checked(group.subscribed)
                            .disabled(self.busy())
                            .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                                this.save_group(Change::Subscribe(id, *checked), cx);
                            })),
                    )
                    .child(div().text_sm().child(if count == 1 {
                        "1 book".to_string()
                    } else {
                        format!("{count} books")
                    }))
                    .when(id == UNGROUPED, |row| {
                        row.child(div().text_sm().child("Default"))
                    })
                    .child(
                        Button::new(format!("rename-group-{id}"))
                            .small()
                            .label("Rename…")
                            .accessibility_label(format!("Rename {}", group.name))
                            .disabled(self.busy())
                            .on_click(
                                cx.listener(move |this, _, w, cx| this.edit_group(Some(id), w, cx)),
                            ),
                    ),
            )
            .when_some(
                self.editor.as_ref().filter(|e| e.id == Some(id)),
                |row, editor| row.child(self.group_editor(editor, cx)),
            )
            .children(books.map(|(i, e)| self.book(i, e, group.subscribed, cx)))
    }

    pub(super) fn destinations(
        &self,
        edition: &Edition,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let document = edition.source.document_id;
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child("Move to:")
            .children(
                self.groups
                    .iter()
                    .filter(|g| g.id != edition.group_id)
                    .map(|group| {
                        let id = group.id;
                        Button::new(format!("destination-{id}"))
                            .label(group.name.clone())
                            .disabled(self.busy())
                            .accessibility_label(format!("Move to {}", group.name))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.save_group(Change::Move(document, id), cx)
                            }))
                    }),
            )
            .child(
                Button::new("cancel-move")
                    .label("Cancel move")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.moving = None;
                        cx.notify();
                    })),
            )
    }
}
