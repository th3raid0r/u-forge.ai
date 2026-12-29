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

fn open_label(world: &SavedWorld) -> String {
    format!("Open {} at {}", world.name, world.path.display())
}

#[gpui::test]
fn saved_worlds_cancel_create_and_reopen_the_selected_workspace(cx: &mut TestAppContext) {
    cx.update(|cx| {
        UiTheme::init(cx);
        cx.set_global(crate::GraphOnlyDriver);
    });
    let home = tempfile::tempdir().unwrap();
    let data = home.path();
    let port = data.join("Salt Harbour");
    let worlds = Worlds::load(data, &port).unwrap();
    {
        let (_, window) = launch(data, cx);
        click_control(window, "Import Schema/World");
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
        click_control(window, "Demo World");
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
