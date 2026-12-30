use super::*;
use crate::node_panel::{GroupVisibility, NodePanel};
use crate::ui::click_control;
use u_forge_core::{EdgeType, ObjectBuilder};
use u_forge_graph_view::build_snapshot;

fn open_canvas(
    graph: Arc<KnowledgeGraph>,
    cx: &mut gpui::TestAppContext,
) -> (Entity<GraphCanvas>, &mut gpui::VisualTestContext) {
    cx.update(crate::UiTheme::init);
    let snapshot = Arc::new(RwLock::new(build_snapshot(&graph).unwrap()));
    let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
    let canvas = cx.new(|cx| {
        GraphCanvas::new(
            snapshot,
            graph,
            selection,
            cx.new(|_| Default::default()),
            cx,
        )
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(canvas.clone(), window, cx));
    cx.simulate_resize(size(px(960.), px(720.)));
    cx.run_until_parked();
    (canvas, cx)
}

fn add(graph: &KnowledgeGraph, kind: &str, name: &str) -> ObjectId {
    ObjectBuilder::custom(kind.into(), name.into())
        .add_to_graph(graph)
        .unwrap()
}

// Exercise the same layout switch and write paths without offering a mock in the menu.
const TEMPORARY: layout::Layout = layout::Layout {
    name: "Temporary",
    draggable: true,
    arrange: Some(|view| {
        for index in 0..view.nodes.len() {
            let position = view.nodes[index].position + Vec2::new(0., 80.);
            view.move_node(index, position);
        }
    }),
};

fn open_group_workspace<'a>(
    graph: Arc<KnowledgeGraph>,
    directory: &std::path::Path,
    cx: &'a mut gpui::TestAppContext,
) -> (
    Entity<NodePanel>,
    Entity<GraphCanvas>,
    &'a mut gpui::VisualTestContext,
) {
    struct Workspace(Entity<NodePanel>, Entity<GraphCanvas>);
    impl Render for Workspace {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .child(div().w(px(290.)).flex_none().child(self.0.clone()))
                .child(div().flex_1().child(self.1.clone()))
        }
    }

    cx.update(crate::UiTheme::init);
    let snapshot = Arc::new(RwLock::new(build_snapshot(&graph).unwrap()));
    let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
    let panel = cx.new(|cx| {
        NodePanel::new(
            snapshot.clone(),
            selection.clone(),
            graph.clone(),
            directory,
            cx,
        )
    });
    let canvas = cx.new(|cx| {
        cx.subscribe(
            &panel,
            |canvas: &mut GraphCanvas, _, groups: &GroupVisibility, cx| {
                canvas.set_groups(groups.clone(), cx);
            },
        )
        .detach();
        GraphCanvas::new(
            snapshot.clone(),
            graph.clone(),
            selection.clone(),
            cx.new(|_| Default::default()),
            cx,
        )
    });
    let workspace = cx.new(|_| Workspace(panel.clone(), canvas.clone()));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(workspace, window, cx));
    cx.simulate_resize(size(px(1200.), px(740.)));
    (panel, canvas, cx)
}

fn filtered_isolate(
    cx: &mut gpui::TestAppContext,
) -> (
    tempfile::TempDir,
    Entity<GraphCanvas>,
    &mut gpui::VisualTestContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let mara = add(&graph, "actor", "Mara");
    let landing = add(&graph, "place", "Salt Landing");
    graph.connect_objects_str(mara, landing, "guards").unwrap();
    graph
        .save_layout(&[(mara, 0., 0.), (landing, 100., 0.)])
        .unwrap();
    let (canvas, cx) = open_canvas(graph, cx);
    click_control(cx, "Graph type filters");
    click_control(cx, "Nodes: place");
    (dir, canvas, cx)
}

fn pan_isolate(
    canvas: &Entity<GraphCanvas>,
    center: Point<Pixels>,
    cx: &mut gpui::VisualTestContext,
) {
    canvas.update(cx, |c, cx| {
        let pan = c.canvas_bounds.get().center() - center;
        c.camera = Vec2::new(pan.x.into(), pan.y.into());
        cx.notify();
    });
    cx.run_until_parked();
}

fn mara_badge(cx: &mut gpui::VisualTestContext) -> Bounds<Pixels> {
    cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .find(|el| el.label() == Some("Mara: 1 connection hidden by node filters"))
            .unwrap()
            .bounds()
    })
}

#[gpui::test]
fn badge_follows_the_open_and_closed_filter_panel(cx: &mut gpui::TestAppContext) {
    let (_dir, canvas, cx) = filtered_isolate(cx);
    let panel = cx.debug_bounds("graph-filter-panel").unwrap();
    let center = point(panel.center().x, panel.bottom() + px(11.));
    pan_isolate(&canvas, center, cx);
    assert!(!mara_badge(cx).intersects(&panel));
    click_control(cx, "Graph type filters");
    assert!(mara_badge(cx).intersects(&panel), "space above Mara freed");
    click_control(cx, "Graph type filters");
    assert!(!mara_badge(cx).intersects(&panel));
}

#[gpui::test]
fn badge_clears_both_viewpoint_panel_sizes(cx: &mut gpui::TestAppContext) {
    let (_dir, canvas, cx) = filtered_isolate(cx);
    click_control(cx, "Graph type filters");
    for width in [960., 360.] {
        cx.simulate_resize(size(px(width), px(720.)));
        cx.run_until_parked();
        let panel = cx.debug_bounds("graph-viewpoint-panel").unwrap();
        let center = point(panel.center().x, panel.bottom() + px(10.));
        pan_isolate(&canvas, center, cx);
        assert!(!mara_badge(cx).intersects(&panel), "width {width}");
    }
}

#[gpui::test]
fn badge_clears_the_single_row_type_legend(cx: &mut gpui::TestAppContext) {
    let (_dir, canvas, cx) = filtered_isolate(cx);
    click_control(cx, "Graph type filters");
    let pane = canvas.read_with(cx, |c, _| c.canvas_bounds.get());
    // 160px wide, inset by 8px. Only the actor row remains.
    let left = pane.right() - px(168.);
    pan_isolate(&canvas, point(left - px(10.), pane.bottom() - px(19.)), cx);
    assert!(mara_badge(cx).right() <= left);
}

