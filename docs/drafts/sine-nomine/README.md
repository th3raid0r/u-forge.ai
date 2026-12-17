# Sine Nomine ontology · draft 5

**Start here:** [v1 design brief and complexity budget](DESIGN.md) · [Fresh v1 proposal: relationships and viewpoints](proposal/README.md) (design only; not importable).

**Who wants what, where is the pressure, and what actually happened?** Look for objectives on actors, situations on places, and history in events. A threatened galaxy needs no special schema: it is a place with a situation.

This is an original sandbox model inspired by Stars, Worlds, Cities and Ashes Without Number. For a new test world use the [eight loose schemas](schemas/) or [build the versioned package](MIGRATION.md). The latter continues the playtest lineage, **not** the [shipped schemas](../../sine-nomine-legacy.md) or the separate icon demo below. Loose imports do not carry package ancestry.

The [first handoff](STRESS-TEST-RESULTS.md) exposed ambiguous recordings. [Test 2](stress-test-2/RESULTS.md) recovered the pairings with child Events and proved that links to individual objectives survive edits. But “during the hearing” would not identify *which* of two same-named hearings. [Test 3](stress-test-3/RESULTS.md) asks the next GM to distinguish repeated occasions and find the surviving proof after a recording is overwritten. The [schema assessment](ASSESSMENT.md) shows what still goes wrong even when the graph accepts every write.

## Try the embedded icons (Draft 4 only)

![Character bust, faction keep, asset crate, place peaks, temporal hourglass, event bolt, rule book and homebrew flask](icons.svg)

The [draft package](package/sine-nomine-draft.v1.ontology.json) embeds all eight outlines and type bindings alongside the Draft 4 definitions. It uses a separate `sine-nomine-draft` identity, not the shipped release lineage. The SVG above is a preview only. Loading loose schemas uses the fallback diamond.

