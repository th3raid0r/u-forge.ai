use super::*;
use std::sync::Arc;

// Same deterministic passage model as the document corpus comparison.
#[path = "../../../../u-forge-documents/tests/common/mod.rs"]
mod common;
use crate::{
    pdf_library::tests::{settle, settle_search},
    ui::{click_control, theme::UiTheme},
};
use gpui::{
    EntityInputHandler, InputEvent, MouseButton, MouseUpEvent, TestAppContext, VisualTestContext,
};
use u_forge_documents::{Bounds, Import, Region, Source};

impl Search {
    fn snapshot<'a>(&self, cx: &'a gpui::App) -> &'a PassageEvidence {
        self.results.as_ref().unwrap().read(cx)
    }

    pub(in crate::pdf_library) fn busy(&self) -> bool {
        self.job.is_some() || self.loading.is_some()
    }
}

fn publish(library: &mut Library, source: Source, text: &str, pages_done: usize) {
    let passage = Passage {
        source: source.clone(),
        item_ref: "#/texts/0".into(),
        location: None,
        regions: vec![Region {
            page_no: 2,
            bbox: Bounds {
                l: 10.,
                t: 60.,
                r: 90.,
                b: 50.,
                coord_origin: "BOTTOMLEFT".into(),
            },
            charspan: [0, 2],
        }],
        headings: vec![],
        text: text.into(),
        table: None,
    };
    let coverage = library
        .publish(
            &Import {
                conversion: None,
                format: u_forge_documents::Format::PDF,
                source,
                pages_done,
                pages_selected: 2,
                issues: vec![],
                passages: vec![passage],
            },
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(coverage.is_complete(), pages_done == 2);
}

#[test]
fn document_snippets_show_the_matched_word_not_an_earlier_substring() {
    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    let source = library.stage("Straits", b"Storm rescue").unwrap();
    let rule = "The crew is paid a silver piece for every passenger brought ashore. Each sailor \
                must tie off a safety line before going over the side. When a wave breaks over \
                the bow, roll a DC 14 Strength check to keep hold of the line. On a failure, \
                drop your pack or go under. A friend can give aid by bracing the rope, granting \
                a reroll. The rope has AC 11 and breaks after five damage.";
    publish(&mut library, source, rule, 2);
    for (query, expected) in [("aid", "aid by bracing the rope"), ("ac", "AC 11")] {
        let words = library
            .words(query, None, 1, &CancellationToken::new())
            .unwrap();
        let passage = &words.hits[0].passage;
        let excerpt = snippet(passage, query);
        assert!(excerpt.contains(expected), "{query}: {excerpt}");
        assert!(excerpt.chars().count() <= 240);
        // Meaning can surface this passage without a literal match.
        assert!(snippet(passage, "shipwreck").starts_with("The crew is paid"));
    }
}

fn book(name: &str) -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../benchmarks/documents/{name}.pdf")),
    )
    .unwrap()
}

fn submitted_words(
    cx: &mut TestAppContext,
    pages_done: usize,
    test: impl FnOnce(&Entity<Search>, &mut Library, &mut VisualTestContext),
) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    let salt = library.stage("Salt", &book("Salt")).unwrap();
    publish(&mut library, salt, "73", pages_done);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let dialog = cx.new(|cx| {
        Search::new(
            profile.path().into(),
            uuid::Uuid::new_v4(),
            runtime.handle().clone(),
            cx,
        )
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(dialog.clone(), w, cx));
    cx.update(|window, _| window.refresh());
    settle_search(&dialog, cx);
    click_control(cx, "Search documents");
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle_search(&dialog, cx);
    test(&dialog, &mut library, cx);
}

fn choose(panel: &Entity<Search>, cx: &mut VisualTestContext, title: &str) {
    settle_search(panel, cx);
    click_control(cx, "Choose book");
    click_control(cx, title);
    settle_search(panel, cx);
}

fn manage_and_search(
    cx: &mut TestAppContext,
    test: impl FnOnce(&Entity<LibraryView>, &Entity<Search>, &mut VisualTestContext),
) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    let salt = library.stage("Salt", &book("Salt")).unwrap();
    publish(&mut library, salt, "73", 2);
    let server = crate::startup_tests::FakeLemonade::fresh();
    let app = server.desktop(&profile.path().join("app.toml"), cx);
    let (tab, panel) = app.update(cx, |a, cx| {
        a.world_setup = None;
        a.mount_document_search(profile.path().into(), cx).unwrap();
        (
            a.open_library_in(profile.path().into(), cx).unwrap(),
            a.document_search.clone().unwrap(),
        )
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(950.)));
    settle(&tab, cx);
    click_control(cx, "Document Search");
    click_control(cx, "Search documents");
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle_search(&panel, cx);
    test(&tab, &panel, cx);
}

#[gpui::test]
fn missing_file_retains_scoped_search(cx: &mut TestAppContext) {
    check_unchanged_import(cx, "missing.pdf", "Reading");
}

#[gpui::test]
fn duplicate_retains_scoped_search(cx: &mut TestAppContext) {
    check_unchanged_import(cx, "Salt.pdf", "Already imported");
}

fn check_unchanged_import(cx: &mut TestAppContext, file: &str, status: &str) {
    manage_and_search(cx, |tab, panel, cx| {
        let salt = tab.read_with(cx, |t, _| t.editions[0].clone());
        choose(panel, cx, &label(&salt));
        click_control(cx, "Search Meaning");
        settle_search(panel, cx);
        let snapshot = panel.read_with(cx, |s, _| s.results.as_ref().unwrap().entity_id());
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../benchmarks/documents")
            .join(file);
        tab.update(cx, |t, cx| t.import_file(path, None, UNGROUPED, cx));
        settle(tab, cx);
        tab.read_with(cx, |t, _| {
            assert!(t.status.contains(status), "{}", t.status)
        });
        settle_search(panel, cx);
        panel.read_with(cx, |s, cx| {
            assert_eq!(s.scope.as_ref(), Some(&salt));
            assert_eq!(s.snapshot(cx).requested, PassageMode::Semantic);
            assert_eq!(s.results.as_ref().unwrap().entity_id(), snapshot);
        });
    });
}

#[gpui::test]
fn failed_conversion_still_refreshes_the_staged_book(cx: &mut TestAppContext) {
    manage_and_search(cx, |tab, panel, cx| {
        tab.update(cx, |t, cx| {
            let path = t.data_dir.join("Damaged.epub");
            std::fs::write(&path, b"not an EPUB archive").unwrap();
            t.import_file(path, None, UNGROUPED, cx);
        });
        settle(tab, cx);
        settle_search(panel, cx);
        panel.read_with(cx, |s, cx| {
            let result = s.snapshot(cx);
            assert_eq!(result.editions.len(), 2);
            assert_eq!(result.hits.len(), 1);
            assert!(
                s.books
                    .iter()
                    .any(|e| e.title == "Damaged" && e.coverage.is_none())
            );
        });
    });
}

