use super::*;
use crate::ui::click_control;
use u_forge_core::{EdgeEdit, queue::CancellationToken};
use u_forge_graph_view::build_snapshot;

#[gpui::test]
fn sizing_is_live_without_moving_nodes_or_camera(cx: &mut gpui::TestAppContext) {
    const LABEL: &str = "Size icons by connection count";
    cx.update(crate::UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let ids @ [a, b, ..] = super::super::viewpoint_fixture::connections(&graph).unwrap();
    let snapshot = Arc::new(RwLock::new(build_snapshot(&graph).unwrap()));
    let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
    let canvas = cx.new(|cx| {
        GraphCanvas::new(
            snapshot.clone(),
            graph.clone(),
            selection,
            cx.new(|_| Default::default()),
            cx,
        )
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(canvas.clone(), window, cx));
    cx.simulate_resize(size(px(360.), px(360.)));
    cx.run_until_parked();
    let checkbox = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .into_iter()
                .find(|el| el.label() == Some(LABEL))
                .unwrap()
        })
    };
    let layout = graph.load_layout().unwrap();
    let radii = |cx: &mut gpui::VisualTestContext| {
        canvas.read_with(cx, |canvas, _| {
            assert_eq!((canvas.camera, canvas.zoom), (Vec2::ZERO, 1.));
            let snap = snapshot.read();
            let viewport = canvas.viewport(Vec2::splat(600.)).unwrap();
            let scene = prepare_scene(
                &snap,
                &viewport,
                None,
                1.,
                canvas.lens.view.as_deref(),
                &Default::default(),
                canvas.by_connections,
            );
            ids.map(|id| {
                let p = Vec2::from(layout[&id]);
                assert_eq!(snap.nodes[snap.id_to_idx[&id]].position, p);
                scene
                    .nodes
                    .iter()
                    .find(|n| n.center == viewport.world_to_screen(p))
                    .unwrap()
                    .radius
            })
        })
    };
    let before = radii(cx);
    assert_eq!(checkbox(cx).role(), Some(gpui::Role::CheckBox));
    assert_eq!(checkbox(cx).checked(), Some(true));
    cx.simulate_keystrokes("tab");
    assert_eq!(checkbox(cx).focused(), Some(true));
    cx.simulate_keystrokes("space");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    cx.run_until_parked();
    assert_eq!(checkbox(cx).checked(), Some(false));
    assert_eq!(radii(cx), [10.; 4]);
    click_control(cx, LABEL);
    assert_eq!(radii(cx), before);

    let edge = u_forge_core::Edge::new(a, b, u_forge_core::EdgeType::new("stance_toward"))
        .with_metadata("stance".into(), "trust".into());
    canvas.update(cx, |c, cx| c.pin(b, cx));
    cx.run_until_parked();
    for edit in [
        EdgeEdit::Put(edge.clone()),
        EdgeEdit::Remove((&edge).into()),
    ] {
        let adding = matches!(edit, EdgeEdit::Put(_));
        let mut patch = graph.begin_patch(a).unwrap();
        patch.edges.push(edit);
        graph
            .commit_edit(&patch, &CancellationToken::new())
            .unwrap();
        *snapshot.write() = build_snapshot(&graph).unwrap();
        canvas.update(cx, |c, cx| c.refresh_viewpoint(&graph, cx));
        cx.run_until_parked();
        let after = radii(cx);
        if adding {
            assert!(after[0] > before[0] && after[1] > before[1]);
            assert_eq!(&after[2..], &before[2..]);
        } else {
            assert_eq!(after, before);
        }
    }
}

