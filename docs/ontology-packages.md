# Ontology releases

Use a package to distribute **rules and artwork**, a [universe handoff](world-handoff.md)
for an editable campaign, and a [checkpoint](graph-checkpoint.md)
for recovery. These have independent versions. A release number is neither the
SQLite layout nor a concurrency guard for the active universe.

## Publish a lineage

A format 1 directory contains immutable `<ontology>.v<version>.ontology.json`
files. Start at 1 (`initial` or `legacy`); ship **every** ancestor through the
target. `ontology` is 1–80 lowercase ASCII letters, digits or hyphens. An
upgrade names its exact predecessor, not just the preceding number.

Use [schema::package](../crates/u-forge-core/src/schema/package.rs) offline:

1. Fill `Candidate::initial(id).definitions` with [external declarations](../.rulesdir/schema-system.mdc#schema-file-contract)
   keyed by internal object label and call `validate(None)`. All explicit
   targets must exist. To capture a loose set, use `Candidate::legacy(id, dir)`.
2. Edit `base.successor()?`, then `validate(Some(&base))`. Review `render()`.
   Retain the source: compiled definitions cannot reconstruct shorthand,
   individual declarations or all assets.
3. `publish` one release at a time in order. It stages and syncs a complete
   file, never overwrites different content, and accepts identical retries.
   Use a trusted directory without concurrent edits. There is no atomic
   publication of an entire history.

`load_chain` checks canonical pretty UTF-8 JSON with a final LF and the digest
of the release. Compare the full `(ontology, version, sha256)` with a trusted
identity. A digest pins bytes and ancestry, not authorship. Don't edit released
files or select the highest filename.

## Type icons

`assets` requires both maps, possibly empty:

```json
{"icons":{"town":"peak"},"polygons":{"peak":[[0,255],[128,0],[255,255]]}}
```

Keys are local identifiers, never URLs or paths. Replacing a polygon changes
every binding to it. Start at top left, use byte coordinates increasing right
and down, and omit the closing point. Repeated vertices select stroked detail
instead of a filled silhouette. A dangling binding is invalid. Icons belong to
the selected namespace, not lore or search. The package resolver returns a
diamond for an unbound type. On the desktop, types without artwork get geometric
markers from the universe palette. Shared headings use the same fallback rather
than guessing artwork for ambiguous labels.

To install canvas icons on the desktop, use **Apply definitions** with an
[editable snapshot](world-handoff.md#edit-a-copy) or select a folder containing
only an initial v1 package. Selecting the `.ontology.json` file directly uses
the package upgrade path instead. Neither **Apply package** nor **Apply repairs**
installs canvas artwork, even for an icon-only release.

A snapshot keeps the source for re-export. It does not execute migration
rules. In a scratch workspace, importing a snapshot starts a new managed
lineage at its stated version. Only subsequent upgrades need predecessors. Use a [scratch installation](scratch-authoring.md#using-a-selected-ruleset)
for versioned authoring.

## Declared migrations

Example successor `origin` (digest abbreviated):

```json
{"upgrade":{
  "predecessor":{"ontology":"loom","version":1,"sha256":"…"},
  "rules":[
    {"operation":"rename","object":"thread","from":"shade","to":"color"},
    {"operation":"default_if_absent","object":"thread","field":"count","value":0}
  ]
}}
```

Rules address top-level properties, never the separate name. Rename requires
an old-only source and new-only destination. Targets cannot repeat. Defaults
must already satisfy the destination field. Only a missing key qualifies;
null, false, zero and invalid data are present. Defaults don't run on insert
or fresh installation. An empty rule list doesn't guarantee compatibility.

To add required item keys to populated arrays, publish a bridge with optional
keys, review and populate each item by owner, then require keys in the next
release. A top-level default cannot assign distinct nested IDs. Don't infer
links from the updated text.

## Upgrade an existing desktop universe

1. [Save a checkpoint](graph-checkpoint.md) before applying repairs. Keep
   the original package files together. Choose **File → Import Schema →
   Choose file…** and select the exact target, e.g. `coast.v3.ontology.json`.
   Choose **Preview**. You don't import the earlier files one by one.
2. Check the starting rules and target. With no imported rules, a package
   installs directly. For matching loose rules the preview asks you to adopt
   the package's legacy starting version as part of approval. A standalone
   snapshot or initial v1 imported **as a folder** isn't a package installation.
   If the versions don't match, use a [compatible definitions import](u-forge-default.md#update-an-existing-desktop-universe)
   or ask the author for an upgrade matching your current rules.
3. The preview lists each step, but only the final result is saved.
   **Apply package** changes rules and version without rewriting facts, even
   if one step renames a field and a later step renames it back.
   **Apply repairs** also changes existing facts. For example, moving
   `shade` to `color` keeps the old value; filling a missing `count` with
   `0` leaves existing counts alone. Rules and repairs commit together.
   **Decline** or Escape leaves the universe alone.
4. A conflict stops the entire upgrade, even if the first step would work.
   Correct the listed facts under the current rules or ask the author for a
   compatible release. Restore any missing original files and preview again.
   After a package change, **Preview previous** isn't available. To undo
   repairs, restore your checkpoint.

## Apply to a universe

Take a pre-migration checkpoint and keep the package chain separately. Use a
[schema session](scratch-authoring.md#schema-sessions) or the [core migration API](../crates/u-forge-core/src/graph/activation/migration.rs).
Never save a compiled definition and patch facts in separate calls.

- `installed_package(directory)` resolves the `imported_schemas` marker and
  verifies the compiled definition. `None` means unmarked. With no imported
  namespace, preview installs the target directly. For an existing loose set,
  compare `matches_legacy` and explicitly adopt the trusted legacy root.
  Runtime equivalence ignores generated IDs, times, path description and
  loose version; it cannot prove provenance.
- Call `preview_migration(directory, &target, adopt)` with `None` except for
  that adoption. Review `report()` through the first blocked step: bindings,
  field and endpoint changes, affected IDs, values, directed keys and conflicts.
  Each step checks its own definitions. Captured bindings, shadowed edges,
  unsupported removals, incompatible types, narrowed endpoints or cardinality,
  and invalid facts can block the **entire** chain. Only nodes selected from
  `imported_schemas` receive repairs. IDs, other bindings, links and notes stay
  in place. An icon-only change advances identity without rewriting lore.
- Retain the graph and opaque preview together. Only after explicit approval
  call `apply_migration(&preview, &token)`. It reloads the lineage and uses
  the [activation transaction](../ARCHITECTURE.md#changing-the-rules). Exact
  retries have no steps. Changed inputs or restart require fresh review;
  serialized reports cannot authorize writes. Reopen other handles. Restoring
  prior definitions cannot undo a repair.
