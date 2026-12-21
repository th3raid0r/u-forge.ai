use super::*;
use gpui::{
    base::test_support::{snapshots, texts},
    px, size,
};
use u_forge_core::{EdgeAnchor, EdgeKey, EdgeType, SchemaIngestion};

pub(super) fn shipped() -> (TempDir, Arc<KnowledgeGraph>) {
    let temp = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../defaults/example_data/asterion/ontology");
    let schema = SchemaIngestion::load_import_directory(&path).unwrap();
    assert_eq!(schema.edge_types.len(), 25);
    let preview = graph.preview_imported_schemas(schema).unwrap();
    graph
        .activate_schemas(&preview, &CancellationToken::new())
        .unwrap();
    (temp, graph)
}

fn add(g: &KnowledgeGraph, kind: &str, name: &str, props: serde_json::Value) -> ObjectId {
    let mut obj = ObjectMetadata::new(kind.into(), name.into());
    obj.properties = props;
    g.add_object(obj).unwrap()
}

fn put(g: &KnowledgeGraph, edge: Edge) {
    let mut edit = g.begin_patch(edge.from).unwrap();
    edit.edges.push(EdgeEdit::Put(edge));
    g.commit_edit(&edit, &CancellationToken::new()).unwrap();
}

fn pick(cx: &mut VisualTestContext, label: &str, query: &str) {
    click_control(cx, label);
    cx.simulate_input(query);
    cx.run_until_parked();
    assert_eq!(candidates(cx).len(), 1, "{label}: {query}");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

fn relationships(cx: &mut VisualTestContext) {
    cx.simulate_resize(size(px(550.), px(3600.)));
    cx.run_until_parked();
    click_control(cx, "Relationships");
}

fn type_field(cx: &mut VisualTestContext, selector: &'static str, value: &str) {
    click(cx, selector);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(value);
    cx.run_until_parked();
}

fn contains(cx: &mut VisualTestContext, part: &str) -> bool {
    cx.update(|w, _| {
        texts(w).iter().any(|t| t.text().contains(part))
            || snapshots(w)
                .iter()
                .any(|s| s.value().is_some_and(|v| v.contains(part)))
    })
}

fn open_edge(cx: &mut VisualTestContext, part: &str) -> String {
    let name = cx.update(|w, _| {
        snapshots(w)
            .into_iter()
            .find_map(|s| {
                let name = s.label()?;
                (name.starts_with("Edit ") && name.contains(part)).then(|| name.to_owned())
            })
            .unwrap_or_else(|| panic!("missing edit {part}"))
    });
    click_control(cx, &name);
    name
}

fn save(panel: &Entity<NodeEditorPanel>, cx: &mut VisualTestContext) {
    panel.update(cx, |p, cx| {
        let result = p.save_active_tab(cx);
        assert!(!result.has_failures(), "{:?}", result.user_diagnostic());
        assert_eq!(result.saved_ids.len(), 1);
    });
    cx.run_until_parked();
}

fn show_properties(panel: &Entity<NodeEditorPanel>, cx: &mut VisualTestContext, height: f32) {
    cx.simulate_resize(size(px(550.), px(height)));
    cx.run_until_parked();
    panel.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}

#[gpui::test]
fn page_navigation_does_not_cover_visibility(cx: &mut TestAppContext) {
    let (_temp, graph) = shipped();
    let id = add(&graph, "actor", "Mara", json!({}));
    let (panel, cx) = open_panel(graph, id, cx);
    show_properties(&panel, cx, 220.);
    click_control(cx, "Next");
    let label = "Visibility for background: Private";
    cx.update(|window, _| {
        let nodes = snapshots(window);
        let bounds = |label: &str| {
            nodes
                .iter()
                .find(|el| el.label() == Some(label))
                .unwrap()
                .bounds()
        };
        let visibility = bounds(label);
        let previous = bounds("Previous");
        assert!(
            visibility.bottom() <= previous.top(),
            "{visibility:?} {previous:?}"
        );
        assert!(previous.bottom() <= px(220.));
    });
    click_control(cx, label);
    click_control(cx, "Public");
    panel.read_with(cx, |p, _| {
        assert_eq!(p.tabs[0].current_page, 1);
        assert_eq!(p.tabs[0].visibility("background"), "Public");
    });
}

#[gpui::test]
fn unkeyed_stats_are_visible_before_whole_list_publication(cx: &mut TestAppContext) {
    use u_forge_core::graph::viewpoint::ContextRecord;
    let (_temp, graph) = shipped();
    let stats = json!([{"name":"Agility","value":7},{"name":"Hidden mana","value":42}]);
    let id = add(&graph, "actor", "Mara", json!({"stats":stats}));
    let observer = add(&graph, "actor", "Rae", json!({}));
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    show_properties(&panel, cx, 3600.);
    for entry in stats.as_array().unwrap() {
        let expected = entry.to_string();
        assert!(cx.update(|window, _| {
            texts(window)
                .iter()
                .any(|t| t.visible() && t.text() == expected)
        }));
    }
    let visible = || {
        graph
            .viewpoint(Some(observer), Some(id), 0, 100)
            .unwrap()
            .records
            .iter()
            .any(|row| {
                matches!(row, ContextRecord::Property { field, value, .. }
                    if field == "stats" && value == &stats)
            })
    };
    click_control(cx, "Entire list for stats: Private");
    click_control(cx, "Public · entire list");
    assert!(!visible());
    save(&panel, cx);
    assert!(visible());
    assert_eq!(
        graph.get_object(id).unwrap().unwrap().properties,
        json!({"stats":stats})
    );
}

#[gpui::test]
fn reverted_absent_number_does_not_block_visibility_only_save(cx: &mut TestAppContext) {
    use u_forge_core::graph::viewpoint::ContextRecord;
    let (_temp, graph) = shipped();
    let props = json!({"role":"miller","traits":["watchful"]});
    let id = add(&graph, "actor", "Mara", props.clone());
    let observer = add(&graph, "actor", "Rae", json!({}));
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    show_properties(&panel, cx, 3600.);
    cx.update(|window, cx| {
        panel.read(cx).tabs[0].field_entities["level"]
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx)
    });
    cx.simulate_input("2");
    panel.read_with(cx, |p, _| assert!(p.has_dirty_tabs()));
    cx.simulate_keystrokes("ctrl-a backspace");
    panel.read_with(cx, |p, _| assert!(!p.has_dirty_tabs()));
    let visible = |key: &str| {
        graph
            .viewpoint(Some(observer), Some(id), 0, 100)
            .unwrap()
            .records
            .iter()
            .any(|row| {
                matches!(row, ContextRecord::Property { field, value, .. }
                    if field == key && value == &props[key])
            })
    };
    assert!(visible("role") && !visible("traits"));
    click_control(cx, "Entire list for traits: Private");
    click_control(cx, "Public · entire list");
    click_control(cx, "Visibility for role: Public");
    click_control(cx, "Private");
    save(&panel, cx);
    assert!(!visible("role") && visible("traits"));
    assert_eq!(graph.get_object(id).unwrap().unwrap().properties, props);
    click_control(cx, "Visibility for role: Private");
    click_control(cx, "Use schema default");
    save(&panel, cx);
    assert!(visible("role") && visible("traits"));
    assert_eq!(graph.get_object(id).unwrap().unwrap().properties, props);
}

