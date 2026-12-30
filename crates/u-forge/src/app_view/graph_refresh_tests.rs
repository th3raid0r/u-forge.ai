use super::*;
use glam::Vec2;
use gpui::TestAppContext;
use parking_lot::Mutex;
use serde_json::json;
use std::time::Duration;
use tempfile::TempDir;
use tracing::{Event, Subscriber, field};
use tracing_subscriber::{Layer, layer::Context as LayerContext, prelude::*};
use u_forge_core::EdgeType;
use u_forge_graph_view::build_snapshot;

use crate::startup_tests::FakeLemonade;

mod schema_import;

struct Fixture {
    graph: Arc<KnowledgeGraph>,
    config: Arc<AppConfig>,
    server: FakeLemonade,
    _dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let mut config = AppConfig::load(&dir.path().join("config.toml")).unwrap();
        config.storage.db_path = dir.path().join("db");
        let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
        Self {
            graph,
            config: Arc::new(config),
            server: FakeLemonade::fresh(),
            _dir: dir,
        }
    }

    fn start(&self, snapshot: GraphSnapshot, cx: &mut TestAppContext) -> Entity<AppView> {
        cx.update(UiTheme::init);
        let view = cx.new(|cx| self.create(snapshot, cx));
        cx.run_until_parked();
        view
    }

    fn create(&self, snapshot: GraphSnapshot, cx: &mut Context<AppView>) -> AppView {
        AppView::new_profiled(
            snapshot,
            self.graph.clone(),
            self.graph.get_schema_manager(),
            self.config.data.import_file.clone(),
            self.config.data.schema_dir.clone(),
            self.config.clone(),
            Arc::new(tokio::runtime::Runtime::new().unwrap()),
            StartupTimeline::default(),
            Some(self.server.connection()),
            cx,
        )
    }

    fn add_node(&self, index: usize) -> ObjectMetadata {
        let object_type = if index.is_multiple_of(2) {
            "character"
        } else {
            "location"
        };
        let node = ObjectMetadata::new(object_type.into(), format!("Node {index}"));
        self.graph.add_object(node.clone()).unwrap();
        self.graph
            .save_layout(&[(node.id, index as f32, -(index as f32))])
            .unwrap();
        node
    }
}

/// Inject a commit synchronously at a named read/build boundary, without
/// sleeps or depending on which GPUI task the test executor polls next.
struct AtEvent<F> {
    name: &'static str,
    skip: usize,
    callback: Mutex<Option<F>>,
    seen: std::sync::atomic::AtomicUsize,
}

impl<S: Subscriber, F: FnOnce() + Send + 'static> Layer<S> for AtEvent<F> {
    fn on_event(&self, event: &Event<'_>, _: LayerContext<'_, S>) {
        if event.metadata().name() == self.name
            && self.seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == self.skip
            && let Some(callback) = self.callback.lock().take()
        {
            callback();
        }
    }
}

#[test]
fn canvas_rows_hold_one_sqlite_snapshot_across_external_commit() {
    let fixture = Fixture::new();
    let node = fixture.add_node(1);
    let writer = KnowledgeGraph::with_storage_config(&fixture.config.storage).unwrap();
    let event = AtEvent {
        name: "graph_snapshot_full_read",
        skip: 1, // after nodes, before edges and positions
        callback: Mutex::new(Some(move || {
            writer.save_layout(&[(node.id, 7., 8.)]).unwrap()
        })),
        seen: Default::default(),
    };
    let snapshot =
        tracing::subscriber::with_default(tracing_subscriber::registry().with(event), || {
            build_snapshot(&fixture.graph).unwrap()
        });
    assert_eq!(snapshot.nodes[0].position, Vec2::new(1., -1.));
    assert_eq!(fixture.graph.load_layout().unwrap()[&node.id], (7., 8.));
}

#[gpui::test]
fn commit_after_read_invalidates_build_before_debounce(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let mut node = fixture.add_node(1);
    let id = node.id;
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    for save_position in [false, true] {
        let graph = fixture.graph.clone();
        node.name = "Committed during build".into();
        let rename = node.clone();
        let event = AtEvent {
            name: "graph_snapshot_spatial_build",
            skip: 0,
            callback: Mutex::new(Some(move || {
                if save_position {
                    graph.save_layout(&[(id, 99., 101.)]).unwrap();
                } else {
                    graph.update_object(rename).unwrap();
                }
            })),
            seen: Default::default(),
        };
        let counter = WorkCounter::default();
        let subscriber = tracing_subscriber::registry()
            .with(event)
            .with(counter.clone());
        tracing::subscriber::with_default(subscriber, || {
            view.update(cx, |view, cx| view.request_snapshot(cx));
            cx.run_until_parked(); // no debounce clock advancement
        });
        assert_eq!(counter.0.lock().spatial_builds, 2);
        cx.read(|cx| assert_matches_fresh(&view.read(cx).state.snapshot.read(), &fixture.graph));
        flush_debounce(cx);
    }
    assert_eq!(fixture.graph.load_layout().unwrap()[&id], (99., 101.));
}

#[gpui::test]
fn one_in_flight_build_coalesces_requests_and_rejects_other_world(cx: &mut TestAppContext) {
    let first = Fixture::new();
    let other = Fixture::new();
    first.add_node(0);
    other.add_node(1);
    assert_eq!(first.graph.canvas_revision(), other.graph.canvas_revision());
    let view = first.start(build_snapshot(&first.graph).unwrap(), cx);
    let work = measure_work(|| {
        view.update(cx, |view, cx| {
            for _ in 0..100 {
                view.request_snapshot(cx);
            }
            assert!(view.state.snapshot_needs_rebuild);
        });
        cx.run_until_parked();
    });
    assert_eq!(work.spatial_builds, 2); // one active, one latest generation
    let work = measure_work(|| {
        view.update(cx, |view, cx| {
            view.request_snapshot(cx);
            // Simulate replacing the graph between dispatch and completion.
            view.state.graph = other.graph.clone();
        });
        cx.run_until_parked();
    });
    assert_eq!(work.spatial_builds, 2);
    cx.read(|cx| assert_matches_fresh(&view.read(cx).state.snapshot.read(), &other.graph));
}

