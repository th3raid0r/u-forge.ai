# Sine Nomine · v1 design brief

Let a GM write in ordinary language and another recover **who wants what, what changed and which rules apply**. Missing evidence means unknown.

## Complexity budget

- **Up to 10 object types.** Start with Character, Faction, Asset, Place, Temporal, Event, Rule and Homebrew. Keep the other two slots in reserve.
- **About 25 edge types.** Count distinct relationship names, not endpoint combinations, anchors or inverse display labels.

## Two ways to express nuance

**Anchored edges identify which fact.** Link directly to an owner’s property or embedded item by stable key, never by display text or array position.

**Rich edges explain the connection.** Define narrative fields on the relationship itself. Require only the detail needed to understand it.

> Mara → supports → Harbor Guild’s *Open the port* objective
>
> **Role:** Lender. **Motive:** The blockade is starving her village.

## When to add a type

Add an object type only for something the GM manages independently. Add an edge type only when the application must traverse, validate or act on it differently.

Keep roles and motives out of sprawling verb lists and mandatory dropdowns. The graph enforces structure; the LLM interprets narrative without turning inference into fact.
