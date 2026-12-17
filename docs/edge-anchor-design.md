# Edge anchors on embedded properties

An edge can point to an item in a node's array without making that item a node.
In the [Sine Nomine handoff](drafts/sine-nomine/STRESS-TEST-RESULTS.md#where-the-handoff-loses-information),
`participants` identifies Siv but not the objective that reached 2/2. With
anchors the hearing can complete two different objectives on Siv, and one
of those objectives can target Eel Gate. Neither relationship changes the
recorded progress. The [Draft 5 playtest](drafts/sine-nomine/README.md) opts in explicitly; the shipped schemas do not.

## Declare the endpoints

These are three separate `.schema.json` files in one directory. The key
field must be a required string on each array item. The optional `retired`
setting names a boolean field; it is not inferred from prose or progress.

```json
{
  "name": "add_actor",
  "properties": {
    "objectives": {
      "type": "array",
      "items": {"type": "object", "properties": {
        "id": {"type": "string", "required": true},
        "aim": {"type": "string"},
        "progress": {"type": "string"},
        "retired": {"type": "boolean"}
      }}
    }
  },
  "anchors": {"objectives": {"key": "id", "retired": "retired"}},
  "anchoredEdges": [
    {"edgeType": "targets", "sourceCollection": "objectives", "targetType": "place"}
  ]
}
```

```json
{
  "name": "add_event",
  "properties": {},
  "anchoredEdges": [
    {"edgeType": "completes", "targetType": "actor", "targetCollection": "objectives"}
  ]
}
```

```json
{"name":"add_place", "properties":{}}
```

Declare `anchoredEdges` on the **source** type. Each rule allows one exact
pair. Either or both endpoints can name a collection; omitted means the node
itself, not a wildcard. Both owners must resolve in the selected relationship
namespace. The collections must be declared by their respective owners.
Anchored rules do not widen legacy source/target sets. A separate legacy
`relationship` can allow a plain edge with the same label; an `idField`
cannot share an anchored label. There is no implied cardinality or inverse
write. Undeclared anchors are rejected even in schema-less worlds.

## Write and read

The selector is `(collection, key)` relative to an owner `ObjectId`. Keys
are literal, nonblank, and unique within that collection, including retired
items. Different actors may have identical keys and aims. Reordering items,
renaming their owner and revising aims leave identity unchanged. Array
indices and display strings such as `Siv#toll-exemption` are never parsed.

```rust
let toll = EdgeAnchor::new("objectives", "toll-exemption");
let mut edit = graph.begin_patch(seal)?;
for goal in [toll.clone(), EdgeAnchor::new("objectives", "winter-supply")] {
    let edge = Edge::new(seal, siv, EdgeType::new("completes")).with_to_anchor(goal);
    edit.edges.push(EdgeEdit::Put(edge));
}
graph.commit_edit(&edit, &token)?;
let target = Edge::new(siv, gate, EdgeType::new("targets")).with_from_anchor(toll.clone());
graph.apply_mutation(GraphMutation::UpsertEdge(target))?;
let links = graph.get_anchor_relationships(siv, &toll)?; // incoming and outgoing
```

`get_relationships(owner)` includes every incident edge, with direction and
both selectors intact. `get_anchor_relationships` distinguishes a missing
item (error) from an item with no links (empty). Resolve the current value on
a node snapshot with `graph.ontology().anchor_item(&node, &toll)`. Traversal
visits owners and deduplicates by the complete directed edge key. Search
evidence appends `/from/collection/key` and/or `/to/collection/key` with
JSON Pointer escaping. Plain evidence paths are unchanged.

Use `EdgeEdit::Remove(EdgeKey::from(&edge))` to unlink an exact fact.
The legacy `delete_edge` addresses **only** the plain edge. Both standalone
puts and edits validate under the SQLite writer reservation. An edit that
changes an owner's properties must preserve every retained selector, including
edges committed by another writer after the draft was opened. Explicit
unlink and item removal can be committed together. Stale same-key edits fail.

Setting an item's retirement flag to `true` preserves the item, reserves
its key, and leaves earlier links readable and removable. New or changed
puts to it fail. Hard removal or rekeying requires unlinking all references;
after removal there is no tombstone. Reusing a key identifies the same slot,
so keep retired items to retain history. Deleting the owner still cascades.
Schema changes cannot drop or reinterpret a referenced anchor declaration.

## Compatibility and storage choice

Before [#346](https://github.com/th3raid0r/u-forge.ai/issues/346), two puts
with different objective metadata on the same `(from, to, type)` failed as
one duplicate operation. Separate commits replaced the first edge. Packing
multiple selectors into one metadata value would force sibling facts to share
payload, edits and conflict checks. A second table would duplicate traversal,
cascades and projection. Instead, [graph version 4](../crates/u-forge-core/src/graph/storage/migrations/004.sql)
adds both selectors to the existing directed key. Empty non-null column pairs
represent plain endpoints. Upgrades copy plain rows verbatim without inferring
anything from metadata. Take an [offline checkpoint](graph-checkpoint.md)
before upgrading a world; older builds cannot open version 4.

JSONL only represents node-to-node edges. **Export refuses a world with
anchored edges before touching the output file** rather than silently changing
its facts. Use a checkpoint for lossless transfer. The desktop canvas and
Details relationship controls omit anchored rows, and saving plain rows
does not delete hidden links. [Scratch authoring](scratch-authoring.md#link-an-event-to-one-objective)
supports discovery, readback, creation and guarded target replacement with
selectors. Assistant relationship writes remain node-only.

[Production regression tests](../crates/u-forge-core/tests/edge_anchor_identity.rs)
exercise reordering, duplicate aims, parallel and plain edges, inverse reads,
self-links, retirement, concurrent edits, schema changes and reopen. Run
`make test-ci` and `make test-graph-checkpoint` for offline coverage.
