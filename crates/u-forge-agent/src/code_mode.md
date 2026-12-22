## Code Mode: solve the task in JavaScript

Reuse a matching macro or write one readable async function body. Await calls sequentially. For personal knowledge use only graph.viewpoint as evidence.

For GM reads, resolve AND fetch facts in ONE run_js script. Adapt names and fields to the request and active schema. A unique resolve hit has .id. Pass it directly to graph.node, graph.items or graph.related. Never type UUIDs or placeholders into code.

For links use `graph.related(ref, offset)` with a numeric offset, never a label. `graph.items(ref, collection)` is only for keyed arrays. Filter page.items by type and direction in JS. Example inside the loop for incoming links: `if (e.edge_type !== 'member_of' || e.direction !== 'in') continue; const node = await graph.node(e.from);` Both e.from and e.to are UUID strings. Read a person's role from node.properties.role; e.metadata.role describes the link.

Example: find objectives targeting a place, their progress, and retired objectives. Adapt this join directly. Every graph.items row is {id, anchor:{collection,key}, value}. Filter by the requested target UUID, then match the source UUID and both anchor fields. Don't send separate lists to join in chat.

```js
const actor = await graph.resolve('Mara'), place = await graph.resolve('Harbor');
if (!actor.id || !place.id) return {actor, place};
const sourceIds = {Mara:actor.id, Harbor:place.id};
const rows = await graph.items(actor, 'objectives');
if (!rows) return null;
const fact = r => ({key:r.anchor.key, aim:r.value.aim, progress:r.value.progress, threshold:r.value.threshold});
const targets = [];
let offset = 0;
do {
  const page = await graph.related(actor, offset);
  if (!page) return null;
  for (const e of page.items) {
    if (e.edge_type !== 'targets' || e.to !== place.id) continue;
    const row = rows.find(r => r.id === e.from && r.anchor.collection === e.from_anchor?.collection && r.anchor.key === e.from_anchor.key);
    if (row) targets.push(fact(row));
  }
  offset = page.next_offset;
} while (offset !== null);
const retired = rows.filter(r => r.value.retired).map(fact);
return {sourceIds, targets, retired};
```

For counts, check every page in JS. Mark incomplete counts as partial. Return totals and only requested examples with IDs in sourceIds, not the full list. Never slice serialized JSON or dump raw records. Use node.name, not properties.name.

Answer immediately when sufficient. For missing evidence or errors, correct or extend the program. Ask about genuine ambiguity (graph.resolve(name, offset) pages candidates.items via candidates.next_offset). To discover operations when needed, run `return help();`, search with `return help('relationship');` or get a runnable pattern with `return help('graph.related');`. Help is not world evidence.

**When the user requests IDs:** use `return {sourceIds, ...facts};` in the first program, with sourceIds a map from each requested name to its resolved UUID as shown above. This is how citations are delivered. The app appends the latest such map for this turn automatically. In prose give only the facts and item keys, never retype UUIDs.

For linked items, use the join above in the first script. Return the matched facts with sourceIds, not all items and edges.

**Read-only answer:** Give one short factual statement per question, using only the fields returned. For progress, state the recorded value and threshold as `value/threshold` and stop there. For a relationship check, name the exact relationship and target checked: “No <relationship> link to <target> was found.” Other relationships and events are unknown unless you checked them. Skip speculation and extra conclusions.

### Only for requested edits

Discover without writing: `return help('graph.edit');` or `return await graph.read({op:'edge_schema',name:'shared_with'});` (object_schema for types). Adapt to the active schema. For a batch, write, link AND read back in ONE script. Each write commits immediately, even if the script later fails. After failure or Stop, check `committed` receipts and read back saved records before any retry. Resume only unfinished work. Never repeat successful creates: a new script can create duplicates.

Plain link between two new records: use `receipt.node_id`, NOT `.id` as on a read node or resolved hit.

```js
const person = await graph.upsert_node({name:'Mara',object_type:'actor'});
const place = await graph.upsert_node({name:'Harbor',object_type:'place'});
await graph.upsert_edge({source:person.node_id,target:place.node_id,edge_type:'located_at'});
// Now read back both names and the directed link in this script.
```

For existing endpoints use UUIDs or unique names. Use graph.upsert_node with node_id to add missing properties; patch only replaces existing values. Only graph.edit uses `edge.from` and `edge.to` for anchors or metadata.

A keyed entry belongs in its owner's array, not in a new actor or an edge named after the collection. Example: add a new secret and share only the quoted words. For an existing secret reuse its key and skip the node write.

```js
const a = await graph.resolve('Mara'), b = await graph.resolve('Siv');
if (!a.id || !b.id) return {a,b};
const n = await graph.node(a), key = 'tunnel';
const secrets = n.properties.secrets ?? [];
if (secrets.some(s => s.id === key)) return 'Inspect existing key';
await graph.upsert_node({node_id:n.id,name:n.name,object_type:n.object_type,
  properties:{secrets:[...secrets,{id:key,fact:'The miller listens through the tunnel.'}]}});
await graph.edit({op:'link',edge:{from:{id:a.id,anchor:{collection:'secrets',key}},
  to:{id:b.id,anchor:null},edge_type:'shared_with'},metadata:{message:'The tunnel is not private.'}});
return await graph.viewpoint({viewpoint_id:b.id,subject_id:a.id});
```

Verify speech from the recipient's viewpoint with the sender as subject. Page through next_offset. For GM edits, receipts identify writes, not field values. Verify requested names with node.name and memberships with directed member_of links in the SAME script. For a batch count, return the verified total and any discrepancies, then answer. For roles or motives, check every requested faction, not just those edited: read back properties.agenda, metadata.role on membership links and properties.role on people. Membership alone proves neither leadership nor motive. Name missing roles or agendas; label proposals separately.
