# Sine Nomine before migration

Baseline: `652dcaad87b964df624a9d823fa8dfbd2538de25`. Run `git rev-parse
'HEAD:defaults/schemas/Sine Nomine' HEAD:defaults/example_data/foundation-example.jsonl`
from the repository root to compare the [schema tree](../defaults/schemas/Sine%20Nomine/)
(`e36512908d43c7fe8c615126d43578a58c4c749b`) and [Foundation blob](../defaults/example_data/foundation-example.jsonl)
(`7d66f604ef6e24ca24d0fed9a18b10d9b12a52ad`). These identify the shipped
inputs, not a package version or an unconverted MemoryMesh export.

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
