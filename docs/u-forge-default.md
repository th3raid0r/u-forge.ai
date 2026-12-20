# The u-forge-default-v1 ontology

Start with [Asterion Station](world-handoff.md#try-asterion-station). The
[shipped package](../defaults/example_data/asterion/ontology/u-forge-default.v1.ontology.json)
includes the definitions and type icons. The package ID is `u-forge-default`
and its version is `1`. This is an initial release, not a migration.

## Tell one person

In this [separate example](ui-driver.md#viewpoint), Mara is a miller.
Her `role` is public; her `secrets` are private:

```json
[
  {"id":"entrance","title":"Tunnel entrance","fact":"The third floorboard lifts a latch leading to the west bank."},
  {"id":"password","title":"Passphrase","fact":"Nine crows."}
]
```

Choose **Shared with** from Mara's outgoing relationships or **Was told by**
from Ivo's incoming ones. Both edit the same link. Select the entrance and
write only what Mara said. Save in the tab that owns the draft. The stored
relationship looks like this (names stand in for UUIDs):

```json
{
  "from":"Mara", "from_anchor":{"collection":"secrets","key":"entrance"},
  "edge_type":"shared_with", "to":"Ivo",
  "metadata":{"when":"During the siege.","message":"Look beneath the mill’s third floorboard."}
}
```

Select Mara. Open **Viewpoint**, choose the recipient Ivo, then click **Why?**
The tip is highlighted. Mara's occupation is background. The latch, destination
and password are unavailable to Ivo. The GM can still inspect everything.
Correcting the note doesn't rewrite the tip.
One key stores one account; use separate Events for significant retellings.
See [visibility and disclosure](../.rulesdir/schema-system.mdc#viewpoint).

![Ivo’s Viewpoint highlights Mara’s exact tip in gold but marks the source secret as private to another actor](../assets/images/viewpoint.png)

A clue can justify an easier knowledge check. Missing evidence doesn't prove
ignorance or prevent a lucky roll. Record what the table decides.

## Keep a history another GM can read

- **Who acts?** `kind` describes the actor; `control` says who plays them.
  Hand a dragon to a player without replacing its identity. Give a faction
  independent aims. Membership alone says nothing about a member's motives.
- **What happened?** Link each occurrence to the exact prepared item by
  owner, collection and key. A full counter, a `completes` link and retirement
  are independent. A skipped scene needs a `scene_result`; silence means
  unknown. Preserve disputes and date a reversal with another `adjudicates`
  event. Evidence isn't a verdict. Don't infer order from a shared era.
- **Which recording survives?** For two writers and two devices, a list of
  participants can't pair them. Give each write a child Event `within` the
  hearing. Record the operator via `involves`, medium via `writes_to`, and
  source via `derived_from`. Follow the medium's `current_recording` back to
  a matching write. A past write, ownership and current custody answer three
  different questions. Flag mismatches rather than guessing.
- **Which rule applies?** Keep the cited Rule intact. For a Homebrew exception,
  match any `applies_to` ID within each `scope` dimension and **all** dimensions.
  Use separate exceptions for different place/era pairs or the cross-pairs
  would also match. Only `["world"]` alone without scope links is global.
  Incomplete scope is unresolved. Except for `introduce`, identify the base rule.

These are reading conventions, not simulated outcomes. Keep the starter to
at most ten object types and roughly 25 relationship names. Add a type only
for something managed independently, a label only for a distinct traversal,
constraint or decision. Keep motives and local terms in prose.
