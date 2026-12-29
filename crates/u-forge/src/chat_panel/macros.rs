//! World-local script library. Editing and running are separate actions.
use super::*;
use gpui::component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
};

pub(super) enum Page {
    Library,
    Editor(Draft),
}

pub(super) struct Draft {
    index: Option<usize>,
    name: Entity<TextFieldView>,
    description: Entity<TextFieldView>,
    params: Entity<TextFieldView>,
    code: Entity<TextFieldView>,
    error: Option<String>,
}

impl Draft {
    fn read(&self, cx: &App) -> anyhow::Result<ScriptMacro> {
        let name = self.name.read(cx).value(cx).trim().to_owned();
        let description = self.description.read(cx).value(cx).trim().to_owned();
        let code = self.code.read(cx).value(cx).to_string();
        anyhow::ensure!(
            !name.is_empty() && !description.is_empty() && !code.trim().is_empty(),
            "Enter a name, description and JavaScript."
        );
        anyhow::ensure!(
            code.len() <= 64 * 1024,
            "Code Mode accepts up to 64 KiB of UTF-8 JavaScript."
        );
        let input = self.params.read(cx).value(cx);
        let params = if input.trim().is_empty() {
            Default::default()
        } else {
            serde_json::from_str(&input)
                .map_err(|e| anyhow::anyhow!("Use a JSON object for params: {e}"))?
        };
        Ok(ScriptMacro {
            name,
            description,
            params,
            code,
        })
    }
}

impl ChatPanel {
    pub(super) fn edit_macro(
        &mut self,
        index: Option<usize>,
        script: ScriptMacro,
        cx: &mut Context<Self>,
    ) {
        let mut field = |multiline, hint: &str, text: &str| {
            cx.new(|cx| {
                let mut field = TextFieldView::new(multiline, hint, cx);
                field.set_content(text, cx);
                field
            })
        };
        self.macro_page = Some(Page::Editor(Draft {
            index,
            name: field(false, "Macro name", &script.name),
            description: field(false, "When to use this macro", &script.description),
            params: field(
                false,
                "{}",
                &serde_json::Value::Object(script.params).to_string(),
            ),
            code: field(true, "return …", &script.code),
            error: None,
        }));
        cx.notify();
    }

    fn submit_macro(&mut self, run: bool, cx: &mut Context<Self>) {
        if self.controls_locked() {
            return;
        }
        if let Err(error) = self.apply_macro(run, cx)
            && let Some(Page::Editor(draft)) = &mut self.macro_page
        {
            draft.error = Some(error.to_string());
        }
        cx.notify();
    }

    fn apply_macro(&mut self, run: bool, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let Some(Page::Editor(draft)) = &self.macro_page else {
            return Ok(());
        };
        let mut script = draft.read(cx)?;
        let (graph, selection) = self
            .workspace
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No world open"))?;
        if run {
            let saved = draft
                .index
                .and_then(|i| self.macros.get(i))
                .ok_or_else(|| anyhow::anyhow!("Save first"))?;
            anyhow::ensure!(
                saved.name == script.name
                    && saved.code == script.code
                    && saved.description == script.description,
                "Save script changes before running."
            );
            let mut params = saved.params.clone();
            params.extend(script.params);
            let title = format!(
                "{} {}",
                script.name,
                serde_json::Value::Object(params.clone())
            );
            script.params = params;
            let binding = graph.begin_mutation_run(selection.read(cx).selected_node_id, true)?;
            // Reuse connected retrieval tools when available. Never install a
            // graph-only runner as the Assistant's chat provider.
            let mut agent = if let Some(agent) = &self.agent {
                agent.clone()
            } else {
                let _entered = self.tokio_rt.enter();
                let mut runner = GraphAgent::graph_only(graph.clone())?;
                if let Some(standard) = &self.library_standard {
                    runner = runner.with_graph_queues(standard.clone(), self.macro_hq.clone());
                }
                self.bind_libraries(runner)
            };
            // Snapshot the same Standard route as PDF Library, not the
            // chat agent's graph queue (which may be absent or retired).
            let runner = Arc::make_mut(&mut agent);
            runner.set_document_standard(self.library_standard.clone());
            if let Some(config) = &self.request_config {
                runner.set_search_config((&config.chat).into());
            }
            self.macro_page = None;
            self.send_turn(
                title,
                Ok(Some(binding)),
                Some((agent, script)),
                Default::default(),
                cx,
            );
        } else {
            anyhow::ensure!(
                !self
                    .macros
                    .iter()
                    .enumerate()
                    .any(|(i, m)| Some(i) != draft.index
                        && m.name.to_lowercase() == script.name.to_lowercase()),
                "That name is already in use."
            );
            let mut library = self.macros.to_vec();
            if let Some(index) = draft.index {
                library[index] = script;
            } else {
                library.push(script);
            }
            self.history_store
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Chat storage unavailable"))?
                .save_macros(graph.world_id()?, &library)?;
            self.macros = library.into();
            if let Some(agent) = &mut self.agent {
                Arc::make_mut(agent).set_macros(self.macros.clone());
            }
            self.macro_page = Some(Page::Library);
        }
        Ok(())
    }

