# The default universe schema

**Empty Universe** uses the [standalone rules](../defaults/schemas/u-forge-default/v2/schema.json)
without sample data. **Demo Universe** uses [Asterion Station](world-handoff.md#try-asterion-station)'s
own copy and facts.

## Update an existing desktop universe

1. Launch the new build. It copies the rules to
   `~/.local/share/u-forge/defaults/schemas/u-forge-default/v2/schema.json`
   (under `$XDG_DATA_HOME` if set). Cargo and packaged builds use the same location.
2. Choose **File → Import Schema**. Keep the prefilled `v2` directory or
   select it if you previously chose a custom schema.
3. Choose **Preview**. If it says **Definitions only**, choose **Apply
   definitions** to add the v2 relationship choices. Existing facts stay
   as they are. You don't need to import v1 first or load any demo data.
   If the preview lists conflicts, decline, correct the listed facts or
   definitions and preview again.

This updates the universe's rules, not the SQLite file format. [Storage
upgrades](../ARCHITECTURE.md#opening-and-upgrading-a-universe) happen when the
app opens the database.

Each release gets its own directory. Startup restores a missing release
directory but leaves edits and deleted files inside existing directories
alone. To get a clean copy, move the entire `v2` directory aside and restart.
Starting the app does not change the definitions saved in your universe.

## Update a managed workspace

For an existing **managed v1 workspace**, use the separate
[release directory](../defaults/ontology/) with the
[v2 successor](../defaults/ontology/u-forge-default.v2.ontology.json).
Start a [schema session](scratch-authoring.md#schema-sessions) against a
copy of that directory. Pass version `2` and the successor file's top-level
`sha256` as `exported_sha256` to `start_draft`. Preview the single step and
approve it in that workspace. The demo and new universe exports don't use this
directory or need a checksum.

## Assemble a rule

For a Positronic Robot, keep the published rules and your changes separate:

1. Create a **True AI** Rule. Link each Rule for a mechanic, such as
   **Autonomy**, to **True AI** with `within`. Repeat for finer details.
2. Create a **Positronic Robot** Homebrew with operation `introduce`.
   For each exception, make an `override` Homebrew. Link it to the exact
   original mechanic with `modifies_rule` and to **Positronic Robot** with
   `within`.
3. Give a PC or NPC one `can_use` link to **Positronic Robot**. Follow
   **contains** to inspect its exceptions. This doesn't apply them automatically
   or change their scope.

Each child has at most one immediate parent. Assets can also be `within`
other Assets. Actors can relate to other Actors via `stance_toward`; all
seven other types support `within` their own kind.

## Browse the Universe panel

Expand **True AI** to see **Autonomy**. The arrow folds the list without
hiding anything on the graph; click the name to open Details. In **Groups**,
a child whose parent belongs to another group stays at the top of its type.
Actors appear under each faction they are a `member_of`, even if the faction
is in another group. Actors without memberships appear under **Unaffiliated**.

To list each item once alphabetically, set **Settings → Appearance → Universe
panel** to **Flat** and save. This applies to both views. For custom schemas,
see [how to declare the parent end](../.rulesdir/schema-system.mdc#exact-narrative-relationships).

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
