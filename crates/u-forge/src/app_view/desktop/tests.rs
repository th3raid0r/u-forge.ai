use super::*;
use crate::{chat_history::ChatHistoryStore, ui::click_control};
use gpui::{TestAppContext, VisualTestContext};
use std::path::Path;

fn launch<'a>(
    data: &Path,
    cx: &'a mut TestAppContext,
) -> (Entity<Desktop>, &'a mut VisualTestContext) {
    let mut config = AppConfig::load(&data.join("config.toml")).unwrap();
    config.storage.db_path = data.join("Salt Harbour");
    let mut desktop = None;
    let (_, window) = cx.add_window_view(|window, cx| {
        let view = Desktop::for_profile(
            Arc::new(config),
            Arc::new(tokio::runtime::Runtime::new().unwrap()),
            StartupTimeline::default(),
            data,
            window,
            cx,
        )
        .unwrap();
        desktop = Some(view.clone());
        gpui::component::Root::new(view, window, cx)
    });
    window.run_until_parked();
    (desktop.unwrap(), window)
}

fn profile(cx: &mut TestAppContext) -> tempfile::TempDir {
    cx.update(|cx| {
        UiTheme::init(cx);
        cx.set_global(crate::GraphOnlyDriver);
    });
    tempfile::tempdir().unwrap()
}

fn open_label(world: &SavedWorld) -> String {
    format!("Open {} at {}", world.name, world.path.display())
}

#[gpui::test]
fn first_run_dismissal_retries_allocation_in_the_welcome_dialog(cx: &mut TestAppContext) {
    let home = profile(cx);
    let data = home.path();
    let (desktop, window) = launch(data, cx);
    let blocked = data.join("Salt Harbour");
    std::fs::write(&blocked, []).unwrap();
    std::fs::write(data.join("worlds"), []).unwrap();
    window.simulate_keystrokes("escape");
    window.run_until_parked();
    assert!(desktop.read_with(window, |desktop, _| desktop.workspace.is_none()));
    click_control(window, "Import Schema/Universe");
    window.simulate_keystrokes("escape");
    window.run_until_parked();
    std::fs::remove_file(blocked).unwrap();
    window.simulate_keystrokes("escape");
    window.run_until_parked();
    desktop.read_with(window, |desktop, cx| {
        let app = desktop.workspace.as_ref().unwrap().read(cx);
        assert!(app.world_setup.is_none());
        assert_eq!(desktop.worlds.list().unwrap().len(), 1);
    });
}

#[gpui::test]
fn failed_handoff_is_not_adopted_on_restart_and_can_be_retried(cx: &mut TestAppContext) {
    let home = profile(cx);
    let data = home.path();
    for retry in [false, true] {
        let (desktop, window) = launch(data, cx);
        assert!(desktop.read_with(window, |desktop, _| {
            desktop.worlds.list().unwrap().is_empty()
        }));
        click_control(window, "Import Schema/Universe");
        click_control(window, "Import Universe Handoff…");
        window.simulate_input(&data.join("lost/manifest.json").to_string_lossy());
        window.run_until_parked();
        click_control(window, "Import Universe");
        if retry {
            window.simulate_keystrokes("ctrl-a");
            let manifest = startup::packaged_defaults_dir()
                .unwrap()
                .join("example_data/asterion/manifest.json");
            window.simulate_input(&manifest.to_string_lossy());
            window.run_until_parked();
            click_control(window, "Import Universe");
            click_control(window, "Open universe");
        } else {
            window.simulate_keystrokes("escape");
            window.run_until_parked();
        }
        window.update(|window, _| window.remove_window());
    }
    let (desktop, window) = launch(data, cx);
    let rows = desktop.read_with(window, |desktop, _| desktop.worlds.list().unwrap());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "Universe 1");
    click_control(window, &open_label(&rows[0]));
    desktop.read_with(window, |desktop, cx| {
        let app = desktop.workspace.as_ref().unwrap().read(cx);
        assert_eq!(app.state.graph.get_all_objects().unwrap().len(), 15);
        assert!(app.world_setup.is_none());
    });
}