#[gpui::test]
fn whole_list_visibility_stays_in_the_draft_until_save(cx: &mut TestAppContext) {
    let (_temp, graph) = shipped();
    let values = json!({"traits":["watchful"], "secrets":[
        {"id":"a","fact":"Door"}, {"id":"b","fact":"Password"}
    ]});
    let id = add(&graph, "actor", "Mara", values.clone());
    let (panel, cx) = open_panel(graph.clone(), id, cx);
    let reopen = |cx: &mut VisualTestContext| {
        panel.update(cx, |p, cx| {
            p.close_tab(0, cx);
            p.open_or_focus_tab(id, cx);
            cx.notify();
        });
        cx.run_until_parked();
    };
    show_properties(&panel, cx, 3600.);
    click_control(cx, "Entire list for traits: Private");
    assert!(cx.update(|window, _| {
        snapshots(window).iter().any(|item| {
            item.role() == Some(gpui::Role::MenuItem)
                && item.label() == Some("All current and future items")
                && item.disabled() == Some(true)
        })
    }));
    click_control(cx, "Public · entire list");
    assert!(contains(cx, "Entire list, including future items"));
    assert!(contains(cx, "traits · Public"));
    assert!(contains(cx, "secrets · Private"));
    assert!(
        graph
            .get_object(id)
            .unwrap()
            .unwrap()
            .visibility_overrides
            .is_empty()
    );
    save(&panel, cx);
    reopen(cx);
    assert!(contains(cx, "traits · Public"));
    click_control(cx, "Entire list for traits: Public");
    click_control(cx, "Private · entire list");
    assert!(contains(cx, "traits · Private"));
    click_control(cx, "Remove traits item 1");
    reopen(cx); // discard both the value change and the visibility change
    assert!(contains(cx, "traits · Public"));
    assert_eq!(graph.get_object(id).unwrap().unwrap().properties, values);

    // Clearing a value must not reset the field's visibility, or hide its control.
    click_control(cx, "Remove traits item 1");
    save(&panel, cx);
    reopen(cx);
    assert_eq!(
        graph.get_object(id).unwrap().unwrap().properties["traits"],
        json!([])
    );
    assert!(contains(cx, "traits · Public"));
    assert!(contains(cx, "Entire list, including future items"));
    click_control(cx, "Add to traits");
    cx.simulate_input("watchful");
    cx.simulate_keystrokes("enter");
    save(&panel, cx);
    reopen(cx);
    click_control(cx, "Entire list for traits: Public");
    click_control(cx, "Use schema default");
    save(&panel, cx);
    reopen(cx);
    assert!(contains(cx, "traits · Private"));
    let saved = graph.get_object(id).unwrap().unwrap();
    assert_eq!(saved.properties, values);
    assert!(saved.visibility_overrides.is_empty());
}

