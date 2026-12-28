use super::*;
use u_forge_core::ObjectBuilder;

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