#[gpui::test]
fn collection_search_recovers_book_picker_after_catalog_error(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    for (name, rule) in [
        ("Salt", "The ferry costs a silver."),
        ("Iron", "The ferry stops at dusk."),
    ] {
        let source = library.stage(name, name.as_bytes()).unwrap();
        publish(&mut library, source, rule, 2);
    }
    let books = library.editions().unwrap();
    let lock = rusqlite::Connection::open(profile.path().join("documents/library.db")).unwrap();
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let panel = cx.new(|cx| {
        Search::new(
            profile.path().into(),
            uuid::Uuid::new_v4(),
            runtime.handle().clone(),
            cx,
        )
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(panel.clone(), w, cx));
    cx.update(|window, _| window.refresh());
    settle_search(&panel, cx);
    panel.read_with(cx, |s, _| {
        assert!(s.status.contains("Could not list subscribed books"))
    });
    lock.execute_batch("ROLLBACK").unwrap();
    click_control(cx, "Search documents");
    cx.simulate_input("ferry");
    cx.simulate_keystrokes("enter");
    settle_search(&panel, cx);
    panel.read_with(cx, |s, cx| {
        assert_eq!(s.snapshot(cx).hits.len(), 2);
        assert_eq!(s.books.len(), 2);
    });
    choose(&panel, cx, &label(&books[0]));
    // A failed refresh must not widen the active query or leave only
    // the selected book in the picker once the catalog recovers.
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
    panel.update(cx, |s, cx| s.reload_books(cx));
    settle_search(&panel, cx);
    panel.read_with(cx, |s, _| assert!(s.books.is_empty()));
    lock.execute_batch("ROLLBACK").unwrap();
    click_control(cx, "Search documents");
    cx.simulate_keystrokes("enter");
    settle_search(&panel, cx);
    let scoped = |book: &Edition, cx: &mut VisualTestContext| {
        panel.read_with(cx, |s, cx| {
            assert_eq!(s.books.len(), 2);
            let hits = &s.snapshot(cx).hits;
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].passage.source, book.source);
        });
    };
    scoped(&books[0], cx);
    choose(&panel, cx, &label(&books[1]));
    scoped(&books[1], cx);
}

#[gpui::test]
fn library_management_is_global_but_search_follows_the_open_universe(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    let ledger = library.stage("Smuggler’s ledger", b"Ledger").unwrap();
    publish(
        &mut library,
        ledger.clone(),
        "The ferry carries contraband at dawn.",
        2,
    );
    let rules = library.stage("Travel", b"Rules").unwrap();
    publish(
        &mut library,
        rules.clone(),
        "Crossing by ferry costs a silver piece.",
        2,
    );
    let server = crate::startup_tests::FakeLemonade::fresh();
    for (turn, universe) in ["harbor", "inland", "harbor", "inland"]
        .into_iter()
        .enumerate()
    {
        let app = server.desktop(&profile.path().join(format!("{universe}.toml")), cx);
        let tab = app.update(cx, |app, cx| {
            app.world_setup = None;
            app.mount_document_search(profile.path().into(), cx)
                .unwrap();
            app.open_library_in(profile.path().into(), cx).unwrap()
        });
        let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
        cx.simulate_resize(gpui::size(gpui::px(1800.), gpui::px(1100.)));
        settle(&tab, cx);
        let panel = app.read_with(cx, |app, _| app.document_search.clone().unwrap());
        if !app.read_with(cx, |app, cx| app.action_context(cx).document_search_open) {
            click_control(cx, "Document Search");
        }
        click_control(cx, "Search documents");
        cx.simulate_input("ferry");
        let find = |cx: &mut VisualTestContext, count| {
            settle_search(&panel, cx);
            click_control(cx, "Search documents");
            cx.simulate_keystrokes("enter");
            settle_search(&panel, cx);
            panel.read_with(cx, |view, cx| {
                let result = view.snapshot(cx);
                assert_eq!(result.editions.len(), count);
                assert_eq!(result.hits.len(), count);
                if count == 1 {
                    assert_eq!(result.hits[0].passage.source, rules);
                }
            });
        };
        let title = tab.read_with(cx, |view, _| {
            assert_eq!(view.editions.len(), 2);
            label(view.editions.iter().find(|e| e.source == ledger).unwrap())
        });
        match turn {
            0 => {
                click_control(cx, "New group…");
                cx.simulate_input("Coast");
                click_control(cx, "Save group");
                settle(&tab, cx);
                click_control(cx, "Rename Coast");
                cx.simulate_keystrokes("ctrl-a");
                cx.simulate_input("Salt Coast");
                click_control(cx, "Save group");
                settle(&tab, cx);
                click_control(cx, &format!("Move {title}"));
                click_control(cx, "Move to Salt Coast");
                settle(&tab, cx);
                find(cx, 1);
                click_control(cx, "Salt Coast");
                settle(&tab, cx);
                find(cx, 2);
            }
            1 => {
                find(cx, 1);
                click_control(cx, "Ungrouped");
                settle(&tab, cx);
                find(cx, 0);
            }
            2 => {
                find(cx, 2);
                click_control(cx, &format!("Move {title}"));
                click_control(cx, "Move to Ungrouped");
                settle(&tab, cx);
            }
            _ => {
                find(cx, 0);
                click_control(cx, "Ungrouped");
                settle(&tab, cx);
                find(cx, 2);
            }
        }
        click_control(cx, "Close Document Library");
    }
}

