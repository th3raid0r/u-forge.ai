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
        let view = cx.new(|cx| {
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
        });
        cx.run_until_parked();
        view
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
                None,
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
    cx.run_until_parked();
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
fn mixed_save_all_keeps_unnamed_draft_and_retries_only_unsaved_tabs(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let graph = &fixture.graph;
    let view = fixture.start(build_snapshot(graph).unwrap(), cx);
    let blocked = ObjectMetadata::new("character".into(), String::new());
    let valid = ObjectMetadata::new("location".into(), "Tower".into());
    let (blocked_id, valid_id) = (blocked.id, valid.id);
    view.update(cx, |view, cx| {
        view.node_editor.update(cx, |editor, cx| {
            editor.open_new_draft(blocked, cx);
            editor.add_edge_row(cx);
            editor.open_new_draft(valid, cx);
        });
        assert!(graph.get_object(valid_id).unwrap().is_none());
        view.do_save_all(cx);
        let message = view.state.data_status.as_deref().unwrap();
        assert!(message.contains("1 saved · 1 unsaved"), "{message}");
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
        assert_eq!(
            view.state.data_status.as_deref(),
            Some("1 saved · 0 unsaved")
        );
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
}

#[gpui::test]
fn graph_refresh_coalesces_renames_without_replacing_the_index(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let nodes: Vec<_> = (0..1000).map(|index| fixture.add_node(index)).collect();
    for (index, node) in nodes.iter().enumerate() {
        for offset in [1, 2] {
            fixture
                .graph
                .connect_objects(
                    node.id,
                    nodes[(index + offset) % nodes.len()].id,
                    EdgeType::new("knows"),
                )
                .unwrap();
        }
    }
    let mut node = nodes[0].clone();
    let id = node.id;
    let snapshot = build_snapshot(&fixture.graph).unwrap();
    let original_entry = snapshot.spatial_index.iter().next().unwrap() as *const _;
    let view = fixture.start(snapshot, cx);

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
    cx.read(|cx| {
        let snapshot = view.read(cx).state.snapshot.read();
        assert_eq!(snapshot.nodes[snapshot.id_to_idx[&id]].name, "Final");
        assert_eq!(
            snapshot.spatial_index.iter().next().unwrap() as *const _,
            original_entry
        );
        assert_matches_fresh(&snapshot, &fixture.graph);
    });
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
            assert_eq!(view.keyword_status, Some("Saved · keyword search current"));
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
        assert_eq!(
            view.keyword_status,
            Some("Saved · keyword indexing pending")
        );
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
    cx.read(|cx| {
        assert_eq!(
            view.read(cx).keyword_status,
            Some("Saved · keyword search current")
        )
    });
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
        assert!(view.keyword_status.unwrap().contains("retry on Save"));
        view.do_save_editor(false, cx);
        assert_eq!(view.keyword_status, Some("Saved · keyword search current"));
    });
    assert_eq!(fixture.graph.get_object(node.id).unwrap().unwrap(), saved);
    assert_eq!(
        fixture.graph.search_chunks_fts("Westhaven", 5).unwrap()[0].1,
        node.id
    );
}