To check the bindings from the repository root, use the [selected-package installer](../../scratch-authoring.md#using-a-selected-ruleset) with a fresh destination:

```bash
pkg=docs/drafts/sine-nomine/package
world=$(mktemp -d)/world
author() { cargo run --locked --quiet -p u-forge-author --bin u-forge-author -- --workspace "$world" "$@"; }
author init "$(jq -c --arg dir "$pkg" '{source:"package", directory:$dir,
  target:{ontology:.release.ontology, version:.release.version, sha256}}' "$pkg/sine-nomine-draft.v1.ontology.json")"
author types | jq '.items[] | select(.kind == "object") | [.name, .icon]'
author describe '{"object_type":"temporal"}' | jq '{icon, points}'
```

Expect eight non-null keys and an `hourglass` with 14 points. Stroke and color belong to the renderer; the [package format](../../ontology-packages.md#type-icons) stores only closed outlines.

## What gets a record?

| Type | Give it an identity when… | Keep on the record |
| --- | --- | --- |
| [Character](schemas/character.schema.json) | An individual can act, whether controlled by a player or referee. | Background, traits, disposition, objectives, stats, rumors and secrets. |
| [Faction](schemas/faction.schema.json) | A group can act or own things independently of its members. | Agenda, methods, scale, objectives, stats and secrets. |
| [Asset](schemas/asset.schema.json) | A possession or holding matters enough to track who owns or carries it. | Kind, condition, quantity, units and stats. |
| [Place](schemas/place.schema.json) | Something has an address, extent or interior, from a galaxy to a map cell. | Coordinates, terrain, traversal conditions, situations, possible encounters, rumors and discoveries. |
| [Temporal](schemas/temporal.schema.json) | A span of time provides context for other records, even without exact dates. | Boundaries, calendar and local time units. |
| [Event](schemas/event.schema.json) | Something actually begins or happens, even if its outcome is unknown. | Start, end, sequence and outcome. |
| [Rule](schemas/rule.schema.json) | A system defines a procedure or capability. An ability is a rule with `kind: "ability"`. | Scope, prerequisites, trigger, cost, expression, effect, duration and source. |
| [Homebrew](schemas/homebrew.schema.json) | The GM changes, interprets or adds to the system for this world. | Operation, effect, rationale, author and conditions. |

All eight types accept `tags` as a list of strings. A GM can invent them or record rolled results. No table lookup or controlled vocabulary is required.

A character and a faction can both want the same thing without sharing a character sheet. Both use the same shape for `objectives` and `stats`. A leader's objective is not automatically the faction's agenda. A faction's holdings are not the leader's personal property.

## Play example: the last relay

**The Reach** is a galaxy. Put the following in its Place properties:

```json
{
  "situations": [
    {
      "issue": "The relay network is failing",
      "stakes": "Twenty systems depend on it for navigation",
      "if_ignored": "Systems lose contact"
    }
  ]
}
```

**Relay 04** is a Place `within` The Reach. The map uses axial hexes. Only the local cell needs these notes:

```json
{
  "tags": ["Abandoned station", "Unreliable beacon"],
  "coordinates": { "x": -3, "y": 4 },
  "terrain": "debris",
  "traversal": "Double time under sail",
  "rumors": [{ "id": "empty", "claim": "The relay is empty", "credibility": "unverified" }],
  "encounters": [{ "id": "courier", "scene": "A stranded courier", "trigger": "Someone answers the beacon" }]
}
```

Players choose a path through cells. No route record is needed. For a non-grid connection such as a portal, `connects_to` names the destination. It is directed; add the return link only if travel works both ways. To find the pressures relevant to a cell, read its situations and walk `within` up the map hierarchy. Don't copy the galactic situation into every cell.

**The Leaseholders** want to buy Relay 04. Their Faction properties include:

```json
{
  "objectives": [
    { "id": "buy", "aim": "Buy the relay", "progress": 2, "threshold": 3, "unit": "votes" }
  ]
}
```

**Ilan**, a member, wants the relay to remain public. His Character properties include:

```json
{
  "objectives": [{ "id": "access", "aim": "Keep the relay public" }],
  "stats": [
    { "name": "Signal sense", "kind": "skill", "value": 2 },
    { "name": "Resolve", "kind": "pool", "value": 3, "maximum": 5 }
  ]
}
```

**Signal sense** is one Rule with `kind: "ability"` and `effect: "Locate the nearest active relay."` Distinguish three paths to the same definition:

```text
Ilan              ──can_use──→ Signal sense     learned personally
The Needle        ──grants───→ Signal sense     provided by a receiver
The Leaseholders  ──teaches──→ Signal sense     available through training
```

If Ilan depends entirely on the receiver, omit `can_use`. Instead record `The Needle → carried_by → Ilan` and `The Needle → held_by → The Leaseholders`. Losing the receiver then changes access without changing Ilan's learned abilities. The rule describes the effect; local stats describe a particular user's proficiency. A matching stat name is not a graph link.

Link the Leaseholders' `objectives/buy` and Ilan's `objectives/access` to Relay 04 with `targets`. These are [embedded endpoints](../../edge-anchor-design.md): the owner UUID, collection and item ID together identify the intent. Use a nonblank key unique within that collection. Keep it on reorder or minor edits. For a different intent, retire the old item and assign a new key. Retirement preserves old links and prevents new ones. Never repurpose an ID.

**Second vote bought** is an Event with `parties` pointing to The Leaseholders. Record the vote and update their progress separately. No event yet says the relay changed hands. A later sale can link to the specific objective via `completes`; neither a full counter nor retirement implies success. The courier is still only a possible scene, and the rumor may be false. If the party answers the beacon, record the actual meeting as an Event `occurred_at` Relay 04.

## Recording an action inside a larger event

The playtest hearing linked two people and two identically named *Witness* shells. Those four links alone cannot tell us who wrote which recording. **Split the event when swapping two participants or assets would change the answer.** Keep the shared time, place and ruling on the hearing. Give each distinct recording its own Event with a specific `outcome`. Use actual IDs for links; the inventory numbers below distinguish the two shells for the reader.

```text
Copy the pledge ─part_of_event──→ The second seal
                ├participants───→ Siv
                ├involved_assets→ Witness #18
                └derived_from───→ Cutting the Bread Song

Record the ruling ─part_of_event──→ The second seal
                   ├participants───→ Orra
                   └involved_assets→ Witness #17
```

These pairings come from the GM's test key, **not** an inference from the old graph. Starting at the hearing, follow incoming `part_of_event` links, then read each child's participants, assets and outcome together. The old proof is on #18 even though Orra carries it now. No opening or closing custody link proves who held it during the hearing.

- `part_of_event` gives an action one immediate parent. Walk upward for shared context. It does not impose sibling order or copy facts onto children. Avoid cycles.
- `follows` means later. `derived_from` identifies the source of information. Neither implies the other. The two recording actions need no invented order.
- Use `produced` for a new Asset and `copied_from` between an Asset and its source. For example, a printing Event produces a facsimile copied from a charter. The hearing did **not** produce the shells. For overwritable media, record each write as an Event rather than making the shell itself a permanent copy of its last source.

For a medium that holds **one** recording, use `Asset → current_recording → Event` to point at its current write, not the original source. That write should link back to the medium via `involved_assets`. On overwrite, record the new action and replace the pointer, leaving both actions intact. The graph enforces at most one target, not the back-link or the write's meaning. A past write alone cannot establish present contents. For several independently replaceable recordings, track the individual media rather than selecting one as representative.

## A skipped scene is not a retired scene

A Place can hold these preparations:

```json
{
  "encounters": [
    { "id": "duet", "scene": "A masked fiddler challenges the bench." },
    { "id": "seller", "scene": "An eel seller offers to buy broken teeth." }
  ],
  "rumors": [
    { "id": "pass", "claim": "No one promised free passage.", "credibility": "refuted" },
    { "id": "bed", "claim": "The clerk sleeps in a floating barrel." }
  ]
}
```

Link **real occasions** to the Place using the indicated target selectors. The IDs below are examples, not backfills for the original graph.

```text
Hearing A ──skips_scene───────→ Gate / encounters / duet
Hearing B ──includes_scene────→ Gate / encounters / duet
Pledge    ──contradicts_claim─→ Gate / rumors / pass
```

The fiddler appeared only at B of these two hearings. Never create a negative Event. The seller's appearances are unknown, not two skips. If a scene repeats within a hearing, distinguish the occasions with child Events. Flag opposing results for the same occurrence instead of choosing one by traversal order.

For both Character and Place, `supports_claim` and `contradicts_claim` record the direction of evidence. Neither changes the GM's separate `credibility` verdict: `unverified` (also when omitted), `confirmed`, `refuted` or `mixed`. The verdict concerns the claim, not the speaker's honesty. Keep older `dispositions[].during` and `rumors[].evidence` notes, but don't use prose as an Event reference or maintain duplicate lists of new results.

## When did the information come from?

The Needle still stores a map from **the Beacon Age**. Its last entry reads “Cycle 418, watch 6.” The current calendar counts from the collapse of the network. Preserve the original date instead of inventing a conversion. The Beacon Age is a Temporal with these properties:

```json
{
  "kind": "era",
  "calendar": "Station reckoning",
  "end": "Cycle 418, watch 6",
  "units": [
    { "name": "cycle", "subunit": "watch", "count": 8 },
    { "name": "watch", "notes": "Length varied by station before synchronization." }
  ]
}
```

```text
The Needle       ──created_in────→ The Beacon Age
The Beacon Age   ──precedes_span─→ The Quiet
Network collapse ──ends──────────→ The Beacon Age
Network collapse ──begins────────→ The Quiet
Network collapse ──occurred_at───→ Relay 04
Second vote bought ──occurred_in─→ The Quiet
```

The collapse is an Event; the two ages are spans it separates. Ilan can tell the receiver predates the vote without knowing the elapsed years. If the map was uploaded later, date that upload with its own Event rather than using the receiver's age as proof of the map's age.

Use `part_of_span` from a shorter span to a containing one, `precedes_span` for known ordering, and `overlaps` for concurrent spans (record once and read from either end). Use separate spans for distinct dating conventions. Missing dates are unknown. These edges support relative chronology, not automatic sorting of arbitrary date strings, calendar conversion or consistency checks.

## What does the rulebook say, and what changes here?

**Signal sense** is editable. Its optional `source` object records a publication, edition, page, section, document hash or notes when known. Use `requires_rule` and `overrides` for relationships in the system itself. Use `valid_during` for a system definition limited to a span. Do not rewrite the definition to record the GM's exception.

**Beacon interference** is a Homebrew record:

```json
{
  "operation": "restrict",
  "effect": "Signal sense locates only relays in the same hex.",
  "rationale": "The failed network cannot relay distant signals."
}
```

```text
Beacon interference ──modifies_rule──→ Signal sense
                    ├─applies_in─────→ Relay 04
                    └─applies_during─→ The Quiet
```

At Relay 04 **during** The Quiet, read the exception alongside the base rule. At that same relay in the Beacon Age, the exception does not apply. Time alone does not extend the exception to other relays. For two different place/era pairings use two records; two independent lists cannot specify which place goes with which era. For narrower exceptions, link a character, faction or asset using the corresponding `applies_to_*` edge.

`operation` describes how to interpret `modifies_rule`: `override`, `extend`, `restrict`, `clarify` or `exempt`. Use `introduce` for something entirely new with no source rule. As an authoring convention, finish the links before treating a record as complete; document world-wide intent in `conditions` rather than assuming a missing scope means everywhere. The graph stores these decisions, not an executor. It does not settle conflicting exceptions, activate schema changes or ingest PDFs.

## Change the setting, not the schema

| Setting | Place and situation | Actor and objective | Asset and granted rule |
| --- | --- | --- | --- |
| Stars | Relay grid failing | Combine seeks a monopoly | Receiver → signal sense |
| Worlds | Valley cut off by winter | Abbey seeks a safe crossing | Lantern → reveal hidden paths |
| Cities | District losing public transit | Tenants seek independent access | Pass → bypass a checkpoint |
| Ashes | Aquifer turning brackish | Convoy seeks another well | Test kit → identify clean water |

A class, career, skill or spell can be a Rule when its definition matters across characters. A descriptive occupation can stay in `role`. A d20 check and a 2d6 check can coexist as different rules. Expressions are notation, not an evaluator.

## Boundaries to test in play

- **Ownership:** use `owned_by` for individual owners and `held_by` for faction owners. Supply an owner for a complete asset; the schema permits an incomplete record because links are added after insertion. `carried_by` and `located_at` do not imply ownership. A ship can have a `represented_by` Place for its interior.
- **Local detail vs. identity:** objectives, scenes and claims have keys because a history entry needs to pick out one of them. Situations and stats still have no such links. Use [scratch MCP](../../scratch-authoring.md#link-an-event-to-one-objective) for item-level links: the desktop relationship controls omit them and legacy JSONL cannot export them.
- **Validation:** the schema checks nested shapes, required fields and numeric values. It does not enforce unique map coordinates, acyclic containment, stat limits or progress arithmetic. Unknown values should be omitted, not entered as zero.
- **Snapshots vs. history:** custody links describe current state. Use events for history. The scratch authoring server supports [guarded property edits and exact relationship replacement](../../scratch-authoring.md#update-saved-facts). Nothing automatically advances objectives, grants effects or turns a rumor into a fact.
