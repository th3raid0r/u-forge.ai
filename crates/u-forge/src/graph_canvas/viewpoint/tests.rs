use super::*;
use crate::ui::click_control;
use u_forge_core::{EdgeEdit, queue::CancellationToken};
use u_forge_graph_view::build_snapshot;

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
    let canvas =
        cx.new(|cx| GraphCanvas::new(snapshot.clone(), graph.clone(), selection.clone(), cx));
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
                .any(|(cue, line)| cue.basis == basis && line.contains(text))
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
    let ordinary = prepare_scene(&snap, &viewport, None, 1., None);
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
    click_control(cx, "Change");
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
            .any(|(cue, text)| cue.basis == Basis::Public && text.contains("baker"))
    );
    let mut schema = super::super::viewpoint_fixture::proposal().unwrap();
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
            .any(|(cue, text)| cue.basis == Basis::Private && text.contains("baker"))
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