#[gpui::test]
fn hidden_connections_count_enabled_arrows_once_across_node_filters(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let ferry = add(&graph, "actor", "Ferrymaster");
    let landing = add(&graph, "place", "Salt Landing");
    let chief = add(&graph, "actor", "Harbor Chief");
    for (from, kind, to) in [
        (ferry, "works at", landing),
        (ferry, "inspects", landing),
        (ferry, "reports to", chief),
        (chief, "pays", ferry),
    ] {
        graph.connect_objects_str(from, to, kind).unwrap();
    }
    graph
        .save_layout(&[(ferry, 0., 0.), (landing, -170., 90.), (chief, 1200., 0.)])
        .unwrap();
    let (_, canvas, cx) = open_group_workspace(graph.clone(), dir.path(), cx);
    let check = |cx: &mut gpui::VisualTestContext, count| {
        cx.run_until_parked();
        cx.update(|window, _| {
            let badges: Vec<_> = gpui::base::test_support::snapshots(window)
                .into_iter()
                .filter(|el| {
                    el.label()
                        .is_some_and(|s| s.ends_with("hidden by node filters"))
                })
                .collect();
            if count == 0 {
                assert!(badges.is_empty(), "{badges:?}");
            } else {
                assert_eq!(badges.len(), 1);
                let expected = format!("Ferrymaster: {count} connections hidden by node filters");
                assert_eq!(badges[0].label(), Some(expected.as_str()));
                assert!(badges[0].visible());
            }
        });
    };
    // The chief is offscreen, not filtered.
    check(cx, 0);
    click_control(cx, "Edge labels");
    check(cx, 0);
    click_control(cx, "Groups");
    click_control(cx, "New group name");
    cx.simulate_input("Ferry strike");
    click_control(cx, "Create group");
    for name in ["Salt Landing", "Harbor Chief"] {
        click_control(cx, &format!("Move {name} to group"));
        click_control(cx, "Ferry strike");
    }
    click_control(cx, "Hide Ferry strike on graph");
    check(cx, 4);
    click_control(cx, "Graph type filters");
    click_control(cx, "Nodes: place");
    check(cx, 4);
    click_control(cx, "Show Ferry strike on graph");
    check(cx, 2);
    click_control(cx, "Nodes: place");
    check(cx, 0);
    click_control(cx, "Links: pays");
    check(cx, 0);
    click_control(cx, "Hide Ferry strike on graph");
    check(cx, 3);
    click_control(cx, "Links: pays");
    click_control(cx, "Move Harbor Chief to group");
    click_control(cx, "Default");
    check(cx, 2);
    graph.connect_objects_str(ferry, landing, "owns").unwrap();
    canvas.update(cx, |c, cx| {
        *c.snapshot.write() = build_snapshot(&graph).unwrap();
        c.refresh_viewpoint(&graph, cx);
        c.select_layout(layout::CIRCLE, cx);
        c.zoom = 0.2;
    });
    check(cx, 3);
}

#[gpui::test]
fn universe_groups_filter_geometry_not_custom_or_viewpoint(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let schema = super::super::viewpoint_fixture::starter_schema().unwrap();
    graph
        .activate_schemas(
            &graph.preview_imported_schemas(schema).unwrap(),
            &u_forge_core::queue::CancellationToken::new(),
        )
        .unwrap();
    let mara = add(&graph, "actor", "Mara");
    let landing = add(&graph, "place", "Salt Pier");
    let shrine = add(&graph, "place", "Flood Shrine");
    graph
        .connect_objects(mara, landing, EdgeType::new("located_at"))
        .unwrap();
    graph
        .connect_objects(landing, shrine, EdgeType::new("connects_to"))
        .unwrap();
    graph
        .save_layout(&[(mara, 0., 0.), (landing, -2200., 0.), (shrine, 100., 0.)])
        .unwrap();
    let saved = graph.load_layout().unwrap();
    let (_, canvas, cx) = open_group_workspace(graph.clone(), dir.path(), cx);
    let selection = canvas.read_with(cx, |c, _| c.selection.clone());
    canvas.update(cx, |c, cx| c.pin_actor(mara, cx));
    cx.run_until_parked();
    let (center, lens) = canvas.read_with(cx, |c, _| {
        (c.canvas_bounds.get().center(), c.lens.view.clone().unwrap())
    });
    click_control(cx, "Groups");
    click_control(cx, "New group name");
    cx.simulate_input("Ferry strike");
    click_control(cx, "Create group");
    for name in ["Mara", "Salt Pier"] {
        click_control(cx, &format!("Move {name} to group"));
        click_control(cx, "Ferry strike");
    }
    click_control(cx, "Hide Ferry strike on graph");
    cx.simulate_click(center, gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(selection.read_with(cx, |s, _| s.selected_node_id), None);
    canvas.update(cx, |c, cx| {
        assert!(Arc::ptr_eq(&lens, c.lens.view.as_ref().unwrap()));
        c.fit_graph(cx);
        assert_eq!(c.camera, Vec2::new(100., 0.));
        c.select_layout(layout::CIRCLE, cx);
        assert!(Arc::ptr_eq(&lens, c.lens.view.as_ref().unwrap()));
        let view = c.displayed().read();
        assert_eq!(view.nodes.len(), 1);
        assert_eq!(view.nodes[0].id, shrine);
        assert_eq!(view.nodes[0].position, Vec2::ZERO);
        assert!(view.edges.is_empty());
        assert_eq!(view.connections, [0]);
    });
    // Restoring a group after fitting one node must not strand the ring offscreen.
    click_control(cx, "Show Ferry strike on graph");
    canvas.read_with(cx, |c, _| {
        let (size, _) = c.canvas_metrics();
        let (min, max) = c.viewport(size).unwrap().world_rect();
        assert_eq!(c.displayed().read().nodes_in_viewport(min, max).len(), 3);
    });
    click_control(cx, "Hide Ferry strike on graph");
    click_control(cx, "Hide Default on graph");
    canvas.update(cx, |c, cx| {
        c.select_layout(layout::CUSTOM, cx);
        assert!(c.displayed().read().nodes.is_empty());
    });
    click_control(cx, "Show Default on graph");
    click_control(cx, "Graph type filters");
    click_control(cx, "Nodes: actor");
    click_control(cx, "Links: connects_to");
    click_control(cx, "Show Ferry strike on graph");
    canvas.read_with(cx, |c, _| {
        let view = c.displayed().read();
        assert_eq!(view.nodes.len(), 2);
        assert!(!view.id_to_idx.contains_key(&mara));
    });
    click_control(cx, "Nodes: actor");
    canvas.read_with(cx, |c, _| {
        assert_eq!(c.displayed().read().edge_types, ["located_at"])
    });
    click_control(cx, "Move Mara to group");
    click_control(cx, "Default");
    click_control(cx, "Hide Ferry strike on graph");

    // A new arrival at the hidden landing must not be placed beside it.
    let crew = add(&graph, "faction", "Unpaid Crew");
    graph
        .connect_objects(crew, landing, EdgeType::new("located_at"))
        .unwrap();
    canvas.update(cx, |c, _| {
        let mut fresh = build_snapshot(&graph).unwrap();
        c.reconcile_snapshot_refresh(&mut fresh);
        *c.snapshot.write() = fresh;
        c.refresh_filters();
        assert!(c.displayed_position(crew).unwrap().length() < 1000.);
        assert!(c.displayed_position(mara).is_some());
        assert!(c.displayed_position(landing).is_none());
        assert!(Arc::ptr_eq(&lens, c.lens.view.as_ref().unwrap()));
    });
    assert_eq!(graph.load_layout().unwrap(), saved);
}

#[gpui::test]
fn first_reveal_by_move_ignores_hidden_default_anchor(cx: &mut gpui::TestAppContext) {
    check_first_reveal(cx, true);
}

#[gpui::test]
fn first_reveal_by_eye_ignores_hidden_neighbour(cx: &mut gpui::TestAppContext) {
    check_first_reveal(cx, false);
}

fn check_first_reveal(cx: &mut gpui::TestAppContext, move_to_strike: bool) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let pier = add(&graph, "place", "Salt Pier");
    let shrine = add(&graph, "place", "Flood Shrine");
    let (near, far) = if move_to_strike {
        (pier, shrine)
    } else {
        (shrine, pier)
    };
    graph
        .save_layout(&[(near, 0., 0.), (far, 9000., 0.)])
        .unwrap();
    let saved = graph.load_layout().unwrap();
    let (panel, canvas, cx) = open_group_workspace(graph.clone(), dir.path(), cx);
    click_control(cx, "Groups");
    click_control(cx, "New group name");
    cx.simulate_input("Ferry strike");
    click_control(cx, "Create group");
    click_control(cx, "Move Salt Pier to group");
    click_control(cx, "Ferry strike");
    click_control(cx, "Hide Default on graph");
    if !move_to_strike {
        click_control(cx, "Hide Ferry strike on graph");
    }

    let mara = add(&graph, "actor", "Mara");
    if !move_to_strike {
        graph
            .connect_objects(mara, pier, EdgeType::new("located_at"))
            .unwrap();
    }
    let mut fresh = build_snapshot(&graph).unwrap();
    let sections = NodePanel::build_groups(&fresh);
    canvas.update(cx, |c, cx| {
        c.reconcile_snapshot_refresh(&mut fresh);
        *c.snapshot.write() = fresh;
        c.refresh_viewpoint(&graph, cx);
        assert_eq!(c.displayed_position(mara), None);
    });
    panel.update(cx, |p, cx| p.refresh_groups(sections, cx));
    cx.run_until_parked();
    if move_to_strike {
        click_control(cx, "Move Mara to group");
        click_control(cx, "Ferry strike");
    } else {
        click_control(cx, "Show Default on graph");
    }
    let placed = canvas.update(cx, |c, cx| {
        c.fit_graph(cx);
        let position = c.displayed_position(mara).unwrap();
        assert!(position.length() < 1000., "placed at {position:?}");
        assert_eq!(c.camera, position * 0.5);
        let view = c.displayed().read();
        assert!(view.edges.is_empty());
        assert_eq!(view.node_at_position(Vec2::new(9000., 0.), 1.), None);
        for (id, point) in [(mara, position), (near, Vec2::ZERO)] {
            assert_eq!(view.node_at_position(point, 0.), Some(view.id_to_idx[&id]));
        }
        position
    });
    click_control(
        cx,
        if move_to_strike {
            "Show Default on graph"
        } else {
            "Show Ferry strike on graph"
        },
    );
    canvas.read_with(cx, |c, _| {
        assert_eq!(c.displayed_position(mara), Some(placed));
        assert_eq!(c.displayed_position(far), Some(Vec2::new(9000., 0.)));
    });
    assert_eq!(graph.load_layout().unwrap(), saved);
}