#[gpui::test]
fn document_search_scopes_words_meaning_and_fallback_after_group_changes(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    let fares = library.stage("Crossings", b"Rules").unwrap();
    let token = CancelToken::new();
    let signal = library
        .stage_with_cancellation(
            None,
            UNGROUPED,
            "Watch orders",
            u_forge_documents::Format::from_path(std::path::Path::new("orders.md")).unwrap(),
            b"# Dock watch\n\nClose the ferry when the floodgate opens.",
            &token,
        )
        .unwrap();
    publish(
        &mut library,
        fares.clone(),
        "The ferry costs three silver after sunset.",
        2,
    );
    let orders = library
        .editions()
        .unwrap()
        .into_iter()
        .find(|e| e.source == signal)
        .unwrap();
    let converted = orders
        .convert(
            library.original(&signal).unwrap().unwrap(),
            &mut None,
            &token,
            None,
        )
        .unwrap();
    assert!(library.publish(&converted, &token).unwrap().is_complete());
    let group = library.create_group("Watch").unwrap();
    library.move_document(signal.document_id, group).unwrap();
    let server = crate::startup_tests::FakeLemonade::fresh();
    for (turn, name) in ["harbor", "inland", "harbor"].iter().enumerate() {
        let app = server.desktop(&profile.path().join(format!("{name}.toml")), cx);
        let (panel, tab) = app.update(cx, |a, cx| {
            a.world_setup = None;
            a.mount_document_search(profile.path().into(), cx).unwrap();
            (
                a.document_search.clone().unwrap(),
                a.open_library_in(profile.path().into(), cx).unwrap(),
            )
        });
        let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
        cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(950.)));
        settle(&tab, cx);
        if !app.read_with(cx, |app, cx| app.action_context(cx).document_search_open) {
            click_control(cx, "Document Search");
        }
        click_control(cx, "Search documents");
        cx.simulate_input("ferry");
        cx.simulate_keystrokes("enter");
        let check = |cx: &mut VisualTestContext, expected: &Source, fallback| {
            settle_search(&panel, cx);
            panel.read_with(cx, |search, cx| {
                assert_eq!(search.query.read(cx).value(cx), "ferry");
                assert_eq!(search.status.contains("Words fallback"), fallback);
                let evidence = search.snapshot(cx);
                assert_eq!(evidence.hits.len(), 1);
                assert_eq!(&evidence.hits[0].passage.source, expected);
            });
        };
        let expected = if turn == 2 { &signal } else { &fares };
        check(cx, expected, false);
        click_control(cx, "Search Meaning");
        check(cx, expected, true);
        if turn == 0 {
            click_control(cx, "Watch");
            settle(&tab, cx);
            panel.read_with(cx, |v, _| assert!(v.results.is_none()));
            choose(&panel, cx, &label(&orders));
            check(cx, &signal, true);
            click_control(cx, "Search Words");
            check(cx, &signal, false);
            click_control(cx, "Search Best Match");
            settle_search(&panel, cx);
            panel.read_with(cx, |s, cx| {
                assert_eq!(s.snapshot(cx).hits.len(), 1);
                assert_eq!(s.snapshot(cx).hits[0].passage.source, signal);
            });
            click_control(cx, "Watch");
            settle(&tab, cx);
            settle_search(&panel, cx);
            panel.read_with(cx, |s, _| {
                assert!(s.scope.is_none() && s.results.is_none());
                assert_eq!(s.books.len(), 1);
                assert_eq!(s.books[0].source, fares);
            });
            click_control(cx, "Search Meaning");
            check(cx, &fares, true);
            click_control(cx, "Watch");
            settle(&tab, cx);
            click_control(cx, "Ungrouped");
            settle(&tab, cx);
            click_control(cx, "Search documents");
            cx.simulate_keystrokes("enter");
            check(cx, &signal, true);
            let rt = panel.read_with(cx, |v, _| v.runtime.clone());
            let (queue, hq) = rt.block_on(async {
                let queue = Arc::new(common::Model::default()).queue();
                let hq = Arc::new(common::Model {
                    version: 1,
                    ..Default::default()
                })
                .queue();
                let retrieval = Retrieval::from(Library::open_in(profile.path()).unwrap());
                for source in [&signal, &fares] {
                    retrieval
                        .index_for_meaning(source, &queue, Some(&hq), &CancellationToken::new())
                        .await
                        .unwrap();
                }
                (queue, hq)
            });
            panel.update(cx, |v, cx| v.set_queues(Some(queue), Some(hq), cx));
            cx.simulate_keystrokes("enter");
            check(cx, &signal, false);
            panel.read_with(cx, |v, cx| {
                assert!(v.snapshot(cx).standard_semantic.is_some())
            });
            click_control(cx, "Search Best Match");
            check(cx, &signal, false);
            panel.read_with(cx, |v, cx| {
                let result = v.snapshot(cx);
                assert_eq!(result.requested, PassageMode::Hybrid);
                assert_eq!(result.selected.limit, 3);
                assert_eq!(result.hits[0].hq_semantic_rank, Some(0));
                assert_eq!(result.hits[0].fts_rank, Some(0));
            });
        }
    }
}

