# Legacy relationship compatibility

A string with a `relationship` annotation is still a string. For example,
[the NPC definition](../defaults/schemas/Sine%20Nomine/npc.schema.json)
requires `currentLocation`, but neither the text nor the existence of an NPC
requires a `located_in` edge. JSONL edge records are separate evidence.

## What the graph accepts

Within a schema, [schema ingestion](../crates/u-forge-core/src/schema/ingestion.rs)
groups declarations by edge label. It collects owning types into one source
list and explicit `targetType` values into one target list. Each nonempty list
restricts its own end independently. An empty list leaves that end unrestricted.
In particular, one omitted target does not override other declarations' targets.

Both [direct validation](../crates/u-forge-core/src/schema/manager.rs) and
[strict import](../crates/u-forge-core/src/ingest/data.rs) use these lists.
The [compatibility tests](../crates/u-forge-core/tests/legacy_relationships.rs)
load string annotations declaring A → B and C → D under `links`, persist
and reopen the schema, then check the stored edges in separate worlds:

| `links` | Direct write | Strict JSONL import | If only the two declared pairs were allowed |
| --- | --- | --- | --- |
| A → B | stored | stored | allowed |
| C → D | stored | stored | allowed |
| A → D | stored | stored | rejected |
| C → B | stored | stored | rejected |
| B → D | rejected | skipped: source | rejected |
| A → C | rejected | skipped: target | rejected |

The lists are `[A, C]` and `[B, D]`. Sorting or zipping the lists cannot
recover the author's pairings. Selecting the same definition in both paths
does not change that.

## Before any change

A possible **future** opt-in is a new candidate schema revision in which the
author explicitly identifies an ID-backed field, lists the exact directed
type pairs for its label and supplies cardinality and an inverse display label.
Only the two declared pairs above would pass that proposed rule. This is not
supported syntax. Keep loading existing string annotations and stored endpoint
lists as-is; neither a label nor matching text opts a field in. Do not infer
missing pairs, rewrite a definition on open, or convert existing values.

Before activation or repair, show the GM the current and proposed rules, the
affected objects and edges (names, types, IDs and direction), and exactly which
facts would become invalid or exceed cardinality. For each field show original
text, explicit edge evidence, source records, candidate targets and diagnostics
side by side. Show what would change and what would remain unresolved. Require
an explicit choice of target for a conflict, allow deferral or cancellation
without loss, and preserve unrelated prose and the original evidence. Even a
unique match is not consent. The representation, activation and repair policy
remain maintainer decisions; this describes a preview requirement, not a
migration or an available UI.
