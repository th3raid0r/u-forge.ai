# Ontology packages (format 1)

`u_forge_core::schema::package` is an offline authoring and inspection API.
It takes no graph handle. A package is a directory containing one immutable
`<ontology>.v<version>.ontology.json` file per release, starting at 1. To
share version N, copy files 1 through N together. No checkout, loose files,
database, inference runtime or agent state is needed. Keep the directory
separate from loose schema imports: those read **every** JSON file.

For scratch graph operations, opt-in draft sessions and offline replay, see
[Author a scratch world](scratch-authoring.md).

## Authoring

```rust
use u_forge_core::schema::package::{Candidate, Origin, Rule, load_chain};
use serde_json::json;

// loose and out are separate existing directories (&Path).
let base = Candidate::legacy("my-setting", loose)?;
base.publish(out)?;
let mut draft = base.successor()?;
let source = draft.definitions.get_mut("town").unwrap();
source["properties"]["population"] = json!({
    "type":"number", "required":true, "validation":{"min_value":0}
});
if let Origin::Upgrade { rules, .. } = &mut draft.origin {
    rules.push(Rule::DefaultIfAbsent {
        object: "town".into(), field: "population".into(), value: json!(0),
    });
}
let next = draft.validate(Some(&base))?;
let bytes_for_review = next.render()?;
next.publish(out)?;
let history = load_chain(out, "my-setting", 2)?;
```

For a new ontology use `Candidate::initial(id)`, fill `definitions`, then
`validate(None)`. Edit the candidate (or its JSON), not a released file.
`Release::source()` retains each external declaration keyed by internal
object label, including the original action name, shorthand, nested rules,
property descriptions and individual relationship declarations. See the
[external contract](../.rulesdir/schema-system.mdc). Filesystem paths,
formatting, generated UUIDs, timestamps and campaign data are not inputs to
release identity. Packages must be self-contained: explicit reference and
relationship targets must exist. Validation uses the ingestion converter,
edge derivation and `EffectiveOntology` compiler. `Release::definition()` is
a generated runtime preview, **not** a reversible source representation.

## Identity and publication

* `format` selects the package grammar, currently `1` only.
* `ontology` is a stable ID (1–80 lowercase ASCII letters, digits or hyphens).
  `version` is its consecutive positive u32 release number, not a loose
  import's arbitrary version string. `origin` is `"legacy"` or `"initial"`
  at 1; later releases require one `upgrade` from exactly N−1.
* `Identity` includes ontology, version and lowercase SHA-256 of the complete
  canonical `release` object, including origin, rules and assets. Each file
  wraps that value as `{"release": ..., "sha256": "..."}`. Both hash input
  and file use recursively sorted object keys, preserved array order,
  `serde_json` pretty UTF-8 (two spaces, round-trip numbers) and one final LF.
  `load_chain` requires canonical bytes. The digest detects changes and pins
  ancestry, not publisher authenticity; compare against a trusted identity
  across directories. There is no global registry or implicit latest version.