#[gpui::test]
fn whole_list_visibility_includes_later_secrets_but_disclosure_stays_keyed(
    cx: &mut TestAppContext,
) {
    use u_forge_core::graph::viewpoint::ContextRecord;

    let (_temp, graph) = shipped();
    let owner = add(
        &graph,
        "actor",
        "Mara",
        json!({"secrets":[{"id":"door","fact":"Hidden latch"}]}),
    );
    let recipient = add(&graph, "actor", "Ivo", json!({}));
    let observer = add(&graph, "actor", "Rae", json!({}));
    let disclosure = Edge::new(owner, recipient, EdgeType::new("shared_with"))
        .with_from_anchor(EdgeAnchor::new("secrets", "door"))
        .with_metadata("message".into(), "Look below the mill".into());
    put(&graph, disclosure.clone());
    let page = |viewer| graph.viewpoint(Some(viewer), Some(owner), 0, 100).unwrap();
    let heard = page(recipient);
    let background = page(observer);
    assert!(heard.records.iter().any(|r| matches!(r,
        ContextRecord::Speech { message, .. } if message == "Look below the mill")));
    for view in [&heard, &background] {
        assert!(!view.records.iter().any(|r| matches!(r,
            ContextRecord::Property { field, .. } if field == "secrets")));
    }

    let (panel, cx) = open_panel(graph.clone(), owner, cx);
    show_properties(&panel, cx, 3600.);
    click_control(cx, "Entire list for secrets: Private");
    click_control(cx, "Public · entire list");
    assert_eq!(page(observer), background);
    save(&panel, cx);
    assert!(contains(cx, "Entire list, including future items"));
    click_control(cx, "Add item secrets");
    cx.simulate_input("Nine crows");
    save(&panel, cx);
    let saved = graph.get_object(owner).unwrap().unwrap().properties;
    assert_eq!(saved["secrets"][1]["fact"], "Nine crows");
    assert!(page(observer).records.iter().any(|r| matches!(r,
        ContextRecord::Property { field, value, .. } if field == "secrets" && value == &saved["secrets"])));

    click_control(cx, "Entire list for secrets: Public");
    click_control(cx, "Private · entire list");
    save(&panel, cx);
    assert_eq!(page(recipient), heard);
    assert_eq!(page(observer), background);
    assert_eq!(graph.get_relationships(owner).unwrap(), [disclosure]);
    let stored = graph.get_object(owner).unwrap().unwrap();
    assert_eq!(stored.properties, saved);
    assert_eq!(
        stored.visibility_overrides["secrets"],
        u_forge_core::schema::Visibility::Private
    );
}

#[gpui::test]
fn explicit_private_survives_a_change_to_the_schema_default(cx: &mut TestAppContext) {
    use u_forge_core::graph::viewpoint::ContextRecord;
    let (_temp, graph) = shipped();
    let props = json!({"traits":["watchful"]});
    let owner = add(&graph, "actor", "Mara", props.clone());
    let peer = add(&graph, "actor", "Peer", props);
    let observer = add(&graph, "actor", "Rae", json!({}));
    let (panel, cx) = open_panel(graph.clone(), owner, cx);
    show_properties(&panel, cx, 3600.);
    click_control(cx, "Entire list for traits: Private");
    click_control(cx, "Private · entire list");
    save(&panel, cx);
    panel.update(cx, |p, cx| p.close_tab(0, cx));
    let mut schema = graph
        .ontology()
        .object("actor", None)
        .unwrap()
        .schema
        .clone();
    schema
        .object_types
        .get_mut("actor")
        .unwrap()
        .properties
        .get_mut("traits")
        .unwrap()
        .visibility = Some(u_forge_core::schema::Visibility::Public);
    let preview = graph.preview_imported_schemas(schema).unwrap();
    graph
        .activate_schemas(&preview, &CancellationToken::new())
        .unwrap();
    panel.update(cx, |p, cx| {
        p.open_or_focus_tab(owner, cx);
        assert_eq!(p.tabs[0].visibility("traits"), "Private");
    });
    let visible = |id| {
        graph
            .viewpoint(Some(observer), Some(id), 0, 100)
            .unwrap()
            .records
            .iter()
            .any(|r| matches!(r, ContextRecord::Property {field, ..} if field == "traits"))
    };
    assert!(!visible(owner));
    assert!(visible(peer));
}

