use super::*;
use u_forge_core::ObjectBuilder;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn batch_visitors_follow_each_input_until_finished_failed_or_stopped() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let result = inventory::saved(
        &graph,
        r#"
        const hub = await graph.resolve('Admiral'), lantern = await graph.resolve('Lantern A');
        const missing = '00000000-0000-0000-0000-000000000000';
        const read = graph.relatedMany, calls = [], visits = [];
        graph.relatedMany = async (refs, filters) => {
          calls.push(refs.map(ref => ref.offset));
          return read(refs, filters);
        };
        const stopped = await graph.relatedManyPages([hub, lantern], async () => false);
        const status = await graph.relatedManyPages(
          [hub, missing, lantern, 'bad', hub.id.toUpperCase()],
          (page, i) => visits.push([i, page.items.length, page.next_offset]),
          {direction:'self'}
        );
        const sample = await graph.relatedManyPages([hub], () => {});
        return {calls, visits, stopped, sample, complete:status.complete,
          errors:status.errors.map(e => [e.index, e.offset, e.error])};
        "#,
    )
    .await;
    assert_eq!(
        result,
        json!({
            "calls":[[0,0],[0,0,0,0,0],[32,32],[0],[32]],
            "visits":[[0,0,32],[2,1,null],[4,0,32],[0,0,null],[4,0,null]],
            "stopped":{"complete":false,"stopped":true,"errors":[]},
            "sample":{"complete":true,"stopped":false,"errors":[]},
            "complete":false,
            "errors":[[1,0,"Missing relationship owner"],[3,0,"invalid UUID"]]
        })
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn batch_continuation_failures_keep_only_finished_inputs() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let result = inventory::saved(
        &graph,
        r#"
        const hub = await graph.resolve('Admiral'), lantern = await graph.resolve('Lantern A');
        const read = graph.relatedMany, results = [];
        for (const fault of ['missing','repeat','throw']) {
          graph.relatedMany = async (refs, filters) => {
            if (!refs[0].offset) return read(refs, filters);
            if (fault === 'throw') throw Error('interrupted');
            const rows = await read(refs, filters);
            if (fault === 'missing') rows[0].value = null;
            else rows[0].value.next_offset = refs[0].offset;
            return rows;
          };
          const finished = [], counts = [0,0,0];
          const status = await graph.relatedManyPages([hub, lantern, hub], (page, i) => {
            counts[i] += page.items.length;
            if (page.next_offset === null) finished.push([i, counts[i]]);
          });
          results.push({finished, complete:status.complete, stopped:status.stopped,
            errors:status.errors.map(e => [e.index, e.offset, e.error])});
        }
        return results;
        "#,
    )
    .await;
    assert_eq!(
        result,
        json!([
            {"finished":[[1,5],[2,35]],"complete":false,"stopped":false,
             "errors":[[0,32,"Missing relationship owner"]]},
            {"finished":[[1,5],[2,35]],"complete":false,"stopped":false,
             "errors":[[0,32,"Invalid or repeated relationship offset"]]},
            {"finished":[[1,5]],"complete":false,"stopped":false,
             "errors":[[0,32,"Error: interrupted"],[2,32,"Error: interrupted"]]}
        ])
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn empty_uuid_only_fails_its_own_batch_row() {
    let (graph, _dir, guardian, sanctum, _) = graph_with_edge_contract();
    let result = inventory::saved(
        &graph,
        r#"
        const a = await graph.resolve('Guardian'), b = await graph.resolve('Sanctum');
        const results = {};
        for (const helper of ['nodes', 'relatedMany']) {
          try { results[helper] = await graph[helper]([a.id, '', b, {id:''}, a]); }
          catch (error) { results[helper] = error.message; }
        }
        return results;
    "#,
    )
    .await;
    for helper in ["nodes", "relatedMany"] {
        let rows = &result[helper];
        assert_eq!(rows[0]["id"], json!(guardian), "{result}");
        assert_eq!(rows[1], json!({"id":null,"error":"invalid UUID"}));
        assert_eq!(rows[2]["id"], json!(sanctum));
        assert!(rows[0]["value"].is_object() && rows[2]["value"].is_object());
        assert_eq!(rows[3], rows[1]);
        assert_eq!(rows[4], rows[0]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn oversized_selected_property_does_not_lose_siblings() -> anyhow::Result<()> {
    let (graph, _dir, _, sanctum, _) = graph_with_edge_contract();
    let mut edit = graph.begin_patch(sanctum)?;
    // A wide selected property exceeds the batch reply budget.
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn related_and_help_accept_uuid_and_whitespace_variants() {
    let (graph, _dir, from, to) = precise::world();
    let code = format!(
        r#"
        const id = "{from}".toUpperCase();
        for (const ref of [id, id.replaceAll("-", ""), "{{" + id + "}}", "urn:uuid:" + id]) {{
            const [edge] = (await graph.related(ref)).items;
            if (edge.direction !== "out" || edge.other !== "{to}") return false;
        }}
        return !!help("  JoIn\t\n\u00a0anchored  ")["graph.related"] &&
            !!help("  ")["graph.resolve"] && !help("join absent")["graph.related"];
    "#
    );
    assert_eq!(inventory::saved(&graph, &code).await, true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn large_batch_keeps_small_siblings() -> anyhow::Result<()> {
    check_large_batch('x', "Intruder").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn large_batch_with_wide_selections_keeps_small_siblings() -> anyhow::Result<()> {
    check_large_batch('—', "Intruder").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn large_batch_with_only_a_wide_final_sibling_keeps_it() -> anyhow::Result<()> {
    check_large_batch('x', "Intruder—").await
}

async fn check_large_batch(first: char, last: &str) -> anyhow::Result<()> {
    let (graph, _dir, _, sanctum, intruder) = graph_with_edge_contract();
    let mut edit = graph.begin_patch(sanctum)?;
    edit.node.set_property(
        "description".into(),
        format!("{first}{}", "x".repeat(262143)),
    );
    graph.commit_edit(&edit, &CancellationToken::new())?;
    let mut edit = graph.begin_patch(intruder)?;
    edit.node.name = last.into();
    graph.commit_edit(&edit, &CancellationToken::new())?;

    let summary = inventory::saved(
        &graph,
        r#"
        const a = (await graph.resolve('Guardian')).id;
        const b = (await graph.resolve('Sanctum')).id;
        const c = (await graph.inventory()).items.find(row => row.name.startsWith('Intruder')).id;
        const ids = [a, ...Array(30).fill(b), c];
        function sample(node) {
          const text = node.properties.description;
          return text ? [text[0],text.length] : node.name;
        }
        const singles = [];
        for (const id of ids) singles.push(sample(await graph.node(id)));
        const rows = await graph.nodes(ids, ['description']);
        return {singles, batch:rows.map(({id,value,error},i) =>
          id !== ids[i] ? 'wrong ID' : error ?? sample(value))};
    "#,
    )
    .await;
    let singles = summary["singles"].as_array().unwrap();
    let batch = summary["batch"].as_array().unwrap();
    assert_eq!(singles.len(), 32);
    assert_eq!(batch.len(), 32);
    assert_eq!(batch[0], "Guardian");
    assert_eq!(batch[31], last);
    let expected = json!([first, 262144]);
    let accepted = batch[1..31]
        .iter()
        .take_while(|sample| **sample == expected)
        .count();
    assert!((1..30).contains(&accepted));
    assert_eq!(batch[1..=accepted], singles[1..=accepted]);
    assert!(singles[1..31].iter().all(|sample| *sample == expected));
    assert!(
        batch[1 + accepted..31]
            .iter()
            .all(|error| error == "Batch full; read this input separately")
    );
    eprintln!(
        "first={first} last={last}: {accepted}/30 large selections fit, both small siblings retained"
    );
    Ok(())
}

// Measure actual UTF-8 reply text (before the native envelope), not re-encoded
// JS numbers or derived edge fields. Replay via public helpers without counters
// to estimate only the final result with its receipts, never intermediate rows.
const SCAN: &str = r#"
const stats = {inventory:0, schema:0, data:0, bytes:0, peak:0, owners:0};
async function raw(kind, args) {
  const text = await tools.read(args);
  stats[kind]++;
  let bytes = 0;
  for (const c of text) {
    const n = c.codePointAt(0);
    bytes += n < 128 ? 1 : n < 2048 ? 2 : n < 65536 ? 3 : 4;
  }
  stats.bytes += bytes;
  if (kind === 'data') {
    stats.peak = Math.max(stats.peak, bytes);
    stats.owners = Math.max(stats.owners, args.ids?.length ?? args.inputs?.length ?? 1);
  }
  return JSON.parse(text);
}
const inventory = cursor => measure ? raw('inventory', {op:'inventory',cursor}) : graph.inventory(cursor);
async function nodes(ids) {
  if (width === 1) {
    const [id] = ids;
    const value = await (measure ? raw('data',{op:'node',id}) : graph.node(id));
    return [{id:value.id,value}];
  }
  const properties = ['situations'];
  return measure ? raw('data',{op:'nodes',ids,properties}) : graph.nodes(ids,properties);
}
async function edges(inputs) {
  if (width === 1) {
    const [{id,offset}] = inputs;
    const value = await (measure ? raw('data',{op:'edges',id,offset}) : graph.related(id,offset));
    return [{id,value}];
  }
  return measure ? raw('data',{op:'edges_many',inputs}) : graph.relatedMany(inputs);
}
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
  for (let start = 0; start < page.items.length; start += width) {
    const ids = page.items.slice(start,start + width).map(row => row.id);
    const totals = new Map();
    for (const [i,{id,value}] of (await nodes(ids)).entries()) {
      if (id !== ids[i] || !value) throw Error('owner');
      report.read++;
      report.live += (value.properties.situations ?? []).filter(s => s.status === 'live').length;
      totals.set(id,0);
    }
    let pending = ids.map(id => ({id,offset:0}));
    while (pending.length) {
      let rows;
      try { rows = await edges(pending); }
      catch {
        report.interrupted = pending.map(({id,offset}) =>
          ({owner:page.items.find(row => row.id === id).name,offset}));
        break;
      }
      const next = [];
      for (const [i,{id,value}] of rows.entries()) {
        if (id !== pending[i].id || !value) throw Error('page');
        const count = totals.get(id) + value.items.length;
        if (value.next_offset !== null) {
          totals.set(id,count);
          next.push({id,offset:value.next_offset});
        } else {
          report.incidents += count;
          report.complete++;
        }
      }
      pending = next;
    }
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
) -> anyhow::Result<()> {
    let expected =
        json!({"enumerated":count,"read":count,"complete":count,"incidents":incidents,"live":live});
    for width in [1, 4, 8, 16, 32] {
        let program = |measure: bool| format!("const measure={measure}, width={width}; {SCAN}");
        if width == 1 && data + count.div_ceil(32) + 4 > 128 {
            // A single-owner scan cannot finish in this native tree. The
            // batched forms below must still return every owner and incident.
            let agent = Arc::new(GraphAgent::graph_only(graph.clone()).unwrap());
            let (reply, attempts) = crate::tests::saved_writes::reported(
                &agent,
                &crate::ScriptMacro {
                    name: "scan".into(),
                    description: String::new(),
                    params: Default::default(),
                    code: program(false),
                },
                graph.begin_mutation_run(None, false)?,
            )
            .await?;
            assert!(attempts.is_empty());
            assert!(
                reply["error"]
                    .as_str()
                    .unwrap()
                    .contains("tool call budget exceeded"),
                "{reply}"
            );
            assert!(reply.get("value").is_none());
            continue;
        }
        let measured = inventory::saved(graph, &program(true)).await;
        let stats = &measured["stats"];
        let (report, output) = inventory::saved_result(graph, &program(false)).await;
        assert_eq!(measured["report"], expected);
        assert_eq!(report, expected);
        assert_eq!(stats["inventory"], count.div_ceil(32) + 1);
        assert_eq!(stats["schema"], 2);
        assert_eq!(stats["owners"], width.min(count));
        let extra_pages = data - 2 * count;
        let starts = 2 * count.div_ceil(width) + extra_pages;
        assert_eq!(stats["data"], starts);
        if width > 1 {
            assert!(starts < data);
            // Include Pi’s initial library snapshot.
            assert!(1 + count.div_ceil(32) + 1 + 2 + starts <= 128);
        }
        eprintln!(
            "width={width}: {report} {stats} result={} bytes, {} estimated tokens",
            output.len(),
            crate::estimate_tokens(&output).tokens
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn measure_inventory_scans() -> anyhow::Result<()> {
    let (graph, _dir, guardian, sanctum, intruder) = graph_with_edge_contract();
    graph.connect_objects_str(guardian, sanctum, "protects")?;
    // One directed edge and one isolate.
    scan(&graph, 3, 2, 0, 6).await?;

    let dir = TempDir::new()?;
    let shared = Arc::new(discovery::world(dir.path())?);
    // One self-edge counts once. Admiral needs a second page.
    scan(&shared, 41, 79, 1, 83).await?;

    // Throw only on the Admiral continuation. Keep all completed owners,
    // not the first 32 links of its unfinished neighborhood.
    let interrupted = inventory::saved(
        &shared,
        &format!(
            r#"
        const width = 32, measure = false;
        const read = graph.relatedMany;
        graph.relatedMany = inputs => {{
          if (inputs.some(input => input.offset)) throw Error('interrupted');
          return read(inputs);
        }};
        {SCAN}
    "#
        ),
    )
    .await;
    assert_eq!(
        interrupted,
        json!({
            "enumerated":41,"read":41,"complete":40,"incidents":44,"live":1,
            "interrupted":[{"owner":"Admiral","offset":32}]
        })
    );

    // Extend the small graph into a chain of 88 nodes, no extra pages.
    graph.connect_objects_str(intruder, guardian, "knows")?;
    let mut prev = intruder;
    for i in 3..88 {
        let id =
            ObjectBuilder::custom("character".into(), format!("Guard {i}")).add_to_graph(&graph)?;
        graph.connect_objects_str(id, prev, "knows")?;
        prev = id;
    }
    scan(&graph, 88, 174, 0, 176).await?;
    Ok(())
}
