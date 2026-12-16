# Edge anchors on embedded objectives

Pre-migration proposal for [#346](https://github.com/th3raid0r/u-forge.ai/issues/346).
This is not supported syntax or a database format change.

## What fails today

In the [Sine Nomine handoff](drafts/sine-nomine/STRESS-TEST-RESULTS.md#where-the-handoff-loses-information),
`participants` links the hearing to Siv, not to the particular embedded goal
that reached 2/2. The desired facts are `The second seal → completes →
Siv#toll-exemption` and `Siv#toll-exemption → targets → Eel Gate`. Joining on
aim text, an array index, or the owner alone loses information. In particular,
two completions by the same event for the same actor must be two edges.

Put two `completes` edges in a `GraphEdit` with the same event and actor IDs,
but different `metadata["objective"]` strings. `commit_edit` returns
`EditError::InvalidOperation` instead of committing two edges. On separate
commits the second replaces the first, including after reopening. This needs
no ontology to reproduce: [`EdgeKey`](../crates/u-forge-core/src/graph/edit.rs)
and the [`edges` UNIQUE constraint](../crates/u-forge-core/src/graph/storage/migrations/001.sql)
ignore metadata. When schemas are loaded, the [strict edge validator](../crates/u-forge-core/src/schema/manager.rs)
also rejects undeclared metadata. The scratch [`Connect`](../crates/u-forge-author/src/facts.rs)
takes two node UUIDs and rejects a duplicate triple. [JSONL exchange](../.rulesdir/json-data-formats.mdc#desktop-exchange)
does not export edge metadata.

The [offline test](../crates/u-forge-core/tests/edge_anchor_identity.rs)
records the current failure and exercises a separate SQLite key probe with
one collection. The probe finds both completions from the event, follows
incoming completion and outgoing target edges at the objective, and walks
back from Eel Gate to both actors' objectives. Siv and Orra start with the
same key and aim. Renaming Siv, editing the aim, reordering her objectives and
reopening leave all edges distinct. The probe refuses missing and ambiguous
keys in inserts, and an exact delete leaves the sibling and the plain edge.
The probe does not exercise production schema validation, graph edits or
exchange for the proposed representation.

```sh
UFORGE_INTEGRATION_TESTS=skip UFORGE_SKIP_EMBEDDED_LEMONADE=1 \
  cargo test --offline --locked -p u-forge-core --test edge_anchor_identity
```

## Representation comparison

| Representation | Consequences |
| --- | --- |
| One metadata string per edge | Smallest change, but cannot store independent parallel edges. The same collision also occurs in snapshots, exact delete and traversal deduplication. |
| Pack a list of anchors into one owner edge's metadata | Can preserve pairings if every entry stores both selectors, but identity, validation, inverse lookup, per-edge payload and compare-and-swap now live inside an opaque edge value. Existing readers and export cannot recover them. |
| Side table for anchored edges | Leaves the legacy table untouched. Both directions and edit snapshots then need a union, with duplicated writer, cascade, validation and projection paths. Useful only if anchored relationships intentionally remain a separate graph. |
| Extend the directed key with a selector per endpoint | One row per fact, exact writes and indexed inverse lookup. Requires widening storage and carrying the full key through every path that reads or edits these edges. **Recommended** after the contract is agreed. |

Independent edge UUIDs alone do not solve the problem: endpoint lookup and
uniqueness still need the full directed key. Separate objective nodes would
avoid the storage change but violate the embedded ownership requirement.

## Proposed identity and compatibility

- An endpoint is an owner `ObjectId` plus either no selector (the node itself)
  or `(collection, key)`. For the first implementation, support explicitly
  declared top-level arrays of objects, such as `objectives`, with a declared
  string key field on each item. No indexes, wildcard paths, arbitrary JSON
  pointers or normalized text joins. Compare collection and key literally;
  reject blank keys and require uniqueness per owner and collection, including
  retired items. Reordering, renaming or editing aim/progress does not change
  identity. Changing a key or collection is removal plus insertion, not an
  automatic retarget.
- Edge identity is `(from endpoint, to endpoint, edge type)`. `completes`
  can occur twice for the same owners and direction; upserting the identical
  full key updates only that fact. Weight, metadata and timestamps are still
  payload. Use non-null selector components (or an equivalent constrained
  representation) so SQLite `NULL` uniqueness cannot admit duplicate plain
  edges. Reserve the empty pair for an unanchored endpoint and reject partial
  selectors. Keep foreign keys to both owners and indexes that can read by
  either endpoint. No existing metadata or relationship string is interpreted
  as a selector on upgrade.
- Schema opt-in must declare both the collection/key field and the permitted
  directed pairs of endpoint types (owner type and node vs named collection).
  Select the owner's bound namespace as for other properties. Do not infer
  anchor rules from observed JSON, edge metadata or ordinary endpoint rules.
  Existing node-only validation and legacy `idField` behavior stay unchanged;
  don't extend `idField` to anchors in this slice. If an anchored rule limits
  targets, count per **source endpoint**, not per source owner. Validate key
  presence and uniqueness on owner writes, and check both resolved endpoints
  on edge writes. A schema activation that would strand an anchor is a
  conflict, not a signal to drop the selector or its edge.
- Retirement retains the embedded item and reserves its key. Propose an
  explicit schema-declared retirement flag rather than interpreting `status`
  prose. Keep historical edges and permit their removal; reject new links
  to a retired endpoint. Reject hard removal of a referenced item unless all
  its exact edges are explicitly removed in the same edit or already unlinked.
  Do not cascade on an array edit. Explicit deletion of the **owner** still
  cascades to its edges, as it does today. Owners that need to keep their
  history should retire the item, not delete it or the owner. No progress or
  status value changes automatically when a `completes` edge is written.
- Resolve and validate under the same SQLite writer reservation as publication.
  Check the final node and incident edge set after explicit puts/removes,
  including retained edges on collection edits or retyping. A stale edit of
  one key must not overwrite a sibling. An edge put must not race an owner
  edit that deletes, retires or duplicates the selected item, or a schema
  replacement; a rejection changes neither facts nor notifications.
- Exact endpoint reads preserve directed edges in either direction. Add an
  explicit owner aggregate for callers that need all its anchored facts.
  Existing node-only entry points must not flatten anchored facts into node
  facts. Before enabling writes, audit all reads and writes that assume the
  old triple: graph edit snapshots/receipts, graph change events, traversal
  deduplication, canvas/Details, Assistant and scratch readback, and search
  relationship evidence paths. Keep legacy projections node-only until they
  can represent anchors; any anchor-aware readback or evidence must carry the
  selector. Authoring MCP write changes are separate from this graph contract.
- Preserve existing node/edge JSONL records for plain facts. For anchored
  facts prefer a separately tagged record with the owner reference and
  selector structured on each side, not optional extra fields on an old edge
  record (old readers could ignore those fields and attach to the whole node).
  An old reader can report an unsupported record, not reinterpret it. A new
  reader resolves the owner through the import alias and checks the key in the
  destination owner's actual properties. Do not attach on loose name reuse:
  conservatively reject an anchored reference to a reused owner absent an
  explicit verified mapping. Until lossless endpoint exchange exists, refuse
  to export a world with anchors rather than emitting a partial file.

`Siv#toll-exemption` above is shorthand for a structured endpoint, not an
input parser or a new object type. No Sine Nomine schema or lore changes are
part of this work.

## Regression plan before enabling anchored writes

| Boundary | Production test |
| --- | --- |
| Identity and reopen | In a governed disposable world, add both completions in one edit, plus the target and a plain edge sharing an owner pair. Read from the event, each exact anchor and Eel Gate; keep two actors with identical keys/aims. Rename the owner and aim, reorder the array, reopen, change payload on one full key, and remove only that key. Verify snapshots, edge events and traversal/readback do not collapse siblings. |
| Validation and lifetime | Reject missing, blank or duplicate keys, non-declared collections and wrong direction/type without any node or edge changes. Verify retirement preserves both incident directions across reopen and blocks new links, referenced removal requires explicit unlink, and owner deletion follows the existing cascade. Assert `progress` is unchanged. |
| Concurrent edits and schema | Use two graph handles to race a put against retirement/removal and against schema replacement; verify atomic rejection without notifications. Test final-set validation for unlink plus removal, stale same-key conflicts and unrelated sibling edits. Reject schema preview/activation that would remove or reinterpret a live declaration. |
| Storage and recovery | If using the widened key, add a forward migration from the supported catalogs with plain/self-loop edges, preserving direction, weight, timestamps and raw metadata, existing cascades and projection/checkpoint invariants. Verify plain-edge uniqueness, a no-op reopen, and no partial upgrade on failure. |
| Exchange | Keep legacy node-only export/import unchanged. Round-trip both selectors using remapped owner IDs in a fresh world, including parallel and plain edges. Diagnose missing/ambiguous owners or selectors without flattening, and verify an older importer cannot accept an anchored record as a node edge. |
