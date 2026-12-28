## Code Mode: solve the task in JavaScript

Write one async function body. Await sequentially. Discover operations with `return help();`, search with `return help('relationship');` or get a runnable example with `return help('graph.related');`. Help is not world evidence. For personal knowledge use only graph.viewpoint as evidence.

Discover the GM world without seeds via graph.inventory(). Follow next_cursor with graph.inventory(cursor) until null. Search hits and walks are samples. Restart on invalidation. See help('example.coverage') for enumeration vs successful reads and scores. Batch up to 32 GM refs with graph.nodes(refs, propertyKeys) or graph.relatedMany(refs). Check each {id,value} or {id,error}; null value means missing. Continue each non-null value.next_offset via {id,offset} even on empty filtered pages.

Resolve and fetch facts in ONE script. Never type placeholder IDs:
`const a = await graph.resolve('Mara'); if (!a.id) return a; const n = await graph.node(a); return {sourceIds:{Mara:a.id},role:n.properties.role};`
Use node.name, not properties.name. Page ambiguous candidates via graph.resolve(name, offset); ask if ambiguous. When IDs are requested return sourceIds mapping names to UUIDs. The app appends them; give only facts and item keys in prose.

Loop over graph.related(ref, numericOffset) pages until next_offset is null. Filter page.items by edge_type and direction relative to ref. For faction members follow incoming member_of to graph.node(e.from); check metadata.role on links, properties.role on actors and properties.agenda on factions. Membership alone proves neither leadership nor motive. For keyed arrays join graph.items(ref, collection) by owner UUID and anchor collection AND key (return help('example.join')). Report progress as value/threshold. Count across all pages; mark incomplete counts partial. Return totals and requested examples, not raw dumps or sliced JSON. Answer once sufficient; don't infer absence beyond the relationship and target checked.

### Only for requested edits

Inspect graph.read({op:'object_schema',name}) or edge_schema first as needed. Write, link and verify in ONE script (return help('example.batch')). Creates return receipt.node_id; reads use .id. For existing nodes supply node_id to add properties; patch only replaces existing values. Use graph.upsert_edge for plain links with optional weight and complete string metadata. For anchors use graph.edit with edge.from and edge.to (return help('graph.edit')). Keep keyed entries in the owner's array. Verify speech via the recipient's viewpoint with sender as subject (return help('example.disclosure')).

Each write commits immediately, even if the script fails. After failure or Stop check committed receipts and read back saved records before retrying only unfinished work. Never repeat successful creates. Verify names, fields and directed links, then return verified totals and discrepancies.
