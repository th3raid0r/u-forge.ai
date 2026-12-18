# Sine Nomine before migration

Historical audit at `652dcaad87b964df624a9d823fa8dfbd2538de25`. The retired
dataset and definitions were removed. New worlds use [Sine Nomine v1](world-handoff.md).

## What an author must supply

Each row is `<type>.schema.json`; the external action is `add_<type>`.
All require `name`. Of 134 fields, 80 are strings and 54 are string lists
(`[]` below). Only the first five lists in `quest` explicitly specify items;
49 rely on [legacy shorthand](../.rulesdir/schema-system.mdc#schema-file-contract).
No numbers, booleans, nested objects or typed references, even for `age`.

| Type | Fields | Other required fields | Outgoing relationship labels (not required edges) |
| --- | ---: | --- | --- |
| artifact | 15 | description, type, rarity, effects[] | owned_by, associated_with, found_at |
| currency | 4 | — | owned_by |
| faction | 12 | type, description | led_by, allied_with, rival_of, subfaction_of |
| inventory | 3 | owner, items[] | owned_by |
| location | 19 | type, description, status | a_part_of, located_in, contains, present_in, takes_place_in, located_at, controlled_by, occurred_at |
| npc | 22 | role, status, currentLocation, description | located_in, originates_from, member_of, npc_can |
| player_character | 17 | age, gender, occupation, status | member_of, player_can |
| quest | 14 | description, status, objectives[], rewards[] | subquest_of, affects_faction |
| setting_reference | 6 | type, content, appliesTo[], modifiesSource[] | applies_to, modifies_source |
| skills | 4 | type, description, source[] | sourced_from |
| system_reference | 4 | type, content, appliesTo[] | applies_to |
| temporal | 9 | type | — |
| transportation | 5 | description, type | owned_by |

Only three fields constrain string values: `quest.status` (Active, Completed,
Failed), optional `quest.type` (Main, Side, Hook, Rumor, Flashback, Mission)
and `temporal.type` (event, baseline, present_day). Descriptive examples do
not impose ranges, patterns or nonempty lists.

Of 30 annotations only `location.parentLocation`, `location.locatedIn`,
`npc.currentLocation` and `npc.origin` specify targets (all `location`).
The other labels restrict sources only. See [legacy compatibility](legacy-relationships.md)
for independent endpoint sets, surviving pairs and ambiguity tests. None of
these fields opts into ID resolution.

## Where the original assertions went

These are **pre-migration** outcomes, not corrections to lore. As the
[maintainer notes](https://github.com/th3raid0r/u-forge.ai/issues/203#issuecomment-7681293468),
MemoryMesh could interpret prose outside its advisory declarations. Neither
acceptance nor rejection today proves what an author meant. This converted
fixture is not representative of new worlds. Line numbers below are one-based.

**Missing input, not a demonstrated schema defect.** Every named node survives
with its type, name and remaining JSON properties unchanged. The sidecar reports
`object:<unknown>:property:name` for six records, keyed by source UUID. Checking
the originals against the table reveals more than that first failure:

| Lines | Type | Absent required fields | Evidence still in the file |
| --- | --- | --- | --- |
| 15, 24 | faction | name, type, description | Tags about banking and trade regulation respectively |
| 61 | transportation | name, description | `Free Merchant`, owner `Independent trader captains`, tags |
| 62, 65–66 | setting_reference | name, content, appliesTo, modifiesSource | `species` and prose in tags about robots, Spacers and Solarians |

No invalid enum or malformed typed value is diagnosed. Tags do not supply
missing names or establish identity. The stage at which fields disappeared
is unknown.

**Edge diagnostics partition the losses in [#204's baseline](legacy-relationships.md#impact-on-the-shipped-example):**

- **9 unresolved records** (`edge_endpoint_resolves_uniquely`, reason `missing`).
  Lines 304–305 assert Z-Rho → Robot (Asimovian) (`is_a`) and the reverse
  (`exemplifies`); 306–307 assert Spacer (Progenitor) → Solarian (`evolved_into`)
  and the reverse (`evolved_from`). Both ends are missing on 306–307. Lines
  308–311 point from references 72–73 to those species names via `applies_to`;
  the lists remain intact, as does 73 → 72 (`modifies_source`, 312). Line 318
  asserts Foundation Trade Commission → Jorane Sutt (`is_led_by`), missing the
  source. None licenses a join to unnamed records. Resolution precedes label
  validation: 304–307 and 318 also use undeclared labels, not counted twice.
- **89 records across 61 undeclared labels** (`edge:<label>`, unknown type)
  with both endpoints present. For example, 229 loses Foundation → Mayor
  Salvor Hardin (`is_led_by`) despite matching `leader` text on 7. The declared
  `led_by` stores both Kingdom of Anacreon → King Lepold I and → Prince Regent
  Wienis (224–225); line 13 names both in one string. A similar spelling is
  not an alias rule, and one string does not imply one leader.
- **3 disallowed sources** (`edge:<label>`, source type). Lines 241 and 509
  point **toward** locations via `located_at`: Seldon's Promise → Terminus
  and Project Damocles Bioweapon Cache → Beta-VII. Only locations can originate
  that label. Line 327 loses Volk's Rarities Inventory → Grand Bazaar
  (`located_in`), while 320 stores the inventory → Serena Volk (`owned_by`).
  Ownership does not establish whereabouts.

## Authoring limits visible even after a successful write

| Evidence | What the definition cannot establish |
| --- | --- |
| `location.relatedArtifacts` on 186 lists Seldon's Promise. Line 496 **stores** Terminus Spaceport → Seldon's Promise (`located_at`), although 22 is `transportation`. | The open target accepts a ship despite the field's artifact wording. Display the actual direction and type; reversing 241 would neither reproduce 496 nor resolve the intended semantics. |
| Line 7 lists Forbidden Knowledge Seekers under `subFactions`; 333 **stores** Foundation → Forbidden Knowledge Seekers (`subfaction_of`). | The label reads like the opposite of the field description. Preserve both, not an inferred parent or inverse. |
| Line 130 gives Lord Valerius Lorian's `currentLocation` as `Anacreon A III (Meneleus)`; 172 lists him under `relatedCharacters` and 473 stores Demetria's Harvest → him (`present_in`). | The field allows association as well as presence. Keep the apparent conflict visible; neither a move nor a second current location follows. |
| `npc.currentLocation` is required. Line 79 says `Haven, The Grand Bazaar`; 321 loses Serena Volk → Grand Bazaar (`operates_in`). By contrast 63 says `Unknown Location` and 489 stores Z-Rho → the explicit placeholder on 64. | Neither split text nor a real placeholder ID proves a precise location. Preserve qualifiers and distinguish unknown from missing. |
| Inventory 81 includes `Basic medkits (3) - 120 credits each`; player 82 has age `"103"` and qualified affiliations. Edges 328–330 from Eris Solara use `is monitored by`, `is former participant of`, `is loosely affiliated with`; all three are skipped. | No typed quantity, price, age or affiliation role is checked. Keep the literal values; treating those three predicates as current `member_of` assertions would erase distinctions. |

## Current offline coverage

`make test-ci` runs the [legacy relationship tests](../crates/u-forge-core/tests/legacy_relationships.rs)
with synthetic Rust records. They reconcile stored facts and diagnostics, not
the historical counts above.
