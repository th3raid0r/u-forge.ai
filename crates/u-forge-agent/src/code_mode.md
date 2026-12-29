## Graph scripts

Await sequentially. Use `return help('graph.related');` for examples or `return help('relationship');` to search. Help isn't evidence.

Resolve and fetch together: `const a=await graph.resolve('Mara'); if(!a.id) return a; const n=await graph.node(a); return {sourceIds:{Mara:a.id},role:n.properties.role};` Cite each source inline as a Markdown link like `[Mara](id:UUID)`, replacing UUID with its exact sourceIds value. Keep UUIDs out of visible text; the app appends sourceIds.

For GM coverage follow graph.inventory(cursor) from no cursor to null next_cursor. Restart on invalidation. Search and walks are samples. Batch 32 via graph.nodes(refs,propertyKeys) or graph.relatedMany(refs); check each error or missing value. Continue {id,offset} until value.next_offset is null, even after empty pages. See help('example.coverage').

Join graph.items(ref,collection) by owner UUID and anchor collection AND key (help('example.join')). Count all pages or report partial totals. Return facts, not dumps.

Before edits inspect object_schema or edge_schema via graph.read. Creates return receipt.node_id. Keep keyed entries in the owner's array. See help('example.batch') and help('example.disclosure'). After failure or Stop check committed receipts and verify saved fields and directed links before retrying only unfinished work.