#[gpui::test]
fn failed_lag_rebuild_keeps_scene_and_retries_on_rename(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let mut node = fixture.add_node(1);
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let db =
        rusqlite::Connection::open(fixture.config.storage.db_path.join("knowledge.db")).unwrap();
    db.execute_batch("ALTER TABLE node_positions RENAME TO missing_positions")
        .unwrap();
    view.update(cx, |view, cx| {
        let mut batch = GraphChangeBatch::new();
        batch.lagged(42);
        view.refresh_graph_changes(batch, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let state = &view.read(cx).state;
        assert!(state.snapshot_needs_rebuild);
        assert_eq!(state.graph_lag_recoveries, 0);
        assert_eq!(state.snapshot.read().nodes[0].position, Vec2::new(1., -1.));
    });
    db.execute_batch("ALTER TABLE missing_positions RENAME TO node_positions")
        .unwrap();
    node.name = "After retry".into();
    fixture.graph.update_object(node).unwrap();
    let work = measure_work(|| flush_debounce(cx));
    assert_eq!(work.spatial_builds, 1);
    assert_eq!(work.metadata_reads, 0);
    cx.read(|cx| {
        let state = &view.read(cx).state;
        assert!(!state.snapshot_needs_rebuild);
        assert_eq!(state.graph_lag_recoveries, 1);
        assert_matches_fresh(&state.snapshot.read(), &fixture.graph);
    });
}

#[gpui::test]
fn onboarding_creates_and_opens_a_saved_location_without_ai(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let (_, cx) = cx.add_window_view(|window, cx| gpui::base::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    // A layout saved before a world existed can restore a maximized dock.
    view.update(cx, |app, cx| {
        app.dock_state.toggle_zoom(PanelId::Assistant);
        app.sync_dock_presentational_state(cx);
    });
    crate::ui::click_control(cx, "Empty Universe");
    assert!(fixture.graph.get_all_objects().unwrap().is_empty());
    crate::ui::click_control(cx, "Create a location");
    flush_debounce(cx);
    let nodes = fixture.graph.get_all_objects().unwrap();
    assert_eq!(nodes.len(), 1);
    let location = &nodes[0];
    assert_eq!(location.object_type, "place");
    assert!(!location.name.trim().is_empty());
    view.read_with(cx, |app, cx| {
        assert!(app.state.schema_loaded && app.world_setup.is_none());
        assert_eq!(app.dock_state.zoomed_panel(), None);
        assert_eq!(app.selection.read(cx).selected_node_id, Some(location.id));
        assert_eq!(app.state.snapshot.read().nodes[0].id, location.id);
        let editor = app.node_editor.read(cx);
        let tab = &editor.tabs[editor.active_tab.unwrap()];
        assert_eq!(tab.node_id, location.id);
        assert!(!tab.dirty);
    });
    assert!(fixture.server.pulls().is_empty());
}

#[gpui::test]
fn onboarding_demo_explores_a_hub_without_creating_an_item(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let (_, cx) = cx.add_window_view(|window, cx| gpui::base::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    crate::ui::click_control(cx, "Demo Universe");
    let nodes = fixture.graph.get_all_objects().unwrap();
    assert_eq!(nodes.len(), 15);
    assert!(nodes.iter().any(|node| node.name == "Rhea Olos"));
    // Activate immediately, even before the debounced canvas refresh.
    crate::ui::click_control(cx, "Start exploring");
    flush_debounce(cx);
    let id = view.read_with(cx, |app, cx| {
        assert!(app.world_setup.is_none());
        app.selection.read(cx).selected_node_id.unwrap()
    });
    let edges = fixture.graph.get_all_edges().unwrap();
    let degree = |id| edges.iter().filter(|e| e.from == id || e.to == id).count();
    assert_eq!(
        degree(id),
        nodes.iter().map(|node| degree(node.id)).max().unwrap()
    );
    assert_eq!(fixture.graph.get_all_objects().unwrap().len(), nodes.len());
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn file_export_world_writes_an_asterion_handoff_not_jsonl(cx: &mut TestAppContext) {
    use crate::ui::click_control;

    let fixture = Fixture::new();
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let (_, cx) = cx.add_window_view(|window, cx| gpui::base::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    click_control(cx, "Demo Universe");
    click_control(cx, "Start exploring");
    click_control(cx, "File");
    click_control(cx, "Export Universe…");
    let out = TempDir::new().unwrap();
    click_control(cx, "Browse for a path");
    cx.simulate_path_prompt_response(|opts| {
        assert!(opts.directories && !opts.files && !opts.multiple);
        Some(vec![out.path().to_path_buf()])
    });
    cx.run_until_parked();
    let confirm = cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .find(|el| {
                el.role() == Some(gpui::Role::Button) && el.label() == Some("Export Universe")
            })
            .expect("the handoff action should open the Export Universe picker")
            .bounds()
            .center()
    });
    cx.simulate_click(confirm, gpui::Modifiers::none());
    cx.run_until_parked();
    let status = view
        .read_with(cx, |app, _| app.state.data_status.clone())
        .unwrap();
    assert!(
        status.starts_with("Exported 15 universe items, 36 relationships"),
        "{status}"
    );
    let exports: Vec<_> = std::fs::read_dir(out.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(exports.len(), 1);
    let shipped = crate::startup::packaged_defaults_dir()
        .unwrap()
        .join("example_data/asterion");
    assert_eq!(
        std::fs::read(exports[0].join("manifest.json")).unwrap(),
        std::fs::read(shipped.join("manifest.json")).unwrap()
    );
}

#[gpui::test]
fn dock_seams_drag_clamp_persist_and_reset(cx: &mut TestAppContext) {
    use crate::panel_contracts::PanelDescriptor;
    use gpui::{Modifiers, MouseButton, point, px, size};

    let fixture = Fixture::new();
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    crate::ui::click_control(cx, "Close");
    cx.simulate_resize(size(px(1600.), px(900.)));
    let path = view.update(cx, |app, cx| {
        app.dock_state.activate_panel(PanelId::Assistant);
        app.dock_state.activate_panel(PanelId::Details);
        cx.notify();
        app.workspace_state_path.clone()
    });
    let seams = [
        (
            "sidebar-resize-handle",
            PanelId::World,
            point(px(-150.), px(0.)),
        ),
        (
            "right-panel-resize-handle",
            PanelId::Assistant,
            point(px(150.), px(0.)),
        ),
        (
            "editor-canvas-resize-handle",
            PanelId::Details,
            point(px(0.), px(150.)),
        ),
    ];
    for (id, panel, delta) in seams {
        cx.run_until_parked();
        let start = cx.debug_bounds(id).unwrap().center();
        let left = MouseButton::Left;
        let mods = Modifiers::default();
        cx.simulate_mouse_down(start, left, mods);
        for end in [start + delta / 4., start + delta] {
            cx.simulate_mouse_move(end, Some(left), mods);
        }
        cx.simulate_mouse_up(start + delta, left, mods);
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(300));
        cx.run_until_parked();
        let limits = PanelDescriptor::for_panel(panel);
        assert_eq!(
            DockState::load(&path).size(panel.position()),
            limits.min_size,
            "{id}"
        );
        let position = cx.debug_bounds(id).unwrap().center();
        cx.simulate_event(gpui::MouseDownEvent {
            position,
            button: left,
            click_count: 2,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position,
            button: left,
            click_count: 2,
            ..Default::default()
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |app, _| app.dock_state.size(panel.position())),
            limits.default_size
        );
    }
}

#[gpui::test]
fn status_button_dispatches_once_and_transfers_focus_to_the_visible_dock(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let snapshot = build_snapshot(&fixture.graph).unwrap();
    cx.update(|cx| {
        UiTheme::init(cx);
        cx.bind_keys(crate::actions::action_key_bindings(cx));
    });
    let view = cx.new(|cx| fixture.create(snapshot, cx));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    crate::ui::click_control(cx, "Close");
    view.update(cx, |app, cx| {
        app.dock_state.activate_panel(PanelId::Search);
        cx.notify();
    });
    cx.run_until_parked();
    crate::ui::click_control(cx, "Universe");
    cx.update(|window, cx| {
        let app = view.read(cx);
        assert!(app.dock_state.is_panel_active(PanelId::World));
        assert!(app.region_contains_focus(FocusRegion::Panel(PanelId::World), window, cx));
    });
    crate::ui::click_control(cx, "Search");
    cx.update(|window, cx| {
        let app = view.read(cx);
        assert!(app.dock_state.is_panel_active(PanelId::Search));
        assert!(app.region_contains_focus(FocusRegion::Panel(PanelId::Search), window, cx));
    });
    cx.simulate_keystrokes("ctrl-shift-m");
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    let persisted = view.read_with(cx, |app, _| DockState::load(&app.workspace_state_path));
    assert_eq!(persisted.zoomed_panel(), Some(PanelId::Search));
    assert_eq!(
        cx.debug_bounds("sidebar-resize-handle").unwrap().size.width,
        gpui::px(0.)
    );
    cx.simulate_keystrokes("ctrl-shift-m");
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("sidebar-resize-handle").unwrap().size.width,
        gpui::px(crate::dock_state::RESIZE_HANDLE_SIZE)
    );
}

#[gpui::test]
fn narrow_status_bar_keeps_scaled_actions_reachable(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    crate::ui::click_control(cx, "Close");
    cx.simulate_resize(gpui::size(gpui::px(640.), gpui::px(600.)));
    for (scale, font) in [(14., 10.), (32., 28.), (14., 28.)] {
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                app.show_advanced_controls = true;
                cx.notify();
            });
            UiTheme::set_sizes(cx, scale, font);
            window.refresh();
        });
        cx.run_until_parked();
        cx.update(|window, _| {
            let controls = gpui::base::test_support::snapshots(window);
            let mut last = gpui::px(0.);
            for name in ["Universe", "Search", "Details", "Assistant", "Perf"] {
                let bounds = controls
                    .iter()
                    .find(|el| el.label() == Some(name))
                    .unwrap_or_else(|| panic!("missing {name}"))
                    .bounds();
                assert!(
                    bounds.left() >= last
                        && bounds.right() <= gpui::px(640.)
                        && bounds.bottom() <= gpui::px(600.)
                        && bounds.top() >= gpui::px(530.),
                    "{name} at {scale}: {bounds:?}"
                );
                last = bounds.right();
            }
        });
        let before = view.read_with(cx, |app, _| app.perf_enabled);
        crate::ui::click_control(cx, "Perf");
        assert_ne!(view.read_with(cx, |app, _| app.perf_enabled), before);
    }
}

#[gpui::test]
fn tab_close_buttons_work_after_redraws(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let node = fixture.add_node(0);
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    view.update(cx, |app, cx| {
        app.selection
            .update(cx, |s, cx| s.select_by_id(Some(node.id), cx));
        app.dock_state.activate_panel(PanelId::Details);
        app.select_preferences(true, cx);
        app.select_preferences(false, cx);
        cx.notify();
    });
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    crate::ui::click_control(cx, "Close Settings");
    view.read_with(cx, |app, cx| {
        assert!(!app.application_tab && app.backend_tab);
        assert_eq!(app.node_editor.read(cx).tabs.len(), 1);
    });
    crate::ui::click_control(cx, "Close Node 0");
    assert!(view.read_with(cx, |app, cx| app.node_editor.read(cx).tabs.is_empty()));
    crate::ui::click_control(cx, "Close Backend Settings");
    assert!(view.read_with(cx, |app, _| !app.backend_tab && app.settings_view.is_none()));
}

