use super::*;
use u_forge_core::ObjectBuilder;

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn raw_batches_keep_each_input_and_its_own_continuation() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let result = inventory::saved(&graph, r#"
        const a = (await graph.resolve('Lantern A')).id;
        const hub = (await graph.resolve('Admiral')).id;
        const isolate = (await graph.resolve('Hidden isolate')).id;
        const missing = '00000000-0000-0000-0000-000000000000';
        const ids = [hub, missing, isolate, a, hub, 'invalid', a];
        const nodes = await graph.read({op:'nodes', ids, properties:['situations']});
        const inputs = ids.map((id,i) => ({id, offset:i === 4 ? 32 : 0}));
        const pages = await graph.read({op:'edges_many',inputs});
        for (let i = 0; i < ids.length; ++i) {
          if (i === 5) continue;
          if (nodes[i].id !== ids[i] || pages[i].id !== ids[i]) throw Error('owner');
          const single = await graph.read({op:'edges',...inputs[i]});
          if (JSON.stringify(pages[i].value) !== JSON.stringify(single)) throw Error('edges');
        }
        return {nodes, counts:pages.map(p => p.value ? [p.value.items.length,p.value.next_offset] : p.error ?? null)};
    "#).await;
    assert_eq!(
        result["counts"],
        json!([
            [32, 32],
            null,
            [0, null],
            [5, null],
            [3, null],
            "invalid UUID",
            [5, null]
        ])
    );
    let rows = &result["nodes"];
    assert!(rows[1]["value"].is_null());
    assert_eq!(rows[2]["value"]["name"], "Hidden isolate");
    assert_eq!(rows[2]["value"]["properties"], json!({}));
    assert_eq!(
        rows[3]["value"]["properties"],
        json!({"situations":[{"issue":"Blackout","status":"live"}]})
    );
    assert_eq!(rows[0], rows[4]);
    assert_eq!(rows[5]["error"], "invalid UUID");
    assert_eq!(rows[3], rows[6]);
    Ok(())
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn raw_batches_fit_an_inventory_page_or_refuse_before_returning_rows() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let binding = graph.begin_mutation_run(None, false).unwrap();
    let result = turn(
        &graph,
        &binding,
        r#"
        const id = (await graph.inventory()).items[0].id;
        const sizes = [];
        for (const n of [0,32,33]) {
          const ids = Array(n).fill(id);
          for (const args of [{op:'nodes', ids},{op:'edges_many',inputs:ids.map(id=>({id}))}]) {
            try { sizes.push((await graph.read(args)).length); }
            catch { sizes.push('refused'); }
          }
        }
        return sizes;
    "#,
    )
    .await;
    assert_eq!(result["refused"], json!([6, 7]), "{result}");
    assert_eq!(result["value"], r#"[0,0,32,32,"refused","refused"]"#);
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn oversized_selected_property_does_not_lose_siblings() -> anyhow::Result<()> {
    let (graph, _dir, _, sanctum, _) = graph_with_edge_contract();
    let mut edit = graph.begin_patch(sanctum)?;
    // Fits as a JSON row, not as text inside the host reply frame.
    edit.node
        .set_property("description".into(), "\"".repeat(2_100_000));
    graph.commit_edit(&edit, &CancellationToken::new())?;
    let result = inventory::saved(&graph, r#"
        const ids = [];
        for (const name of ['Guardian','Sanctum','Intruder']) ids.push((await graph.resolve(name)).id);
        const selected = await graph.read({op:'nodes',ids,properties:['description']});
        const identity = await graph.read({op:'nodes',ids});
        return {selected,identity};
    "#).await;
    assert_eq!(result["selected"][0], result["identity"][0]);
    assert_eq!(result["selected"][2], result["identity"][2]);
    assert_eq!(result["selected"][1]["id"], json!(sanctum));
    assert!(result["selected"][1]["error"].is_string());
    assert_eq!(result["identity"][1]["value"]["properties"], json!({}));
    Ok(())
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn batch_helpers_keep_direction_both_anchors_and_other() {
    let (graph, _dir, from, to) = precise::world();
    let rows = inventory::saved(&graph, &format!(r#"
        const ids = ['{from}'.replaceAll('-','').toUpperCase(), 'urn:uuid:{to}', '{from}'];
        const nodes = await graph.nodes(ids, ['objectives','absent']);
        const edges = await graph.relatedMany(ids);
        for (const [i,id] of ids.entries()) {{
          const node = await graph.node(id);
          if (nodes[i].id !== node.id ||
              JSON.stringify(nodes[i].value.properties) !== JSON.stringify(node.properties) ||
              JSON.stringify(edges[i].value) !== JSON.stringify(await graph.related(id))) throw Error('mismatch');
        }}
        return edges;
    "#)).await;
    assert_eq!(rows[0], rows[2]);
    for (i, direction, other) in [(0, "out", to), (1, "in", from)] {
        let items = rows[i]["value"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        for edge in items {
            assert_eq!(edge["direction"], direction);
            assert_eq!(edge["other"], json!(other));
            assert_eq!(edge["edge_type"], "depends_on");
            assert_eq!(edge["from_anchor"]["collection"], "objectives");
            assert_eq!(edge["to_anchor"]["collection"], "objectives");
        }
    }
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn filtered_batch_pages_keep_offsets_and_gm_scope() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let result = inventory::saved(&graph, r#"
        const a = await graph.resolve('Lantern A'), hub = await graph.resolve('Admiral');
        const hidden = await graph.resolve('Hidden isolate');
        const [gm] = await graph.nodes([hidden]);
        const view = await graph.viewpoint({viewpoint_id:a.id,subject_id:hidden.id});
        const filters = {edge_type:'stance_toward',direction:'self'};
        const [first,self] = await graph.relatedMany([hub,a],filters);
        const [last] = await graph.relatedMany([{id:hub.id,offset:first.value.next_offset}],filters);
        const [shared] = await graph.relatedMany([a],{edge_type:'shared_with',direction:'out'});
        return {first:first.value, last:last.value, self:self.value.items.map(e => [e.direction,e.other === a.id]),
          keys:shared.value.items.map(e => e.from_anchor.key).sort(), name:gm.value.name,view:view.records};
    "#).await;
    assert_eq!(
        result,
        json!({
            "first":{"items":[],"next_offset":32},"last":{"items":[],"next_offset":null},
            "self":[["self",true]],"keys":["one","two"],"name":"Hidden isolate","view":[]
        })
    );
    for helper in ["nodes", "relatedMany"] {
        let doc = inventory::saved(&graph, &format!("return help('graph.{helper}');")).await;
        let sample = inventory::saved(&graph, doc["example"].as_str().unwrap()).await;
        assert_eq!(sample.as_array().unwrap().len(), 3);
        assert!(
            sample
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row.get("error").is_none())
        );
    }
    Ok(())
}

// Measure actual UTF-8 reply text (before the pipe envelope), not re-encoded
// JS numbers or derived edge fields. Replay via public helpers without counters
// to estimate only the final result with its receipts, never intermediate rows.
const SCAN: &str = r#"
const stats = {inventory:0, schema:0, data:0, bytes:0, peak:0};
async function raw(kind, args) {
  const text = await tools.read(args);
  stats[kind]++;
  let bytes = 0;
  for (const c of text) {
    const n = c.codePointAt(0);
    bytes += n < 128 ? 1 : n < 2048 ? 2 : n < 65536 ? 3 : 4;
  }
  stats.bytes += bytes;
  if (kind === 'data') stats.peak = Math.max(stats.peak, bytes);
  return JSON.parse(text);
}
const inventory = cursor => measure ? raw('inventory', {op:'inventory',cursor}) : graph.inventory(cursor);
const types = new Set();
const report = {enumerated:0, read:0, complete:0, incidents:0, live:0};
let cursor, revision;
do {
  const page = await inventory(cursor);
  revision ??= page.revision;
  if (page.revision !== revision) throw Error('changed');
  report.enumerated += page.items.length;
  for (const {object_type:name} of page.items) {
    if (types.has(name)) continue;
    const args = {op:'object_schema',name};
    if (!(await (measure ? raw('schema', args) : graph.read(args)))) throw Error('schema');
    types.add(name);
  }
  for (const {id} of page.items) {
    const node = await (measure ? raw('data',{op:'node',id}) : graph.node(id));
    if (node.id !== id) throw Error('owner');
    report.read++;
    report.live += (node.properties.situations ?? []).filter(s => s.status === 'live').length;
    let offset = 0;
    do {
      const links = await (measure ? raw('data',{op:'edges',id,offset}) : graph.related(id,offset));
      report.incidents += links.items.length;
      offset = links.next_offset;
    } while (offset !== null);
    report.complete++;
  }
  cursor = page.next_cursor;
} while (cursor !== null);
if ((await inventory()).revision !== revision) throw Error('changed');
return measure ? {report, stats} : report;
"#;

async fn scan(
    graph: &Arc<KnowledgeGraph>,
    count: usize,
    incidents: usize,
    live: usize,
    data: usize,
) {
    let measured = inventory::saved(graph, &format!("const measure = true; {SCAN}")).await;
    let stats = &measured["stats"];
    let (report, output) =
        inventory::saved_result(graph, &format!("const measure = false; {SCAN}")).await;
    assert_eq!(measured["report"], report);
    assert_eq!(
        report,
        json!({"enumerated":count,"read":count,"complete":count,"incidents":incidents,"live":live})
    );
    assert_eq!(stats["inventory"], count.div_ceil(32) + 1);
    assert_eq!(stats["schema"], 2);
    assert_eq!(stats["data"], data);
    eprintln!(
        "individual: {report} {stats} result={} bytes, {} estimated tokens",
        output.len(),
        crate::estimate_tokens(&output).tokens
    );
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn measure_inventory_scans() -> anyhow::Result<()> {
    let (graph, _dir, guardian, sanctum, intruder) = graph_with_edge_contract();
    graph.connect_objects_str(guardian, sanctum, "protects")?;
    // One directed edge and one isolate.
    scan(&graph, 3, 2, 0, 6).await;

    let dir = TempDir::new()?;
    let shared = Arc::new(discovery::world(dir.path())?);
    // One self-edge counts once. Admiral needs a second page.
    scan(&shared, 41, 79, 1, 83).await;

    // Extend the small graph into a chain of 88 nodes, no extra pages.
    graph.connect_objects_str(intruder, guardian, "knows")?;
    let mut prev = intruder;
    for i in 3..88 {
        let id =
            ObjectBuilder::custom("character".into(), format!("Guard {i}")).add_to_graph(&graph)?;
        graph.connect_objects_str(id, prev, "knows")?;
        prev = id;
    }
    scan(&graph, 88, 174, 0, 176).await;
    Ok(())
}