#[gpui::test]
fn document_search_keeps_the_cited_revision_and_query_across_tabs(cx: &mut TestAppContext) {
    use crate::panel_contracts::WorldCanvasViewId;
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    let source = library.stage("River", b"Crossing rules").unwrap();
    let text = "After curfew the west ferry patrol checks wagons for salt.";
    publish(&mut library, source.clone(), text, 2);
    let edition = library.editions().unwrap().remove(0);
    let server = crate::startup_tests::FakeLemonade::fresh();
    let app = server.desktop(&profile.path().join("harbor.toml"), cx);
    let panel = app.update(cx, |a, cx| {
        a.world_setup = None;
        a.mount_document_search(profile.path().into(), cx).unwrap();
        a.document_search.clone().unwrap()
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    // Switching from maximized graph search must not restore it over
    // Document Search when the passage opens in the canvas.
    app.update(cx, |app, cx| {
        app.dock_state
            .toggle_zoom(crate::panel_contracts::PanelId::Search);
        cx.notify();
    });
    cx.run_until_parked();
    click_control(cx, "Document Search");
    click_control(cx, "Search documents");
    cx.simulate_input("ferry");
    cx.simulate_keystrokes("enter");
    settle_search(&panel, cx);
    let snapshot = panel.read_with(cx, |v, _| v.results.clone().unwrap());
    // A replacement has the same title and quote, but a different revision.
    let replacement = library
        .stage_replacement(source.document_id, "River", b"Revised crossing rules")
        .unwrap();
    publish(&mut library, replacement, text, 2);
    assert_ne!(source, library.editions().unwrap()[0].source);
    let hit = format!("{} · p. 2: {text}", label(&edition));
    click_control(cx, &hit);
    let reader = app.read_with(cx, |app, cx| {
        let reader = &app.readers[0];
        assert!(app.action_context(cx).document_search_open);
        assert_eq!(reader.read(cx).edition, edition);
        assert_eq!(
            app.active_world_canvas_view,
            WorldCanvasViewId::DocumentReader(reader.entity_id())
        );
        reader.clone()
    });
    click_control(cx, "Connections");
    click_control(cx, &hit);
    app.read_with(cx, |app, _| assert_eq!(app.readers, [reader]));
    panel.read_with(cx, |search, cx| {
        assert_eq!(search.query.read(cx).value(cx), "ferry");
        assert_eq!(search.results.as_ref(), Some(&snapshot));
    });
}

#[gpui::test]
fn library_tab_retains_book_query_results_and_background_index(cx: &mut TestAppContext) {
    use crate::panel_contracts::WorldCanvasViewId;
    use gpui::{px, size};
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    let salt = library.stage("Salt", &book("Salt")).unwrap();
    publish(&mut library, salt.clone(), "73", 2);
    let server = crate::startup_tests::FakeLemonade::fresh();
    let app = server.desktop(&profile.path().join("app.toml"), cx);
    let (tab, panel) = app.update(cx, |app, cx| {
        app.world_setup = None;
        app.mount_document_search(profile.path().into(), cx)
            .unwrap();
        (
            app.open_library_in(profile.path().into(), cx).unwrap(),
            app.document_search.clone().unwrap(),
        )
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
    cx.simulate_resize(size(px(1600.), px(900.)));
    settle(&tab, cx);
    let model = Arc::new(common::Model {
        pause: Some(Default::default()),
        ..Default::default()
    });
    let runtime = tab.read_with(cx, |t, _| t.runtime.clone());
    let queue = runtime.block_on(async { model.queue() });
    let title = tab.update(cx, |t, cx| {
        t.set_queues(Some(queue), None, cx);
        label(&t.editions[0])
    });
    click_control(cx, &format!("Index {title} for Meaning"));
    let (started, resume) = model.pause.as_ref().unwrap();
    runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
            .await
            .expect("indexing did not start");
    });
    click_control(cx, "Document Search");
    choose(&panel, cx, &title);
    click_control(cx, "Search documents");
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle_search(&panel, cx);
    let snapshot = panel.read_with(cx, |s, _| s.results.as_ref().unwrap().entity_id());
    click_control(cx, "Connections");
    assert_eq!(
        app.read_with(cx, |a, _| a.active_world_canvas_view),
        WorldCanvasViewId::Connections
    );
    // Return before the index finishes. Cancel must not crowd out progress.
    let (interface, font) = cx.update(|window, cx| {
        let sizes = (UiTheme::get(cx).interface_size, window.rem_size());
        UiTheme::set_sizes(cx, 28., 28.);
        window.refresh();
        sizes
    });
    cx.simulate_resize(size(px(646.), px(340.)));
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::OpenLibrary), cx));
    cx.run_until_parked();
    let view = cx.debug_bounds("library-view");
    let status = cx.debug_bounds("library-status");
    let retained = tab.read_with(cx, |t, _| t.status.starts_with("Indexing"))
        && panel.read_with(cx, |search, cx| {
            search.query.read(cx).value(cx) == "73"
                && search.results.as_ref().map(Entity::entity_id) == Some(snapshot)
        });
    cx.update(|window, cx| {
        UiTheme::set_sizes(cx, interface, font.into());
        window.refresh();
    });
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    click_control(cx, "Connections");
    resume.notify_one();
    settle(&tab, cx);
    let (view, status) = (view.unwrap(), status.unwrap());
    assert!(retained);
    assert_eq!(view.size.width, px(360.));
    assert!(
        view.intersect(&status) == status && status.size.width >= px(140.),
        "progress: {status:?} in {view:?}"
    );
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::OpenLibrary), cx));
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(
            app.read(cx).active_world_canvas_view,
            WorldCanvasViewId::DocumentLibrary
        );
        let t = tab.read(cx);
        assert!(t.focus.contains_focused(window, cx));
        assert!(t.status.contains("indexed 1 passages"), "{}", t.status);
        let search = panel.read(cx);
        assert_eq!(search.scope.as_ref().unwrap().source, salt);
        assert_eq!(search.query.read(cx).value(cx), "73");
        assert_eq!(search.results.as_ref().unwrap().entity_id(), snapshot);
        assert_eq!(search.snapshot(cx).hits[0].passage.text, "73");
    });
    // Both settings and the library are still open. At minimum canvas width
    // the strip needs to scroll to keep the active close button reachable.
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_backend_settings(window, cx)));
    cx.run_until_parked();
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::OpenLibrary), cx));
    cx.run_until_parked();
    cx.simulate_resize(size(px(646.), px(700.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-tab shift-tab");
    assert_eq!(control(cx, "Document Library").focused(), Some(true));
    assert_eq!(control(cx, "Close Document Library").focused(), Some(false));
    for (key, name) in [("home", "Connections"), ("end", "Document Library")] {
        cx.simulate_keystrokes(key);
        let focused = control(cx, name);
        assert_eq!(focused.focused(), Some(true));
        assert!(focused.visible(), "{name}: {:?}", focused.bounds());
        assert_eq!(control(cx, "Document Library").selected(), Some(true));
    }
    click_control(cx, "Close Document Library");
    assert_eq!(
        app.read_with(cx, |a, _| a.active_world_canvas_view),
        WorldCanvasViewId::Connections
    );
    assert_eq!(
        panel.read_with(cx, |s, _| s.results.as_ref().unwrap().entity_id()),
        snapshot
    );
    let reopened = app.update(cx, |app, cx| {
        app.open_library_in(profile.path().into(), cx).unwrap()
    });
    settle(&reopened, cx);
    assert_eq!(
        reopened.read_with(cx, |t, _| t.editions[0].source.clone()),
        salt
    );
}

#[gpui::test]
fn pdf_exit_on_app_quit(cx: &mut TestAppContext) {
    check_exit(cx, true);
}

#[gpui::test]
fn pdf_exit_on_last_window_release(cx: &mut TestAppContext) {
    check_exit(cx, false);
}

fn check_exit(cx: &mut TestAppContext, quit: bool) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    let salt = library.stage("Salt", &book("Salt")).unwrap();
    publish(&mut library, salt.clone(), "73", 2);
    let server = crate::startup_tests::FakeLemonade::fresh();
    let view = server.desktop(&profile.path().join("app.toml"), cx);
    let runtime = view.read_with(cx, |v, _| v.state.tokio_rt.clone());
    let retained = runtime.block_on(async {
        let queue = Arc::new(common::Model::default()).queue();
        Retrieval::from(library)
            .index(&salt, &queue, &CancellationToken::new())
            .await
            .unwrap();
        queue
    });
    let (dialog, panel) = view.update(cx, |v, cx| {
        v.world_setup = None;
        v.mount_document_search(profile.path().into(), cx).unwrap();
        (
            v.open_library_in(profile.path().into(), cx).unwrap(),
            v.document_search.clone().unwrap(),
        )
    });
    let (root, cx) =
        cx.add_window_view(|window, cx| gpui::base::Root::new(view.clone(), window, cx));
    drop(root);
    cx.update(|window, _| window.refresh());
    settle(&dialog, cx);
    settle_search(&panel, cx);
    click_control(cx, "Document Search");
    let replacement = runtime.block_on(async {
        Arc::new(common::Model {
            version: 1,
            ..Default::default()
        })
        .queue()
    });
    let db = profile.path().join("documents/library.db");
    let reader = rusqlite::Connection::open(&db).unwrap();
    reader
        .execute_batch("BEGIN; SELECT * FROM editions")
        .unwrap();
    let probe = rusqlite::Connection::open(&db).unwrap();
    probe.busy_timeout(std::time::Duration::ZERO).unwrap();
    dialog.update(cx, |d, cx| {
        d.set_queues(Some(replacement), None, cx);
        d.index(&d.editions[0].clone(), cx);
    });
    // A pending EXCLUSIVE writer rejects fresh readers. The original
    // reader keeps publication blocked until both lifecycle checks run.
    let start = std::time::Instant::now();
    loop {
        match probe.execute_batch("SELECT * FROM editions") {
            Ok(()) => assert!(
                start.elapsed().as_secs() < 3,
                "publication never waited for the reader"
            ),
            Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => break,
            Err(e) => panic!("{e}"),
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    click_control(cx, "Search documents");
    cx.simulate_input("73");
    click_control(cx, "Search Meaning");
    let (index, search) = dialog.read_with(cx, |d, cx| {
        let Some(Job::Index(token, _)) = &d.job else {
            panic!("index no longer pending")
        };
        (
            token.clone(),
            panel.read(cx).job.as_ref().unwrap().cancel.clone(),
        )
    });
    assert!(!index.is_cancelled() && !search.is_cancelled());
    // Retain the dialog and runtime so their eventual destructors cannot
    // mask missing cancellation in the AppView callbacks.
    if quit {
        cx.cx.quit();
    } else {
        let weak = view.downgrade();
        drop(view);
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        assert!(weak.upgrade().is_none(), "root was not released");
    }
    let cancelled = (index.is_cancelled(), search.is_cancelled());
    reader.execute_batch("ROLLBACK").unwrap();
    let reopened = Retrieval::from(Library::open_in(profile.path()).unwrap());
    let found = runtime
        .block_on(reopened.search(
            "73",
            None,
            1,
            u_forge_documents::PassageSearch::UserSemantic(Some(&retained)),
            &CancellationToken::new(),
        ))
        .unwrap();
    assert_eq!(
        (cancelled, found.outcomes.standard_semantic.status),
        ((true, true), SearchStageStatus::Applied)
    );
    assert_eq!(found.hits[0].passage.source, salt);
}

fn control(cx: &mut VisualTestContext, name: &str) -> gpui::base::test_support::ElementSnapshot {
    cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .find(|el| el.label() == Some(name))
            .unwrap_or_else(|| panic!("Missing {name}"))
    })
}

#[gpui::test]
fn tab_reveals_sidebar_results(cx: &mut TestAppContext) {
    submitted_words(cx, 2, |panel, _, cx| {
        cx.simulate_resize(gpui::size(gpui::px(360.), gpui::px(270.)));
        cx.run_until_parked();
        let focus = |cx: &mut VisualTestContext, name: &str| {
            let action = control(cx, name);
            assert_eq!(action.focused(), Some(true), "{name}");
            assert!(
                action.visible() && action.bounds().bottom() <= gpui::px(270.),
                "{name}: {:?}",
                action.bounds()
            );
        };
        let hit = panel.read_with(cx, |s, cx| {
            format!("{} · p. 2: 73", label(&s.snapshot(cx).editions[0]))
        });
        cx.simulate_keystrokes("tab tab tab");
        focus(cx, "Search Best Match");
        cx.simulate_keystrokes("tab");
        focus(cx, &hit);
        cx.simulate_keystrokes("shift-tab shift-tab shift-tab shift-tab");
        focus(cx, "Search documents");
    });
}

#[gpui::test]
fn narrow_search_keeps_query_and_running_actions_reachable(cx: &mut TestAppContext) {
    use gpui::{px, size};

    submitted_words(cx, 2, |dialog, _, cx| {
        cx.update(|window, cx| {
            UiTheme::set_sizes(cx, 28., 28.);
            window.refresh();
        });
        cx.simulate_resize(size(px(360.), px(600.)));
        cx.run_until_parked();
        let check = |cx: &mut VisualTestContext, name: &str| {
            let control = control(cx, name);
            let bounds = control.bounds();
            assert!(
                control.visible() && bounds.left() >= px(0.) && bounds.right() <= px(360.),
                "{name}: {bounds:?}"
            );
            if name == "Search documents" {
                assert!(bounds.size.width >= px(140.), "{bounds:?}");
            }
        };
        assert_eq!(cx.update(|window, _| window.rem_size()), px(28.));
        check(cx, "Search documents");
        click_control(cx, "Search documents");
        cx.simulate_input("harbor");
        let field = control(cx, "Search documents");
        assert!(field.value().unwrap().contains("harbor"));
        // Hold the read briefly so Stop cannot race a fast local query.
        let reader = dialog.read_with(cx, |t, _| {
            rusqlite::Connection::open(t.data_dir.join("documents/library.db")).unwrap()
        });
        reader.execute_batch("BEGIN EXCLUSIVE").unwrap();
        click_control(cx, "Search");
        for name in [
            "Search documents",
            "Search",
            "Search Meaning",
            "Search Best Match",
            "Stop",
        ] {
            check(cx, name);
        }
        click_control(cx, "Stop");
        reader.execute_batch("ROLLBACK").unwrap();
        assert!(dialog.read_with(cx, |t, _| { t.status.contains("cancelled") }));
    });
}

#[gpui::test]
fn displayed_stop_only_cancels_its_pending_query(cx: &mut TestAppContext) {
    submitted_words(cx, 1, |dialog, _, cx| {
        click_control(cx, "Search Meaning");
        settle_search(dialog, cx);
        let (snapshot, status, reader) = dialog.read_with(cx, |s, _| {
            assert!(s.status.contains("Words fallback") && s.status.contains("Partial"));
            let reader =
                rusqlite::Connection::open(s.data_dir.join("documents/library.db")).unwrap();
            reader.execute_batch("BEGIN EXCLUSIVE").unwrap();
            (s.results.clone().unwrap(), s.status.clone(), reader)
        });
        for completed in [true, false] {
            click_control(cx, "Search");
            let position = cx.update(|window, _| {
                gpui::base::test_support::snapshots(window)
                    .into_iter()
                    .find(|el| el.label() == Some("Stop"))
                    .unwrap()
                    .bounds()
                    .center()
            });
            cx.simulate_mouse_down(position, MouseButton::Left, Default::default());
            // The last painted Stop is released after a result or a new
            // submission arrives, without an intervening repaint.
            cx.update(|window, cx| {
                dialog.update(cx, |d, cx| {
                    if completed {
                        d.job = None;
                        d.results = Some(snapshot.clone());
                        d.status = status.clone();
                        cx.notify();
                    } else {
                        d.refresh_search(cx);
                    }
                });
                window.dispatch_event(
                    MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                    }
                    .to_platform_input(),
                    cx,
                );
            });
            cx.run_until_parked();
            if completed {
                dialog.read_with(cx, |s, cx| {
                    assert_eq!(s.status, status);
                    assert_eq!(s.snapshot(cx).hits[0].passage.text, "73");
                });
            } else {
                let pending = dialog.read_with(cx, |d, _| d.job.as_ref().unwrap().cancel.clone());
                assert!(!pending.is_cancelled());
                click_control(cx, "Stop");
                assert!(pending.is_cancelled());
            }
        }
        reader.execute_batch("ROLLBACK").unwrap();
        settle_search(dialog, cx);
        dialog.read_with(cx, |s, _| {
            assert!(s.results.is_none() && s.job.is_none());
            assert_eq!(s.status, "Meaning search cancelled.");
        });
    });
}