* A world's active revision remains the [complete persisted definition
  set](../ARCHITECTURE.md#schema-system-srcschema), including other namespaces.
  Neither a release ID nor its compiled preview replaces this concurrency
  guard. SQLite's storage version governs table layout, not authored facts;
  package inspection and publication do not change either world version.

`publish` validates the existing lineage, stages one complete file in the
same directory, syncs it and persists without clobbering. Identical retries
succeed; other contents at that identity fail. The publication unit is one
release, not an entire history: export validated releases in order. No
mutable index can point at a partially written release. Use a trusted local
directory with ordinary atomic file creation; do not edit, replace or delete
ancestors out of band. This is not a filesystem backup or crash-recovery log.

## Matching an existing world

Choose the trusted loose source directory explicitly. The bundled Sine Nomine
package is a fresh release, not a loose directory or migration. `Candidate::legacy` reads a loose directory without
modification and rejects an empty set or duplicate object labels. Compare
`base.matches_legacy(installed)` against the world's actual `imported_schemas`
namespace. This checks full compiled object and edge definitions and metadata,
including nested rules and endpoint sets. Required-field and allowed-edge
membership order is immaterial. It ignores generated schema
identity/times, the path-bearing root description and the caller's version.
A mismatch requires investigation, not automatic adoption. A match establishes
runtime equivalence, **not** original source provenance: two external inputs
can compile identically. Confirm the intended source and pin its exact package
identity before migration. Check other bindings with the world's captured
`EffectiveOntology` selection rules; never merge namespaces by type name.

## Downstream contracts

For migration, `load_chain` returns verified releases in order. Locate
the exact installed `Identity`, not just its number. Example `origin` for a
successor (digest abbreviated here):

```json
{
  "upgrade": {
    "predecessor": {"ontology":"loom", "version":1, "sha256":"…"},
    "rules": [
      {"operation":"rename", "object":"thread", "from":"shade", "to":"color"},
      {"operation":"default_if_absent", "object":"thread", "field":"count", "value":0}
    ]
  }
}
```

Rules address top-level properties, not the separately stored `name`. Rename
requires an old-only source and new-only destination. Targets cannot repeat.
Defaults are JSON values checked against the target field without coercion;
only a missing key qualifies, never null, false, zero, empty or invalid data.
They are not insert defaults. An empty rules list is explicit and does not
certify compatibility. There are no migration scripts. The package reader
never writes to a graph.

### Scratch-world migration API (#194 / #202)

Use `KnowledgeGraph` directly; do **not** save `release.definition()` or
send property edits separately. The graph uses the existing schema activation
transaction. Select a trusted package directory, exact target `Identity` and
one open scratch graph. Keep the package files for discovery and export.

```rust
use u_forge_core::queue::CancellationToken;

let installed = graph.installed_package(directory)?;
let preview = graph.preview_migration(directory, &target, None)?;
let review_json = serde_json::to_value(preview.report())?;
let summary = preview.report().summary();
// Return review_json and summary for review; retain preview, not just target.
// ONLY on a separate explicit approval of that preview:
graph.apply_migration(&preview, &CancellationToken::new())?;
let updated = graph.ontology(); // rediscover before the next write
```

* `installed_package` checks the complete persisted revision, resolves the
  `u-forge.package.identity` marker in `imported_schemas` metadata against
  the supplied directory and verifies the compiled definition. Missing files,
  divergent histories and drift are errors. `None` means **unmarked**, not
  necessarily empty. There is no SQLite layout change, registry or embedded
  copy of the source package. For icons and export use the matching release.
* With no imported namespace, preview installs the target directly; historical
  backfills are not insert defaults. An existing loose namespace requires
  `Some(root.identity())` as the third argument, where `root` is the reviewed
  legacy release above. Only an equivalent baseline can be adopted. Never
  infer consent from a matching name or version. After adoption pass `None`.
* Upgrades must descend from the exact installed digest. Each step is checked
  against its own effective definitions. Rules only touch nodes selected from
  `imported_schemas`; other namespaces, explicit bindings, IDs, edges and notes
  stay in place. Capturing existing nodes, shadowing another namespace's edge,
  removals without a rename, incompatible types, narrowing directed endpoints
  or cardinality, and invalid facts block approval. No links are inferred.
* `graph::migration::MigrationReport` lists ordered steps through the first
  blocked step. Review field changes, defaults and renames, affected node IDs
  and before/after properties, preserved inputs, directed edge keys and
  `conflicts`. A blocked report cannot be applied, even for a valid prefix.
  Empty steps mean an exact retry: no writes or publication. An icon-only
  successor advances the marker without rewriting any node.
* `MigrationPreview` is opaque, in memory and bound to that graph handle.
  Drop it to decline. A host must retain the handle and preview together;
  neither serialized review data nor a release number is an approval token.
  After restart, request a new preview and consent. Apply reloads the pinned
  lineage and checks the complete definition set and all node and edge values
  under the writer reservation. A changed input requires fresh review. Only
  after commit does the graph publish its new ontology. Reopen other handles.

Before upgrading, follow the [checkpoint drill](graph-checkpoint.md). Restore
from the **pre-migration** checkpoint into a fresh directory for rollback;
replacing definitions cannot undo repairs. To run the disposable drill and
migration tests locally (including the opt-in Make subprocess):

```bash
make test-ci WORKSPACE_TESTS='cargo test --locked --offline -p u-forge-core --test ontology_migration -- --include-ignored --test-threads=4'
```

### Presentation

## Type icons

Desktop **Create your world** and **File → Import Schema** can take a
directory whose only JSON file is a canonical `<id>.v1.ontology.json` with
`initial` origin. This imports a **snapshot**, not a migration or a package
installation. The normal schema preview and fact checks apply. The desktop
copies each bound polygon into its object type's `u-forge.canvas.icon`
metadata so reopening doesn't need the original directory. It doesn't set
the installed-package marker or choose a version from a history. Keep the
source package for versioned scratch work. The loose loader is unchanged.

Graph nodes use the artwork of their selected namespace. World group
headings and graph legend entries use the same type color and icon. For
labels defined by multiple namespaces the shared heading and legend show
only the color rather than guessing which icon represents every row.

`assets.icons` maps internal object labels to keys in the same release's
`assets.polygons`. Both maps are required and can be empty. For example:

```json
{"icons":{"town":"peak"},"polygons":{"peak":[[0,255],[128,0],[255,255]]}}
```

Each vector is a single closed outline: draw straight segments between
successive `[x,y]` byte pairs and from last to first. The origin is top left,
with x increasing right and y down, each from 0 to 255 inclusive. Scale both
axes equally. Color and stroke width belong to the renderer. A missing
binding (including a loose legacy type) uses a built-in diamond, not a
name-based lookup. A declared binding with no polygon is an error. Keys are
local identifiers, never paths or URLs; there is no SVG, script, font or
external resource loader. Assets are not lore properties or embedding inputs.

A release can hold up to 1,024 polygons and 4,096 bindings (object labels
up to 256 UTF-8 bytes each). Polygon keys are 1–80 ASCII letters, digits,
`-`, `_` or `.`, excluding `.` and `..` alone. Dotted keys such as `peak.v1`
are preserved verbatim because they contribute to the release digest.
Each polygon has 3–256 points including at least three that are not collinear.
Self-crossings are valid. For the desktop canvas, use a simple silhouette
without repeating the closing point. The canvas fills these shapes with
the even-odd rule. It strokes paths with repeated vertices to preserve
retraced details such as the older draft's crate seams.
`Candidate::validate` checks these limits even for unused polygons. These
are limits on accepted assets, not on the size of the JSON input to parse.

```rust
// base is a validated release that defines town.
let mut draft = base.successor()?;
let current = draft.assets.icons.get("town"); // None means fallback
// Choose an unused key: replacing a polygon changes every binding to it.
draft.assets.polygons.insert("peak".into(), vec![[0,255],[128,0],[255,255]]);
draft.set_icon("town", Some("peak"))?; // None clears just this binding
let next = draft.validate(Some(&base))?;
let icon = next.resolve_icon("town");
assert_eq!(icon.key, Some("peak"));
assert_eq!(icon.points[1], [128, 0]);
```

Resolve against the release for the selected namespace, not a global label
registry. Unknown labels also return `ResolvedIcon::FALLBACK`, the same
outline available to callers without a package. An icon-only successor
changes release identity, not the compiled fact rules. Leave the upgrade
rules empty: no node rewrite or fact backfill is needed. Publish in order as
above; earlier releases keep their own bindings and outlines.

`crates/u-forge-core/tests/ontology_icons.rs` draws the outlines into 9×9
pixel grids before export and after loading the copied history without the
original directories. Run just that offline check with
`make test-ci WORKSPACE_TESTS='cargo test --offline --locked -p u-forge-core --test ontology_icons --'`.

`make test-ci` includes `crates/u-forge-core/tests/ontology_package.rs`:
the child test starts in the exported directory with a cleared environment,
loads both histories and republishes them for byte and semantic comparisons.