    pub(super) fn macro_view(
        &self,
        page: &Page,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut view = div()
            .id("macro-library")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_2()
            .text_sm()
            .text_color(rgb(0xcdd6f4))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("World macros")
                    .child(
                        Button::new("macro-close")
                            .small()
                            .label("Back to chat")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.macro_page = None;
                                cx.notify();
                            })),
                    ),
            );
        if let Some(error) = &self.macro_error {
            return view.child(error.clone());
        }
        match page {
            Page::Library => {
                view = view.child("Inspect a script before running it. Save a successful run_js from chat to add one.");
                for (i, m) in self.macros.iter().enumerate() {
                    view = view.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .gap_1()
                            .child(
                                Button::new(("macro-open", i))
                                    .small()
                                    .label(m.name.clone())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.edit_macro(Some(i), this.macros[i].clone(), cx);
                                    })),
                            )
                            .child(m.description.clone()),
                    );
                }
                view
            }
            Page::Editor(draft) => {
                for (id, label, field) in [
                    ("macro-name", "Name", &draft.name),
                    ("macro-description", "Description", &draft.description),
                    (
                        "macro-source",
                        "JavaScript · 64 KiB UTF-8 · use params.name for a name input",
                        &draft.code,
                    ),
                    (
                        "macro-params",
                        "params · JSON object, saved as defaults",
                        &draft.params,
                    ),
                ] {
                    view = view.child(
                        div()
                            .id(id)
                            .flex()
                            .flex_col()
                            .flex_none()
                            .gap_1()
                            .child(label)
                            .child(field.clone()),
                    );
                }
                view.child(
                    div()
                        .flex()
                        .flex_none()
                        .gap_2()
                        .child(
                            Button::new("macro-cancel")
                                .small()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.macro_page = Some(Page::Library);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("macro-save")
                                .small()
                                .label("Save")
                                .disabled(self.controls_locked())
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.submit_macro(false, cx)),
                                ),
                        )
                        .when(draft.index.is_some(), |row| {
                            row.child(
                                Button::new("macro-run")
                                    .small()
                                    .primary()
                                    .label("Run")
                                    .disabled(self.controls_locked())
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.submit_macro(true, cx)),
                                    ),
                            )
                        }),
                )
                .when_some(draft.error.clone(), |el, error| {
                    el.child(div().text_color(rgb(0xf38ba8)).child(error))
                })
                .when(draft.index.is_some(), |el| {
                    el.child("Run uses these inputs once. Scripts can change the world.")
                })
            }
        }
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
impl ChatPanel {
    pub(crate) fn run_pdf_fixture(
        panel: &Entity<Self>,
        cx: &mut gpui::VisualTestContext,
    ) -> String {
        let start = panel.update(cx, |p, cx| {
            assert!(!p.has_provider() && !p.controls_locked());
            let mut script = p.macros[0].clone();
            script.code = r#"
                const [book] = await documents.list();
                const r = await documents.semantic({
                    document_id: book.source.document_id, query: "floodgate"
                });
                return [r.outcomes.standard_semantic.status, r.outcomes.fts.status,
                        r.hits[0].passage.text];
            "#
            .into();
            p.edit_macro(Some(0), script, cx);
            p.apply_macro(false, cx).unwrap();
            p.edit_macro(Some(0), p.macros[0].clone(), cx);
            let start = p.messages.len();
            p.apply_macro(true, cx).unwrap();
            assert!(p.queued_send.is_none());
            let _ = p.tokio_rt.block_on(p.stream_completion.clone().unwrap());
            start
        });
        cx.run_until_parked();
        panel.read_with(cx, |p, cx| {
            assert!(!p.has_provider() && !p.has_active_run());
            assert_eq!(p.messages[start + 1].read(cx).text(), "run_js");
        });
        let pos = cx.update(|window, _| {
            gpui::base::test_support::find(window, &[], &("copy", start + 1).into())
                .expect("run_js Copy")
                .bounds()
                .center()
        });
        cx.simulate_click(pos, Default::default());
        cx.run_until_parked();
        let copy = cx.read_from_clipboard().unwrap().text().unwrap();
        let (args, result) = copy.split_once("\nResult:\n").unwrap();
        assert!(args.starts_with("run_js\nArgs:\n") && args.contains("documents.semantic"));
        let raw = serde_json::from_str::<serde_json::Value>(result).unwrap();
        raw["value"]
            .as_str()
            .unwrap_or_else(|| panic!("{copy}"))
            .to_owned()
    }
}