#[gpui::test]
fn edge_labels_follow_the_canvas_not_filters_or_layout(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let mara = add(&graph, "actor", "Mara");
    let guild = add(&graph, "faction", "The Ferrymen");
    graph
        .save_layout(&[(mara, -120., 0.), (guild, 120., 0.)])
        .unwrap();
    for kind in ["leads", "owes"] {
        graph
            .connect_objects(mara, guild, EdgeType::new(kind))
            .unwrap();
    }
    let (canvas, cx) = open_canvas(graph, cx);
    let checkbox = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .into_iter()
                .find(|el| el.label() == Some("Edge labels"))
                .unwrap()
        })
    };
    assert_eq!(checkbox(cx).role(), Some(gpui::Role::CheckBox));
    assert_eq!(checkbox(cx).checked(), Some(true));
    click_control(cx, "Edge labels");
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: owes");
    click_control(cx, "Graph type filters");
    canvas.update(cx, |c, cx| c.select_layout(layout::CIRCLE, cx));
    cx.run_until_parked();
    assert_eq!(checkbox(cx).checked(), Some(false));
    canvas.update(cx, |c, cx| c.select_layout(layout::CUSTOM, cx));
    cx.run_until_parked();
    cx.simulate_resize(size(px(360.), px(360.)));
    cx.run_until_parked();
    assert_eq!(checkbox(cx).checked(), Some(false));
    let before = canvas.read_with(cx, |c, _| (c.displayed().clone(), c.camera, c.zoom));
    click_control(cx, "Edge labels");
    assert_eq!(checkbox(cx).checked(), Some(true));
    canvas.read_with(cx, |c, _| {
        assert!(Arc::ptr_eq(&before.0, c.displayed()));
        assert_eq!((before.1, before.2), (c.camera, c.zoom));
        let snap = c.displayed().read();
        assert_eq!(snap.edge_types, ["leads"]);
        assert_eq!(
            snap.nodes[snap.id_to_idx[&mara]].position,
            Vec2::new(-120., 0.)
        );
    });
}

#[gpui::test]
fn circle_redistributes_the_cast_and_keeps_picks_on_the_ring(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let chair = add(&graph, "actor", "Chair Mara");
    let clerk = add(&graph, "actor", "Clerk Ivo");
    let newcomer = add(&graph, "actor", "Newcomer Linn");
    let east = add(&graph, "ward", "East Docks");
    let west = add(&graph, "ward", "West Quay");
    for (to, kind) in [(clerk, "appoints"), (east, "taxes"), (west, "taxes")] {
        graph.connect_objects_str(chair, to, kind).unwrap();
    }
    graph.save_layout(&[(chair, 900., 200.)]).unwrap();
    let saved = graph.load_layout().unwrap();
    let (canvas, cx) = open_canvas(graph.clone(), cx);
    let ring = |cx: &mut gpui::VisualTestContext, count| {
        canvas.read_with(cx, |c, _| {
            let view = c.displayed().read();
            assert_eq!(view.nodes.len(), count);
            let mut nodes: Vec<_> = view.nodes.iter().collect();
            nodes.sort_by_key(|node| node.id.0);
            let turn = Vec2::from_angle(std::f32::consts::TAU / count as f32);
            assert!(nodes[0].position.length() > 0.);
            for pair in nodes.windows(2) {
                let expected = turn.rotate(pair[0].position);
                assert!(expected.abs_diff_eq(pair[1].position, 0.001));
            }
            nodes.iter().map(|n| (n.id, n.position)).collect::<Vec<_>>()
        })
    };
    click_control(cx, "Layout: Custom");
    click_control(cx, "Circle");
    let full = ring(cx, 5);
    click_control(cx, "Graph type filters");
    click_control(cx, "Nodes: ward");
    let actors = ring(cx, 3);
    canvas.read_with(cx, |c, _| {
        let view = c.displayed().read();
        assert_eq!(view.hidden_connections[view.id_to_idx[&chair]], 2);
        assert_eq!(view.edges.len(), 1);
        let edge = &view.edges[0];
        assert_eq!(view.nodes[edge.source_idx].id, chair);
        assert_eq!(view.nodes[edge.target_idx].id, clerk);
    });
    click_control(cx, "Links: None");
    click_control(cx, "Graph type filters");
    assert_eq!(ring(cx, 3), actors);
    let start = canvas.update(cx, |c, cx| {
        assert!(c.displayed().read().edges.is_empty());
        c.fit_graph(cx);
        let (size, origin) = c.canvas_metrics();
        let position = c.displayed_position(newcomer).unwrap();
        let hit = origin + c.viewport(size).unwrap().world_to_screen(position);
        point(px(hit.x), px(hit.y))
    });
    cx.run_until_parked();
    let end = start + point(px(20.), px(10.));
    let mods = gpui::Modifiers::none();
    cx.simulate_mouse_down(start, MouseButton::Left, mods);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), mods);
    cx.simulate_mouse_up(end, MouseButton::Left, mods);
    cx.run_until_parked();
    canvas.read_with(cx, |c, cx| {
        assert_eq!(c.selection.read(cx).selected_node_id, Some(newcomer));
        c.save_layout();
    });
    assert_eq!(ring(cx, 3), actors);
    assert_eq!(graph.load_layout().unwrap(), saved);
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: All");
    click_control(cx, "Nodes: All");
    assert_eq!(ring(cx, 5), full);
    click_control(cx, "Nodes: actor");
    ring(cx, 2);
    click_control(cx, "Layout: Circle");
    click_control(cx, "Custom");
    click_control(cx, "Nodes: All");
    canvas.read_with(cx, |c, _| {
        assert_eq!(c.displayed_position(chair), Some(Vec2::new(900., 200.)));
    });
}

