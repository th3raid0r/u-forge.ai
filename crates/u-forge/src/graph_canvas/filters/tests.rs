use super::*;
use crate::ui::click_control;
use u_forge_core::{EdgeType, ObjectBuilder};
use u_forge_graph_view::build_snapshot;

#[gpui::test]
fn filter_hide_restore_fit_drag_and_save_all(cx: &mut gpui::TestAppContext) {
    cx.update(crate::UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let add = |kind: &str, name: &str| {
        ObjectBuilder::custom(kind.into(), name.into())
            .add_to_graph(&graph)
            .unwrap()
    };
    let guild = add("faction", "The Ferrymen");
    let mara = add("actor", "Mara");
    let pier = add("place", "Salt Pier");
    let tide = add("omen", "The Red Tide");
    for (from, to, kind) in [
        (mara, guild, "member_of"),
        (guild, pier, "owns"),
        (mara, pier, "guards"),
    ] {
        graph
            .connect_objects(from, to, EdgeType::new(kind))
            .unwrap();
    }
    // The only omen is far outside the viewport; the faction is visible.
    graph
        .save_layout(&[
            (guild, -100., 0.),
            (mara, 0., 0.),
            (pier, 90., 0.),
            (tide, 5000., 0.),
        ])
        .unwrap();
    let initial = graph.load_layout().unwrap();
    let snapshot = Arc::new(RwLock::new(build_snapshot(&graph).unwrap()));
    let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
    let canvas = cx.new(|cx| {
        GraphCanvas::new(
            snapshot.clone(),
            graph.clone(),
            selection.clone(),
            cx.new(|_| Default::default()),
            cx,
        )
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(canvas.clone(), window, cx));
    cx.simulate_resize(size(px(960.), px(720.)));
    cx.run_until_parked();
    let state = |cx: &mut gpui::VisualTestContext| {
        canvas.read_with(cx, |c, _| {
            let view = c.displayed().read();
            (view.nodes.len(), view.edge_types.clone())
        })
    };
    let checked = |cx: &mut gpui::VisualTestContext, name: &str| {
        cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .into_iter()
                .find(|el| el.label() == Some(name))
                .and_then(|el| el.checked())
        })
    };
    click_control(cx, "Graph type filters");
    assert_eq!(checked(cx, "Nodes: omen"), Some(true));
    click_control(cx, "Nodes: faction");
    assert_eq!(state(cx), (3, vec!["guards".into()]));
    click_control(cx, "Links: member_of");
    click_control(cx, "Nodes: faction");
    assert_eq!(state(cx), (4, vec!["guards".into(), "owns".into()]));
    assert_eq!(checked(cx, "Links: member_of"), Some(false));
    click_control(cx, "Links: None");
    assert_eq!(state(cx), (4, vec![]));
    click_control(cx, "Nodes: None");
    assert_eq!(state(cx), (0, vec![]));
    click_control(cx, "Graph type filters");
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: All");
    assert_eq!(state(cx), (0, vec![]));
    click_control(cx, "Nodes: All");
    assert_eq!(state(cx), (4, snapshot.read().edge_types.clone()));
    assert_eq!(graph.load_layout().unwrap(), initial);

    click_control(cx, "Nodes: faction");
    click_control(cx, "Nodes: omen");
    let center = canvas.read_with(cx, |c, _| c.canvas_bounds.get().center());
    let mods = gpui::Modifiers::default();
    cx.simulate_click(center - point(px(100.), px(0.)), mods);
    cx.run_until_parked();
    assert_eq!(selection.read_with(cx, |s, _| s.selected_node_id), None);
    let end = center + point(px(30.), px(20.));
    cx.simulate_mouse_down(center, MouseButton::Left, mods);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), mods);
    // A metadata-only notification does not replace the shared snapshot.
    // Preserve the transient position in the filtered view until release.
    canvas.update(cx, |c, cx| c.refresh_viewpoint(&graph, cx));
    cx.run_until_parked();
    cx.simulate_mouse_up(end, MouseButton::Left, mods);
    cx.run_until_parked();
    assert_eq!(
        selection.read_with(cx, |s, _| s.selected_node_id),
        Some(mara)
    );
    let mut expected = initial;
    expected.insert(mara, (30., 20.));
    assert_eq!(graph.load_layout().unwrap(), expected);
    canvas.update(cx, |c, cx| {
        c.fit_graph(cx);
        assert_eq!(c.camera, Vec2::new(60., 10.));
        c.save_layout();
    });
    click_control(cx, "Nodes: All");
    assert_eq!(
        canvas.read_with(cx, |c, _| c.displayed_position(mara)),
        Some(Vec2::new(30., 20.))
    );
    let reopened = KnowledgeGraph::new(dir.path()).unwrap();
    assert_eq!(reopened.load_layout().unwrap(), expected);
    assert_eq!(build_snapshot(&reopened).unwrap().edges.len(), 3);

    // Removing the last instance drops even disabled options. Their next
    // appearance is enabled, without reviving unrelated hidden types.
    click_control(cx, "Nodes: faction");
    click_control(cx, "Links: member_of");
    click_control(cx, "Nodes: omen");
    let refresh = |cx: &mut gpui::VisualTestContext| {
        *snapshot.write() = build_snapshot(&graph).unwrap();
        canvas.update(cx, |c, cx| c.refresh_viewpoint(&graph, cx));
        cx.run_until_parked();
    };
    graph.delete_object(guild).unwrap();
    refresh(cx);
    assert_eq!(checked(cx, "Nodes: faction"), None);
    assert_eq!(checked(cx, "Links: member_of"), None);
    let watch = add("faction", "The Pier Watch");
    graph
        .connect_objects(mara, watch, EdgeType::new("member_of"))
        .unwrap();
    refresh(cx);
    assert_eq!(checked(cx, "Nodes: faction"), Some(true));
    assert_eq!(checked(cx, "Links: member_of"), Some(true));
    assert_eq!(checked(cx, "Nodes: omen"), Some(false));
}
