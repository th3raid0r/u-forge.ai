# Draft 3 playtest: Which Witness do we bring to court?

[Stress-test brief](STRESS-TEST.md) · [Graph readback](stress-test-readback.json)

**Verdict:** A returning GM could run tonight's session, but could not tell the players which shell would prove their case. Both possible assignments fit every saved fact. A second setting recovered the pairing without changing the eight types.

## What a cold reader recovered

At **Eel Gate** (2, −1), Siv wants bread boats permanently exempt from tolls. Her guild, the Brass Oars, wants to tax every one to pay winter crews. Siv stayed behind. While the party sailed, the bench granted the second and final seal at Bell 26. Bread boats now cross free. The guild's aim was frustrated; whether it abandoned that aim is unknown.

- **Title, custody and skill.** The Brass Oars own both echo shells named *Witness* (`held_by`). Siv carries cobalt 17 (`be4116`); Orra carries ochre 18 (`4b9853`). Both `grants` edges point to the same ability, Undertone. Only Orra has `can_use`. Siv's `stats[].name` matches the rule and her guild `teaches` it, but neither establishes independent use. Her ability without gear is unconfirmed, not disproved.
- **Threats.** The south winch is shedding teeth and could strand the school skiff at low tide. Follow `within` once to Saffron Wash: drifting peat islands threaten the main ferry channel and flour traffic. Both are `situations`, not completed disasters.
- **Evidence versus preparation.** The claim that free passage was never promised is false: *Cutting the Bread Song* records the promise here. The clerk's floating bed is unverified. *The second seal* explicitly says no masked fiddler appeared **during the hearing**. The eel seller remains a possible encounter, not an established occurrence or a proved absence.
- **Two ages.** The pledge was inscribed on the lintel at Rush 81 / green knot in the Reed Years. *First Chime* `ends` that era and `begins` the Iron Years; `precedes_span` and `follows` agree. The shells were both `created_in` the Iron Years and existed by Bell 26. That hearing produced a fresh copy of the old song and a recording of the new ruling. The shared phrase “Bread Song” and the lintel in both outcomes identify the source in prose. `follows` means later, not copied from. Exact ages and elapsed time are unknown; knots varied in length.

### Strongest result: the exception stayed local

The fictional *Songs for the Ferryman*, ed. 2, p. 19, “Gate voices”: touch the gate and hum, spend **1 breath**, hear its last **three** promises verbatim. The entire Undertone node was identical before and after play. *One voice in the iron* `modifies_rule` Undertone with `operation: restrict`: one surviving reed beneath the iron retains only one voice. Both scope links must match.

| Promises heard | Reed Years | Iron Years |
| --- | --- | --- |
| Eel Gate | Three | Most recent only |
| Flax Gate (3, −1) | Three | Three |

The reader recovered the three requested cases; a separate ID check covered all four. The trigger, cost and citation did not change. Authoring the exception cost one Homebrew insert and three links (`modifies_rule`, `applies_in`, `applies_during`), not a fork of the rule.

## Where the handoff loses information

**The intended answers below are the GM's test key, not extra graph evidence.** The cold reader did not see them.

1. **Which shell has the old proof?** Minimum: one hearing, two participants, two shells, two different recordings, then reissue. Intended: Siv used **18** for the song, Orra **17** for the ruling. Stored: `event.participants` and `event.involved_assets` are independent sets. `outcome` names the people, not shell IDs; `carried_by` is current. Both shells returned to a common basket. Reversing the recording assignments changes no stored fact. Guessing from current carriers would get both wrong. This is a missing pairing *within one event*, not an inability to track title or distinguish duplicate names.
2. **Which objective did the seal advance?** Minimum: one actor goal, one place, one ruling. Intended: Siv's Eel Gate petition reached 2/2. A human recovered it, but `objectives[].aim` repeats the place name, and `event.outcome` repeats the seal and toll terms. `participants` identifies Siv, not a particular embedded objective. No stable objective target or result link exists. Even after index refresh, the exact phrase `"bread boats"` missed the guild's singular `bread boat`; `"bread boat"*` found both actors. Search is not a join.
3. **Can silence prove a prepared scene was skipped?** Minimum: one `place.encounters[].scene` with no matching event. Intended: the eel seller never came during the hearing. Stored: unknown. Unlike the fiddler, nothing records this negative. `encounters[]` has no disposition or event reference; `rumors[]` contains strings, not verdicts. The false rumor and the fiddler were resolved by comparing or repeating prose in actual event outcomes. No invented encounter event was needed.

## Same problem, corporate city

The city filed a lifetime free-lift promise for night staff in Civic Shifts. The tower lease switched calendars and introduced landlord prices. Liftworkers Local 8 holds two same-named *Fare Cache* chips made in Dividend Quarters. **A** (`a94911`) received new prices; **B** (`dc03c4`) received a new copy of the old pass. Neither copy's exact date nor their order is known.

Only the **recording granularity** changed beyond the fiction. Two write events each name one payload in `outcome` and link exactly one chip by `involved_assets`. Each has its own `occurred_in` and `follows` links. The cold reader matched both without guessing by display name. Compared with a combined write with the same time and predecessor, that costs one extra event and two repeated links. The old source is still identified in words, not by a provenance edge. Try this convention before adding a type.

## Tool boundary and run evidence

- The scratch server has no property update or link replacement. `Siv.objectives[0].progress` still says 1/2, explicitly at departure. Completion follows from the hearing, not a refreshed counter. This is different from the missing objective ID. No conflicting link or duplicate Siv was added.
- `world_author` reported `not_created` at `data/world-author`. All eight files matched Git `923deaa` (schema tree `48dab92af5bac85c3f5c412b9aea9ee9b1349af8`). Validated and created `sine-nomine` v1, SHA-256 `de5fa3eee5c378a31394a716075e4b557ca20d4abce17cbe5330dce4d9a429c6`. Verified zero nodes/edges, matching package and revision, eight definitions, 46 edge names and 48 directed type pairs before facts.
- Opening: 13 nodes / 20 links. Session: +2 / +13. Separate city example: +9 / +15. Total: **24 inserts, 48 connects**. All writes returned `committed` and were read back. A reader without the scenario notes reopened the same revision from the two entry names. Independent walks checked both endpoints of every link. See the [MCP readback](stress-test-readback.json) for the opening and both handoff components, not the GM key.
- No schema edits or campaign resets. Automatic adjudication, roll tables, PDF ingestion and calendar conversion were neither required nor tested.