#[gpui::test]
fn grid_compacts_partial_rows_and_picks_every_visible_record(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let captain = add(&graph, "actor", "Captain Mara");
    let pilot = add(&graph, "actor", "Pilot Ivo");
    let lookout = add(&graph, "actor", "Lookout Alba");
    let eclipse = add(&graph, "event", "The Eclipse");
    graph.connect_objects_str(captain, pilot, "hires").unwrap();
    graph
        .connect_objects_str(captain, lookout, "hires")
        .unwrap();
    for port in [
        "Salt Pier",
        "West Quay",
        "Rill",
        "Long Key",
        "Flood Shrine",
        "Crow Rock",
        "Beacon Isle",
    ] {
        let place = add(&graph, "place", port);
        graph.connect_objects_str(pilot, place, "visits").unwrap();
    }
    graph.save_layout(&[(pilot, -810., 92.)]).unwrap();
    let saved = graph.load_layout().unwrap();
    let (canvas, cx) = open_canvas(graph.clone(), cx);
    // At the normal desktop pane size the first cell must clear Viewpoint.
    cx.simulate_resize(size(px(874.), px(612.)));
    cx.run_until_parked();
    let grid = |cx: &mut gpui::VisualTestContext, count: usize, columns: usize| {
        let (mut cells, viewport, origin) = canvas.read_with(cx, |c, _| {
            let (size, origin) = c.canvas_metrics();
            let view = c.displayed().read();
            let cells: Vec<_> = view.nodes.iter().map(|n| (n.id, n.position)).collect();
            (cells, c.viewport(size).unwrap(), origin)
        });
        cells.sort_by_key(|(id, _)| id.0);
        assert_eq!(cells.len(), count);
        let step = cells[1].1.x - cells[0].1.x;
        assert!(step > 0.);
        for (i, &(id, position)) in cells.iter().enumerate() {
            let offset = Vec2::new((i % columns) as f32, (i / columns) as f32);
            assert_eq!(position, cells[0].1 + offset * step);
            let hit = origin + viewport.world_to_screen(position);
            cx.simulate_click(point(px(hit.x), px(hit.y)), gpui::Modifiers::none());
            cx.run_until_parked();
            canvas.read_with(cx, |c, cx| {
                assert_eq!(c.selection.read(cx).selected_node_id, Some(id), "cell {i}");
            });
        }
        cells
    };
    click_control(cx, "Layout: Custom");
    click_control(cx, "Grid");
    let full = grid(cx, 11, 4);
    click_control(cx, "Graph type filters");
    click_control(cx, "Nodes: place");
    click_control(cx, "Graph type filters");
    let crew = grid(cx, 4, 2);
    canvas.read_with(cx, |c, _| {
        let view = c.displayed().read();
        assert_eq!(view.hidden_connections[view.id_to_idx[&pilot]], 7);
        assert_eq!(view.edges.len(), 2);
    });
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: None");
    click_control(cx, "Graph type filters");
    assert_eq!(grid(cx, 4, 2), crew);
    canvas.read_with(cx, |c, _| {
        assert!(c.displayed().read().edges.is_empty());
        c.save_layout();
    });
    click_control(cx, "Graph type filters");
    click_control(cx, "Nodes: actor");
    canvas.read_with(cx, |c, _| {
        assert_eq!(c.displayed_position(eclipse), Some(Vec2::ZERO));
    });
    click_control(cx, "Nodes: event");
    assert!(canvas.read_with(cx, |c, _| c.displayed().read().nodes.is_empty()));
    click_control(cx, "Nodes: All");
    click_control(cx, "Graph type filters");
    assert_eq!(grid(cx, 11, 4), full);
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: All");
    click_control(cx, "Graph type filters");
    assert_eq!(grid(cx, 11, 4), full);
    assert_eq!(
        KnowledgeGraph::open_existing(dir.path())
            .unwrap()
            .load_layout()
            .unwrap(),
        saved
    );
}