#[gpui::test]
fn details_visibility_uses_workspace_save_and_dirty_close(cx: &mut TestAppContext) {
    use crate::ui::click_control;
    use u_forge_core::{ObjectTypeSchema, PropertySchema, SchemaDefinition, schema::Visibility};
    let fixture = Fixture::new();
    let graph = &fixture.graph;
    let mut schema = SchemaDefinition::new("imported_schemas".into(), "1".into(), String::new());
    schema.add_object_type(
        "character".into(),
        ObjectTypeSchema::new("character".into(), String::new())
            .with_property("name".into(), PropertySchema::string("Name")),
    );
    graph.get_schema_manager().save_schema(&schema).unwrap();
    let node = fixture.add_node(0);
    let view = fixture.start(build_snapshot(graph).unwrap(), cx);
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    view.update(cx, |app, cx| {
        app.selection
            .update(cx, |s, cx| s.select_by_id(Some(node.id), cx));
        app.dock_state.activate_panel(PanelId::Details);
        cx.notify();
    });
    cx.run_until_parked();
    click_control(cx, "Visibility for name: Unmarked");
    click_control(cx, "Public");
    click_control(cx, "Save the active Details item (Ctrl+S)");
    let saved = graph.get_object(node.id).unwrap().unwrap();
    assert_eq!(saved.visibility_overrides["name"], Visibility::Public);
    click_control(cx, "Visibility for name: Public");
    click_control(cx, "Private");
    click_control(cx, "Close Node 0");
    click_control(cx, "Don't Save");
    assert!(view.read_with(cx, |app, cx| app.node_editor.read(cx).tabs.is_empty()));
    assert_eq!(graph.get_object(node.id).unwrap().unwrap(), saved);
}

#[gpui::test]
fn command_popups_shield_background_and_dispatch_once(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let node = fixture.add_node(0);
    let snapshot = build_snapshot(&fixture.graph).unwrap();
    cx.update(|cx| {
        UiTheme::init(cx);
        cx.bind_keys(crate::actions::action_key_bindings(cx));
    });
    let view = cx.new(|cx| fixture.create(snapshot, cx));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    view.update(cx, |app, cx| {
        app.dock_state.activate_panel(PanelId::Search);
        app.selection
            .update(cx, |s, cx| s.select_by_id(Some(node.id), cx));
        app.dock_state.activate_panel(PanelId::Details);
        cx.notify();
    });
    cx.run_until_parked();
    crate::ui::click_control(cx, "File");
    let save = cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .find(|el| el.label() == Some("Save Changes"))
            .unwrap()
    });
    assert_eq!(save.disabled(), Some(true));
    cx.simulate_click(save.bounds().center(), Default::default());
    assert!(view.read_with(cx, |app, _| app.menu.is_some()));
    // Click the status toggle through the backdrop. Only dismissal is allowed.
    crate::ui::click_control(cx, "Universe");
    view.read_with(cx, |app, _| {
        assert!(app.menu.is_none());
        assert!(app.dock_state.is_panel_active(PanelId::Search));
    });
    cx.update(|window, cx| assert!(view.read(cx).file_menu_button_focus.is_focused(window)));

    // Make sure the Search field extends past File's popup. Dismissing
    // the menu can expose the field before the same gesture ends.
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    view.update(cx, |app, cx| {
        app.dock_state
            .resize_horizontal(crate::panel_contracts::DockPosition::Left, 640., 1600.);
        cx.notify();
    });
    cx.run_until_parked();
    let query = view.read_with(cx, |app, cx| app.search_panel.read(cx).query_editor());
    let input = query.read_with(cx, |field, cx| field.line().read(cx).input_bounds());
    let position = input.center() + gpui::point(input.size.width / 4., gpui::px(0.));
    crate::ui::click_control(cx, "File");
    cx.simulate_mouse_down(position, gpui::MouseButton::Right, Default::default());
    cx.run_until_parked();
    assert!(view.read_with(cx, |app, _| app.menu.is_none()));
    cx.simulate_mouse_up(position, gpui::MouseButton::Right, Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("command-popup").is_none());
    cx.update(|window, cx| assert!(view.read(cx).file_menu_button_focus.is_focused(window)));

    crate::ui::click_control(cx, "View");
    cx.simulate_keystrokes("down enter");
    view.read_with(cx, |app, _| {
        assert!(app.menu.is_none());
        assert!(app.dock_state.is_panel_active(PanelId::World));
    });

    let tab = cx.debug_bounds("details-tab-0").unwrap().center();
    let pinned = view.read_with(cx, |app, cx| app.node_editor.read(cx).tabs[0].pinned);
    cx.simulate_mouse_down(tab, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(tab, gpui::MouseButton::Right, Default::default());
    cx.run_until_parked();
    crate::ui::click_control(
        cx,
        if pinned {
            "Allow Preview Replacement"
        } else {
            "Keep Open"
        },
    );
    view.read_with(cx, |app, cx| {
        let tab = &app.node_editor.read(cx).tabs[0];
        assert_eq!(tab.node_id, node.id);
        assert_ne!(tab.pinned, pinned);
    });
}

#[gpui::test]
fn clear_data_requires_explicit_activation_and_contains_focus(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let node = fixture.add_node(0);
    let snapshot = build_snapshot(&fixture.graph).unwrap();
    cx.update(|cx| {
        UiTheme::init(cx);
        cx.bind_keys(crate::actions::action_key_bindings(cx));
    });
    let view = cx.new(|cx| fixture.create(snapshot, cx));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    for action in ["keyboard", "outside", "Cancel", "Clear Data"] {
        crate::ui::click_control(cx, "File");
        crate::ui::click_control(cx, "Clear Data");
        assert!(view.read_with(cx, |app, _| app.confirmation.is_some()));
        let focused = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| {
                gpui::base::test_support::snapshots(window)
                    .into_iter()
                    .find(|el| {
                        el.focused() == Some(true)
                            && matches!(el.label(), Some("Cancel" | "Clear Data"))
                    })
                    .and_then(|el| el.label().map(str::to_owned))
            })
        };
        assert_eq!(focused(cx).as_deref(), Some("Cancel"));
        cx.simulate_keystrokes("f6 shift-f6 shift-tab");
        assert_eq!(focused(cx).as_deref(), Some("Clear Data"));
        cx.simulate_keystrokes("tab");
        assert_eq!(focused(cx).as_deref(), Some("Cancel"));
        match action {
            "keyboard" => {
                cx.simulate_keystrokes("enter");
                assert!(view.read_with(cx, |app, _| app.confirmation.is_some()));
                cx.simulate_event(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse("enter").unwrap(),
                });
            }
            "outside" => crate::ui::click_control(cx, "Universe"),
            label => crate::ui::click_control(cx, label),
        }
        cx.run_until_parked();
        cx.update(|window, cx| {
            let app = view.read(cx);
            assert!(app.confirmation.is_none(), "{action}");
            assert!(app.file_menu_button_focus.is_focused(window));
        });
        assert_eq!(
            fixture.graph.get_object(node.id).unwrap().is_none(),
            action == "Clear Data"
        );
    }
}

