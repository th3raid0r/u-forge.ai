# Sine Nomine · fresh v1 proposal

**One GM, one complete graph.** Edit a relationship from either end. Ask what
an actor could know using the agent or the graph's Viewpoint toggle.
Neither changes what the GM can inspect or edit.

These [eight definitions](schemas/) are the fresh candidate for
[#354](https://github.com/th3raid0r/u-forge.ai/issues/354). The
[blind playtest](playtest/README.md) used every relationship name and
two readings of the same story with only three item keys changed.
The definitions build on the [first trial's v1](https://github.com/th3raid0r/u-forge.ai/tree/923deaa476115cc6b4ef3b3610f50caf1203a56d/docs/drafts/sine-nomine/schemas)
and follow the [new brief](../DESIGN.md). They keep the keyed items that
worked in [Draft 5](../README.md), not its compatibility fields or release
history. This is the [installed default](../../../../defaults/example_data/eel-gate/ontology/),
with no predecessor or migration of existing worlds.

## Try the candidate

For a populated world, [open the Eel Gate handoff](../../../world-handoff.md)
through the authoring MCP. It includes this exact initial package and icons.

![Actor bust, asset crate, event bolt, faction keep, homebrew flask, place peaks, rule book and temporal hourglass](icons.svg)

The [fresh v1 package](package/sine-nomine.v1.ontology.json) includes the
same definitions and eight filled silhouettes. The bust now belongs to Actor.
The crate and book use cutouts rather than retraced strokes. The SVG is only
a preview; the [package](../../../ontology-packages.md#type-icons) stores
closed polygons. The loose `schemas/` directory has no icons.

In the desktop, point **Create your world** or **File → Import Schema** at
[`package/`](package/) rather than `schemas/` for icons in the World
groups, graph and legend. World shows the filled silhouettes above in
each type's color, without a tile. This imports a snapshot of the rules
and artwork, not package ancestry. Loose files still show type colors.

For a [scratch world](../../../scratch-authoring.md#using-a-selected-ruleset)
use a **new** destination. Don't mix this candidate with earlier playtest
packages: even the old `sine-nomine` v1 has a different digest.

```bash
pkg=docs/drafts/sine-nomine/proposal/package
world=$(mktemp -d)/world
source_json=$(jq -c --arg directory "$pkg" '{source:"package",directory:$directory,
  target:{ontology:.release.ontology, version:.release.version, sha256}}' "$pkg/sine-nomine.v1.ontology.json")
cargo run --locked --quiet -p u-forge-author --bin u-forge-author -- \
  --workspace "$world" init "$source_json"
```

From the repository root, `node docs/drafts/sine-nomine/proposal/verify.mjs`
checks the embedded definitions, icons, vocabulary, endpoints and example
below. It doesn't install a world or test runtime support. The [offline core
suite](../../../../crates/u-forge-core/tests/narrative.rs) loads these files,
activates them in temporary worlds and exercises the reads and writes below.
Run `make test-ui-viewpoint` for a [headless desktop check](../../../ui-driver.md#inspect-the-world-canvas-from-an-actors-viewpoint)
of the icons and viewpoint example.

## Who acts and who plays them?

An [Actor](schemas/actor.schema.json) can be a miller, a wolf or a river god.
Optional `kind` describes what the actor is in the GM's words. `control`
describes who plays them at the table. A wolf with `control: "player"` is
a player character. If the GM takes over, change control to `"referee"`;
keep the same actor, relationships and history. Omit control if unknown.

## One relationship, two ways in

Mara's public `role` is “miller”. Two entries in her private `secrets` are:

```json
[
  {"id":"entrance","title":"Tunnel entrance","fact":"The third floorboard lifts a latch leading to the west bank."},
  {"id":"password","title":"Passphrase","fact":"Nine crows."}
]
```

From **Mara → Relationships → Outgoing** choose **Shared with**.
From **Ivo → Relationships → Incoming** choose **Was told by**.
Both routes open the same relationship panel. For a new link the starting
node is already filled in, on the correct side. For an existing link both
routes address the same directed key.

```text
From                   Relationship             To
Mara                   shared with          →   Ivo
  Secrets · Tunnel entrance

Source fact (on Mara)   The third floorboard lifts a latch leading to the west bank.
When                    During the siege.
Message                 Look beneath the mill’s third floorboard.
```

**The source fact is a reference. Only When and Message belong to this
connection.** The GM can open Mara to correct the fact. Changing her note
doesn't rewrite what she told Ivo. Never prefill the message from the fact.
The same panel for a muster and a prepared scene picks an item on the
**right** and shows Result and Note instead. A normal membership has no
item picker and asks for Role and Since.

- Offer legal incoming and outgoing choices for the current node, then only
  compatible opposite nodes and item collections. Show names and meaningful
  summaries, with IDs available to distinguish ties. Select by ID, not row.
  The editor generates opaque keys; these examples use readable ones.
- Keep the original directed key while editing. The first editing tab owns
  the draft; opening the other end focuses it rather than cloning it.
  Cancel restores the prior draft. Stage in the named tab; its normal Save
  commits once. Don't save changes on a different node implicitly.
- Editing the message is a same-key update. Changing the recipient or item
  is a reviewed replacement: show old and new endpoints, confirm what text
  goes with the new fact, and remove + put atomically. A collision, stale
  edit or retired destination keeps the draft and the old link. Unlink
  removes just this relationship, never the item.

## Viewpoint is a question about the fiction

Pin Ivo by ID and toggle **Viewpoint** on the graph. Selecting Mara doesn't
switch the viewpoint. Keep the whole layout and hit targets. Use three
cues, independently of selection, with a reason on inspection:

| Ivo's graph | Example | Agent's `viewpoint(viewpoint_id, subject_id?)` result |
| --- | --- | --- |
| Highlight: available and directly connected | Ivo, Mara as speaker, and the tip | Attributed speech from Mara, with the recorded time |
| Normal: available background | Mara's occupation; a public place with no direct connection | Public context, not evidence that Ivo learned it |
| Grey: unavailable to Ivo | The latch and destination, password, another person's disclosure | Omitted, not reported false |

A mixed node gets its strongest cue; inspecting it explains each fact.
Highlight **the message**, not the whole private collection. A stranger
gets the occupation and no disclosure. Mara's own context includes her
private notes. The GM always sees all of the above, even with the toggle on.

Both consumers use the same core decision on a consistent snapshot:

1. A top-level property's `visibility` covers its entire value, including
   nested data. Include public fields and the viewpoint's own private fields.
   Withhold unmarked fields. Treat the separately stored name by its declaration;
   a private name outside the viewpoint withholds the node from agent context.
   Keep spoilers out of public names. These are defaults per field, not per row.
2. Ordinary edges need available endpoints, including selected collections.
   Public rows are available; private rows additionally require the viewpoint
   to be their source. Check availability **before** direct connection in
   either direction. A link doesn't make every other fact on its owner known.
3. A private rule with `disclosure` names the required message field and
   optional time field. Only an exact recipient gets that speech, attributed
   to the public sender, **instead of** the private row. No selector, raw
   note or other metadata in that result. No forwarding via membership,
   ownership or second hops. Neither a disclosure nor a public claim proves
   truth or belief.

The agent tool returns complete facts with their basis, not the GM's search
chunks. Without a subject, page the immediate neighborhood. An unknown ID
is an error. Ordinary search and editing don't change. Use names when
pronouns are missing.

Use viewpoint as evidence when [setting a knowledge check](../DESIGN.md#prepare-precisely-leave-room-for-the-dice).
Grey means “outside this viewpoint,” not “cannot succeed.”
The agent can suggest a DC and explain why; the table resolves the check.

## Proposed schema contract

Keep the [current property dialect](../../../../.rulesdir/schema-system.mdc)
and [stable anchors](../../../edge-anchor-design.md). Two additions:
`visibility` and a source-side `edgeRules` map. Unlike a legacy relationship
property, an entry creates **no duplicate property holding a target name**.

- Each `endpoints` entry declares exactly one target type and optionally
  `sourceCollection`, `targetCollection` or both. Omission means the node.
  Union exact pairs, never a Cartesian product. For example, an Event can
  be `within` an Event, not a Temporal. Use `during` for the latter.
- One label has one metadata contract across the namespace. Reject conflicting
  declarations, missing anchor definitions and mixing that label with legacy
  declarations. `inverseLabel` is display text. `cardinality: "one"` caps
  outgoing edges per source endpoint and label, across all targets; otherwise
  many. Neither means a link is required at creation.
- Edge `properties` use string, text and enum definitions, including required
  and validation rules. Validate the existing string-valued `metadata` map,
  even when empty. Reject unknown fields. No new edge ID. Identity is the
  directed pair of owner IDs with both optional collection/key selectors
  and the label. A different payload alone cannot create a second link.
- Require a private anchored source, private edge, plain recipient and
  nonblank message for a disclosure. For example, the GM's stored link
  above has this shape (aliases stand in for UUIDs):

```json
{
  "from": "Mara", "from_anchor": {"collection":"secrets","key":"entrance"},
  "edge_type": "shared_with", "to": "Ivo",
  "metadata": {"when":"During the siege.","message":"Look beneath the mill’s third floorboard."}
}
```

A single link is one account, not a transcript of successive tellings.
Use Events for independently significant occasions. Keep an old keyed item
for a correction; retire it and create a fresh key for a change of intent.
Past links survive retirement. A stable key isn't a snapshot of old wording.

## What earns a relationship name?

**8 types, 25 names.** Two object slots remain unused. Roles, motives,
methods and local terms are prose. Only distinctions used for traversal,
validation or a decision get separate structure.

| GM question | Relationships | How to read the answer |
| --- | --- | --- |
| Who wants what? | `member_of`, `stance_toward`, `targets`, `completes`, `shared_with` | [Actors](schemas/actor.schema.json) and [factions](schemas/faction.schema.json) have independent aims. Membership doesn't transfer motives. A full counter, retirement and completion are independent. |
| Where and when? | `within`, `located_at`, `connects_to`, `during`, `follows`, `marks_boundary` | Walk [place](schemas/place.schema.json) containment for regional pressures. A [span](schemas/temporal.schema.json) isn't an occurrence. Record boundary direction and local dates, not inferred conversions or sibling order. |
| What changed? | `involves`, `scene_result`, `evidence`, `adjudicates` | An [Event](schemas/event.schema.json) can resolve two preparations on one owner. Missing isn't skipped. Evidence can cut both ways; only an explicit ruling sets a verdict for that occasion. |
| Which proof survives? | `writes_to`, `derived_from`, `current_recording`, `owned_by`, `carried_by` | Follow the [medium](schemas/asset.schema.json) to its current write, then the source chain. A historical write alone doesn't establish retention or erasure. Title isn't custody. |
| Which rules apply? | `can_use`, `grants`, `teaches`, `modifies_rule`, `applies_to` | Independent use differs from equipment or instruction. Keep the cited [Rule](schemas/rule.schema.json) intact; read each [Homebrew](schemas/homebrew.schema.json) alongside it. |

### Decisions to rehearse on fresh facts

- **Two devices, two writers.** The [first hearing](../STRESS-TEST-RESULTS.md)
  has two possible assignments. A role on each participant still doesn't
  pair the sets. Give each independent write a child Event `within` the
  hearing. Link the operator and witness via `involves` with their roles,
  the output via `writes_to`, and the source occasion via `derived_from`.
  A current pointer should have a matching write back to this medium.
  Swapping carriers must not change any of those answers.
- **Same words, different history.** In [Plume Yard](../stress-test-3/KEY.md)
  join by occurrence ID, owner ID, collection and key. Swapping only eight
  scene/evidence selectors must change just those eight answers. Keep a
  disputed scene explicit. Date a later reversal with a new `adjudicates`
  event; preserve the first ruling. If order is unknown, show both.
- **Two places, two eras.** Declare `scope: ["place","temporal"]` and link
  both dimensions via `applies_to`. Match any listed ID within a dimension
  and **all** declared dimensions. Use separate records for Plume/Wheel
  (one impression) and Marrow/Drift (three); the other two cases retain
  two impressions. All four still cost one wick. Only `["world"]` alone
  with no scope links is global. Empty, mismatched or partial scope is
  unresolved. Except for `introduce`, require a base before applying it.

These are reading and handoff conventions, not a rule engine. Review cycles,
unmatched current writes and incomplete exceptions rather than silently
repairing them. The graph validates structure; it doesn't invent missing lore.