#[gpui::test]
fn concentric_ranks_only_visible_arrows_and_picks_the_new_hub(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let guild = add(&graph, "faction", "Ferrymen");
    let watch = add(&graph, "faction", "Harbor Watch");
    let storm = add(&graph, "event", "The Long Gale");
    let mara = add(&graph, "actor", "Mara");
    let ivo = add(&graph, "actor", "Ivo");
    let alba = add(&graph, "actor", "Alba");
    for member in [mara, ivo, alba] {
        graph
            .connect_objects_str(member, guild, "member_of")
            .unwrap();
    }
    for name in ["Salt Pier", "Crow Rock"] {
        let port = add(&graph, "place", name);
        graph.connect_objects_str(watch, port, "patrols").unwrap();
    }
    graph.save_layout(&[(guild, 810., -90.)]).unwrap();
    let saved = graph.load_layout().unwrap();
    let (_, canvas, cx) = open_group_workspace(graph, dir.path(), cx);
    let positions = |cx: &mut gpui::VisualTestContext, count| {
        canvas.read_with(cx, |c, _| {
            let view = c.displayed().read();
            let (size, _) = c.canvas_metrics();
            let (min, max) = c.viewport(size).unwrap().world_rect();
            assert_eq!(view.nodes.len(), count);
            assert_eq!(view.nodes_in_viewport(min, max).len(), count);
            for (i, node) in view.nodes.iter().enumerate() {
                assert_eq!(view.node_at_position(node.position, 1.), Some(i));
            }
            view.nodes
                .iter()
                .map(|n| (n.id, n.position))
                .collect::<std::collections::HashMap<_, _>>()
        })
    };
    click_control(cx, "Layout: Custom");
    click_control(cx, "Concentric");
    let full = positions(cx, 8);
    assert_eq!(full[&guild], Vec2::ZERO);
    assert!(full[&watch].length() < full[&mara].length());
    assert!(full[&mara].length() < full[&storm].length());
    assert!((full[&mara].length() - full[&ivo].length()).abs() < 0.001);

    click_control(cx, "Groups");
    click_control(cx, "New group name");
    cx.simulate_input("Night shift");
    click_control(cx, "Create group");
    for name in ["Mara", "Ivo"] {
        click_control(cx, &format!("Move {name} to group"));
        click_control(cx, "Night shift");
    }
    click_control(cx, "Hide Night shift on graph");
    assert_eq!(positions(cx, 6)[&watch], Vec2::ZERO);
    click_control(cx, "Show Night shift on graph");
    assert_eq!(positions(cx, 8), full);

    click_control(cx, "Edge labels");
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: member_of");
    click_control(cx, "Graph type filters");
    let hidden = positions(cx, 8);
    assert_eq!(hidden[&watch], Vec2::ZERO);
    assert!((hidden[&guild].length() - hidden[&storm].length()).abs() < 0.001);
    let hit = canvas.read_with(cx, |c, _| {
        let (size, origin) = c.canvas_metrics();
        origin + c.viewport(size).unwrap().world_to_screen(Vec2::ZERO)
    });
    cx.simulate_click(point(px(hit.x), px(hit.y)), gpui::Modifiers::none());
    cx.run_until_parked();
    canvas.read_with(cx, |c, cx| {
        assert!(!c.show_edge_labels);
        assert_eq!(c.selection.read(cx).selected_node_id, Some(watch));
        c.save_layout();
    });
    assert_eq!(positions(cx, 8), hidden);
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: None");
    let tied = positions(cx, 8);
    click_control(cx, "Links: All");
    assert_eq!(positions(cx, 8), full);
    click_control(cx, "Nodes: actor");
    assert_eq!(positions(cx, 5)[&watch], Vec2::ZERO);
    click_control(cx, "Nodes: place");
    click_control(cx, "Nodes: faction");
    assert_eq!(positions(cx, 1)[&storm], Vec2::ZERO);
    click_control(cx, "Nodes: All");
    click_control(cx, "Graph type filters");
    click_control(cx, "Layout: Concentric");
    click_control(cx, "Circle");
    assert_eq!(positions(cx, 8), tied);
    assert_eq!(
        KnowledgeGraph::open_existing(dir.path())
            .unwrap()
            .load_layout()
            .unwrap(),
        saved
    );
}

#[gpui::test]
fn hierarchy_tracks_filtered_orders_and_keeps_custom_on_reopen(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let captain = add(&graph, "actor", "Captain Mara");
    let dawn = add(&graph, "crew", "Dawn Watch");
    let dusk = add(&graph, "crew", "Dusk Watch");
    let office = add(&graph, "place", "Harbor Office");
    let tide = add(&graph, "event", "The Red Tide");
    let orders = [
        (captain, dawn, "directs"),
        (captain, dusk, "directs"),
        (dawn, dusk, "relieves"),
        (dawn, office, "reports"),
        (dusk, office, "reports"),
        (office, captain, "pays"),
    ];
    for (from, to, kind) in orders {
        graph.connect_objects_str(from, to, kind).unwrap();
    }
    graph
        .save_layout(&[(captain, 800., -50.), (office, -300., 95.)])
        .unwrap();
    let saved = graph.load_layout().unwrap();
    let (_, canvas, cx) = open_group_workspace(graph, dir.path(), cx);
    let positions =
        |cx: &mut gpui::VisualTestContext, count, links: &[(ObjectId, ObjectId, &str)]| {
            canvas.read_with(cx, |c, _| {
                let view = c.displayed().read();
                let (size, _) = c.canvas_metrics();
                let (min, max) = c.viewport(size).unwrap().world_rect();
                assert_eq!(view.nodes.len(), count);
                assert_eq!(view.nodes_in_viewport(min, max).len(), count);
                for (i, node) in view.nodes.iter().enumerate() {
                    assert_eq!(view.node_at_position(node.position, 1.), Some(i));
                }
                assert_eq!(view.edges.len(), links.len());
                for edge in &view.edges {
                    assert!(links.contains(&(
                        view.nodes[edge.source_idx].id,
                        view.nodes[edge.target_idx].id,
                        edge.edge_type.as_str(),
                    )));
                }
                view.nodes
                    .iter()
                    .map(|n| (n.id, n.position))
                    .collect::<std::collections::HashMap<_, _>>()
            })
        };

    click_control(cx, "Layout: Custom");
    click_control(cx, "Hierarchy");
    let full = positions(cx, 5, &orders);
    assert!(full[&captain].y < full[&dawn].y && full[&dawn].y < full[&office].y);
    assert_eq!(full[&dawn].y, full[&dusk].y);
    assert_ne!(full[&dawn].x, full[&dusk].x);
    assert!(full.contains_key(&tide));

    click_control(cx, "Groups");
    click_control(cx, "New group name");
    cx.simulate_input("Night shift");
    click_control(cx, "Create group");
    click_control(cx, "Move Dusk Watch to group");
    click_control(cx, "Night shift");
    click_control(cx, "Hide Night shift on graph");
    let cycle = positions(cx, 4, &[orders[0], orders[3], orders[5]]);
    assert!(!cycle.contains_key(&dusk));
    // The return link must not run through the remaining crew or vice versa.
    let a = cycle[&dawn] - cycle[&captain];
    let b = cycle[&office] - cycle[&captain];
    assert_ne!(a.perp_dot(b), 0.);
    click_control(cx, "Show Night shift on graph");
    assert_eq!(positions(cx, 5, &orders), full);

    click_control(cx, "Edge labels");
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: pays");
    assert_eq!(positions(cx, 5, &orders[..5]), full);
    click_control(cx, "Nodes: crew");
    let reduced = positions(cx, 3, &[]);
    assert_ne!(reduced[&office], full[&office]);
    click_control(cx, "Nodes: All");
    click_control(cx, "Graph type filters");
    assert_eq!(positions(cx, 5, &orders[..5]), full);

    let mods = gpui::Modifiers::none();
    let (start, camera, zoom) = canvas.read_with(cx, |c, _| {
        (c.canvas_bounds.get().center(), c.camera, c.zoom)
    });
    let end = start + point(px(25.), px(10.));
    cx.simulate_mouse_down(start, MouseButton::Left, mods);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), mods);
    cx.simulate_mouse_up(end, MouseButton::Left, mods);
    cx.run_until_parked();
    let hit = canvas.read_with(cx, |c, _| {
        let (size, origin) = c.canvas_metrics();
        let p = origin + c.viewport(size).unwrap().world_to_screen(full[&office]);
        point(px(p.x), px(p.y))
    });
    cx.simulate_event(ScrollEvent {
        position: hit,
        delta: ScrollDelta::Lines(point(0., 1.)),
        ..Default::default()
    });
    cx.run_until_parked();
    cx.simulate_click(hit, mods);
    cx.run_until_parked();
    canvas.update(cx, |c, cx| {
        assert_ne!(c.camera, camera);
        assert!(c.zoom > zoom);
        assert_eq!(c.selection.read(cx).selected_node_id, Some(office));
        assert!(!c.show_edge_labels);
        c.fit_graph(cx);
        c.save_layout();
    });
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: All");
    assert_eq!(positions(cx, 5, &orders), full);
    click_control(cx, "Graph type filters");
    click_control(cx, "Layout: Hierarchy");
    click_control(cx, "Custom");
    canvas.read_with(cx, |c, _| {
        assert_eq!(c.displayed_position(office), Some(Vec2::new(-300., 95.)));
    });
    assert_eq!(
        KnowledgeGraph::open_existing(dir.path())
            .unwrap()
            .load_layout()
            .unwrap(),
        saved
    );
}

