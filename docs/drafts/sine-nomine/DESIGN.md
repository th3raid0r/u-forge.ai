# Sine Nomine · v1 design brief

Let a GM write in ordinary language and another recover **who wants what, what changed and which rules apply**. Missing evidence means unknown.

## Prepare precisely. Leave room for the dice.

Be exact about what the GM prepared and what happened at the table. Leave what happens next to the players, the GM and the dice. The graph helps the GM run a fun session; it doesn't simulate the world or pick the most likely outcome.

For a knowledge check, an agent can point to clues, training or contacts and suggest a difficulty class (DC) under the table’s rules. Explain the suggestion. Don’t turn a missing link into a veto or a strong connection into automatic success. Sometimes the unlikely result is the fun one. Record the outcome the table actually reached.

## Complexity budget

- **Up to 10 object types.** Start with Actor, Faction, Asset, Place, Temporal, Event, Rule and Homebrew. Keep the other two slots in reserve.
- **About 25 edge types.** Count distinct relationship names, not endpoint combinations, anchors or inverse display labels.

An **Actor** is an individual who can act: a person, monster, god or animal. A **player character** is an Actor controlled by a human player. Hand a dragon to a player mid-session and it’s still the same dragon, with the same history. A group that acts independently of its members is a Faction.

## Facts, connections and point of view

**Public and private node properties** set what each viewpoint can see by default. Public information is available to everyone, not necessarily known by everyone.

**Anchored edges** identify the exact fact a connection concerns by stable key, never by display text or array position.

**Rich edges** carry schema-defined narrative details specific to the connection.

### A shared secret

Mara’s occupation as miller is public. The tunnel entrance and its password are separate private facts.

> `Mara.secrets[entrance] → shared_with → Ivo`
>
> **When:** During the siege. **What Mara told Ivo:** “Look beneath the mill’s third floorboard.”

Ivo’s viewpoint includes the tip, not the password. A stranger sees neither the secrets nor the disclosure. **Sharing is a relationship, not a third visibility setting.**

If Ivo and a stranger each try to recall where the old tunnel runs, Mara’s tip might justify an easier check for Ivo. The stranger can still roll well and remember an old survey. That success doesn’t mean Mara told the stranger anything.

**Core status:** The [fresh proposal](proposal/README.md) exercises keyed anchors, exact narrative relationships and visibility-based viewpoint reads in core. It does not replace installed defaults.

**One GM, two uses of viewpoint:** a read-only tool for the agent and a graph toggle. Highlight available connections, leave unrelated public context neutral and grey out unavailable facts. The GM can still inspect and edit everything. Open the same relationship panel from either endpoint.

See the [fresh v1 proposal](proposal/README.md) and [feature issues](https://github.com/th3raid0r/u-forge.ai/issues/354).

## When to add a type

Add an object type only for something the GM manages independently. Add an edge type only when the application must traverse, validate or act on it differently.

Keep roles and motives out of sprawling verb lists and mandatory dropdowns. The graph enforces structure; the LLM interprets narrative without turning inference into fact.
