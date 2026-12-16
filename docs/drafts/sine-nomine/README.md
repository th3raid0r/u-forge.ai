# Sine Nomine ontology · draft 2

**Who wants what, where is the pressure, and what actually happened?** Look for objectives on actors, situations on places, and history in events. A threatened galaxy needs no special schema: it is a place with a situation.

This is an original sandbox model inspired by Stars, Worlds, Cities and Ashes Without Number. The [seven schemas](schemas/) are for **new test worlds**. Import just that directory, or pass its files keyed by bare type name as `definitions` to `validate_world` with ontology `sine-nomine`. Draft 2 is a design iteration, not package version 2 or a migration from the [shipped schemas](../../sine-nomine-legacy.md). The declarations use nouns, not `add_` actions.

## What gets a record?

| Type | Give it an identity when… | Keep on the record |
| --- | --- | --- |
| [Character](schemas/character.schema.json) | An individual can act, whether controlled by a player or referee. | Background, traits, disposition, objectives, stats, rumors and secrets. |
| [Faction](schemas/faction.schema.json) | A group can act or own things independently of its members. | Agenda, methods, scale, objectives, stats and secrets. |
| [Asset](schemas/asset.schema.json) | A possession or holding matters enough to track who owns or carries it. | Kind, condition, quantity, units and stats. |
| [Place](schemas/place.schema.json) | Something has an address, extent or interior, from a galaxy to a map cell. | Coordinates, terrain, traversal conditions, situations, possible encounters, rumors and discoveries. |
| [Event](schemas/event.schema.json) | Something actually begins or happens, even if its outcome is unknown. | Start, end, sequence and outcome. |
| [Rule](schemas/rule.schema.json) | A definition or procedure is worth reusing. An ability is a rule with `kind: "ability"`. | Scope, prerequisites, trigger, cost, expression, effect and duration. |
| [Tag](schemas/tag.schema.json) | A recurring theme supplies creative prompts across records. | Possible pressures, allies, adversaries, complications, rewards and sites. |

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
  "coordinates": { "x": -3, "y": 4 },
  "terrain": "debris",
  "traversal": "Double time under sail",
  "rumors": ["The relay is empty"],
  "encounters": [{ "scene": "A stranded courier", "trigger": "Someone answers the beacon" }]
}
```

Players choose a path through cells. No route record is needed. For a non-grid connection such as a portal, `connects_to` names the destination. It is directed; add the return link only if travel works both ways. To find the pressures relevant to a cell, read its situations and walk `within` up the map hierarchy. Don't copy the galactic situation into every cell.

**The Leaseholders** want to buy Relay 04. Their Faction properties include:

```json
{
  "objectives": [
    { "aim": "Buy the relay", "progress": 2, "threshold": 3, "unit": "votes" }
  ]
}
```

**Ilan**, a member, wants the relay to remain public. His Character properties include:

```json
{
  "objectives": [{ "aim": "Keep the relay public" }],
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

**Second vote bought** is an Event with `parties` pointing to The Leaseholders. Record the vote and update their progress separately. No event yet says the relay changed hands. The courier is still only a possible scene, and the rumor may be false. If the party answers the beacon, record the actual meeting as an Event `occurred_at` Relay 04.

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
- **Local detail vs. identity:** objectives, situations, stats and encounters are embedded records, not edge endpoints. Search can find their containing records, but cannot join two objectives by target. If several objectives mention Relay 04, renaming the place will not rewrite their prose. Test this tradeoff before adding more node types.
- **Validation:** the schema checks nested shapes, required fields and numeric values. It does not enforce unique map coordinates, acyclic containment, stat limits or progress arithmetic. Unknown values should be omitted, not entered as zero.
- **Snapshots vs. history:** links describe current state. Use events for history. The scratch authoring server can insert and connect but cannot replace existing values or links. Use an editor for updates. Nothing automatically advances objectives, grants effects or turns a tag prompt into a fact.