#[gpui::test]
fn incoming_disclosure_and_item_navigation_share_one_draft(cx: &mut TestAppContext) {
    let (_temp, g) = shipped();
    let mara = add(
        &g,
        "actor",
        "Mara",
        json!({"role":"miller","secrets":[
            {"id":"entrance","title":"Same","fact":"The third floorboard lifts a latch."},
            {"id":"password","title":"Same","fact":"Nine crows."},
            {"id":"old","fact":"Forgotten","retired":true}
        ]}),
    );
    let ivo = add(&g, "actor", "Ivo", json!({}));
    add(&g, "actor", "Mara", json!({}));
    let (panel, cx) = open_panel(g.clone(), ivo, cx);
    relationships(cx);
    pick(cx, "Add relationship", "Incoming was told by actor secrets");
    pick(cx, "Choose owner", &mara.to_string());
    click_control(cx, "From secrets");
    let options = candidates(cx);
    assert_eq!(options.len(), 2);
    assert!(options.iter().all(|s| !s.contains("Forgotten")));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    pick(cx, "From secrets", "#entrance");
    assert!(contains(cx, "third floorboard"));
    click_control(cx, "Stage");
    assert!(contains(cx, "message is required"));
    type_field(cx, "relationship-message", "Look below the mill");
    cx.simulate_resize(size(px(900.), px(1800.)));
    cx.run_until_parked();
    panel.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    let input = cx.debug_bounds("relationship-message").unwrap();
    cx.update(|window, _| {
        let fact = texts(window)
            .into_iter()
            .find(|t| t.text().contains("third floorboard"))
            .unwrap();
        assert!(fact.bounds().right() <= input.left());
    });
    click_control(cx, "Stage");
    assert!(g.get_relationships(mara).unwrap().is_empty());
    panel.update(cx, |p, cx| {
        assert_eq!(p.tabs[0].baseline.edges.len(), 1);
        p.open_or_focus_tab(mara, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(contains(cx, "role · Public"));
    assert!(contains(cx, "secrets · Private"));
    assert!(contains(cx, "Same · Private · 1 links"));
    click_control(cx, "Inspect secrets entrance");
    let open = cx.update(|w, _| {
        snapshots(w)
            .into_iter()
            .find_map(|s| {
                s.label()
                    .filter(|l| l.starts_with("Open ") && l.contains("third floorboard"))
                    .map(str::to_owned)
            })
            .unwrap()
    });
    click_control(cx, &open);
    panel.read_with(cx, |p, _| assert_eq!(p.active_tab, Some(0)));
    assert!(contains(cx, "third floorboard"));
    assert!(contains(cx, "Look below the mill"));
    type_field(cx, "relationship-when", "Discard me");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    open_edge(cx, "shared with");
    assert!(!contains(cx, "Discard me"));
    type_field(cx, "relationship-when", "During the siege");
    click_control(cx, "Stage");
    save(&panel, cx);
    let edges = g.get_relationships(ivo).unwrap();
    assert_eq!(edges, g.get_relationships(mara).unwrap());
    assert_eq!(edges.len(), 1);
    let e = &edges[0];
    assert_eq!(
        (e.from, e.to, e.edge_type.as_str()),
        (mara, ivo, "shared_with")
    );
    assert_eq!(e.from_anchor.as_ref().unwrap().key, "entrance");
    assert_eq!(e.metadata["message"], "Look below the mill");
    assert_eq!(e.metadata["when"], "During the siege");
    panel.update(cx, |p, cx| {
        assert!(p.save_dirty_tabs(cx).saved_ids.is_empty())
    });
    panel.update(cx, |p, cx| p.activate_tab(1, cx));
    cx.run_until_parked();
    click_control(cx, "Relationships");
    open_edge(cx, "shared with");
    assert!(contains(cx, "third floorboard"));
    assert!(contains(cx, "During the siege"));
    type_field(cx, "relationship-when", "Later");
    click_control(cx, "Stage");
    save(&panel, cx);
    let mut expected = e.clone();
    expected.metadata.insert("when".into(), "Later".into());
    assert_eq!(g.get_relationships(ivo).unwrap(), vec![expected]);
}

#[gpui::test]
fn linked_name_opens_the_exact_peer_without_replacing_the_source(cx: &mut TestAppContext) {
    let (_temp, graph) = shipped();
    let event = add(&graph, "event", "Council", json!({}));
    let mut actors = [
        add(&graph, "actor", "Mara", json!({})),
        add(&graph, "actor", "Mara", json!({})),
    ];
    actors.sort_by_key(ToString::to_string);
    put(
        &graph,
        Edge::new(event, actors[1], EdgeType::new("involves")),
    );
    let (panel, cx) = open_panel(graph, event, cx);
    relationships(cx);
    let link = "Open #2 · Mara · actor in Details";
    click_control(cx, link);
    panel.update(cx, |p, cx| {
        assert_eq!(p.tabs.len(), 2);
        assert_eq!(p.tabs[p.active_tab.unwrap()].node_id, actors[1]);
        assert_eq!(p.tabs[0].node_id, event);
        assert!(!p.has_dirty_tabs());
        p.activate_tab(0, cx);
    });
    cx.run_until_parked();
    open_edge(cx, "involves");
    click_control(cx, link);
    panel.update(cx, |p, cx| {
        assert_eq!(p.tabs.len(), 2);
        assert_eq!(p.active_tab, Some(1));
        assert!(p.tabs[0].relationship.is_some());
        p.activate_tab(0, cx);
    });
    cx.run_until_parked();
    click_control(cx, "Cancel");
    panel.read_with(cx, |p, _| assert!(!p.has_dirty_tabs()));
}

#[gpui::test]
fn many_connections_filter_before_editing_the_exact_link(cx: &mut TestAppContext) {
    let (_temp, graph) = shipped();
    let actor = add(
        &graph,
        "actor",
        "Mara",
        json!({"secrets":[
            {"id":"key","fact":"Hidden gate"}
        ]}),
    );
    for recipient in ["Ivo", "Hana", "Milo", "Sharon", "Zara"] {
        let to = add(&graph, "actor", recipient, json!({}));
        put(
            &graph,
            Edge::new(actor, to, EdgeType::new("shared_with"))
                .with_from_anchor(EdgeAnchor::new("secrets", "key"))
                .with_metadata("message".into(), format!("Told {recipient}")),
        );
    }
    let (panel, cx) = open_panel(graph, actor, cx);
    relationships(cx);
    type_field(cx, "filter-relationships", "zara");
    assert!(!contains(cx, "Hana"));
    assert!(contains(cx, "Hidden gate"));
    open_edge(cx, "Zara");
    assert!(contains(cx, "Told Zara"));
    click_control(cx, "Cancel");
    panel.read_with(cx, |p, _| assert!(!p.has_dirty_tabs()));
}

#[gpui::test]
fn shipped_actor_picker_keeps_duplicate_names_and_facts_distinct_at_scale(cx: &mut TestAppContext) {
    let (_temp, g) = shipped();
    let name = "Mara of the extraordinarily long and winding western river road";
    let secret = "shared-prefix-1234567890-abcdef";
    let mara = add(
        &g,
        "actor",
        name,
        json!({"secrets":[
            {"id":format!("{secret}-a"), "fact":"Hidden gate"},
            {"id":format!("{secret}-b"), "fact":"Hidden gate"}
        ]}),
    );
    add(&g, "actor", name, json!({}));
    let ivo = add(&g, "actor", "Ivo", json!({}));
    let (panel, cx) = open_panel(g.clone(), ivo, cx);
    relationships(cx);
    cx.update(|w, cx| {
        UiTheme::set_sizes(cx, 24., 22.);
        w.set_rem_size(px(22.));
    });
    cx.simulate_resize(size(px(260.), px(1200.)));
    cx.run_until_parked();
    let inside = |cx: &mut VisualTestContext, labels: &[&str]| {
        cx.update(|w, _| {
            let nodes = snapshots(w);
            for &label in labels {
                let node = nodes
                    .iter()
                    .find(|s| s.label() == Some(label))
                    .unwrap_or_else(|| panic!("missing {label}"));
                let b = node.bounds();
                assert!(
                    node.visible()
                        && b.left() >= px(0.)
                        && b.right() <= px(260.)
                        && b.size.width > px(0.),
                    "{label}: {b:?}"
                );
            }
            for text in texts(w).iter().filter(|s| s.visible()) {
                assert!(
                    !text.text().contains(&mara.to_string()) && !text.text().contains(secret),
                    "{text:?}"
                );
            }
        });
    };
    assert!(contains(cx, "No relationships yet"));
    assert!(!contains(cx, "was told by"));
    inside(cx, &["Add relationship"]);
    click_control(cx, "Add relationship");
    cx.simulate_keystrokes("down up escape");
    cx.run_until_parked();
    panel.read_with(cx, |p, _| assert!(!p.has_dirty_tabs()));
    pick(cx, "Add relationship", "incoming shared_with actor");
    click_control(cx, "Choose owner");
    cx.simulate_input("Mara");
    cx.run_until_parked();
    let titles = candidates(cx);
    assert_eq!(titles.len(), 2);
    assert_ne!(titles[0], titles[1]);
    inside(cx, &[&titles[0], &titles[1]]);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    pick(cx, "Choose owner", &mara.to_string());
    click_control(cx, "From secrets");
    cx.run_until_parked();
    assert_eq!(candidates(cx), ["#1 · Hidden gate", "#2 · Hidden gate"]);
    // With an empty query Select starts without a cursor.
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();
    inside(
        cx,
        &[
            "Cancel",
            "Copy IDs",
            "Stage",
            "From secrets",
            "Choose owner",
        ],
    );
    type_field(cx, "relationship-message", "Behind the mill");
    click_control(cx, "Stage");
    save(&panel, cx);
    let edges = g.get_relationships(ivo).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].from, mara);
    assert_eq!(
        edges[0].from_anchor.as_ref().unwrap().key,
        format!("{secret}-b")
    );
}

#[gpui::test]
fn retarget_one_completion_by_key_after_reorder_and_reject_collision(cx: &mut TestAppContext) {
    let (_temp, g) = shipped();
    let actor = add(
        &g,
        "actor",
        "Mara",
        json!({"objectives":[
            {"id":"a","aim":"Same"},{"id":"b","aim":"Same"},{"id":"c","aim":"Same"},
            {"id":"x","aim":"Gone","retired":true}
        ]}),
    );
    let event = add(&g, "event", "Siege", json!({}));
    let completion = |key: &str| {
        Edge::new(event, actor, EdgeType::new("completes"))
            .with_to_anchor(EdgeAnchor::new("objectives", key))
            .with_metadata("outcome".into(), format!("Result {key}"))
    };
    put(&g, completion("a"));
    put(&g, completion("b"));
    let before = g.get_relationships(actor).unwrap();
    let (panel, cx) = open_panel(g.clone(), actor, cx);
    relationships(cx);
    open_edge(cx, "objectives: #1");
    click_control(cx, "Copy IDs");
    cx.update(|_, cx| {
        let ids = cx.read_from_clipboard().unwrap().text().unwrap();
        assert!(
            ids.contains(&event.to_string())
                && ids.contains(&actor.to_string())
                && ids.contains("objectives [a]")
        );
    });
    pick(cx, "To objectives", "#b");
    click_control(cx, "Stage");
    assert!(contains(cx, "already exists"));
    pick(cx, "To objectives", "#c");
    click_control(cx, "Stage");
    assert!(contains(cx, "Result a"));
    assert_eq!(g.get_relationships(actor).unwrap(), before);
    panel.update(cx, |p, cx| {
        p.tabs[0]
            .edited_values
            .get_mut("objectives")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .reverse();
        cx.notify();
    });
    cx.run_until_parked();
    click_control(cx, "Confirm replacement");
    panel.read_with(cx, |p, _| assert_eq!(p.tabs[0].baseline.edges.len(), 2));
    save(&panel, cx);
    let after = g.get_relationships(actor).unwrap();
    assert_eq!(after.len(), 2);
    assert!(
        after.iter().any(
            |e| e.to_anchor.as_ref().unwrap().key == "c" && e.metadata["outcome"] == "Result a"
        )
    );
    assert!(
        after.iter().any(
            |e| e.to_anchor.as_ref().unwrap().key == "b" && e.metadata["outcome"] == "Result b"
        )
    );
    open_edge(cx, "objectives: #2");
    click_control(cx, "Unlink");
    assert_eq!(g.get_relationships(actor).unwrap().len(), 2);
    save(&panel, cx);
    assert_eq!(g.get_relationships(actor).unwrap().len(), 1);
    panel.update(cx, |p, cx| {
        p.close_tab(0, cx);
        p.open_or_focus_tab(actor, cx);
    });
    cx.run_until_parked();
    relationships(cx);
    open_edge(cx, "objectives: #3");
    assert!(contains(cx, "Result a"));
    panel.read_with(cx, |p, _| {
        let saved = p.tabs[0].baseline.original().unwrap().edges();
        assert_eq!(saved.len(), 1);
        assert!(saved.contains_key(&EdgeKey::from(&completion("c"))));
    });
    assert_eq!(
        g.get_object(actor).unwrap().unwrap().properties["objectives"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}

#[gpui::test]
fn opening_a_staged_key_does_not_focus_a_sibling_form(cx: &mut TestAppContext) {
    let (_temp, g) = shipped();
    let actor = add(
        &g,
        "actor",
        "Mara",
        json!({"objectives":[{"id":"a","aim":"First"},{"id":"b","aim":"Second"}]}),
    );
    let event = add(&g, "event", "Siege", json!({}));
    for key in ["a", "b"] {
        put(
            &g,
            Edge::new(event, actor, EdgeType::new("completes"))
                .with_to_anchor(EdgeAnchor::new("objectives", key))
                .with_metadata("outcome".into(), format!("Result {key}")),
        );
    }
    let (panel, cx) = open_panel(g.clone(), actor, cx);
    relationships(cx);
    open_edge(cx, "First");
    type_field(cx, "relationship-outcome", "Staged first");
    click_control(cx, "Stage");
    open_edge(cx, "Second");
    type_field(cx, "relationship-outcome", "Typing second");
    panel.update(cx, |p, cx| {
        p.open_or_focus_tab(event, cx);
        cx.notify();
    });
    cx.run_until_parked();
    click_control(cx, "Relationships");
    open_edge(cx, "First");
    panel.read_with(cx, |p, _| assert_eq!(p.active_tab, Some(1)));
    assert!(contains(
        cx,
        "Stage or cancel the open relationship in Mara"
    ));
    panel.update(cx, |p, cx| p.activate_tab(0, cx));
    cx.run_until_parked();
    assert!(contains(cx, "Second"));
    assert!(contains(cx, "Typing second"));
    click_control(cx, "Stage");
    panel.update(cx, |p, cx| p.activate_tab(1, cx));
    cx.run_until_parked();
    open_edge(cx, "First");
    panel.read_with(cx, |p, _| assert_eq!(p.active_tab, Some(0)));
    assert!(contains(cx, "First"));
    assert!(contains(cx, "Staged first"));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    save(&panel, cx);
    let edges = g.get_relationships(actor).unwrap();
    assert_eq!(edges.len(), 2);
    for (key, outcome) in [("a", "Staged first"), ("b", "Typing second")] {
        assert!(edges.iter().any(|edge| {
            edge.to_anchor.as_ref().unwrap().key == key && edge.metadata["outcome"] == outcome
        }));
    }
}

#[gpui::test]
fn single_target_self_link_keyboard_conflict_retains_input(cx: &mut TestAppContext) {
    let (_temp, g) = shipped();
    let a = add(&g, "event", "Scene", json!({}));
    let b = add(&g, "event", "Scene", json!({}));
    let edge =
        Edge::new(a, b, EdgeType::new("within")).with_metadata("detail".into(), "Start".into());
    put(&g, edge);
    let (panel, cx) = open_panel(g.clone(), a, cx);
    relationships(cx);
    cx.update(|w, cx| {
        UiTheme::set_sizes(cx, 24., 22.);
        w.set_rem_size(px(22.));
    });
    cx.simulate_resize(size(px(260.), px(3400.)));
    cx.run_until_parked();
    let name = open_edge(cx, "within");
    cx.update(|w, _| {
        for label in ["Cancel", "Stage", "Unlink"] {
            let b = snapshots(w)
                .into_iter()
                .find(|s| s.label() == Some(label))
                .unwrap()
                .bounds();
            assert!(
                b.left() >= px(0.) && b.right() <= px(260.) && b.size.width > px(0.),
                "{label}: {b:?}"
            );
        }
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|w, _| {
        assert_eq!(
            snapshots(w)
                .into_iter()
                .find(|s| s.label() == Some(&name))
                .unwrap()
                .focused(),
            Some(true)
        )
    });
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    pick(cx, "Choose owner", &a.to_string());
    click_control(cx, "Stage");
    click_control(cx, "Confirm replacement");
    save(&panel, cx);
    assert!(g.get_relationships(b).unwrap().is_empty());
    let mut peer = g.get_relationships(a).unwrap().remove(0);
    assert_eq!((peer.from, peer.to), (a, a));
    open_edge(cx, "within");
    type_field(cx, "relationship-detail", "My revision");
    click_control(cx, "Stage");
    peer.metadata
        .insert("detail".into(), "External revision".into());
    put(&g, peer.clone());
    panel.update(cx, |p, cx| {
        assert!(p.save_active_tab(cx).has_failures());
        assert!(p.tabs[0].dirty);
        assert_eq!(
            p.incident(0)[&EdgeKey::from(&peer)].metadata["detail"],
            "My revision"
        );
    });
    assert_eq!(g.get_relationships(a).unwrap(), vec![peer]);
}

#[gpui::test]
fn two_pickers_use_saved_peer_facts_and_enum_and_follow_keys_through_remote_reorder(
    cx: &mut TestAppContext,
) {
    use u_forge_core::schema::package::load_chain;
    let temp = TempDir::new().unwrap();
    let g = Arc::new(KnowledgeGraph::new(temp.path()).unwrap());
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../defaults/example_data/asterion/ontology");
    let chain = load_chain(&path, "u-forge-default", 1).unwrap();
    let mut candidate = chain[0].source().clone();
    let actor = candidate.definitions.get_mut("actor").unwrap();
    actor["properties"]["rumors"]["visibility"] = json!("public");
    actor["properties"]["unclassified"] = json!({"type":"string"});
    actor["edgeRules"]["compares"] = json!({
        "endpoints":[{"sourceCollection":"rumors","targetType":"actor","targetCollection":"objectives"}],
        "properties":{"direction":{"type":"enum","required":true,"validation":{"allowed_values":["for","against"]}}}
    });
    g.get_schema_manager()
        .save_schema(candidate.validate(None).unwrap().definition())
        .unwrap();
    let source = add(
        &g,
        "actor",
        "Witness",
        json!({"rumors":[{"id":"same","claim":"Saved report"},{"id":"other","claim":"Another"}]}),
    );
    let target = add(
        &g,
        "actor",
        "Reader",
        json!({"objectives":[{"id":"same","aim":"Locate records"}]}),
    );
    let empty = add(
        &g,
        "actor",
        "Empty",
        json!({"rumors":[{"id":"same","claim":"Old","retired":true}]}),
    );
    let (panel, cx) = open_panel(g.clone(), source, cx);
    cx.simulate_resize(size(px(540.), px(3600.)));
    cx.run_until_parked();
    panel.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(contains(cx, "unclassified · Unmarked"));
    assert!(contains(cx, "Saved report · Public"));
    click_control(cx, "Inspect rumors same");
    click_control(cx, "Correct rumors same");
    type_field(cx, "item-rumors-same-claim", "Unsaved report");
    panel.update(cx, |p, cx| {
        assert!(p.tabs[0].dirty);
        p.open_or_focus_tab(target, cx);
        cx.notify();
    });
    cx.run_until_parked();
    click_control(cx, "Relationships");
    pick(
        cx,
        "Add relationship",
        "Incoming compares actor objectives rumors",
    );
    pick(cx, "Choose owner", &empty.to_string());
    assert!(contains(cx, "No active rumors item"));
    click_control(cx, "Stage");
    assert!(g.get_relationships(target).unwrap().is_empty());
    pick(cx, "Choose owner", &source.to_string());
    pick(cx, "From rumors", "#same");
    pick(cx, "To objectives", "#same");
    assert!(contains(cx, "Saved report"));
    assert!(!contains(cx, "Unsaved report"));
    click_control(cx, "for");
    let mut saved = g.get_object(source).unwrap().unwrap();
    saved.properties["rumors"].as_array_mut().unwrap().reverse();
    g.update_object(saved).unwrap();
    click_control(cx, "Stage");
    save(&panel, cx);
    panel.read_with(cx, |p, _| {
        assert!(p.tabs[0].dirty);
        assert_eq!(
            p.tabs[0].edited_values["rumors"][0]["claim"],
            "Unsaved report"
        );
    });
    let edge = g.get_relationships(source).unwrap().remove(0);
    assert_eq!(edge.metadata["direction"], "for");
    assert_eq!(
        edge.from_anchor.as_deref(),
        Some(&EdgeAnchor::new("rumors", "same"))
    );
    assert_eq!(
        edge.to_anchor.as_deref(),
        Some(&EdgeAnchor::new("objectives", "same"))
    );
    assert_eq!(
        g.get_object(source).unwrap().unwrap().properties["rumors"][1]["claim"],
        "Saved report"
    );
    panel.update(cx, |p, cx| {
        assert_eq!(p.incident(0).get(&EdgeKey::from(&edge)), Some(&edge));
        assert!(p.tabs[0].baseline.original().unwrap().edges().is_empty());
        p.activate_tab(0, cx);
    });
    cx.run_until_parked();
    assert!(contains(cx, "Unsaved report · Public · 1 links"));
    let open = cx.update(|w, _| {
        snapshots(w)
            .into_iter()
            .find_map(|s| {
                s.label()
                    .filter(|l| {
                        l.starts_with("Open ") && l.contains("rumors:") && l.contains("compares")
                    })
                    .map(str::to_owned)
            })
            .unwrap()
    });
    click_control(cx, &open);
    assert!(contains(cx, "Selected: for"));
    assert!(contains(cx, "Locate records"));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    panel.update(cx, |p, cx| p.activate_tab(1, cx));
    cx.run_until_parked();
    open_edge(cx, "compares");
    click_control(cx, "Unlink");
    save(&panel, cx);
    panel.update(cx, |p, cx| {
        assert!(p.incident(0).is_empty());
        assert!(p.save_tab(0, cx).has_failures());
        assert_eq!(
            p.tabs[0].edited_values["rumors"][0]["claim"],
            "Unsaved report"
        );
    });
}

#[gpui::test]
fn inactive_unsupported_and_untouched_exact_rows_survive_unrelated_save(cx: &mut TestAppContext) {
    let (_temp, g) = shipped();
    let a = add(
        &g,
        "actor",
        "A",
        json!({"secrets":[{"id":"key","fact":"A note"}]}),
    );
    let b = add(&g, "actor", "B", json!({}));
    put(
        &g,
        Edge::new(a, b, EdgeType::new("shared_with"))
            .with_from_anchor(EdgeAnchor::new("secrets", "key"))
            .with_metadata("message".into(), "A story".into()),
    );
    put(
        &g,
        Edge::new(a, b, EdgeType::new("stance_toward"))
            .with_metadata("stance".into(), "Friendly".into()),
    );
    let before = g.get_relationships(a).unwrap();
    let (panel, cx) = open_panel(g.clone(), a, cx);
    relationships(cx);
    panel.update(cx, |p, cx| {
        // The shared graph view may temporarily omit the peer.
        p.snapshot.write().id_to_idx.remove(&b);
        p.tabs[0]
            .edited_values
            .insert("role".into(), json!("miller"));
        p.tabs[0].recompute_dirty();
        cx.notify();
    });
    cx.run_until_parked();
    assert!(contains(cx, "retained"));
    save(&panel, cx);
    let after = g.get_relationships(a).unwrap();
    assert_eq!(after.len(), 2);
    assert!(before.iter().all(|e| after.contains(e)));
}
