# Sine Nomine: a sandbox ontology draft

**Design question:** If the party leaves for a month, who has the means to change this place, what will they try, and how might the party find out?

Start with a place under pressure, not a character sheet or a quest log. The same graph should support a referee preparing a frontier, players following a lead, and the group reconstructing what actually happened. This is an original model inspired by the sandbox play of Stars, Worlds, Cities and Ashes Without Number. It contains no game tables or prescribed character builds.

The [schemas](schemas/) are an experimental **new-world** set. Import that directory alone into an empty test world, or pass the files keyed by filename stem (without `.schema.json`) as `definitions` to `validate_world` with ontology `sine-nomine`. This is neither a published release nor an upgrade to the [legacy set](../../sine-nomine-legacy.md). Do not import it over an existing campaign.

## What deserves an identity?

Give something a node if it can be revisited, shared, contested, or changed independently. Use a field for local detail and an edge for a link to another identity. A salt cart can be scenery in a description. If two parties dispute its ownership, make it an asset.

| Question at the table | Types and boundaries |
| --- | --- |
| Who can act? | **character** is an individual, regardless of who plays them. **faction** is a collective with an agenda, including the party if it acts as a unit. A change of player control does not create a new person. |
| Where can we go? | **place** nests from sector to room. **route** is a journey between places, not containment. Two routes can connect the same places at different costs. Use separate legs for asymmetric journeys. |
| What can change hands? | **asset** is a particular thing, unit or stockpile. Ownership, custody and location are distinct. A ship can have an interior represented by a place without making every vehicle a location. |
| What makes this place playable? | **tag** is a reusable premise with prompts. **situation** is an actual local tension with stakes and consequences if ignored. Selecting a tag never instantiates its suggestions. |
| Who is doing something about it? | **project** is one proposed intervention with a sponsor, means, opposition and measurable progress. Rival projects can address the same situation. A job offered to the party need not be their goal. |
| What might the players discover? | **lead** carries a claim, source, audience and next step. **encounter** is a possible interaction with motives and exits. Neither asserts an occurrence. |
| What happened? | **event** records an occurrence, its participants and consequences. `realizes` connects it to preparation when applicable. Improvised events need no encounter. |
| What can someone do? | **option** is a reusable choice or template (background, class, talent, equipment design). **ability** is a capability. Multiple options and assets can grant the same ability. |
| How good are they at it? | **statistic** defines a measure and its units. **rating** records one subject's value, optionally relative to a faction. A missing rating is unknown, not zero. |
| How is it resolved? | **rule** describes a procedure, the statistics consulted, scope and exceptions. Keep dice, comparison direction and results here rather than baking a universal d20 check into every character. |

## Play through Salt Gate

The Ninth Shift wants exclusive control of the only crossing before winter. A courier claims the gate has already closed. The party could investigate, bargain for passage, or go elsewhere.

```text
Salt Gate          ─has_tag──────→ Chokepoint
The crossing will close ─centred_on→ Salt Gate
                   └inspired_by──→ Chokepoint
Buy the crossing   ─pursued_by───→ The Ninth Shift
                   ├targets──────→ Salt Gate
                   └addresses────→ The crossing will close
A stranded courier ─reveals──────→ A warning
A warning          ─points_to────→ The crossing will close
Second vote bought ─advances─────→ Buy the crossing
```

* **Before play:** `Chokepoint` suggests toll collectors and stranded travelers. The local situation says what happens without intervention. The project needs three votes. The lead's `claim` is “The gate is already sealed.” Do not write a closure event or a `controls` edge on that evidence.
* **During play:** If the party meets the courier, record an event that `realizes` the encounter. If they cross the open gate, record that event separately; it `tests_claim` the warning. Mark the lead `refuted`. A false warning can still point to a real threat.
* **Away from the party:** Record `Second vote bought` and set project progress to 2 of 3 votes. The project can advance without the courier scene ever occurring. At three votes, adjudicate the result before recording control. `advances` does not increment a counter automatically.

To answer **who could shut the gate?**, traverse incoming `targets` from Salt Gate, then outgoing `pursued_by` and `uses` from each project. To answer **who controls it now?**, follow incoming `controls` instead. For **what do we actually know?**, distinguish leads `known_to` a character from events `witnessed_by` them. These links describe knowledge, not access permissions.

## Change the genre, keep the questions

| Setting lens | Place and route | Who wants what? | Asset or constraint |
| --- | --- | --- | --- |
| Stars | Orbital port and jump passage | A shipping combine wants exclusive docking rights | Tender, transit time, fuel stock |
| Worlds | Mountain keep and pilgrim road | A temple wants to restore sanctuary | Charter, winter stores, oath |
| Cities | Arcology and service tunnel | A tenants' union wants an independent exit | Access credentials, surveillance, favors |
| Ashes | Reservoir and dry riverbed | A convoy wants the pumps running before drought | Filters, water volume, travel exposure |

Mechanics vary **within** a setting too. For example, a referee might use `d20 + bonus` against a defense, `2d6 + rank` against a difficulty for skilled work, and a roll under a rating for a hazard. These are three rule records, not three schema variants. A pilot's `rating` of 2 `measures` Navigation and links `of_character` to the pilot. The Navigation statistic can be consulted by several rules.

For a D&D-like game, populate options with classes and backgrounds, abilities with spells, and ratings with pools. For Pathfinder-like play, add prerequisite chains and proficiency measures. For Traveller-like play, record career terms as events and ship obligations as projects or liabilities in ratings. These are modeling sketches, not claims of full rules compatibility. Ranked choices, conditional prerequisites, scheduled payments and stacking modifiers would need more structure for automation.

## Authoring limits to test next

* The schema requires a name on each record and a number on each rating. This permits quick notes. Before using a rating, supply one `measures` edge and exactly one subject across `of_character`, `of_faction`, `of_asset`. Before routing, supply both endpoints. These completeness checks are **author conventions**, not enforced across fields.
* Use the declared outgoing edges and IDs, not name strings or duplicate reverse links. `inverseLabel` describes the read from the other end. A faction's declaration of alliance does not prove reciprocity. Avoid cycles in containment and prerequisite chains; the draft does not detect them.
* Current location, custody, progress and control are snapshots. Keep historical changes in events. The scratch MCP can add records and links but cannot replace them; use a graph editor for updates. No automatic clock, rule evaluator, truth propagation or historical replay is implied.
* Stress-test two questions before promoting this draft: does a shared **rating** record make frequent character edits too cumbersome? When a party earns a specific option twice with different ranks or sources, should acquisition become its own record? Test real character and faction turns before adding more types.