#[gpui::test]
fn displayed_hit_cannot_open_a_replacement_before_repaint(cx: &mut TestAppContext) {
    check_obsolete_hit(cx, 2, |library, salt| {
        library
            .stage_replacement(salt.document_id, "Iron", &book("Iron"))
            .unwrap()
    });
}

#[gpui::test]
fn displayed_hit_cannot_open_changed_evidence_on_retry(cx: &mut TestAppContext) {
    check_obsolete_hit(cx, 1, |_, salt| salt.clone());
}

fn check_obsolete_hit(
    cx: &mut TestAppContext,
    pages_done: usize,
    next: impl FnOnce(&mut Library, &Source) -> Source,
) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut db = Library::open_in(profile.path()).unwrap();
    let library = &mut db;
    let salt = library.stage("Salt", &book("Salt")).unwrap();
    publish(library, salt, "73", pages_done);
    let server = crate::startup_tests::FakeLemonade::fresh();
    let app = server.desktop(&profile.path().join("app.toml"), cx);
    let dialog = app.update(cx, |a, cx| {
        a.world_setup = None;
        a.mount_document_search(profile.path().into(), cx).unwrap();
        a.document_search.clone().unwrap()
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(950.)));
    click_control(cx, "Document Search");
    click_control(cx, "Search documents");
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle_search(&dialog, cx);
    let position = cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .find(|el| el.label().is_some_and(|s| s.ends_with(": 73")))
            .unwrap()
            .bounds()
            .center()
    });
    cx.simulate_mouse_down(position, MouseButton::Left, Default::default());
    let salt = library.editions().unwrap()[0].source.clone();
    let source = next(library, &salt);
    publish(library, source.clone(), "73 corrected", 2);
    let refreshed = dialog.read_with(cx, |d, _| {
        let library = Library::open_in(&d.data_dir).unwrap();
        d.runtime
            .block_on(Retrieval::from(library).search(
                "73",
                None,
                25,
                u_forge_documents::PassageSearch::Words,
                &CancellationToken::new(),
            ))
            .unwrap()
    });
    assert_eq!(refreshed.hits[0].passage.source, source);
    assert_eq!(refreshed.hits[0].passage.text, "73 corrected");
    // Deliver the new snapshot and release against the last painted Salt
    // button in the same update, without a frame in between.
    cx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            let results = &mut d.results;
            let old = &results.as_ref().unwrap().read(cx).hits[0].passage;
            assert_eq!(old.source, salt);
            assert_eq!(old.text, "73");
            assert_eq!(library.resolve(old).unwrap().is_some(), source != salt);
            *results = Some(cx.new(|_| refreshed));
            cx.notify();
        });
        window.dispatch_event(
            MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Default::default(),
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    });
    settle_search(&dialog, cx);
    app.read_with(cx, |a, _| assert!(a.readers.is_empty()));
    let hit = dialog.read_with(cx, |s, cx| {
        format!(
            "{} · p. 2: 73 corrected",
            label(s.snapshot(cx).editions.iter().find(|e| e.current).unwrap())
        )
    });
    click_control(cx, &hit);
    app.read_with(cx, |a, cx| {
        assert_eq!(a.readers[0].read(cx).edition.source, source)
    });
}