#[gpui::test]
fn force_pins_survive_filtering_but_never_reach_custom(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let pier = add(&graph, "place", "Salt Pier");
    let pilot = add(&graph, "actor", "Tess");
    let crew = add(&graph, "faction", "Ferrymen");
    graph.connect_objects_str(pilot, pier, "guards").unwrap();
    graph.connect_objects_str(crew, pier, "leases").unwrap();
    graph
        .save_layout(&[(pier, 700., 20.), (pilot, -50., 10.)])
        .unwrap();
    let saved = graph.load_layout().unwrap();
    let (canvas, cx) = open_canvas(graph, cx);
    click_control(cx, "Layout: Custom");
    click_control(cx, "Force");
    let center = canvas.update(cx, |c, cx| {
        c.zoom = 1.;
        c.camera = Vec2::ZERO;
        cx.notify();
        c.canvas_bounds.get().center()
    });
    cx.run_until_parked();
    let mods = gpui::Modifiers::none();
    let pos = |cx: &mut gpui::VisualTestContext, id| {
        canvas.read_with(cx, |c, _| c.displayed_position(id).unwrap())
    };
    let screen = |v: Vec2| center + point(px(v.x), px(v.y));
    let settle = |cx: &mut gpui::VisualTestContext| {
        canvas.update(cx, |c, _| assert!((0..200).any(|_| !c.advance_force())));
    };
    let drag = |cx: &mut gpui::VisualTestContext, id, to| {
        let from = screen(pos(cx, id));
        cx.simulate_mouse_down(from, MouseButton::Left, mods);
        cx.simulate_mouse_move(screen(to), Some(MouseButton::Left), mods);
        assert!(pos(cx, id).abs_diff_eq(to, 0.01));
    };
    settle(cx);
    let west = Vec2::new(-350., 0.);
    drag(cx, pilot, west);
    cx.simulate_mouse_up(screen(west), MouseButton::Left, mods);
    settle(cx);
    let before = pos(cx, crew);
    let east = Vec2::new(380., 0.);
    drag(cx, pier, east);
    settle(cx); // still holding down the left button
    let pulled = pos(cx, crew);
    assert!(pulled.x > before.x + 100.);
    assert!(pos(cx, pilot).abs_diff_eq(west, 0.01));
    cx.simulate_mouse_up(screen(east), MouseButton::Left, mods);
    click_control(cx, "Edge labels");
    assert_eq!(pos(cx, crew), pulled);
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: leases");
    settle(cx);
    assert!(pos(cx, crew).length() < 40.);
    click_control(cx, "Nodes: place");
    click_control(cx, "Links: All");
    settle(cx);
    assert!(pos(cx, crew).length() < 40.);
    click_control(cx, "Nodes: All");
    click_control(cx, "Graph type filters");
    settle(cx);
    assert!(pos(cx, pier).abs_diff_eq(east, 0.01));
    assert!(pos(cx, crew).x > 150.);
    let moved = Vec2::new(280., 130.);
    drag(cx, pier, moved);
    cx.simulate_mouse_up(screen(moved), MouseButton::Left, mods);
    settle(cx);
    assert!(pos(cx, pier).abs_diff_eq(moved, 0.01));
    canvas.read_with(cx, |c, _| c.save_layout());
    cx.simulate_mouse_down(screen(moved), MouseButton::Right, mods);
    cx.simulate_mouse_up(screen(moved), MouseButton::Right, mods);
    settle(cx);
    assert!(pos(cx, pier).distance(moved) > 100.);
    assert!(pos(cx, pilot).abs_diff_eq(west, 0.01));
    click_control(cx, "Layout: Force");
    click_control(cx, "Grid");
    canvas.update(cx, |c, _| assert!(!c.advance_force()));
    click_control(cx, "Layout: Grid");
    click_control(cx, "Custom");
    assert_eq!(pos(cx, pier), Vec2::new(700., 20.));
    assert_eq!(
        KnowledgeGraph::open_existing(dir.path())
            .unwrap()
            .load_layout()
            .unwrap(),
        saved
    );
}

#[test]
fn force_ignores_display_only_item_links() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let link = super::super::viewpoint_fixture::anchored_only(&graph)?;
    graph.save_layout(&[(link.from, 500., 0.), (link.to, 0., 0.)])?;
    let mut view = build_snapshot(&graph)?;
    assert_eq!(view.item_links.len(), 1);
    let mut motion = u_forge_graph_view::ForceMotion::default();
    motion.wake();
    // The distant owner cannot pull the other one away from the origin.
    assert!(!motion.advance(&mut view, |id| id == link.from));
    assert_eq!(view.nodes[view.id_to_idx[&link.to]].position, Vec2::ZERO);
    Ok(())
}

#[gpui::test]
fn large_circle_fits_after_restore_and_zooms_around_a_pick(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    add(&graph, "actor", "Harbormaster");
    for i in 1..512 {
        add(&graph, "place", &format!("Berth {i}"));
    }
    let (canvas, cx) = open_canvas(graph, cx);
    let fitted = |cx: &mut gpui::VisualTestContext, count| {
        canvas.read_with(cx, |c, _| {
            let (size, _) = c.canvas_metrics();
            let (min, max) = c.viewport(size).unwrap().world_rect();
            let view = c.displayed().read();
            assert_eq!(view.nodes.len(), count);
            assert_eq!(view.nodes_in_viewport(min, max).len(), count);
            c.zoom
        })
    };
    click_control(cx, "Layout: Custom");
    click_control(cx, "Circle");
    let zoom = fitted(cx, 512);
    click_control(cx, "Graph type filters");
    click_control(cx, "Nodes: place");
    assert!(fitted(cx, 1) > zoom);
    click_control(cx, "Nodes: All");
    click_control(cx, "Graph type filters");
    let restored = fitted(cx, 512);

    let (id, mouse) = canvas.read_with(cx, |c, _| {
        let view = c.displayed().read();
        let right = view
            .nodes
            .iter()
            .max_by(|a, b| a.position.x.total_cmp(&b.position.x))
            .unwrap();
        let (size, origin) = c.canvas_metrics();
        let hit = origin + c.viewport(size).unwrap().world_to_screen(right.position);
        (right.id, point(px(hit.x), px(hit.y)))
    });
    // Back out from Fit, then zoom in far enough to crop the opposite rim.
    for (lines, scale) in [(-1., 0.9), (5., 1.35)] {
        cx.simulate_event(ScrollEvent {
            position: mouse,
            delta: ScrollDelta::Lines(point(0., lines)),
            ..Default::default()
        });
        cx.run_until_parked();
        let actual = canvas.read_with(cx, |c, _| c.zoom / restored);
        assert!((actual - scale).abs() < 0.001, "zoom ratio {actual}");
    }
    cx.simulate_click(mouse, gpui::Modifiers::none());
    cx.run_until_parked();
    canvas.read_with(cx, |c, cx| {
        assert_eq!(c.selection.read(cx).selected_node_id, Some(id));
    });
    canvas.update(cx, |c, cx| c.fit_graph(cx));
    fitted(cx, 512);
}