#[gpui::test]
fn first_run_dismissal_retries_the_same_unlisted_world(cx: &mut TestAppContext) {
    let home = profile(cx);
    let data = home.path();
    let (desktop, window) = launch(data, cx);
    let db = rusqlite::Connection::open(data.join("worlds.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER full BEFORE INSERT ON worlds BEGIN SELECT RAISE(FAIL, 'disk full'); END;",
    )
    .unwrap();
    click_control(window, "Close");
    let id = desktop.read_with(window, |desktop, cx| {
        assert!(desktop.worlds.list().unwrap().is_empty());
        let app = desktop.workspace.as_ref().unwrap().read(cx);
        assert!(app.world_setup.is_some());
        app.state.graph.world_id().unwrap()
    });
    db.execute_batch("DROP TRIGGER full").unwrap();
    window.simulate_keystrokes("escape");
    window.run_until_parked();
    desktop.read_with(window, |desktop, cx| {
        let app = desktop.workspace.as_ref().unwrap().read(cx);
        assert!(app.world_setup.is_none());
        let saved = desktop.worlds.list().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(
            KnowledgeGraph::open_existing(&saved[0].path)
                .unwrap()
                .world_id()
                .unwrap(),
            id
        );
    });
}

#[gpui::test]
fn missing_legacy_graph_keeps_its_chat_and_layout_out_of_a_new_demo(cx: &mut TestAppContext) {
    let home = profile(cx);
    let data = home.path();
    let port = data.join("Salt Harbour");
    let original = KnowledgeGraph::new(&port).unwrap().world_id().unwrap();
    ChatHistoryStore::open(&port)
        .unwrap()
        .create_session("The midnight ferry", Some(original))
        .unwrap();
    let mut dock = DockState::default();
    dock.activate_panel(PanelId::Assistant);
    dock.save(&DockState::state_path(&port)).unwrap();
    let graph = port.join("knowledge.db");
    let away = data.join("away");
    std::fs::rename(&graph, &away).unwrap();
    {
        let (desktop, window) = launch(data, cx);
        click_control(window, "Demo Universe");
        click_control(window, "Start exploring");
        assert!(!graph.exists());
        desktop.read_with(window, |desktop, cx| {
            let app = desktop.workspace.as_ref().unwrap().read(cx);
            assert!(!app.dock_state.is_panel_active(PanelId::Assistant));
            assert_eq!(app.state.graph.get_all_objects().unwrap().len(), 15);
        });
        window.update(|window, _| window.remove_window());
    }
    std::fs::rename(away, graph).unwrap();
    let (desktop, window) = launch(data, cx);
    let rows = desktop.read_with(window, |desktop, _| desktop.worlds.list().unwrap());
    assert_eq!(rows.len(), 2);
    let restored = rows.iter().find(|row| row.path == port).unwrap();
    click_control(window, &open_label(restored));
    desktop.read_with(window, |desktop, cx| {
        let app = desktop.workspace.as_ref().unwrap().read(cx);
        assert_eq!(app.state.graph.world_id().unwrap(), original);
        assert!(app.dock_state.is_panel_active(PanelId::Assistant));
    });
    click_control(window, "Conversation history: The midnight ferry");
}

#[gpui::test]
fn saved_worlds_cancel_create_and_reopen_the_selected_workspace(cx: &mut TestAppContext) {
    let home = profile(cx);
    let data = home.path();
    let port = data.join("Salt Harbour");
    let worlds = Worlds::load(data, &port).unwrap();
    {
        let (_, window) = launch(data, cx);
        click_control(window, "Import Schema/Universe");
        window.simulate_keystrokes("escape");
        window.run_until_parked();
        assert!(worlds.list().unwrap().is_empty());
        assert!(!data.join("worlds").exists());
        window.update(|window, _| window.remove_window());
    }
    let graph = KnowledgeGraph::new(&port).unwrap();
    let origin = graph.world_id().unwrap();
    u_forge_core::ObjectBuilder::location("Drowned Bell Pier".into())
        .add_to_graph(&graph)
        .unwrap();
    drop(graph);
    ChatHistoryStore::open(&port)
        .unwrap()
        .create_session("The midnight ferry", Some(origin))
        .unwrap();
    let mut dock = DockState::default();
    dock.activate_panel(PanelId::Assistant);
    dock.save(&DockState::state_path(&port)).unwrap();
    {
        let (desktop, window) = launch(data, cx);
        assert_eq!(worlds.list().unwrap().len(), 1);
        click_control(window, "Demo Universe");
        click_control(window, "Start exploring");
        desktop.read_with(window, |desktop, cx| {
            let app = desktop.workspace.as_ref().unwrap().read(cx);
            assert_eq!(app.state.graph.get_all_objects().unwrap().len(), 15);
            assert_ne!(app.state.graph.world_id().unwrap(), origin);
            assert!(!app.dock_state.is_panel_active(PanelId::Assistant));
        });
        window.update(|window, _| window.remove_window());
    }
    let rows = worlds.list().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].name, "Asterion Station");
    {
        let (desktop, window) = launch(data, cx);
        click_control(window, &open_label(&rows[0]));
        desktop.read_with(window, |desktop, cx| {
            let app = desktop.workspace.as_ref().unwrap().read(cx);
            assert_eq!(app.state.graph.world_id().unwrap(), origin);
            assert!(app.world_setup.is_none());
            assert!(app.dock_state.is_panel_active(PanelId::Assistant));
            let items = app.state.graph.get_all_objects().unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].name, "Drowned Bell Pier");
        });
        click_control(window, "Conversation history: The midnight ferry");
        window.update(|window, _| window.remove_window());
    }
    std::fs::rename(&port, data.join("unmounted")).unwrap();
    let (desktop, window) = launch(data, cx);
    click_control(window, &open_label(&rows[0]));
    assert!(desktop.read_with(window, |desktop, _| desktop.workspace.is_none()));
    assert!(!port.exists());
    click_control(window, &open_label(&rows[1]));
    desktop.read_with(window, |desktop, cx| {
        let app = desktop.workspace.as_ref().unwrap().read(cx);
        assert!(app.state.schema_loaded && app.world_setup.is_none());
        assert_eq!(app.state.graph.get_all_objects().unwrap().len(), 15);
        assert!(!app.dock_state.is_panel_active(PanelId::Assistant));
    });
    assert_eq!(worlds.list().unwrap(), rows);
}