#[gpui::test]
fn releasing_over_explanation_finishes_canvas_gestures(cx: &mut gpui::TestAppContext) {
    cx.update(crate::UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let [mara, ivo, ..] = super::super::viewpoint_fixture::seed(&graph).unwrap();
    let snapshot = Arc::new(RwLock::new(build_snapshot(&graph).unwrap()));
    let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
    let canvas = cx.new(|cx| {
        GraphCanvas::new(
            snapshot.clone(),
            graph.clone(),
            selection,
            cx.new(|_| Default::default()),
            cx,
        )
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(canvas.clone(), window, cx));
    cx.simulate_resize(size(px(800.), px(700.)));
    canvas.update(cx, |c, cx| c.pin(ivo, cx));
    cx.run_until_parked();
    click_control(cx, "Why?");
    let center = canvas.read_with(cx, |c, _| c.canvas_bounds.get().center());
    let state = |cx: &mut gpui::VisualTestContext| {
        canvas.read_with(cx, |c, _| {
            let snap = c.snapshot.read();
            (c.camera, snap.nodes[snap.id_to_idx[&mara]].position)
        })
    };
    let left = MouseButton::Left;
    let mods = gpui::Modifiers::default();
    for (start, node) in [(center, true), (center + point(px(230.), px(160.)), false)] {
        let before = state(cx);
        cx.simulate_mouse_down(start, left, mods);
        cx.simulate_mouse_move(start + point(px(24.), px(15.)), Some(left), mods);
        cx.run_until_parked();
        let over_panel = canvas.read_with(cx, |c, _| {
            let reasons = c.lens.reasons.bounds();
            assert!(reasons.size.height > px(0.));
            reasons.center()
        });
        cx.simulate_mouse_move(over_panel, Some(left), mods);
        cx.simulate_mouse_up(over_panel, left, mods);
        cx.run_until_parked();
        let released = state(cx);
        assert_eq!(before.1 != released.1, node);
        assert_eq!(before.0 != released.0, !node);
        cx.simulate_mouse_move(start, None, mods);
        cx.run_until_parked();
        assert_eq!(state(cx), released, "unpressed hover moved the graph");
        assert!(canvas.read_with(cx, |c, _| !c.panning && c.dragging_node.is_none()));
        assert_eq!(
            graph.load_layout().unwrap()[&mara],
            (released.1.x, released.1.y)
        );
    }
}

#[gpui::test]
fn double_click_requires_two_clicks_on_the_same_actor(cx: &mut gpui::TestAppContext) {
    cx.update(crate::UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let [mara, ivo, ..] = super::super::viewpoint_fixture::seed(&graph).unwrap();
    let snapshot = Arc::new(RwLock::new(build_snapshot(&graph).unwrap()));
    let selection = cx.new(|_| SelectionModel::new(snapshot.clone()));
    let canvas = cx.new(|cx| {
        GraphCanvas::new(
            snapshot,
            graph.clone(),
            selection,
            cx.new(|_| Default::default()),
            cx,
        )
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(canvas.clone(), window, cx));
    cx.simulate_resize(size(px(800.), px(700.)));
    cx.run_until_parked();
    let center = canvas.read_with(cx, |c, _| c.canvas_bounds.get().center());
    let other = center + point(px(100.), px(-50.));
    let empty = center + point(px(200.), px(150.));
    let left = MouseButton::Left;
    let mods = gpui::Modifiers::default();
    let second = |cx: &mut gpui::VisualTestContext, position, end| {
        cx.simulate_event(MouseDownEvent {
            position,
            button: left,
            modifiers: mods,
            click_count: 2,
            first_mouse: false,
        });
        if position != end {
            cx.simulate_mouse_move(end, Some(left), mods);
        }
        cx.simulate_event(MouseUpEvent {
            position: end,
            button: left,
            modifiers: mods,
            click_count: 2,
        });
        cx.run_until_parked();
    };
    let pin = |cx: &mut gpui::VisualTestContext| canvas.read_with(cx, |c, _| c.lens.pin);
    let layout = graph.load_layout().unwrap();
    cx.simulate_click(center, mods);
    second(cx, other, other);
    assert_eq!(pin(cx), None, "different hit targets");
    cx.simulate_click(center, mods);
    second(cx, center, center);
    assert_eq!(pin(cx), Some(mara));
    cx.simulate_click(empty, mods);
    second(cx, empty, empty);
    assert_eq!(pin(cx), Some(mara));
    assert_eq!(graph.load_layout().unwrap(), layout);
    assert_eq!(canvas.read_with(cx, |c, _| c.camera), Vec2::ZERO);

    let delta = point(px(22.), px(10.));
    cx.simulate_click(other, mods);
    second(cx, other, other + delta);
    assert_eq!(pin(cx), Some(mara), "second press became a drag");
    assert_ne!(graph.load_layout().unwrap()[&ivo], layout[&ivo]);
    cx.simulate_click(empty, mods);
    second(cx, empty, empty + delta);
    assert_eq!(pin(cx), Some(mara));
    assert_ne!(canvas.read_with(cx, |c, _| c.camera), Vec2::ZERO);
}

#[gpui::test]
fn likely_highlights_follow_the_pin_not_filters_or_the_camera(cx: &mut gpui::TestAppContext) {
    cx.update(crate::UiTheme::init);
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let [salvor, talla, orrin, landing, smyrno, hamlet] =
        super::super::viewpoint_fixture::trade_routes(&graph).unwrap();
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
    cx.simulate_resize(size(px(1000.), px(800.)));
    canvas.update(cx, |c, cx| c.pin(salvor, cx));
    cx.run_until_parked();
    let view = |cx: &mut gpui::VisualTestContext| {
        canvas.read_with(cx, |c, _| c.lens.view.clone().unwrap())
    };
    let lens = view(cx);
    assert_eq!(lens.likely.len(), 5);
    assert_eq!(&lens.likely[..2], &[smyrno, landing]);
    assert_eq!(lens.nodes[&orrin].cue.identity.basis, Basis::Disclosure);
    assert!(!lens.likely.contains(&orrin));
    assert_eq!(explain(&lens, orrin)[0].0.basis, Basis::Disclosure);
    assert_eq!(
        likelihood(&lens, smyrno).unwrap(),
        "Likely #1 of 5\n5 public links"
    );
    assert!(
        likelihood(&lens, landing)
            .unwrap()
            .contains("two links away via Tidegate")
    );
    // Orrin targets the hamlet privately. Neither his disclosure nor Talla's
    // private stance toward Salvor is a route to their respective towns.
    assert_eq!(lens.nodes[&hamlet].incident.len(), 2);
    assert_eq!(
        likelihood(&lens, hamlet).unwrap(),
        "Public · outside the shortlist\n1 public link"
    );
    for name in ["Glass Bay", "Wool Pass"] {
        let town = lens.nodes.values().find(|n| n.object.name == name).unwrap();
        assert_eq!(town.familiarity.via, None);
    }

    // Pick the omitted hamlet right next to Salvor on the GM canvas.
    let center = canvas.read_with(cx, |c, _| c.canvas_bounds.get().center());
    cx.simulate_click(center + point(px(75.), px(65.)), gpui::Modifiers::none());
    cx.run_until_parked();
    click_control(cx, "Why?");
    assert_eq!(
        selection.read_with(cx, |s, _| s.selected_node_id),
        Some(hamlet)
    );
    assert!(
        explain(&view(cx), hamlet)
            .iter()
            .any(|(cue, text, _)| cue.basis == Basis::Public && text.contains("Drovers’ road"))
    );
    click_control(cx, "Hide");
    graph
        .save_layout(&[(hamlet, 800., 600.), (landing, 10., 20.)])
        .unwrap();
    *snapshot.write() = build_snapshot(&graph).unwrap();
    click_control(cx, "Graph type filters");
    click_control(cx, "Links: connects_to");
    click_control(cx, "Nodes: actor");
    click_control(cx, "Graph type filters");
    canvas.update(cx, |c, cx| {
        c.camera = Vec2::new(-50., 60.);
        c.zoom = 1.25;
        c.pin(salvor, cx);
    });
    cx.run_until_parked();
    assert_eq!(view(cx).likely, lens.likely);
    canvas.read_with(cx, |c, _| {
        let snap = c.displayed().read();
        assert!(snap.edges.is_empty());
        let viewport = c.viewport(Vec2::new(1000., 800.)).unwrap();
        let scene = prepare_scene(
            &snap,
            &viewport,
            None,
            1.,
            c.lens.view.as_deref(),
            &Default::default(),
            true,
        );
        assert_eq!(scene.nodes.iter().filter(|n| n.likely).count(), 5);
    });
    click_control(cx, &format!("Choose viewpoint: Salvor Hardin · {salvor}"));
    click_control(cx, "Talla Reed");
    let switched = view(cx);
    assert_eq!(switched.id, talla);
    assert_eq!(&switched.likely[..2], &[smyrno, hamlet]);
    assert!(
        likelihood(&switched, hamlet)
            .unwrap()
            .contains("via Wool Pass")
    );
    assert!(!switched.likely.contains(&landing));
    assert_eq!(switched.nodes[&orrin].cue.identity.basis, Basis::Public);
}

#[gpui::test]
fn pin_inspect_switch_unlink_and_clear(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        crate::UiTheme::init(cx);
        cx.bind_keys(crate::actions::action_key_bindings(cx));
    });
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let [mara, ivo, stranger, mill, yard] = super::super::viewpoint_fixture::seed(&graph).unwrap();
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
    selection.update(cx, |s, cx| s.select_by_id(Some(ivo), cx));
    cx.run_until_parked();
    let revision = graph.canvas_revision();
    let camera = canvas.read_with(cx, |c, _| (c.camera, c.zoom));
    cx.simulate_keystrokes("tab enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    click_control(cx, "Use selected actor");
    let view = |cx: &mut gpui::VisualTestContext| {
        canvas.read_with(cx, |c, _| c.lens.view.clone().unwrap())
    };
    let lens = view(cx);
    assert_eq!(lens.id, ivo);
    cx.update(|window, cx| {
        assert!(canvas.read(cx).viewpoint_trigger.is_focused(window));
    });
    assert_eq!(lens.nodes[&mill].cue.identity.basis, Basis::Direct);
    assert_eq!(lens.nodes[&yard].cue.identity.basis, Basis::Public);
    assert_eq!(camera, canvas.read_with(cx, |c, _| (c.camera, c.zoom)));
    assert_eq!(graph.canvas_revision(), revision);
    selection.update(cx, |s, cx| s.select_by_id(Some(mara), cx));
    cx.run_until_parked();
    click_control(cx, "Why?");
    assert_eq!(view(cx).id, ivo);
    let inspection = explain(&view(cx), mara);
    for (text, basis) in [
        ("Nine crows", Basis::Private),
        ("west bank", Basis::Private),
        ("miller", Basis::Public),
        ("During the siege.", Basis::Disclosure),
        ("shared_with", Basis::Private),
    ] {
        assert!(
            inspection
                .iter()
                .any(|(cue, line, _)| cue.basis == basis && line.contains(text))
        );
    }
    let snap = snapshot.read();
    let viewport = Viewport::new(Vec2::ZERO, Vec2::splat(800.), 1.).unwrap();
    let scene = prepare_scene(
        &snap,
        &viewport,
        Some(snap.id_to_idx[&mara]),
        1.,
        Some(&lens),
        &Default::default(),
        true,
    );
    assert_eq!(
        scene
            .nodes
            .iter()
            .filter(|n| n.emphasis == Availability::Connected)
            .count(),
        3
    );
    assert!(
        scene
            .nodes
            .iter()
            .any(|n| n.selected && n.emphasis == Availability::Connected)
    );
    let ordinary = prepare_scene(&snap, &viewport, None, 1., None, &Default::default(), true);
    assert_eq!(ordinary.edges.len(), scene.edges.len());
    assert_eq!(ordinary.edges.iter().filter(|e| e.item).count(), 1);
    assert_eq!(snap.edges.len(), 2, "no additional layout springs");
    assert_eq!(scene.edges.len(), 3);
    assert_eq!(scene.edges[0].emphasis, Availability::Unavailable);
    assert_eq!(scene.edges[1].emphasis, Availability::Background);
    assert_eq!(scene.edges[2].emphasis, Availability::Connected);
    drop(snap);
    selection.update(cx, |s, cx| s.select_by_id(Some(stranger), cx));
    cx.run_until_parked();
    click_control(cx, &format!("Choose viewpoint: Ivo · {ivo}"));
    click_control(cx, "Use selected actor");
    assert_eq!(view(cx).id, stranger);
    assert_eq!(view(cx).nodes[&mara].cue.identity.basis, Basis::Public);
    click_control(cx, "Off");
    assert!(canvas.read_with(cx, |c, _| c.lens.view.is_none()));
    assert_eq!(
        selection.read_with(cx, |s, _| s.selected_node_id),
        Some(stranger)
    );
    assert_eq!(graph.canvas_revision(), revision);
    canvas.update(cx, |canvas, cx| {
        canvas.pin(stranger, cx);
        canvas.pin(ivo, cx);
    });
    cx.run_until_parked();
    assert_eq!(view(cx).id, ivo);

    let mut patch = graph.begin_patch(mara).unwrap();
    patch
        .edges
        .push(EdgeEdit::Remove(lens.nodes[&mara].incident[0].clone()));
    graph
        .commit_edit(&patch, &CancellationToken::new())
        .unwrap();
    let refresh = |cx: &mut gpui::VisualTestContext| {
        *snapshot.write() = build_snapshot(&graph).unwrap();
        canvas.update(cx, |canvas, cx| canvas.refresh_viewpoint(&graph, cx));
        cx.run_until_parked();
    };
    refresh(cx);
    assert_eq!(view(cx).nodes[&mara].cue.identity.basis, Basis::Public);
    assert!(view(cx).nodes[&mara].incident.is_empty());
    let mut updated = graph.get_object(mara).unwrap().unwrap();
    updated.set_property("role".into(), "baker".into());
    graph.update_object(updated).unwrap();
    refresh(cx);
    assert!(
        explain(&view(cx), mara)
            .iter()
            .any(|(cue, text, _)| cue.basis == Basis::Public && text.contains("baker"))
    );
    let mut schema = super::super::viewpoint_fixture::starter_schema().unwrap();
    schema
        .object_types
        .get_mut("actor")
        .unwrap()
        .properties
        .get_mut("role")
        .unwrap()
        .visibility = Some(u_forge_core::schema::Visibility::Private);
    graph
        .activate_schemas(
            &graph.preview_imported_schemas(schema).unwrap(),
            &CancellationToken::new(),
        )
        .unwrap();
    refresh(cx);
    assert!(
        explain(&view(cx), mara)
            .iter()
            .any(|(cue, text, _)| cue.basis == Basis::Private && text.contains("baker"))
    );
    graph.delete_object(ivo).unwrap();
    refresh(cx);
    assert!(canvas.read_with(cx, |c, _| c.lens.pin.is_none()));
    let other = tempfile::tempdir().unwrap();
    let replacement = Arc::new(KnowledgeGraph::new(other.path()).unwrap());
    canvas.update(cx, |c, cx| {
        c.pin(mara, cx);
        c.refresh_viewpoint(&replacement, cx);
    });
    cx.run_until_parked();
    assert!(canvas.read_with(cx, |c, _| c.lens.pin.is_none() && c.lens.view.is_none()));
}