#[gpui::test]
fn returning_to_unfiltered_custom_during_a_temporary_drag_discards_it(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let pier = add(&graph, "place", "Salt Pier");
    graph.save_layout(&[(pier, -120., 50.)]).unwrap();
    let saved = graph.load_layout().unwrap();
    let (canvas, cx) = open_canvas(graph.clone(), cx);
    let center = canvas.update(cx, |c, cx| {
        c.select_layout(TEMPORARY, cx);
        c.canvas_bounds.get().center()
    });
    cx.run_until_parked();
    let end = center + point(px(60.), px(40.));
    let mods = gpui::Modifiers::none();
    cx.simulate_mouse_down(center, MouseButton::Left, mods);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), mods);
    canvas.update(cx, |c, cx| {
        assert!(c.moved_node);
        assert_eq!(c.dragging_node, Some(pier));
        c.select_layout(layout::CUSTOM, cx);
    });
    cx.simulate_mouse_up(end, MouseButton::Left, mods);
    cx.run_until_parked();
    canvas.read_with(cx, |c, _| {
        assert_eq!(c.displayed_position(pier), Some(Vec2::new(-120., 50.)));
        c.save_layout();
    });
    assert_eq!(graph.load_layout().unwrap(), saved);
}

#[gpui::test]
fn temporary_drags_and_save_all_never_replace_custom(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let mara = add(&graph, "actor", "Mara");
    let pier = add(&graph, "place", "Salt Pier");
    graph
        .save_layout(&[(mara, 0., 0.), (pier, -120., 50.)])
        .unwrap();
    let tide = add(&graph, "omen", "The Red Tide");
    let (canvas, cx) = open_canvas(graph.clone(), cx);
    let (center, generated) = canvas.read_with(cx, |c, _| {
        assert!(c.layout.is_custom());
        assert_eq!(c.displayed_position(mara), Some(Vec2::ZERO));
        assert_eq!(c.displayed_position(pier), Some(Vec2::new(-120., 50.)));
        (c.canvas_bounds.get().center(), c.displayed_position(tide))
    });
    let mods = gpui::Modifiers::none();
    let end = center + point(px(30.), px(20.));
    cx.simulate_mouse_down(center, MouseButton::Left, mods);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), mods);
    cx.simulate_mouse_up(end, MouseButton::Left, mods);
    cx.run_until_parked();
    let custom = graph.load_layout().unwrap();
    assert_eq!(custom.len(), 2);
    assert_eq!(custom[&mara], (30., 20.));
    assert_eq!(custom[&pier], (-120., 50.));

    canvas.update(cx, |c, cx| {
        c.select_layout(TEMPORARY, cx);
        // Keep the drag deterministic regardless of fit and the generated isolate.
        c.camera = Vec2::ZERO;
        c.zoom = 1.;
    });
    cx.run_until_parked();
    let start = center + point(px(30.), px(100.));
    cx.simulate_mouse_down(start, MouseButton::Left, mods);
    cx.simulate_mouse_move(center, Some(MouseButton::Left), mods);
    cx.simulate_mouse_up(center, MouseButton::Left, mods);
    cx.run_until_parked();
    assert_eq!(graph.load_layout().unwrap(), custom);
    canvas.read_with(cx, |c, _| {
        assert_eq!(c.displayed_position(mara), Some(Vec2::ZERO));
        assert_eq!(c.dragging_node, None);
        c.save_layout();
    });
    assert_eq!(graph.load_layout().unwrap(), custom);
    click_control(cx, "Graph type filters");
    click_control(cx, "Nodes: place");
    canvas.read_with(cx, |c, _| {
        assert_eq!(c.displayed_position(pier), None);
        assert_eq!(c.displayed_position(mara), Some(Vec2::new(30., 100.)));
        c.save_layout();
    });
    click_control(cx, "Layout: Temporary");
    click_control(cx, "Custom");
    canvas.read_with(cx, |c, _| {
        assert!(c.layout.is_custom());
        assert_eq!(c.displayed_position(pier), None);
        assert_eq!(c.displayed_position(mara), Some(Vec2::new(30., 20.)));
        assert_eq!(c.displayed_position(tide), generated);
    });
    click_control(cx, "Nodes: place");
    canvas.read_with(cx, |c, _| {
        assert_eq!(c.displayed_position(pier), Some(Vec2::new(-120., 50.)));
        assert_eq!(c.displayed_position(mara), Some(Vec2::new(30., 20.)));
    });
    let reopened = KnowledgeGraph::open_existing(dir.path()).unwrap();
    assert_eq!(reopened.load_layout().unwrap(), custom);
}

#[gpui::test]
fn save_active_renames_without_moving_a_filtered_neighbour(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let mara = add(&graph, "actor", "Mara");
    let ivo = add(&graph, "actor", "Ivo");
    graph
        .connect_objects(mara, ivo, EdgeType::new("owes"))
        .unwrap();
    let (canvas, cx) = open_canvas(graph.clone(), cx);
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: owes");
    let (right, left, start) = canvas.read_with(cx, |c, _| {
        let snap = c.displayed().read();
        let right = snap.nodes.iter().find(|n| n.position.x > 0.).unwrap();
        let left = snap.nodes.iter().find(|n| n.id != right.id).unwrap();
        let start =
            c.canvas_bounds.get().center() + point(px(right.position.x), px(right.position.y));
        (right.id, left.clone(), start)
    });
    let end = start + point(px(10.), px(5.));
    let mods = gpui::Modifiers::none();
    cx.simulate_mouse_down(start, MouseButton::Left, mods);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), mods);
    cx.simulate_mouse_up(end, MouseButton::Left, mods);
    cx.run_until_parked();
    let saved = graph.load_layout().unwrap();
    assert_eq!(saved.len(), 1);
    assert!(saved.contains_key(&right));

    canvas.update(cx, |c, cx| {
        let editor = cx.new(|cx| {
            crate::node_editor::NodeEditorPanel::new(
                c.snapshot.clone(),
                c.selection.clone(),
                graph.clone(),
                c.avatars.clone(),
                cx,
            )
        });
        editor.update(cx, |editor, cx| {
            editor.open_or_focus_tab(right, cx);
            let tab = &mut editor.tabs[0];
            tab.edited_values
                .insert("name".into(), "Captain Vale".into());
            tab.dirty = true;
            assert_eq!(editor.save_active_tab(cx).saved_ids, [right]);
        });
        assert!(
            c.snapshot
                .write()
                .refresh_node_metadata(&graph, &HashSet::from([right]))
                .unwrap()
        );
        c.refresh_viewpoint(&graph, cx);
        let view = c.displayed().read();
        assert_eq!(view.nodes[view.id_to_idx[&right]].name, "Captain Vale");
        assert_eq!(view.nodes[view.id_to_idx[&left.id]].position, left.position);
        assert_eq!(
            view.node_at_position(left.position, 0.),
            Some(view.id_to_idx[&left.id])
        );
    });
    assert_eq!(graph.load_layout().unwrap(), saved);
}

