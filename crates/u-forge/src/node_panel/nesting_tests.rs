use super::*;
use crate::ui::click_control;
use gpui::{TestAppContext, VisualTestContext};
use u_forge_core::{
    Edge, EdgeEdit, EdgeKey, EdgeType, KnowledgeGraph, ObjectBuilder, SchemaIngestion,
    queue::CancellationToken,
};
use u_forge_graph_view::build_snapshot;

fn open<'a>(
    cx: &'a mut TestAppContext,
    dir: &std::path::Path,
    graph: Arc<KnowledgeGraph>,
) -> (Entity<NodePanel>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        UiTheme::init(cx);
        cx.bind_keys(crate::actions::action_key_bindings(cx));
    });
    let snapshot = Arc::new(RwLock::new(build_snapshot(&graph).unwrap()));
    let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
    let panel = cx.new(|cx| NodePanel::new(snapshot, selection, graph, dir, cx));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(panel.clone(), window, cx));
    cx.simulate_resize(gpui::size(px(360.), px(900.)));
    cx.run_until_parked();
    (panel, cx)
}

fn refresh(panel: &Entity<NodePanel>, cx: &mut VisualTestContext) {
    panel.update(cx, |panel, cx| {
        let snapshot = build_snapshot(&panel.graph).unwrap();
        let sections = NodePanel::build_groups(&snapshot);
        *panel.snapshot.write() = snapshot;
        panel.refresh_groups(sections, cx);
    });
    cx.run_until_parked();
}

fn items(panel: &Entity<NodePanel>, cx: &mut VisualTestContext) -> Vec<(String, usize)> {
    panel.read_with(cx, |panel, _| {
        panel
            .visible_rows
            .iter()
            .filter_map(|row| match row {
                WorldRow::Item { name, depth, .. } => Some((name.clone(), *depth)),
                _ => None,
            })
            .collect()
    })
}