#[gpui::test]
fn refresh_does_not_submit_marked_text(cx: &mut TestAppContext) {
    submitted_words(cx, 2, |dialog, _, cx| {
        let field = dialog.read_with(cx, |d, cx| d.query.read(cx).line());
        field.update_in(cx, |s, window, cx| {
            s.replace_and_mark_text_in_range(Some(0..2), "74", Some(2..2), window, cx);
            assert_eq!(s.marked_text_range(window, cx), Some(0..2));
        });
        cx.run_until_parked();
        assert_eq!(field.read_with(cx, |s, _| s.value().to_string()), "74");
        dialog.update(cx, |d, cx| d.refresh_search(cx));
        settle_search(dialog, cx);
        field.read_with(cx, |s, _| {
            assert!(s.is_composing());
            assert_eq!(s.value(), "74");
        });
        dialog.read_with(cx, |d, cx| {
            let hits = &d.snapshot(cx).hits;
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].passage.text, "73");
        });
    });
}

#[gpui::test]
fn book_best_match_enriches_the_standard_index_and_shows_lane_coverage(cx: &mut TestAppContext) {
    manage_and_search(cx, |dialog, panel, cx| {
        let standard = Arc::new(common::Model::default());
        let high = Arc::new(common::Model {
            version: 1,
            ..Default::default()
        });
        let title = dialog.update(cx, |d, cx| {
            let q = d.runtime.block_on(async { standard.queue() });
            d.set_queues(Some(q), None, cx);
            label(&d.editions[0])
        });
        let index = format!("Index {title} for Meaning");
        click_control(cx, &index);
        settle(dialog, cx);
        dialog.update(cx, |d, cx| {
            let hq = d.runtime.block_on(async { high.queue() });
            d.set_queues(d.standard.clone(), Some(hq), cx);
            panel.update(cx, |s, cx| {
                s.search_config.limit = 1;
                s.set_queues(d.standard.clone(), d.hq.clone(), cx);
            });
        });
        click_control(cx, &index);
        settle(dialog, cx);
        assert_eq!(standard.inputs.lock().unwrap().len(), 1);
        assert_eq!(high.inputs.lock().unwrap().len(), 1);
        choose(panel, cx, &title);
        click_control(cx, "Search Best Match");
        settle_search(panel, cx);
        panel.read_with(cx, |search, cx| {
            assert!(search.status.contains("HQ applied"), "{}", search.status);
            let result = search.snapshot(cx);
            assert_eq!(result.selected.limit, 1);
            assert_eq!(result.semantic_coverage[0].high_quality, 1);
            assert_eq!(result.hits[0].passage.text, "73");
        });
    });
}

