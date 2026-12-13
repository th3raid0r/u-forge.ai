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

## Impact on the shipped example

Early MemoryMesh treated schemas as advisory. A calling model could use
names, prose and surrounding facts to interpret a record even when it did
not match the declared schema. The maintainer recalls that this happened
more often with edges than with nodes. A relationship could be useful in
MemoryMesh even if today's strict importer cannot store it.

The repeatedly converted [Foundation data](../defaults/example_data/foundation-example.jsonl)
and the original [Sine Nomine definitions](../defaults/schemas/Sine%20Nomine/)
both have known quality problems. They are legacy compatibility fixtures,
**not representative of future u-forge.ai worlds**. A skip records an import
outcome, not a verdict on the source assertion. To investigate a missing
relationship, compare the original directed edge and surrounding text with
the declaration and import diagnostic. The stored graph alone omits that
evidence. A plausible reading is not proof of the intended target ID.

The counts below describe this import, not acceptable loss. If they change,
inspect the affected records and explain why. Do not reintroduce a skip to
keep the baseline unchanged.

[The authoring epic](https://github.com/th3raid0r/u-forge.ai/issues/193)
separates [data errors from gaps in the definitions](https://github.com/th3raid0r/u-forge.ai/issues/203).
Its [original example](https://github.com/th3raid0r/u-forge.ai/issues/196)
will be checked against intended story facts under the revised ontology, not
against Foundation's counts.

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

## Mayor Salvor Hardin: text and edge evidence

Foundation line 8 says `currentLocation: "Terminus"`; line 221 separately
asserts `located_in` → Terminus. The tests import the locations on lines 5–6
and vary the edge or the available candidates in disposable worlds. In **all**
cases, after reopening, the string is still `Terminus`, the role is still
`Mayor of Terminus`, and the description is unchanged.

| Evidence | Legacy result | What a future preview must distinguish |
| --- | --- | --- |
| Matching (as shipped) | One explicit edge to Terminus | Two agreeing sources, not consent to convert |
| Text only (omit line 221) | No edge, even with one Terminus | Text and a possible target, not a selected ID |
| Conflicting (edge to Seldon Vault) | One edge to the Vault; no conflict diagnostic | Both destinations; neither silently wins |
| Ambiguous (two location IDs named Terminus) | Edge skipped; sidecar lists both candidates | Unresolved reference, not an absent assertion; show both IDs |

Run `make test-ci` for these offline checks. The tests use copies of the
example, not a user's campaign, and write diagnostics only in temporary directories.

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