#[cfg(test)]
fn macro_panel(
    cx: &mut gpui::TestAppContext,
    path: &Path,
    graph: &Arc<KnowledgeGraph>,
) -> Entity<ChatPanel> {
    cx.update(UiTheme::init);
    let snapshot = u_forge_graph_view::build_snapshot(graph).unwrap();
    let selection = cx.new(|_| SelectionModel::new(Arc::new(parking_lot::RwLock::new(snapshot))));
    let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
    cx.new(|cx| {
        ChatPanel::for_workspace(
            "system".into(),
            path,
            rt,
            false,
            Some((graph.clone(), selection)),
            cx,
        )
    })
}

#[cfg(test)]
#[gpui::test]
fn saved_macro_starts_without_model_readiness(cx: &mut gpui::TestAppContext) {
    for connected in [false, true] {
        check_macro_start(cx, connected);
    }
}

#[cfg(test)]
fn check_macro_start(cx: &mut gpui::TestAppContext, connected: bool) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let panel = macro_panel(cx, dir.path(), &graph);
    panel.update(cx, |panel, cx| {
        panel.managed_demand = true;
        if connected {
            panel.set_agent(
                GraphAgent::new(
                    "http://127.0.0.1:1/v1",
                    graph.clone(),
                    Arc::new(u_forge_core::queue::InferenceQueueBuilder::new().build()),
                    None,
                    "system",
                )
                .unwrap(),
            );
            panel.begin_capability_initialization();
        }
        panel.edit_macro(Some(0), panel.macros[0].clone(), cx);
        panel.apply_macro(true, cx).unwrap();
        assert_eq!(panel.has_provider(), connected);
        assert!(panel.queued_send.is_none());
        assert!(panel.stream_report.is_some());
        let stored = ChatHistoryStore::open(dir.path())
            .unwrap()
            .load_messages(panel.current_session_id.as_ref().unwrap())
            .unwrap();
        assert_eq!(stored[0].role, crate::chat_history::StoredRole::Macro);
        let binding = stored[0].mutation_run.as_ref().unwrap();
        assert_eq!(binding.world_id(), graph.world_id().unwrap());
        panel.stop_stream(cx);
        assert!(panel.stream_cancellation.as_ref().unwrap().is_cancelled());
        let _ = panel
            .tokio_rt
            .block_on(panel.stream_completion.clone().unwrap());
    });
    cx.run_until_parked();
    panel.read_with(cx, |panel, cx| {
        assert!(!panel.has_active_run());
        assert_eq!(panel.messages[1].read(cx).text(), "[Cancelled]");
        assert!(panel.messages[2].read(cx).text().contains("No writes"));
    });
}

#[cfg(test)]
#[gpui::test]
fn macro_editor_saves_64_kib_utf8_but_not_one_byte_more(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let panel = macro_panel(cx, dir.path(), &graph);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    cx.simulate_resize(gpui::size(px(900.), px(720.)));
    let code = format!("// {}\n", "é".repeat(62)).repeat(511)
        + &format!("return 1; // {}\n", "é".repeat(57));
    assert_eq!(code.len(), 64 * 1024);
    panel.update(cx, |panel, cx| {
        let mut script = panel.macros[0].clone();
        script.code = code.clone();
        panel.edit_macro(Some(0), script, cx);
    });
    cx.run_until_parked();
    crate::ui::click_control(cx, "Save");
    let stored = || {
        ChatHistoryStore::open(dir.path())
            .unwrap()
            .macros(graph.world_id().unwrap())
            .unwrap()
    };
    assert_eq!(stored()[0].code.len(), code.len());
    crate::ui::click_control(cx, &stored()[0].name);
    cx.update(|window, cx| {
        let Some(Page::Editor(draft)) = &panel.read(cx).macro_page else {
            panic!("expected the saved macro")
        };
        draft.code.clone().update(cx, |field, cx| {
            field.insert_at_cursor(" ", window, cx);
        });
    });
    cx.run_until_parked();
    crate::ui::click_control(cx, "Save");
    panel.read_with(cx, |panel, _| {
        assert!(matches!(&panel.macro_page, Some(Page::Editor(draft))
            if draft.error.as_deref().is_some_and(|error| error.contains("64 KiB"))));
        assert!(panel.messages.is_empty());
    });
    assert_eq!(stored()[0].code, code);
}