#[gpui::test]
fn save_all_with_one_isolate_hidden_keeps_both_pickable(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let north = add(&graph, "place", "North Bank");
    let south = add(&graph, "place", "South Bank");
    let mara = add(&graph, "actor", "Mara");
    let guild = add(&graph, "faction", "The Ferrymen");
    graph
        .save_layout(&[(north, 0., -200.), (south, 0., 200.)])
        .unwrap();
    let (canvas, cx) = open_canvas(graph.clone(), cx);
    let [a, b] = canvas.read_with(cx, |c, _| {
        [mara, guild].map(|id| c.displayed_position(id).unwrap())
    });
    let (hidden, check) = if a.x > 0. {
        (mara, "Nodes: actor")
    } else {
        (guild, "Nodes: faction")
    };
    let assert_pickable = |snap: &GraphSnapshot| {
        for (id, position) in [(mara, a), (guild, b)] {
            assert_eq!(
                snap.node_at_position(position, 0.),
                Some(snap.id_to_idx[&id])
            );
        }
    };
    click_control(cx, "Graph type filters");
    click_control(cx, check);
    assert_eq!(graph.load_layout().unwrap().len(), 2);
    canvas.read_with(cx, |c, _| c.save_layout());
    assert!(!graph.load_layout().unwrap().contains_key(&hidden));
    click_control(cx, check);
    canvas.read_with(cx, |c, _| {
        assert_pickable(&c.displayed().read());
        c.save_layout();
        assert_pickable(&c.displayed().read());
    });
    let reopened = KnowledgeGraph::new(dir.path()).unwrap();
    assert_eq!(reopened.load_layout().unwrap().len(), 4);
    assert_pickable(&build_snapshot(&reopened).unwrap());
}

#[gpui::test]
fn new_actor_stays_pickable_when_a_hidden_faction_returns(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let mara = add(&graph, "actor", "Mara");
    let ivo = add(&graph, "actor", "Ivo");
    let guild = add(&graph, "faction", "The Ferrymen");
    graph
        .save_layout(&[(mara, 0., -200.), (ivo, 0., 200.)])
        .unwrap();
    let anchors = graph.load_layout().unwrap();
    let (canvas, cx) = open_canvas(graph.clone(), cx);
    let guild_pos = canvas.read_with(cx, |c, _| c.displayed_position(guild).unwrap());
    click_control(cx, "Graph type filters");
    click_control(cx, "Nodes: faction");

    let alba = add(&graph, "actor", "Alba");
    let alba_pos = canvas.update(cx, |c, cx| {
        let mut fresh = build_snapshot(&graph).unwrap();
        c.reconcile_snapshot_refresh(&mut fresh);
        *c.snapshot.write() = fresh;
        c.refresh_viewpoint(&graph, cx);
        assert_eq!(c.displayed_position(guild), None);
        c.displayed_position(alba).unwrap()
    });
    assert_eq!(graph.load_layout().unwrap(), anchors);
    assert_ne!(alba_pos, guild_pos);
    canvas.read_with(cx, |c, _| c.save_layout());
    assert!(!graph.load_layout().unwrap().contains_key(&guild));

    click_control(cx, "Nodes: faction");
    let assert_pickable = |snap: &GraphSnapshot| {
        for (id, position) in [(guild, guild_pos), (alba, alba_pos)] {
            assert_eq!(
                snap.node_at_position(position, 0.),
                Some(snap.id_to_idx[&id])
            );
        }
    };
    canvas.read_with(cx, |c, _| {
        assert_pickable(&c.displayed().read());
        c.save_layout();
        assert_pickable(&c.displayed().read());
    });
    let reopened = KnowledgeGraph::new(dir.path()).unwrap();
    let saved = reopened.load_layout().unwrap();
    assert_eq!(saved.len(), 4);
    for (id, position) in anchors {
        assert_eq!(saved[&id], position);
    }
    assert_pickable(&build_snapshot(&reopened).unwrap());
}

#[gpui::test]
fn structural_refresh_only_carries_a_still_visible_drag(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let mara = add(&graph, "actor", "Mara");
    let guild = add(&graph, "faction", "The Ferrymen");
    graph
        .save_layout(&[(mara, 0., 0.), (guild, -120., 0.)])
        .unwrap();
    let saved = graph.load_layout().unwrap();
    let (canvas, cx) = open_canvas(graph.clone(), cx);
    click_control(cx, "Graph type filters");
    click_control(cx, "Nodes: faction");
    let start = canvas.read_with(cx, |c, _| c.canvas_bounds.get().center());
    let end = start + point(px(35.), px(20.));
    let mods = gpui::Modifiers::none();
    cx.simulate_mouse_down(start, MouseButton::Left, mods);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), mods);

    // A structural change that leaves Mara visible must preserve her drag.
    // The subsequent edit puts her in the hidden group before mouse-up.
    for visible in [true, false] {
        let mut patch = graph.begin_patch(mara).unwrap();
        if visible {
            patch
                .edges
                .push(u_forge_core::EdgeEdit::Put(u_forge_core::Edge::new(
                    mara,
                    guild,
                    EdgeType::new("owes"),
                )));
        } else {
            patch.node.object_type = "faction".into();
        }
        graph
            .commit_edit(&patch, &u_forge_core::queue::CancellationToken::new())
            .unwrap();
        canvas.update(cx, |c, cx| {
            let mut fresh = build_snapshot(&graph).unwrap();
            c.reconcile_snapshot_refresh(&mut fresh);
            *c.snapshot.write() = fresh;
            c.refresh_viewpoint(&graph, cx);
            let full = c.snapshot.read();
            assert_eq!(full.nodes[full.id_to_idx[&mara]].position, Vec2::ZERO);
            assert_eq!(c.dragging_node, visible.then_some(mara));
            assert_eq!(
                c.displayed_position(mara),
                visible.then_some(Vec2::new(35., 20.))
            );
        });
    }
    cx.simulate_mouse_up(end, MouseButton::Left, mods);
    cx.run_until_parked();
    click_control(cx, "Nodes: faction");
    canvas.read_with(cx, |c, _| {
        assert_eq!(c.displayed_position(mara), Some(Vec2::ZERO));
        c.save_layout();
    });
    assert_eq!(graph.load_layout().unwrap(), saved);
    let reopened = KnowledgeGraph::new(dir.path()).unwrap();
    assert_eq!(reopened.load_layout().unwrap(), saved);
}

#[gpui::test]
fn filter_hide_restore_fit_drag_and_save_all(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let add = |kind, name| add(&graph, kind, name);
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
    let (canvas, cx) = open_canvas(graph.clone(), cx);
    let (snapshot, selection) =
        canvas.read_with(cx, |c, _| (c.snapshot.clone(), c.selection.clone()));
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
