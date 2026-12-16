# Ontology packages (format 1)

`u_forge_core::schema::package` is an offline authoring and inspection API.
It takes no graph handle. A package is a directory containing one immutable
`<ontology>.v<version>.ontology.json` file per release, starting at 1. To
share version N, copy files 1 through N together. No checkout, loose files,
database, inference runtime or agent state is needed. Keep the directory
separate from loose schema imports: those read **every** JSON file.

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

Choose the trusted loose source directory explicitly. For Sine Nomine this
is `defaults/schemas/Sine Nomine`; `Candidate::legacy` reads it without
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

For presentation (#201), `assets.icons` maps internal labels to keys in
`assets.polygons`, e.g. `{"icons":{"town":"peak"},"polygons":{"peak":[[0,255],[128,0],[255,255]]}}`.
A polygon is a closed vector outline with 3–256 unsigned byte coordinate
pairs in a 255×255 view box. Keys are opaque, never paths or URLs. Both maps
are required and can be empty. Missing bindings leave fallback to the
renderer. Assets are not lore properties or embedding inputs. No rendering
or visual quality checks are performed here.

`make test-ci` includes `crates/u-forge-core/tests/ontology_package.rs`:
the child test starts in the exported directory with a cleared environment,
loads both histories and republishes them for byte and semantic comparisons.