#[gpui::test]
fn root_traversal_skips_clipped_docks_and_contains_dialogs(cx: &mut TestAppContext) {
    use gpui::base::test_support::snapshots;

    let fixture = Fixture::new();
    let snapshot = build_snapshot(&fixture.graph).unwrap();
    cx.update(|cx| {
        UiTheme::init(cx);
        cx.bind_keys(crate::actions::action_key_bindings(cx));
    });
    let view = cx.new(|cx| fixture.create(snapshot, cx));
    let (_, cx) = cx.add_window_view(|window, cx| gpui::base::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    crate::ui::click_control(cx, "Close");
    let start = view.update_in(cx, |app, window, cx| {
        app.active_world_canvas_view = WorldCanvasViewId::Connections;
        app.dock_state.activate_panel(PanelId::Search);
        app.file_menu_button_focus.focus(window, cx);
        cx.notify();
        app.file_menu_button_focus.clone()
    });
    cx.run_until_parked();

    let focused =
        |cx: &mut gpui::VisualTestContext| cx.update(|window, cx| window.focused(cx).unwrap());
    let mut order = vec![start.clone()];
    let mut reached_search = false;
    for _ in 0..64 {
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| {
            let app = view.read(cx);
            for panel in [PanelId::World, PanelId::Assistant, PanelId::Details] {
                assert!(
                    !app.region_contains_focus(FocusRegion::Panel(panel), window, cx),
                    "{panel:?}"
                );
            }
            let chrome = &app.window_control_focus;
            assert!(
                ![&chrome.minimize, &chrome.maximize, &chrome.close]
                    .iter()
                    .any(|handle| handle.is_focused(window))
            );
            reached_search |=
                app.region_contains_focus(FocusRegion::Panel(PanelId::Search), window, cx);
        });
        let next = focused(cx);
        if next == start {
            break;
        }
        assert!(!order.contains(&next));
        order.push(next);
    }
    assert!(reached_search && order.len() > 2);
    assert_eq!(focused(cx), start);
    for expected in order.iter().rev() {
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(&focused(cx), expected);
    }
    cx.simulate_keystrokes("f6");
    cx.update(|window, cx| {
        assert!(view.read(cx).region_contains_focus(
            FocusRegion::Panel(PanelId::Search),
            window,
            cx
        ))
    });
    cx.simulate_keystrokes("f6");
    cx.update(|window, cx| {
        assert!(
            view.read(cx)
                .region_contains_focus(FocusRegion::WorldCanvas, window, cx)
        )
    });
    cx.simulate_keystrokes("shift-f6");
    cx.update(|window, cx| {
        assert!(view.read(cx).region_contains_focus(
            FocusRegion::Panel(PanelId::Search),
            window,
            cx
        ))
    });

    let query = view.read_with(cx, |app, cx| app.search_panel.read(cx).query_editor());
    let caller = query.read_with(cx, |field, cx| field.focus_handle(cx));
    assert!(order.contains(&caller));
    cx.update(|window, cx| caller.focus(window, cx));
    cx.simulate_input("Vault");
    for _ in 0..2 {
        view.update_in(cx, |app, window, cx| {
            app.toggle_dock_panel(PanelId::Search, window, cx)
        });
        cx.run_until_parked();
    }
    assert_eq!(focused(cx), caller);
    cx.simulate_input("!");
    assert_eq!(query.read_with(cx, |f, cx| f.value(cx)), "Vault!");
    view.update_in(cx, |app, window, cx| {
        app.do_import_schema_picker(window, cx)
    });
    cx.run_until_parked();
    let (scope, input) = view.read_with(cx, |app, cx| {
        let picker = &app.path_picker.as_ref().unwrap().1;
        (
            picker.read(cx).dialog.scope.clone().unwrap(),
            picker.read(cx).path_field.focus_handle(cx),
        )
    });
    assert_eq!(focused(cx), input);
    for key in ["tab", "shift-tab"] {
        for step in 1..=5 {
            cx.simulate_keystrokes(key);
            assert!(cx.update(|window, cx| scope.contains_focused(window, cx)));
            assert_eq!(focused(cx) == input, step == 5);
        }
    }
    cx.simulate_keystrokes("f6 shift-f6");
    assert_eq!(focused(cx), input);
    cx.simulate_keystrokes("enter");
    crate::ui::click_control(cx, "File");
    assert!(view.read_with(cx, |app, _| app.path_picker.is_some() && app.menu.is_none()));
    cx.simulate_keystrokes("escape");
    assert!(view.read_with(cx, |app, _| app.path_picker.is_none()));
    assert_eq!(focused(cx), caller);

    view.update(cx, |app, cx| {
        app.state.schema_loaded = false;
        app.open_world_setup(cx);
    });
    cx.run_until_parked();
    // Reopening setup before world creation must still offer all three paths.
    crate::ui::click_control(cx, "Import Schema/Universe");
    let scope = view.read_with(cx, |app, cx| {
        app.world_setup
            .as_ref()
            .unwrap()
            .read(cx)
            .dialog
            .scope
            .clone()
            .unwrap()
    });
    let field = focused(cx);
    cx.update(|window, cx| {
        assert!(scope.contains_focused(window, cx));
        assert!(
            snapshots(window).iter().any(|el| {
                el.role() == Some(gpui::Role::TextInput) && el.focused() == Some(true)
            }),
            "expected initial focus on the schema field"
        );
    });
    let mut buttons = [
        "Browse for a path",
        "Import Universe Handoff…",
        "Back",
        "Next",
        "Close",
    ];
    for key in ["tab", "shift-tab"] {
        for label in buttons {
            cx.simulate_keystrokes(key);
            cx.update(|window, cx| {
                assert!(scope.contains_focused(window, cx));
                assert!(
                    snapshots(window).iter().any(|el| {
                        el.role() == Some(gpui::Role::Button)
                            && el.label() == Some(label)
                            && el.focused() == Some(true)
                    }),
                    "{key}: expected focus on {label}"
                );
            });
        }
        cx.simulate_keystrokes(key);
        assert_eq!(focused(cx), field, "{key}: expected wrap to schema field");
        buttons.reverse();
    }
    cx.simulate_keystrokes("f6 shift-f6 enter");
    assert_eq!(focused(cx), field);
    crate::ui::click_control(cx, "File");
    assert!(view.read_with(cx, |app, _| app.world_setup.is_some() && app.menu.is_none()));
    cx.simulate_keystrokes("escape");
    assert!(view.read_with(cx, |app, _| app.world_setup.is_none()));
    assert_eq!(focused(cx), caller);

    // Successful creation drops the owner without an Escape or Close event.
    view.update(cx, |app, cx| app.open_world_setup(cx));
    cx.run_until_parked();
    assert_ne!(focused(cx), caller);
    view.update(cx, |app, cx| {
        app.world_setup = None;
        app._world_setup_subs.clear();
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(focused(cx), caller);
    cx.update(|window, _| {
        assert!(
            !snapshots(window)
                .iter()
                .any(|el| el.role() == Some(gpui::Role::Dialog))
        );
    });

    // At first launch there's no caller, but shortcuts must work without a click.
    cx.update(|window, cx| window.blur(cx));
    view.update(cx, |app, cx| app.open_world_setup(cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("escape ctrl-,");
    assert!(view.read_with(cx, |app, _| app.application_tab));
}

#[gpui::test]
fn hidden_world_keeps_drag_selection_and_focused_draft_until_deletion(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let mut node = fixture.add_node(0);
    let snapshot = build_snapshot(&fixture.graph).unwrap();
    cx.update(UiTheme::init);
    let (view, cx) = cx.add_window_view(|_, cx| fixture.create(snapshot, cx));
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        view.active_world_canvas_view = WorldCanvasViewId::Connections;
        view.selection
            .update(cx, |sel, cx| sel.select_by_id(Some(node.id), cx));
    });
    cx.run_until_parked();
    let transient = Vec2::new(12., 35.);
    let focus = view.update(cx, |view, cx| {
        view.dock_state.activate_panel(PanelId::Details);
        view.dock_state.activate_panel(PanelId::World);
        view.dock_state.toggle_panel(PanelId::World);
        view.graph_canvas
            .update(cx, |canvas, _| canvas.start_test_drag(node.id, transient));
        cx.notify();
        view.node_editor.update(cx, |editor, cx| {
            let tab = &mut editor.tabs[0];
            tab.edited_values.insert("name".into(), json!("Draft"));
            tab.dirty = true;
            tab.field_entities["name"].read(cx).focus_handle(cx)
        })
    });
    cx.update(|window, cx| focus.focus(window, cx));
    node.name = "Remote rename".into();
    fixture.graph.update_object(node.clone()).unwrap();
    let work = measure_work(|| flush_debounce(cx));
    assert_eq!(work.metadata_reads, 1);
    assert_eq!(work.spatial_builds, 0);
    view.update(cx, |view, cx| {
        view.node_editor.update(cx, |editor, cx| {
            assert_eq!(editor.tabs[0].edited_values["name"], "Draft");
            let result = editor.save_active_tab(cx);
            assert!(
                result
                    .user_diagnostic()
                    .unwrap()
                    .contains("changed since the edit began")
            );
        });
    });
    fixture.add_node(1);
    flush_debounce(cx);
    view.update(cx, |view, cx| {
        assert!(!view.dock_state.is_panel_active(PanelId::World));
        view.dock_state.toggle_panel(PanelId::World);
        assert!(view.dock_state.is_panel_active(PanelId::World));
        view.graph_canvas.read(cx).assert_test_drag(Some(node.id));
        assert_eq!(view.selection.read(cx).selected_node_id, Some(node.id));
        let snap = view.state.snapshot.read();
        assert_eq!(snap.nodes.len(), 2);
        let i = snap.id_to_idx[&node.id];
        assert_eq!(snap.nodes[i].name, "Remote rename");
        assert_eq!(snap.node_at_position(transient, 1.), Some(i));
        cx.notify();
    });
    assert_eq!(fixture.graph.load_layout().unwrap()[&node.id], (0., 0.));
    fixture.graph.delete_object(node.id).unwrap();
    flush_debounce(cx);
    cx.update(|window, app| {
        let view = view.read(app);
        assert!(focus.is_focused(window));
        view.graph_canvas.read(app).assert_test_drag(None);
        assert!(view.selection.read(app).selected_node_id.is_none());
        let tab = &view.node_editor.read(app).tabs[0];
        assert!(tab.dirty);
        assert_eq!(tab.edited_values["name"], json!("Draft"));
    });
}

#[gpui::test]
fn import_schema_prefills_user_rules_but_keeps_custom_paths(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let (_, cx) = cx.add_window_view(|window, cx| gpui::base::Root::new(view.clone(), window, cx));
    cx.run_until_parked();
    crate::ui::click_control(cx, "Close");
    let defaults = u_forge_core::UserPaths::discover().unwrap().defaults_dir;
    let current = defaults.join("schemas/u-forge-default/v2");
    let custom = fixture._dir.path().join("example_data/eel-gate/ontology");
    let future = defaults.join("schemas/u-forge-default/v3");
    for (saved, expected) in [
        (defaults.join("example_data/eel-gate/ontology"), &current),
        (defaults.join("example_data/asterion/ontology"), &current),
        (defaults.join("schemas/u-forge-default/v1"), &current),
        (current.clone(), &current),
        (future.clone(), &future),
        (custom.clone(), &custom),
    ] {
        view.update_in(cx, |app, window, cx| {
            app.state.schema_dir = saved.clone();
            app.do_import_schema_picker(window, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |app, cx| {
            let picker = app.path_picker.as_ref().unwrap().1.read(cx);
            assert_eq!(
                picker.path_field.read(cx).value(cx),
                expected.to_str().unwrap()
            );
            assert_eq!(app.state.schema_dir, saved);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
    let legacy = defaults.join("example_data/eel-gate");
    let paths =
        crate::startup::import_paths(&legacy.join("ontology"), &legacy.join("manifest.json"));
    assert!(paths.import_file.as_os_str().is_empty());
    let data = fixture
        ._dir
        .path()
        .join("example_data/eel-gate/manifest.json");
    assert_eq!(
        crate::startup::import_paths(&custom, &data).import_file,
        data
    );
}

#[gpui::test]
fn schema_review_requires_consent_and_blocks_used_type_removal(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let graph = &fixture.graph;
    let node = fixture.add_node(0);
    let view = fixture.start(build_snapshot(graph).unwrap(), cx);
    let preview = |allow: bool, cx: &mut TestAppContext| {
        let mut schema = u_forge_core::SchemaDefinition::new(
            "imported_schemas".into(),
            "1".into(),
            String::new(),
        );
        if allow {
            schema.add_object_type(
                "character".into(),
                u_forge_core::ObjectTypeSchema::new("character".into(), String::new()),
            );
        }
        view.update(cx, |view, cx| {
            view.review_schemas(
                graph.preview_imported_schemas(schema),
                "Review",
                cx.focus_handle(),
                cx,
            );
            view.confirmation.clone().unwrap()
        })
    };
    let declined = preview(true, cx);
    assert!(graph.ontology().is_empty());
    declined.update(cx, |_, cx| cx.emit(ConfirmationCancelled));
    cx.run_until_parked();
    assert!(graph.ontology().is_empty());
    let accepted = preview(true, cx);
    accepted.update(cx, |_, cx| cx.emit(ConfirmationAccepted));
    let work = measure_work(|| flush_debounce(cx));
    assert_eq!(work.spatial_builds, 1);
    assert_eq!(work.metadata_reads, 0);
    let active = graph.ontology();
    assert!(active.object("character", None).is_some());
    let blocked = preview(false, cx);
    // Even a synthetic accept cannot bypass the decline-only dialog.
    blocked.update(cx, |_, cx| cx.emit(ConfirmationAccepted));
    cx.run_until_parked();
    assert!(Arc::ptr_eq(&active, &graph.ontology()));
    view.update(cx, |view, _| {
        assert!(view.confirmation.is_some());
        assert!(view.state.schema_loaded);
        assert!(view.previous_schemas.is_some());
    });
    assert_eq!(graph.get_object(node.id).unwrap(), Some(node));
}

#[gpui::test]
fn save_all_persists_surviving_anchor_before_delete_refresh(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let graph = &fixture.graph;
    for name in ["A", "B"] {
        graph
            .add_object(ObjectMetadata::new("character".into(), name.into()))
            .unwrap();
    }
    let mut snapshot = build_snapshot(graph).unwrap();
    // Delete the first ID in canvas save order, independent of SQLite ordering.
    let removed = snapshot.nodes[0].id;
    let survivor = snapshot.nodes[1].id;
    let displayed = Vec2::new(42.5, -19.25);
    snapshot.move_node(1, displayed);
    let view = fixture.start(snapshot, cx);
    view.update(cx, |view, cx| {
        view.node_editor.update(cx, |editor, cx| {
            editor.open_or_focus_tab(survivor, cx);
            let tab = &mut editor.tabs[0];
            tab.edited_values.insert("name".into(), json!("Saved"));
            tab.dirty = true;
        });
        view.delete_node_by_id(removed, cx);
        assert!(graph.get_object(removed).unwrap().is_none());
        assert_eq!(view.state.snapshot.read().nodes[0].id, removed);
        assert!(graph.load_layout().unwrap().is_empty());
        view.do_save_all(cx);
        assert_eq!(graph.get_object(survivor).unwrap().unwrap().name, "Saved");
        let layout = graph.load_layout().unwrap();
        assert_eq!(layout.get(&survivor), Some(&(displayed.x, displayed.y)));
        assert!(!layout.contains_key(&removed));
    });
    flush_debounce(cx);
    cx.read(|cx| {
        let snapshot = view.read(cx).state.snapshot.read();
        assert_eq!(snapshot.nodes.len(), 1);
        assert_eq!(snapshot.nodes[0].id, survivor);
        assert_eq!(snapshot.nodes[0].position, displayed);
        assert!(!snapshot.id_to_idx.contains_key(&removed));
    });
}

fn ferry_strike_panel<'a>(
    view: &Entity<AppView>,
    cx: &'a mut TestAppContext,
) -> (Entity<NodePanel>, &'a mut gpui::VisualTestContext) {
    use crate::ui::click_control;

    cx.update(|cx| cx.bind_keys(crate::actions::action_key_bindings(cx)));
    let panel = view.read_with(cx, |app, _| app.node_panel.clone());
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    cx.run_until_parked();
    click_control(cx, "Groups");
    click_control(cx, "New group name");
    cx.simulate_input("Ferry strike");
    click_control(cx, "Create group");
    (panel, cx)
}

#[gpui::test]
fn grouped_drafts_keep_their_destination_across_save_all_and_retry(cx: &mut TestAppContext) {
    use crate::node_panel::GroupVisibility;
    use crate::ui::click_control;

    let fixture = Fixture::new();
    let graph = &fixture.graph;
    let pier = ObjectMetadata::new("place".into(), "Salt Pier".into());
    graph.add_object(pier.clone()).unwrap();
    let view = fixture.start(build_snapshot(graph).unwrap(), cx);
    let (panel, cx) = ferry_strike_panel(&view, cx);
    click_control(cx, "Add node to Ferry strike");
    click_control(cx, "place");
    click_control(cx, "Add place to Default");
    click_control(cx, "Groups");
    let (named, default) = view.update(cx, |app, cx| {
        let ids = app.node_editor.update(cx, |editor, cx| {
            assert_eq!(editor.tabs.len(), 2);
            let default = &mut editor.tabs[1];
            default
                .edited_values
                .insert("name".into(), json!("Fish Market"));
            editor.move_tab(0, 1, cx);
            (editor.tabs[1].node_id, editor.tabs[0].node_id)
        });
        app.do_save_all(cx);
        assert!(graph.get_object(ids.0).unwrap().is_none());
        assert_eq!(
            graph.get_object(ids.1).unwrap().unwrap().name,
            "Fish Market"
        );
        app.node_editor.update(cx, |editor, _| {
            editor.tabs[1]
                .edited_values
                .insert("name".into(), json!("Reed Landing"));
        });
        app.save_and_close_editor_tab(1, cx);
        ids
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert!(graph.get_relationships(named).unwrap().is_empty());
    click_control(cx, "Groups"); // Saving did not switch views.
    click_control(cx, "Add place to Ferry strike");
    view.update(cx, |app, cx| {
        app.node_editor.update(cx, |editor, _| {
            editor.tabs[1]
                .edited_values
                .insert("name".into(), json!("Net Loft"));
        });
        app.do_save_all(cx);
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    let mut visibility = cx.events::<GroupVisibility, _>(&panel);
    click_control(cx, "Hide Ferry strike on graph");
    let groups = visibility.try_recv().unwrap();
    assert!(!groups.visible(named));
    assert!(groups.visible(default) && groups.visible(pier.id));
    click_control(cx, "Ferry strike: place (2)");
}

#[gpui::test]
fn grouped_save_all_keeps_keyboard_target_after_rows_shift(cx: &mut TestAppContext) {
    use crate::ui::click_control;

    let fixture = Fixture::new();
    let county = ObjectMetadata::new("place".into(), "Salt County".into());
    fixture.graph.add_object(county.clone()).unwrap();
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let (panel, cx) = ferry_strike_panel(&view, cx);
    click_control(cx, "Add node to Ferry strike");
    click_control(cx, "place");
    view.update(cx, |app, cx| {
        app.node_editor.update(cx, |editor, _| {
            editor.tabs[0]
                .edited_values
                .insert("name".into(), json!("Reed Landing"));
        });
    });
    click_control(cx, "Salt County");
    view.update(cx, |app, cx| app.do_save_all(cx));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    // Ferry strike now has a type heading and a row above the Default group.
    assert!(cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .iter()
            .any(|el| el.label() == Some("Ferry strike: place (1)"))
    }));
    let mut requests = cx.events::<DeleteNodeRequest, _>(&panel);
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    click_control(cx, "Delete…");
    assert_eq!(requests.try_recv().unwrap().0, county.id);
    cx.simulate_keystrokes("delete");
    cx.run_until_parked();
    assert_eq!(requests.try_recv().unwrap().0, county.id);
}

fn check_failed_group_save(
    cx: &mut TestAppContext,
    resolve: impl FnOnce(&mut AppView, &mut Context<AppView>),
    expected: &str,
) {
    let fixture = Fixture::new();
    let graph = &fixture.graph;
    let view = fixture.start(build_snapshot(graph).unwrap(), cx);
    let (_, cx) = ferry_strike_panel(&view, cx);
    // Keep the real group loaded, but make its atomic file replacement fail.
    let path = fixture.config.storage.db_path.join(format!(
        "workspace-groups-{}.json",
        graph.world_id().unwrap()
    ));
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let landing = ObjectMetadata::new("place".into(), "Reed Landing".into());
    let unnamed = ObjectMetadata::new("place".into(), String::new());
    view.update(cx, |app, cx| {
        app.node_editor.update(cx, |editor, cx| {
            editor.open_new_draft(unnamed.clone(), None, cx);
            editor.open_new_draft(landing.clone(), Some("Ferry strike".into()), cx);
        });
        app.do_save_all(cx);
    });
    cx.run_until_parked();
    view.update(cx, |app, cx| {
        let status = app.state.data_status.as_deref().unwrap();
        assert!(status.starts_with("Could not save group membership · 1 saved · 1 unsaved"));
        assert!(status.contains("Enter a name"));
        assert!(graph.get_object(landing.id).unwrap().is_some());
        assert!(graph.get_object(unnamed.id).unwrap().is_none());
        resolve(app, cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        assert_eq!(app.state.data_status.as_deref(), Some(expected));
        assert!(app.failed_editor_save.is_none());
    });
}

#[gpui::test]
fn grouped_save_all_keeps_membership_error_after_correction(cx: &mut TestAppContext) {
    check_failed_group_save(
        cx,
        |app, cx| {
            app.node_editor.update(cx, |editor, cx| {
                let tab = &mut editor.tabs[0];
                tab.edited_values.insert("name".into(), json!("Net Loft"));
                tab.recompute_dirty();
                cx.notify();
            });
        },
        "Could not save group membership",
    );
}

#[gpui::test]
fn grouped_save_all_keeps_membership_error_after_discard(cx: &mut TestAppContext) {
    check_failed_group_save(
        cx,
        |app, cx| {
            app.node_editor
                .update(cx, |editor, cx| editor.close_tab(0, cx))
        },
        "Could not save group membership",
    );
}

#[gpui::test]
fn grouped_save_all_respects_later_status_on_discard(cx: &mut TestAppContext) {
    check_failed_group_save(
        cx,
        |app, cx| {
            app.state.data_status = Some("Export complete".into());
            app.node_editor
                .update(cx, |editor, cx| editor.close_tab(0, cx));
        },
        "Export complete",
    );
}

#[gpui::test]
fn mixed_save_all_keeps_unnamed_draft_and_retries_only_unsaved_tabs(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let graph = &fixture.graph;
    let view = fixture.start(build_snapshot(graph).unwrap(), cx);
    let blocked = ObjectMetadata::new("character".into(), String::new());
    let valid = ObjectMetadata::new("location".into(), "Tower".into());
    let (blocked_id, valid_id) = (blocked.id, valid.id);
    view.update(cx, |view, cx| {
        view.node_editor.update(cx, |editor, cx| {
            editor.open_new_draft(blocked, None, cx);
            editor.add_edge_row(cx);
            editor.open_new_draft(valid, None, cx);
        });
        assert!(graph.get_object(valid_id).unwrap().is_none());
        view.do_save_all(cx);
        let message = view.state.data_status.as_deref().unwrap();
        assert_eq!(message.lines().next(), Some("1 saved · 1 unsaved"));
        assert!(
            message.contains("Enter a name")
                && message.contains("Relationship 1: fill in type, target")
        );
        assert!(graph.get_object(blocked_id).unwrap().is_none());
        let tower = graph.get_object(valid_id).unwrap().unwrap();
        assert_eq!(tower.name, "Tower");
        assert!(view.keyword_status.is_some());
        view.save_and_close_editor_tab(0, cx);
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert!(
            view.state
                .data_status
                .as_deref()
                .unwrap()
                .contains("1 unsaved")
        );
        view.node_editor.update(cx, |editor, cx| {
            assert_eq!(editor.tabs.len(), 2);
            assert!(editor.tabs[0].dirty && !editor.tabs[1].dirty);
            assert_eq!(editor.tabs[0].edited_edges.len(), 1);
            editor.activate_tab(0, cx);
            editor.remove_edge_row(0, cx);
            let tab = &mut editor.tabs[0];
            tab.name = "Guard".into();
            tab.edited_values.insert("name".into(), json!("Guard"));
            tab.recompute_dirty();
        });
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert!(view.state.data_status.is_none());
        let tower = graph.get_object(valid_id).unwrap().unwrap();
        view.do_save_all(cx);
        assert_eq!(view.state.data_status.as_deref(), Some("1 saved"));
        assert!(!view.node_editor.read(cx).has_dirty_tabs());
        assert_eq!(graph.get_object(blocked_id).unwrap().unwrap().name, "Guard");
        assert_eq!(graph.get_object(valid_id).unwrap().unwrap(), tower);
    });
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SnapshotWork {
    metadata_reads: u64,
    full_reads: u64,
    spatial_builds: u64,
    spatial_entries: u64,
}

#[derive(Clone, Default)]
struct WorkCounter(Arc<Mutex<SnapshotWork>>);

impl<S: Subscriber> Layer<S> for WorkCounter {
    fn on_event(&self, event: &Event<'_>, _: LayerContext<'_, S>) {
        match event.metadata().name() {
            "graph_snapshot_metadata_read" => self.0.lock().metadata_reads += 1,
            "graph_snapshot_full_read" => self.0.lock().full_reads += 1,
            "graph_snapshot_spatial_build" => {
                let mut work = self.0.lock();
                work.spatial_builds += 1;
                event.record(&mut *work);
            }
            _ => {}
        }
    }
}

impl field::Visit for SnapshotWork {
    fn record_u64(&mut self, field: &field::Field, value: u64) {
        if field.name() == "entries" {
            self.spatial_entries += value;
        }
    }

    fn record_debug(&mut self, _: &field::Field, _: &dyn std::fmt::Debug) {}
}

fn measure_work(run: impl FnOnce()) -> SnapshotWork {
    let counter = WorkCounter::default();
    tracing::subscriber::with_default(tracing_subscriber::registry().with(counter.clone()), run);
    std::mem::take(&mut *counter.0.lock())
}

fn flush_debounce(cx: &mut TestAppContext) {
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(16));
    cx.run_until_parked();
}

fn assert_matches_fresh(actual: &GraphSnapshot, graph: &KnowledgeGraph) {
    let fresh = build_snapshot(graph).unwrap();
    let ids = |snap: &GraphSnapshot| snap.id_to_idx.keys().copied().collect::<HashSet<_>>();
    assert_eq!(ids(actual), ids(&fresh));
    for (&id, &index) in &fresh.id_to_idx {
        let expected = &fresh.nodes[index];
        let node = &actual.nodes[actual.id_to_idx[&id]];
        assert_eq!(node.id, expected.id);
        assert_eq!(node.name, expected.name);
        assert_eq!(node.object_type, expected.object_type);
        assert_eq!(node.icon, expected.icon);
        assert_eq!(node.properties, expected.properties);
        assert_eq!(node.position, expected.position);
    }
    let edges = |snap: &GraphSnapshot| {
        let mut edges: Vec<_> = snap
            .edges
            .iter()
            .map(|edge| {
                (
                    snap.nodes[edge.source_idx].id.0,
                    snap.nodes[edge.target_idx].id.0,
                    edge.edge_type.clone(),
                    edge.weight.to_bits(),
                )
            })
            .collect();
        edges.sort_unstable();
        edges
    };
    assert_eq!(edges(actual), edges(&fresh));
    for (min, max) in [
        (Vec2::splat(-2000.0), Vec2::splat(2000.0)),
        (Vec2::new(30.0, -40.0), Vec2::new(40.0, -30.0)),
        (Vec2::splat(30.0), Vec2::splat(40.0)),
    ] {
        let hits = |snap: &GraphSnapshot| {
            let mut hits: Vec<_> = snap
                .nodes_in_viewport(min, max)
                .into_iter()
                .map(|idx| snap.nodes[idx].id.0)
                .collect();
            hits.sort_unstable();
            hits
        };
        assert_eq!(hits(actual), hits(&fresh));
    }
    assert_eq!(actual.type_counts, fresh.type_counts);
    assert_eq!(actual.legend_types, fresh.legend_types);
    assert_eq!(actual.legend_icons, fresh.legend_icons);
}

#[gpui::test]
fn graph_refresh_resolves_icons_after_rebinding_and_restore(cx: &mut TestAppContext) {
    use u_forge_core::{ObjectTypeSchema, SchemaDefinition, SchemaIngestion};
    let fixture = Fixture::new();
    let graph = &fixture.graph;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../defaults/example_data/asterion/ontology");
    let mut other = SchemaDefinition::new("other".into(), "1".into(), String::new());
    other.add_object_type(
        "actor".into(),
        ObjectTypeSchema::new("actor".into(), String::new()),
    );
    graph.get_schema_manager().save_schema(&other).unwrap();
    let token = CancellationToken::new();
    let activate = |schema| {
        let preview = graph.preview_imported_schemas(schema).unwrap();
        graph.activate_schemas(&preview, &token).unwrap()
    };
    activate(SchemaIngestion::load_import_directory(&dir).unwrap());
    let add = |kind: &str, schema: &str| {
        graph
            .add_object(ObjectMetadata::new(kind.into(), schema.into()).with_schema(schema.into()))
            .unwrap()
    };
    let actor = add("actor", "imported_schemas");
    let peer = add("actor", "other");
    let place = add("place", "imported_schemas");
    graph
        .save_layout(&[(actor, 0., 0.), (peer, 50., 0.), (place, 100., 0.)])
        .unwrap();
    let view = fixture.start(build_snapshot(graph).unwrap(), cx);
    let check = |cx: &mut TestAppContext, actor_icon, place_icon| {
        flush_debounce(cx);
        cx.read(|cx| {
            let snap = view.read(cx).state.snapshot.read();
            assert_matches_fresh(&snap, graph);
            let has_icon = |id| snap.nodes[snap.id_to_idx[&id]].icon.is_some();
            assert_eq!(has_icon(actor), actor_icon);
            assert!(!has_icon(peer));
            assert!(!snap.legend_icons.contains_key("actor"));
            assert_eq!(has_icon(place), place_icon);
            assert_eq!(snap.legend_icons.contains_key("place"), place_icon);
        });
    };
    check(cx, true, true);
    let release = u_forge_core::schema::package::load_chain(
        &dir.join("../../../ontology"),
        "u-forge-default",
        1,
    )
    .unwrap();
    let previous = activate(release[0].definition().clone());
    check(cx, false, false);
    let restore = graph.preview_previous_schemas(&previous).unwrap();
    graph.activate_schemas(&restore, &token).unwrap();
    check(cx, true, true);
    let mut edit = graph.begin_patch(actor).unwrap();
    edit.node.schema_name = Some("other".into());
    graph.commit_edit(&edit, &token).unwrap();
    check(cx, false, true);
}

#[gpui::test]
fn graph_refresh_coalesces_renames_without_replacing_the_index(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let nodes: Vec<_> = (0..4).map(|index| fixture.add_node(index)).collect();
    fixture
        .graph
        .connect_objects(nodes[0].id, nodes[1].id, EdgeType::new("knows"))
        .unwrap();
    let mut node = nodes[0].clone();
    let id = node.id;
    let snapshot = build_snapshot(&fixture.graph).unwrap();
    let view = fixture.start(snapshot, cx);

    let counts = Rc::new(Cell::new([0_u32; 3]));
    let _subscriptions = view.update(cx, |view, cx| {
        let count = |index: usize| {
            let counts = counts.clone();
            move || {
                let mut next = counts.get();
                next[index] += 1;
                counts.set(next);
            }
        };
        let (canvas, world, details) = (count(0), count(1), count(2));
        [
            cx.observe(&view.graph_canvas, move |_, _, _| canvas()),
            cx.observe(&view.node_panel, move |_, _, _| world()),
            cx.observe(&view.node_editor, move |_, _, _| details()),
        ]
    });
    let work = measure_work(|| {
        node.name = "Intermediate".into();
        fixture.graph.update_object(node.clone()).unwrap();
        cx.run_until_parked(); // First event is waiting in the debounce window.
        node.name = "Final".into();
        node.properties = json!({"description": "Edited"});
        fixture.graph.update_object(node).unwrap();
        flush_debounce(cx);
    });
    assert_eq!(
        work,
        SnapshotWork {
            metadata_reads: 1,
            ..Default::default()
        }
    );
    assert_eq!(counts.get(), [1, 1, 1]);
    cx.read(|cx| {
        let snapshot = view.read(cx).state.snapshot.read();
        assert_eq!(snapshot.nodes[snapshot.id_to_idx[&id]].name, "Final");
        assert_matches_fresh(&snapshot, &fixture.graph);
    });
}

#[gpui::test]
fn committed_rename_refreshes_clean_details_and_save_guard(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let mut node = fixture.add_node(0);
    let id = node.id;
    cx.update(UiTheme::init);
    let snapshot = build_snapshot(&fixture.graph).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| fixture.create(snapshot, cx));
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        view.dock_state.activate_panel(PanelId::Details);
        view.selection
            .update(cx, |selection, cx| selection.select_by_id(Some(id), cx));
        cx.notify();
    });
    cx.run_until_parked();
    let field = view.update(cx, |view, cx| {
        view.node_editor.update(cx, |editor, cx| {
            editor.tabs[0].pinned = true;
            editor.tabs[0].field_entities["name"].clone()
        })
    });
    cx.run_until_parked();
    let focus = cx.update(|window, cx| {
        let focus = field.read(cx).focus_handle(cx);
        focus.focus(window, cx);
        focus
    });
    for (name, structural) in [("Ivo", false), ("Ivo Kestrel", true)] {
        node.name = name.into();
        node.properties = json!({"description": "Engineer"});
        fixture.graph.update_object(node.clone()).unwrap();
        if structural {
            fixture.add_node(1);
        }
        let work = measure_work(|| flush_debounce(cx));
        assert_eq!(work.spatial_builds, u64::from(structural));
        cx.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(view.selection.read(cx).selected_node_id, Some(id));
            assert!(focus.is_focused(window), "{name}");
            let snapshot = view.state.snapshot.read();
            assert_eq!(snapshot.nodes[snapshot.id_to_idx[&id]].name, name);
            let editor = view.node_editor.read(cx);
            assert_eq!(editor.active_tab, Some(0));
            let tab = &editor.tabs[0];
            assert_eq!(tab.node_id, id);
            assert_eq!(tab.name, name);
            assert!(tab.pinned && !tab.dirty);
            assert_eq!(tab.edited_values["name"], name);
            assert_eq!(tab.field_entities["name"], field);
            assert_eq!(field.read(cx).value(cx).as_ref(), name);
        });
    }
    view.update(cx, |view, cx| {
        view.node_editor.update(cx, |editor, cx| {
            let tab = &mut editor.tabs[0];
            tab.edited_values.insert("name".into(), json!("Local"));
            tab.recompute_dirty();
            assert!(!editor.save_active_tab(cx).has_failures());
        });
    });
    let saved = fixture.graph.begin_patch(id).unwrap().node;
    assert_eq!(saved.name, "Local");
    assert_eq!(saved.properties["description"], "Engineer");
}

#[gpui::test]
fn editor_save_refreshes_metadata_once_through_the_subscriber(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let node = fixture.add_node(0);
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let work = measure_work(|| {
        view.update(cx, |view, cx| {
            view.node_editor.update(cx, |editor, cx| {
                editor.open_or_focus_tab(node.id, cx);
                let tab = &mut editor.tabs[editor.active_tab.unwrap()];
                tab.edited_values
                    .insert("name".into(), json!("Renamed in Details"));
                tab.dirty = true;
            });
            view.do_save_editor(false, cx);
            // Before the debounced subscriber runs and without a provider.
            let hits = fixture.graph.search_chunks_fts("Renamed", 5).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].1, node.id);
            assert_eq!(view.keyword_status, Some(KeywordStatus::Current));
        });
        flush_debounce(cx);
    });
    assert_eq!(
        work,
        SnapshotWork {
            metadata_reads: 1,
            ..Default::default()
        }
    );
    cx.read(|cx| {
        let snapshot = view.read(cx).state.snapshot.read();
        assert_eq!(
            snapshot.nodes[snapshot.id_to_idx[&node.id]].name,
            "Renamed in Details"
        );
        assert_matches_fresh(&snapshot, &fixture.graph);
    });
}

#[gpui::test]
fn structural_publication_refreshes_clean_edges_without_rebasing_dirty_details(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new();
    let source = fixture.add_node(0).id;
    let old = fixture.add_node(1).id;
    let new = fixture.add_node(2).id;
    let graph = &fixture.graph;
    graph.connect_objects_str(source, old, "knows").unwrap();
    let view = fixture.start(build_snapshot(graph).unwrap(), cx);
    view.update(cx, |view, cx| {
        view.node_editor.update(cx, |editor, cx| {
            for id in [old, new, source] {
                editor.open_or_focus_tab(id, cx);
                editor.tabs.last_mut().unwrap().pinned = true;
            }
            editor.remove_edge_row(0, cx);
        });
    });
    let work = measure_work(|| {
        graph.delete_edge(source, old, "knows").unwrap();
        graph.connect_objects_str(source, new, "knows").unwrap();
        flush_debounce(cx);
    });
    assert_eq!(work.spatial_builds, 1);
    assert_eq!(work.full_reads, 3);
    view.update(cx, |view, cx| {
        view.node_editor.update(cx, |editor, cx| {
            assert!(editor.tabs[0].edited_edges.is_empty());
            assert_eq!(editor.tabs[1].edited_edges[0].from, Some(source));
            assert!(editor.tabs[2].dirty);
            assert!(editor.tabs[2].edited_edges.is_empty());
            let result = editor.save_active_tab(cx);
            assert!(
                result
                    .user_diagnostic()
                    .unwrap()
                    .contains("changed since the edit began")
            );
            assert!(editor.tabs[2].dirty);
        });
    });
}

#[gpui::test]
fn graph_refresh_rebuilds_for_mixed_batches_and_recovers_after_lag(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let mut first = fixture.add_node(0);
    let second = fixture.add_node(1);
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let work = measure_work(|| {
        first.name = "Renamed before connecting".into();
        fixture.graph.update_object(first.clone()).unwrap();
        cx.run_until_parked();
        fixture
            .graph
            .connect_objects(first.id, second.id, EdgeType::new("knows"))
            .unwrap();
        first.name = "Renamed after connecting".into();
        fixture.graph.update_object(first.clone()).unwrap();
        flush_debounce(cx);
    });
    assert_eq!(
        work,
        SnapshotWork {
            metadata_reads: 0,
            full_reads: 3,
            spatial_builds: 1,
            spatial_entries: 2
        }
    );
    cx.read(|cx| assert_matches_fresh(&view.read(cx).state.snapshot.read(), &fixture.graph));

    let work = measure_work(|| {
        fixture.graph.delete_object(second.id).unwrap();
        // Overflow the receiver before it is polled, dropping the only event
        // that reported the deletion (and the cascaded deletion of the edge).
        for index in 0..300 {
            first.name = format!("Rename {index}");
            fixture.graph.update_object(first.clone()).unwrap();
        }
        flush_debounce(cx);
    });
    assert_eq!(
        work,
        SnapshotWork {
            metadata_reads: 0,
            full_reads: 3,
            spatial_builds: 1,
            spatial_entries: 1
        }
    );
    cx.read(|cx| {
        let state = &view.read(cx).state;
        assert_eq!(state.graph_lag_recoveries, 1);
        assert_matches_fresh(&state.snapshot.read(), &fixture.graph);
    });
}

#[gpui::test]
fn graph_refresh_rebuilds_for_unknown_ids_and_type_changes(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let snapshot = build_snapshot(&fixture.graph).unwrap();
    let mut node = fixture.add_node(0); // Not represented in the initial snapshot.
    let view = fixture.start(snapshot, cx);
    let work = measure_work(|| {
        node.name = "Unknown ID".into();
        fixture.graph.update_object(node.clone()).unwrap();
        flush_debounce(cx);
    });
    assert_eq!(
        work,
        SnapshotWork {
            metadata_reads: 0,
            full_reads: 3,
            spatial_builds: 1,
            spatial_entries: 1
        }
    );
    cx.read(|cx| assert_matches_fresh(&view.read(cx).state.snapshot.read(), &fixture.graph));

    let work = measure_work(|| {
        node.object_type = "location".into();
        fixture.graph.update_object(node).unwrap();
        flush_debounce(cx);
    });
    assert_eq!(
        work,
        SnapshotWork {
            metadata_reads: 1,
            full_reads: 3,
            spatial_builds: 1,
            spatial_entries: 1
        }
    );
    cx.read(|cx| assert_matches_fresh(&view.read(cx).state.snapshot.read(), &fixture.graph));
}

#[gpui::test]
fn details_fanout_is_committed_but_pending_before_background_projection(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    // Alternating digits and letters make the UUIDs in relationship paths
    // token-heavy enough to split the hub across multiple search chunks.
    let add_node = |index: u128, kind: &str, name: &str| {
        let mut node = ObjectMetadata::new(kind.into(), name.into());
        node.id = ObjectId(uuid::Uuid::from_u128(
            0xa1b2c3d4_e5f6_4a7b_8c9d_0a1b2c3d4e00 + index,
        ));
        fixture.graph.add_object(node).unwrap()
    };
    let hub = add_node(1, "location", "Node 1");
    let mut owners = vec![hub];
    for i in 1..=16 {
        // Identical names must not collapse distinct guards.
        let guard = add_node(i * 2, "character", "Guard");
        fixture
            .graph
            .connect_objects_str(guard, hub, "guards")
            .unwrap();
        owners.push(guard);
    }
    fixture
        .graph
        .refresh_search(&CancellationToken::new())
        .unwrap();
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    view.update(cx, |view, cx| {
        view.node_editor.update(cx, |editor, cx| {
            editor.open_or_focus_tab(hub, cx);
            let tab = &mut editor.tabs[editor.active_tab.unwrap()];
            tab.edited_values.insert("name".into(), json!("Summergate"));
            tab.dirty = true;
        });
        view.do_save_editor(false, cx);
        assert_eq!(
            fixture.graph.get_object(hub).unwrap().unwrap().name,
            "Summergate"
        );
        assert_eq!(view.keyword_status, Some(KeywordStatus::Indexing));
    });
    cx.run_until_parked();

    // FTS returns chunks, not distinct nodes. Require a match for every
    // owner and consume each matching chunk exactly once, in any rank order.
    let mut expected = HashMap::new();
    for owner in owners {
        let chunks = fixture.graph.get_text_chunks(owner).unwrap();
        let mut matches = 0;
        for chunk in chunks {
            if chunk.content.contains("Summergate") {
                assert!(expected.insert(chunk.id, (owner, chunk.content)).is_none());
                matches += 1;
            }
        }
        if owner == hub {
            assert!(matches > 1, "fixture must exercise a split hub");
        } else {
            assert_eq!(matches, 1, "guard {owner}");
        }
    }
    let hits = fixture
        .graph
        .search_chunks_fts("Summergate", expected.len() + 1)
        .unwrap();
    for (id, owner, content) in hits {
        assert_eq!(expected.remove(&id), Some((owner, content)), "chunk {id}");
    }
    assert!(expected.is_empty(), "missing chunks: {expected:?}");
    cx.read(|cx| assert_eq!(view.read(cx).keyword_status, Some(KeywordStatus::Current)));
}

#[gpui::test]
fn clean_save_retries_failed_keyword_publication_without_replaying_edit(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let node = fixture.add_node(0);
    let view = fixture.start(build_snapshot(&fixture.graph).unwrap(), cx);
    let db =
        rusqlite::Connection::open(fixture.config.storage.db_path.join("knowledge.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_index BEFORE INSERT ON chunks
        BEGIN SELECT RAISE(ABORT, 'fixture indexing failure'); END;",
    )
    .unwrap();
    view.update(cx, |view, cx| {
        view.node_editor.update(cx, |editor, cx| {
            editor.open_or_focus_tab(node.id, cx);
            let tab = &mut editor.tabs[editor.active_tab.unwrap()];
            tab.edited_values.insert("name".into(), json!("Westhaven"));
            tab.dirty = true;
        });
        view.do_save_editor(false, cx);
    });
    cx.run_until_parked();
    let saved = fixture.graph.get_object(node.id).unwrap().unwrap();
    assert_eq!(saved.name, "Westhaven");
    assert!(fixture.graph.search_pending().unwrap());
    assert!(
        fixture
            .graph
            .search_chunks_fts("Westhaven", 5)
            .unwrap()
            .is_empty()
    );
    db.execute_batch(
        "DROP TRIGGER reject_index;
        CREATE TRIGGER reject_replay BEFORE UPDATE ON nodes
        BEGIN SELECT RAISE(ABORT, 'must not replay'); END;",
    )
    .unwrap();
    view.update(cx, |view, cx| {
        let pending = view.keyword_status.unwrap();
        assert_eq!(pending, KeywordStatus::Retry);
        assert!(pending.notice().unwrap().contains("retry on Save"));
        view.do_save_editor(false, cx);
        let current = view.keyword_status.unwrap();
        assert_eq!(current, KeywordStatus::Current);
        assert_eq!(current.notice(), None);
    });
    assert_eq!(fixture.graph.get_object(node.id).unwrap().unwrap(), saved);
    assert_eq!(
        fixture.graph.search_chunks_fts("Westhaven", 5).unwrap()[0].1,
        node.id
    );
}