fn click_occurrence(cx: &mut VisualTestContext, label: &str, nth: usize) {
    let point = cx.update(|window, _| {
        let mut rows = gpui::base::test_support::snapshots(window)
            .into_iter()
            .filter(|el| el.label() == Some(label))
            .collect::<Vec<_>>();
        rows.sort_by_key(|el| el.bounds().origin.y);
        rows[nth].bounds().center()
    });
    cx.simulate_click(point, gpui::Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn branches_follow_saved_edits_local_members_and_duplicate_towns(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    universe_fixture::seed(&graph).unwrap();
    let nodes = graph.display_rows().unwrap().objects;
    let id = |name: &str| nodes.iter().find(|n| n.name == name).unwrap().id;
    let port = id("Port Rill");
    let reed = id("Reed County");
    let salt = id("Salt County");
    let (panel, cx) = open(cx, dir.path(), graph.clone());
    let selection = panel.read_with(cx, |p, _| p.selection.clone());
    let assert_indented = |cx: &mut VisualTestContext, heading: &str, branch: &str| {
        cx.update(|window, _| {
            let controls = gpui::base::test_support::snapshots(window);
            let left = |label| {
                controls
                    .iter()
                    .find(|el| el.role() == Some(gpui::Role::Button) && el.label() == Some(label))
                    .unwrap()
                    .bounds()
                    .origin
                    .x
            };
            assert!(
                left(branch) > left(heading),
                "{branch} must sit inside {heading}"
            );
        });
    };
    assert_indented(cx, "rule (2)", "Collapse True AI");
    let before = items(&panel, cx);
    assert_eq!(
        &before[4..],
        &[
            ("Free City of Orra".into(), 0),
            ("Kingdom of Aster".into(), 0),
            ("Reed County".into(), 1),
            ("Port Rill".into(), 2),
            ("Salt County".into(), 1),
            ("True AI".into(), 0),
            ("Autonomy".into(), 1),
        ]
    );
    click_control(cx, "Collapse Reed County");
    assert_eq!(selection.read_with(cx, |s, _| s.selected_node_id), None);
    assert!(
        !items(&panel, cx)
            .iter()
            .any(|(name, _)| name == "Port Rill")
    );
    assert!(
        panel.read_with(cx, |p, _| p.snapshot.read().id_to_idx.contains_key(&port)
            && p.visibility.visible(port))
    );
    click_control(cx, "Expand Reed County");
    assert_eq!(items(&panel, cx), before);
    let mut edit = graph.begin_patch(port).unwrap();
    edit.edges.push(EdgeEdit::Remove(EdgeKey::plain(
        port,
        reed,
        EdgeType::new("within"),
    )));
    edit.edges.push(EdgeEdit::Put(Edge::new(
        port,
        salt,
        EdgeType::new("within"),
    )));
    graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
    refresh(&panel, cx);
    let mut moved = before;
    moved.swap(7, 8);
    assert_eq!(items(&panel, cx), moved);
    click_control(cx, "Groups");
    assert_indented(cx, "Default: rule (2)", "Collapse True AI in Default");
    click_control(cx, "New group name");
    cx.simulate_input("Coastal patrol");
    click_control(cx, "Create group");
    for name in ["Port Rill", "Salt County"] {
        click_control(cx, &format!("Move {name} to group"));
        click_control(cx, "Coastal patrol");
    }
    assert_eq!(
        &items(&panel, cx)[..2],
        &[("Salt County".into(), 0), ("Port Rill".into(), 1)]
    );
    click_control(cx, "Move Salt County to group");
    click_control(cx, "Default");
    assert_eq!(items(&panel, cx)[0], ("Port Rill".into(), 0));
    click_control(cx, "Groups");
    let twin = ObjectBuilder::custom("place".into(), "Port Rill".into())
        .add_to_graph(&graph)
        .unwrap();
    graph.connect_objects_str(twin, reed, "within").unwrap();
    refresh(&panel, cx);
    let mut deletes = cx.events::<DeleteNodeRequest, _>(&panel);
    click_occurrence(cx, "Port Rill", 1);
    assert_eq!(
        selection.read_with(cx, |s, _| s.selected_node_id),
        Some(port)
    );
    cx.simulate_keystrokes("up up enter delete");
    cx.run_until_parked();
    assert_eq!(
        selection.read_with(cx, |s, _| s.selected_node_id),
        Some(twin)
    );
    assert_eq!(deletes.try_recv().unwrap().0, twin);
    click_occurrence(cx, "Delete Port Rill", 1);
    assert_eq!(deletes.try_recv().unwrap().0, port);
}

#[gpui::test]
fn affiliations_cross_groups_and_follow_renames_and_removals(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    universe_fixture::seed(&graph).unwrap();
    let nodes = graph.display_rows().unwrap().objects;
    let id = |name: &str| nodes.iter().find(|n| n.name == name).unwrap().id;
    let mara = id("Mara");
    let watch = id("Harbor Watch");
    let guild = id("River Guild");
    graph.connect_objects_str(watch, guild, "within").unwrap();
    let (panel, cx) = open(cx, dir.path(), graph.clone());
    let selection = panel.read_with(cx, |p, _| p.selection.clone());
    for nth in 0..2 {
        selection.update(cx, |s, cx| s.clear(cx));
        click_occurrence(cx, "Mara", nth);
        assert_eq!(
            selection.read_with(cx, |s, _| s.selected_node_id),
            Some(mara)
        );
    }
    assert_eq!(
        &items(&panel, cx)[2..4],
        &[("River Guild".into(), 0), ("Harbor Watch".into(), 1)]
    );
    click_control(cx, "actor: Harbor Watch (1)");
    assert_eq!(
        items(&panel, cx)
            .iter()
            .filter(|(name, _)| name == "Mara")
            .count(),
        1
    );
    click_control(cx, "Groups");
    click_control(cx, "New group name");
    cx.simulate_input("Coastal patrol");
    click_control(cx, "Create group");
    let mut deletes = cx.events::<DeleteNodeRequest, _>(&panel);
    click_occurrence(cx, "Delete Mara", 1);
    assert_eq!(deletes.try_recv().unwrap().0, mara);
    click_occurrence(cx, "Move Mara to group", 1);
    click_control(cx, "Coastal patrol");
    let occurrences = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |p, _| {
            assert_eq!(p.visibility.groups.group(mara), "Coastal patrol");
            assert_eq!(p.visibility.groups.group(guild), "Default");
            p.visible_rows
                .iter()
                .filter_map(|row| match row {
                    WorldRow::Item {
                        node_id, faction, ..
                    } if *node_id == mara => Some(*faction),
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(occurrences(cx), [Some(watch), Some(guild)]);
    panel.update(cx, |p, cx| {
        p.set_nesting(false);
        cx.notify();
    });
    assert_eq!(occurrences(cx), [None]);
    cx.run_until_parked();
    click_control(cx, "Delete Mara");
    assert_eq!(deletes.try_recv().unwrap().0, mara);
    assert!(items(&panel, cx).iter().all(|(_, depth)| *depth == 0));
    panel.update(cx, |p, cx| {
        p.set_nesting(true);
        cx.notify();
    });
    cx.run_until_parked();
    click_occurrence(cx, "Mara", 1);
    let mut rename = graph.begin_patch(guild).unwrap();
    rename.node.name = "Aster Ferrymen".into();
    graph
        .commit_edit(&rename, &CancellationToken::new())
        .unwrap();
    panel.update(cx, |p, cx| {
        let ids = HashSet::from([guild]);
        assert!(p.snapshot.write().refresh_node_metadata(&graph, &ids).unwrap());
        p.refresh_metadata(&ids, cx);
        assert!(matches!(p.visible_rows[p.cursor_index.unwrap()], WorldRow::Item { faction: Some(id), .. } if id == guild));
    });
    assert_eq!(occurrences(cx), [Some(guild), Some(watch)]);
    for faction in [watch, guild] {
        let mut patch = graph.begin_patch(mara).unwrap();
        patch.edges.push(EdgeEdit::Remove(EdgeKey::plain(
            mara,
            faction,
            EdgeType::new("member_of"),
        )));
        graph
            .commit_edit(&patch, &CancellationToken::new())
            .unwrap();
        refresh(&panel, cx);
        assert_eq!(occurrences(cx), [(faction == watch).then_some(guild)]);
    }
    click_control(cx, "Coastal patrol: actor: Unaffiliated (1)");
    assert!(occurrences(cx).is_empty());
}

#[gpui::test]
fn active_custom_directions_ignore_display_text_and_recover_cycles(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let rules = tempfile::tempdir().unwrap();
    let source = serde_json::json!({"name":"add_domain", "properties":{}, "edgeRules":{
        "governs":{"endpoints":[{"targetType":"domain"}],"parentDirection":"source"},
        "part_of":{"endpoints":[{"targetType":"domain"}],"parentDirection":"target"},
        "supplies":{"endpoints":[{"targetType":"domain"}],"cardinality":"one","inverseLabel":"contains"}
    }});
    std::fs::write(rules.path().join("domain.json"), source.to_string()).unwrap();
    let schema = SchemaIngestion::load_import_directory(rules.path()).unwrap();
    graph
        .activate_schemas(
            &graph.preview_imported_schemas(schema).unwrap(),
            &CancellationToken::new(),
        )
        .unwrap();
    let add = |name: &str| {
        ObjectBuilder::custom("domain".into(), name.into())
            .add_to_graph(&graph)
            .unwrap()
    };
    let coast = add("West Coast");
    let bay = add("Moon Bay");
    let port = add("Bellport");
    let mill = add("Old Mill");
    graph.connect_objects_str(coast, bay, "governs").unwrap();
    graph.connect_objects_str(port, bay, "part_of").unwrap();
    graph.connect_objects_str(mill, port, "supplies").unwrap();
    let (panel, cx) = open(cx, dir.path(), graph.clone());
    assert_eq!(
        items(&panel, cx),
        [
            ("Old Mill".into(), 0),
            ("West Coast".into(), 0),
            ("Moon Bay".into(), 1),
            ("Bellport".into(), 2)
        ]
    );
    graph.connect_objects_str(coast, port, "part_of").unwrap();
    refresh(&panel, cx);
    assert_eq!(
        items(&panel, cx),
        [
            ("Bellport".into(), 0),
            ("West Coast".into(), 1),
            ("Moon Bay".into(), 2),
            ("Old Mill".into(), 0)
        ]
    );
    click_control(cx, "Collapse Bellport");
    assert_eq!(
        items(&panel, cx),
        [("Bellport".into(), 0), ("Old Mill".into(), 0)]
    );
    click_control(cx, "Expand Bellport");
    assert_eq!(items(&panel, cx).len(), 4);

    // A deep branch still has a distinct level and an actionable leaf.
    let mut parent = bay;
    for name in [
        "Outer Islands",
        "Gannet Isle",
        "Lantern Point",
        "Fog Tower",
        "Bell Room",
    ] {
        let child = add(name);
        graph.connect_objects_str(child, parent, "part_of").unwrap();
        parent = child;
    }
    refresh(&panel, cx);
    click_control(cx, "Level 8: Bell Room");
    assert_eq!(
        panel.read_with(cx, |p, cx| p.selection.read(cx).selected_node_id),
        Some(parent)
    );
    click_control(cx, "Collapse Fog Tower");
    assert!(
        !items(&panel, cx)
            .iter()
            .any(|(name, _)| name == "Bell Room")
    );
}