#[gpui::test]
fn meaning_reports_fallback_and_dispatch_failure_with_independent_words(cx: &mut TestAppContext) {
    manage_and_search(cx, |dialog, panel, cx| {
        click_control(cx, "Search Meaning");
        settle_search(panel, cx);
        panel.read_with(cx, |s, cx| {
            assert!(
                s.status
                    .contains("Meaning unavailable: no verified Standard queue")
            );
            assert!(s.status.contains("Words fallback"));
            assert_eq!(s.snapshot(cx).hits[0].passage.text, "73");
        });
        let index = dialog.read_with(cx, |d, _| {
            format!("Index {} for Meaning", label(&d.editions[0]))
        });
        click_control(cx, &index);
        assert!(dialog.read_with(cx, |d, _| d.status.contains("no Standard")));
        let model = Arc::new(common::Model::default());
        dialog.update(cx, |d, cx| {
            let _rt = d.runtime.enter();
            let queue = model.queue();
            drop(_rt);
            panel.update(cx, |s, cx| s.set_queues(Some(queue.clone()), None, cx));
            d.set_queues(Some(queue), None, cx);
        });
        click_control(cx, &index);
        settle(dialog, cx);
        assert_eq!(model.inputs.lock().unwrap().len(), 1);
        click_control(cx, "Search documents");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("fail");
        cx.simulate_keystrokes("enter");
        settle_search(panel, cx);
        panel.read_with(cx, |s, cx| {
            assert!(s.status.contains("Meaning failed"), "{}", s.status);
            assert!(
                s.status.contains("Words fallback · No matching"),
                "{}",
                s.status
            );
            assert!(s.snapshot(cx).embedding_error.is_some());
        });
        let inputs = model.inputs.lock().unwrap().len();
        click_control(cx, "Search Words");
        settle_search(panel, cx);
        assert_eq!(model.inputs.lock().unwrap().len(), inputs);
        assert!(panel.read_with(cx, |d, _| d.status == "No matching indexed passages"));
    });
}

#[gpui::test]
fn words_remains_usable_during_reindex_and_after_superseding_meaning(cx: &mut TestAppContext) {
    manage_and_search(cx, |dialog, panel, cx| {
        let runtime = dialog.read_with(cx, |d, _| d.runtime.clone());
        let install = |model: &Arc<common::Model>, cx: &mut VisualTestContext| {
            let queue = runtime.block_on(async { model.queue() });
            panel.update(cx, |s, cx| s.set_queues(Some(queue.clone()), None, cx));
            dialog.update(cx, |d, cx| d.set_queues(Some(queue), None, cx));
        };
        let paused = |version| {
            Arc::new(common::Model {
                version,
                pause: Some(Default::default()),
                ..Default::default()
            })
        };
        let started = |m: &common::Model| {
            runtime.block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    m.pause.as_ref().unwrap().0.notified(),
                )
                .await
                .expect("request did not reach the fixture");
            })
        };
        let index = dialog.read_with(cx, |d, _| {
            format!("Index {} for Meaning", label(&d.editions[0]))
        });
        install(&Arc::new(common::Model::default()), cx);
        click_control(cx, &index);
        settle(dialog, cx);
        let replacement = paused(1);
        install(&replacement, cx);
        click_control(cx, &index);
        started(&replacement);
        // The status bar also has a “Search” button; it opens graph search.
        click_control(cx, "Search documents");
        cx.simulate_keystrokes("enter");
        settle_search(panel, cx);
        dialog.read_with(cx, |d, _| assert!(matches!(d.job, Some(Job::Index(..)))));
        panel.read_with(cx, |s, cx| assert_eq!(s.snapshot(cx).hits.len(), 1));
        click_control(cx, "Cancel");
        replacement.pause.as_ref().unwrap().1.notify_one();
        settle(dialog, cx);
        assert!(dialog.read_with(cx, |d, _| d.status.contains("indexing cancelled")));
        // An actual query on the previous space proves the cancelled reindex
        // did not replace it. Supersede that paused query with offline Words.
        let original = paused(0);
        install(&original, cx);
        click_control(cx, "Search Meaning");
        started(&original);
        let token = panel.read_with(cx, |d, _| d.job.as_ref().unwrap().cancel.clone());
        click_control(cx, "Search Words");
        assert!(token.is_cancelled());
        original.pause.as_ref().unwrap().1.notify_one();
        settle_search(panel, cx);
        panel.read_with(cx, |d, cx| {
            let result = d.snapshot(cx);
            assert_eq!(result.requested, PassageMode::Words);
            assert_eq!(result.hits[0].passage.text, "73");
        });
    });
}

