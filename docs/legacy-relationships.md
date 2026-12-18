# Legacy relationship compatibility

A string with a `relationship` annotation is still a string. For example,
the [test NPC](../crates/u-forge-core/tests/support/location_rows.rs)
can specify `currentLocation`, but neither the text nor the existence of an NPC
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

## Historical impact on the retired example

Early MemoryMesh treated schemas as advisory. A calling model could use
names, prose and surrounding facts to interpret a record even when it did
not match the declared schema. The maintainer recalls that this happened
more often with edges than with nodes. A relationship could be useful in
MemoryMesh even if today's strict importer cannot store it.

The [historical audit](sine-nomine-legacy.md) describes the retired Foundation
dataset. It is no longer included. These counts are not acceptance criteria
for [Eel Gate](world-handoff.md) or the synthetic compatibility tests.

With only that schema set loaded in a fresh world, strict import stores
214 of 220 nodes and **211 of 312** edge records. The importer already skips
101 edges. For example, line 327 uses an `inventory` source for `located_in`,
which allows only `npc` and `location` sources. These skips are not a cost of
pairing.

**None of the 211 surviving edges is a crossed pair.** That does not mean
the importer enforces pairings: the independent A–D matrix above shows it
accepts crossed pairs. Comparing each stored edge to its own
source type's field declarations, all 48 `a_part_of` and 26 `located_in` edges
match an explicit target. The other 137 have no `targetType` on the declaring
field. Preserving those open targets would lose no edges. Requiring an explicit
target everywhere instead would invalidate all 137 below, not because they
are crossed but because their declarations lack that information.

| Label | Stored edges | Foundation JSONL lines |
| --- | ---: | --- |
| `affects_faction` | 4 | 405–406, 518–519 |
| `applies_to` | 1 | 313 |
| `contains` | 31 | 289, 341–342, 348–351, 359–360, 366–367, 370–371, 379, 382–398 |
| `controlled_by` | 23 | 433–441, 465, 469–470, 475–476, 478–479, 482–483, 493, 497–498, 503, 505 |
| `found_at` | 2 | 292–293 |
| `led_by` | 3 | 224–225, 401 |
| `located_at` | 1 | 496 |
| `member_of` | 10 | 399–400, 466–467, 472, 485–488, 517 |
| `modifies_source` | 2 | 312, 314 |
| `npc_can` | 26 | 407–432 |
| `owned_by` | 2 | 319–320 |
| `present_in` | 6 | 468, 473–474, 477, 491, 495 |
| `rival_of` | 1 | 402 |
| `sourced_from` | 22 | 442–463 |
| `subfaction_of` | 3 | 333–335 |

## Text and edge evidence

The [synthetic fixtures](../crates/u-forge-core/tests/support/location_rows.rs)
give Mira Reed a location string, Windport. Tests vary the explicit edge
and available destinations. A missing edge stays missing; a conflicting
edge to Copper Vault does not rewrite the text. When two Windport IDs
match a name, the sidecar reports the ambiguity. Run `make test-ci` to
exercise these cases in temporary worlds.

## Opt in through a candidate revision

The following is a **properties fragment**, not a change to the shipped samples:

```json
{
  "currentLocation": {
    "type": "string",
    "relationship": {
      "edgeType": "located_in",
      "targetType": "location",
      "idField": {
        "cardinality": "one",
        "inverseLabel": "hosts",
        "evidenceField": "originalLocationEvidence"
      }
    }
  },
  "originalLocationEvidence": { "type": "string" }
}
```

Use an optional string for the input. The declaring object type and
`targetType` form **one directed pair**. Opt in every declaration of that label
in the namespace, including `location.locatedIn` for the example above.
Do not mix legacy and paired declarations or assign the same outgoing label
to two fields of one type. Each source type chooses `one` (zero or one target)
or `many` (zero or more). The inverse label displays the source at the
destination; it is not a second edge.

Preview the candidate before activation. Incompatible pairs and excess
targets block activation; adjust the candidate or the facts explicitly.
Neither activation nor reopening converts any text. Review literal candidate
IDs alongside the original text and outgoing edges. JSONL still resolves
references using its own aliases and diagnostics. For multiple different
legal targets in a single-valued import group, inspect each
`single_target_conflict` in the diagnostics sidecar; none is picked by order.
Keep the source file and sidecar for skipped records.

In Details, **Choose … by ID** opens the Edges picker. Return to Properties
and confirm the specific ID before saving if there is original text, even
when it matches. To defer, leave that field and edge untouched. Resolving text
requires an unused, separate optional string named by `evidenceField`. Save
archives a JSON record with `text` and `originalEdges` in that property, removes
the unresolved input and commits the directed edge edit together. The archive
is read-only history, not a live link or a second display name. Name changes,
deletions and exact-word search follow canonical edges. A title, description
or historical evidence can still mention a former destination. For a current
fact use the cited `/relationships/<label>/<source ID>/<target ID>` path.

See [offline cases](../crates/u-forge-core/tests/id_fields.rs) and the
[disposable candidate](../crates/u-forge-core/tests/support/location_world.rs).
Returning to a previous revision always requires another compatible preview.