#[gpui::test]
fn words_query_failure_is_not_an_empty_result(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let dialog = cx.new(|cx| {
        Search::new(
            profile.path().into(),
            uuid::Uuid::new_v4(),
            runtime.handle().clone(),
            cx,
        )
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::base::Root::new(dialog.clone(), w, cx));
    cx.update(|window, _| window.refresh());
    settle_search(&dialog, cx);
    click_control(cx, "Search documents");
    click_control(cx, "Search");
    settle_search(&dialog, cx);
    dialog.read_with(cx, |search, _| {
        assert!(search.results.is_none());
        assert!(search.status.contains("no searchable words"));
    });
    cx.update(|window, cx| dialog.read(cx).query.focus_handle(cx).focus(window, cx));
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle_search(&dialog, cx);
    dialog.read_with(cx, |search, cx| {
        assert!(search.snapshot(cx).hits.is_empty());
        assert_eq!(search.status, "No matching indexed passages");
    });
}

#[gpui::test]
fn editing_words_cancels_inflight_search_and_prevents_import_refresh(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let dialog = cx.new(|cx| {
        Search::new(
            profile.path().into(),
            uuid::Uuid::new_v4(),
            runtime.handle().clone(),
            cx,
        )
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::base::Root::new(dialog.clone(), w, cx));
    cx.update(|window, _| window.refresh());
    settle_search(&dialog, cx);
    click_control(cx, "Search documents");
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle_search(&dialog, cx);
    assert!(dialog.read_with(cx, |d, _| d.results.is_some()));

    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("74");
    dialog.update(cx, |search, cx| {
        search.refresh_search(cx); // the import completion path
        assert!(search.results.is_none() && search.job.is_none() && search.status.is_empty());
    });

    // Hold the only blocking worker so the second edit races a real pending query.
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let blocker = runtime.spawn_blocking(move || wait.recv());
    cx.simulate_keystrokes("enter");
    let token = dialog.read_with(cx, |d, _| d.job.as_ref().unwrap().cancel.clone());
    cx.simulate_input("5");
    release.send(()).unwrap();
    runtime.block_on(blocker).unwrap().unwrap();
    assert!(token.is_cancelled());
    dialog.update(cx, |d, cx| d.refresh_search(cx));
    settle_search(&dialog, cx);
    dialog.read_with(cx, |search, cx| {
        assert_eq!(search.query.read(cx).value(cx), "745");
        assert!(search.results.is_none() && search.job.is_none() && search.status.is_empty());
    });
}

#[gpui::test]
#[ignore = "set DOCLING_LAYOUT_ONNX to the Docling int8 model"]
fn desktop_pdf_corpus(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let server = crate::startup_tests::FakeLemonade::fresh();
    let app = server.desktop(&profile.path().join("app.toml"), cx);
    let (dialog, panel) = app.update(cx, |a, cx| {
        a.world_setup = None;
        a.mount_document_search(profile.path().into(), cx).unwrap();
        (
            a.open_library_in(profile.path().into(), cx).unwrap(),
            a.document_search.clone().unwrap(),
        )
    });
    let runtime = panel.read_with(cx, |s, _| s.runtime.clone());
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
    cx.simulate_resize(gpui::size(gpui::px(1700.), gpui::px(1100.)));
    click_control(cx, "Document Search");
    settle(&dialog, cx);
    let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/documents");
    for name in ["Salt", "Salt", "Iron"] {
        let path = corpus.join(format!("{name}.pdf"));
        dialog.update(cx, |d, cx| {
            d.start(Request::File(path, None, UNGROUPED), cx)
        });
        settle(&dialog, cx);
        dialog.read_with(cx, |d, _| {
            assert!(d.editions.iter().all(complete), "{}", d.status)
        });
    }
    let salt = dialog.read_with(cx, |d, _| {
        assert_eq!(d.editions.len(), 2);
        d.editions
            .iter()
            .find(|e| e.title == "Salt")
            .unwrap()
            .clone()
    });
    click_control(cx, "Search documents");
    cx.simulate_input("Roll d100 73");
    cx.simulate_keystrokes("enter");
    settle_search(&panel, cx);
    panel.read_with(cx, |d, cx| {
        let words = d.snapshot(cx);
        assert_eq!(words.hits.len(), 2);
        for hit in &words.hits {
            let p = &hit.passage;
            let text = evidence(p);
            assert_eq!(p.regions[0].page_no, 2);
            assert!(text.contains("Roll d100 | Harbor consequence"));
            if p.source == salt.source {
                assert!(text.contains("Salt Harbor") && text.contains("73 | Open the floodgate"));
            } else {
                assert!(text.contains("Iron Harbor") && text.contains("73 | Seal the vault"));
            }
        }
    });
    choose(&panel, cx, &label(&salt));
    panel.read_with(cx, |s, cx| {
        let hits = &s.snapshot(cx).hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].passage.source, salt.source);
    });
    let model = Arc::new(common::Model::default());
    let queue = runtime.block_on(async { model.queue() });
    panel.update(cx, |s, cx| s.set_queues(Some(queue.clone()), None, cx));
    dialog.update(cx, |d, cx| d.set_queues(Some(queue), None, cx));
    let iron = dialog.read_with(cx, |d, _| {
        d.editions
            .iter()
            .find(|e| e.title == "Iron")
            .unwrap()
            .clone()
    });
    let mut indexed = 0;
    for (edition, query, text) in [
        (&salt, "release water?", "73 | Open the floodgate"),
        (&iron, "protect riches!", "73 | Seal the vault"),
    ] {
        click_control(cx, &format!("Index {} for Meaning", label(edition)));
        settle(&dialog, cx);
        indexed += edition.coverage.as_ref().unwrap().passage_count;
        dialog.read_with(cx, |d, _| {
            assert!(d.status.contains("indexed"), "{}", d.status)
        });
        for scoped in [true, false] {
            click_control(cx, "Search documents");
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input(query);
            let scope = if scoped {
                label(edition)
            } else {
                "All subscribed books".into()
            };
            choose(&panel, cx, &scope);
            if panel.read_with(cx, |s, _| s.mode == PassageMode::Words) {
                click_control(cx, "Search Meaning");
                settle_search(&panel, cx);
            }
            panel.read_with(cx, |search, cx| {
                let result = search.snapshot(cx);
                assert_eq!(
                    result.outcomes.standard_semantic.status,
                    SearchStageStatus::Applied,
                    "{}",
                    search.status
                );
                assert_eq!(result.hits[0].passage.source, edition.source);
                assert_eq!(result.hits[0].semantic_distance, Some(0.));
                assert!(evidence(&result.hits[0].passage).contains(text));
                assert_eq!(
                    result
                        .semantic_coverage
                        .iter()
                        .map(|c| c.indexed)
                        .sum::<usize>(),
                    if scoped {
                        edition.coverage.as_ref().unwrap().passage_count
                    } else {
                        indexed
                    }
                );
                if !scoped && edition == &salt {
                    assert!(
                        search.status.contains("0/104 passages indexed"),
                        "{}",
                        search.status
                    );
                }
            });
            assert_eq!(model.inputs.lock().unwrap().last().unwrap(), query);
        }
    }
    let broken = corpus.join("Broken.pdf");
    dialog.update(cx, |d, cx| {
        d.start(
            Request::File(broken, Some(salt.source.document_id), UNGROUPED),
            cx,
        )
    });
    settle(&dialog, cx);
    click_control(cx, "Search documents");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("73");
    click_control(cx, "Search Words");
    settle_search(&panel, cx);
    panel.read_with(cx, |d, cx| {
        let hits = &d.snapshot(cx).hits;
        assert_eq!(hits.len(), 2);
        let p = &hits
            .iter()
            .find(|h| h.passage.source.document_id == salt.source.document_id)
            .unwrap()
            .passage;
        assert_ne!(p.source, salt.source);
        assert!(evidence(p).contains("Ambiguous header"));
        assert!(!evidence(p).contains("Harbor consequence"));
    });
}
