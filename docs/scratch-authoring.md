# Author a scratch world

The [world authoring skill](../.agents/skills/world-authoring/SKILL.md) can
[build and configure the server](../.agents/skills/world-authoring/references/setup.md).
For an existing world, use MCP for discovery, reads, writes, verification,
schema changes and exports.

## Creating a world

[Issue #339](https://github.com/th3raid0r/u-forge.ai/issues/339) tracks the
missing MCP creation workflow. The server opens an existing world. Until
Pi can create a world and verify its new ontology entirely through MCP,
publish the original definitions with the core API and run CLI `init`.

Follow the [design steps](../.agents/skills/world-authoring/references/setup.md#create-a-scratch-world)
to write a nonempty `definitions.json` for this setting. From the checkout
root in Bash, set `definitions` to its absolute path, `ontology` to the new
ID and `world` to the desired fresh absolute path. This temporary Cargo
project uses the [package API](ontology-packages.md#authoring) to validate
the definitions, publish an initial release and supply its exact identity.

```bash
set -euo pipefail
: "${definitions:?definitions.json path}" "${ontology:?new ID}" "${world:?new workspace path}"
work=$(mktemp -d)
mkdir "$work/src" "$work/releases"
core=$(jq -Rn --arg p "$PWD/crates/u-forge-core" '$p')
cat > "$work/Cargo.toml" <<EOF
[package]
name = "publish-initial-world"
version = "0.1.0"
edition = "2024"

[dependencies]
serde_json = "1"
u-forge-core = { path = $core }
EOF
cat > "$work/src/main.rs" <<'RS'
use std::{env, fs, path::Path};
use u_forge_core::schema::package::Candidate;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let mut first = Candidate::initial(args.next().unwrap());
    first.definitions = serde_json::from_slice(&fs::read(args.next().unwrap())?)?;
    if first.definitions.is_empty() { return Err("Define at least one type".into()); }
    let release = first.validate(None)?;
    release.publish(Path::new(&args.next().unwrap()))?;
    println!("{}", serde_json::to_string(release.identity())?);
    Ok(())
}
RS
target=$(cargo run --quiet --manifest-path "$work/Cargo.toml" -- \
  "$ontology" "$definitions" "$work/releases")
source_json=$(jq -cn --arg directory "$work/releases" --argjson target "$target" \
  '{source:"package",directory:$directory,target:$target}')
cargo run --locked --quiet -p u-forge-author --bin u-forge-author -- \
  --workspace "$world" init "$source_json"
```

The new world contains the setting’s rules and zero facts. Keep the source
definitions for future edits. The workspace holds its own copy of the release.
For subsequent authoring, connect MCP to `$world`, compare `status` against
the package and revision printed by `init`, then verify the type definitions.

## Using a selected ruleset

When the user requests an existing [release](ontology-packages.md), use
the final `init` command above with `source_json` containing `source` set to
`package`, its release `directory` and the trusted `target` identity
(`ontology`, `version`, `sha256`). For selected loose schema files, use
`source` set to `legacy`, their `directory` and the selected `ontology` ID.

## What MCP cannot do yet

- **“Move Iva from Ford to Hilltop.”** `insert` and `connect` add records and
  links. There’s no tool to edit or delete an individual record or replace
  or remove a link. Creating a second Iva isn’t a fix.
- **“Export my world.”** `export_release` saves the rules and their history,
  not the facts. MCP has no tool to export or import the people, places
  and links as JSONL.

Rule changes are different: MCP **does** support drafts, previews, approved
changes and replay of an exported release on a matching existing world.
Those tools require separate permission at setup. If they’re disabled,
report that rather than treating the feature as missing.

## Developer example: a ship visits a port

`u-forge-author` is a development tool, not a desktop command. Run from the
checkout with Bash and `jq`. This example uses the same tiny definitions and
insert fixture as the offline tests. No model, desktop profile or server is
needed. Every invocation after `init` reopens the world.

```bash
set -euo pipefail
cargo build --locked -p u-forge-author
world=$(mktemp -d)/world
fixture=crates/u-forge-author/tests/fixtures
author() { target/debug/u-forge-author --workspace "$world" "$@"; }
revision=$(author init "{\"source\":\"legacy\",\"directory\":\"$fixture/harbor\",\"ontology\":\"harbor\"}" | jq -er .revision)
author types
author describe '{"object_type":"ship"}'
author targets '{"edge_type":"visits","source_type":"ship"}'
ship=$(author insert "$(jq --arg r "$revision" '. + {expected_revision:$r}' "$fixture/insert.json")" | jq -er .committed)
port=$(author insert "{\"expected_revision\":\"$revision\",\"object_type\":\"port\",\"name\":\"Bay\",\"properties\":{}}" | jq -er .committed)
author connect "{\"expected_revision\":\"$revision\",\"from\":\"$ship\",\"to\":\"$port\",\"edge_type\":\"visits\"}"
author status
author node "{\"id\":\"$ship\"}"
author edges "{\"id\":\"$port\"}"
```

`init` requires a **new** directory under an existing parent. It never adopts,
clears or retries over an existing path. After a setup failure inspect any
partial directory and choose a fresh path.

For a package install, the tool copies the verified chain into `packages/`, activates through core
migration, and records the scratch world ID. Keep those files with the DB.
Use trusted local scratch paths; this marker prevents mistakes, not hostile
filesystem changes. One-shot operations cannot edit schemas. For opt-in
successors see [Schema sessions](#schema-sessions).

## Results and retries

- `status` returns the package identity and an opaque `revision` covering the
  world ID and all persisted definitions. It is not a fact counter. Pass it as
  `expected_revision` on both writes. Reopen and rediscover after activation;
  do not automatically retry a stale request.
- `types` includes icon keys; `describe` includes the resolved outline (null
  key means fallback), field rules and `required_in_properties`. Always pass
  the separate node `name`. `relationship` shows edge rules and directed ID
  pairs; `targets` checks type compatibility, not a specific node's remaining
  cardinality. Text evidence never resolves itself to an ID.
- `find '{"name":"Wren"}'` reports `missing`, `unique` or `ambiguous` across
  **all** exact matches. Duplicate names are legal. Each successful `insert`
  creates a new UUID, even on retry. Use IDs for `node`, `edges` and `connect`.
  A duplicate directed `(from,to,edge_type)` is rejected, never overwritten.
  `edges` returns both directions with original orientation. Lists return
  at most 32 items; pass `next_offset` as `offset` until null (under
  `candidates` for `find`). Pages are not a snapshot across concurrent writes.
- Only `committed` reports a successful write. A rejection returns nonzero
  and JSON on stdout with `error.code`, `message`, and where applicable
  `fields`, `endpoint` or `edge`. No import coercion, dropping or inference.
  Inspect the graph before retrying if the process lost its response.

## Pi code mode over stdio

Pi calls `u-forge-author-mcp` on one existing test world. The connection name
`world_author` is just an example. `harbor` is the name of the sample rules
for ships and ports, not the tool or a required connection name.

For this example, connect Pi to an empty test world with those rules.
With Pi's default codemode exposure, try
`return await api("world_author")` in codemode, then use this script body **once**
(each successful insert creates a new ID). Pi gets MCP CallToolResults;
the helper throws structured operation errors. Invalid argument shapes or
protocol errors need not have an authoring error code.

```js
async function call(tool, args = {}) {
  const result = await tool(args)
  if (result.isError) throw result.structuredContent?.error ?? result.content
  return result.structuredContent
}

const { revision: expected_revision } = await call(tools.mcp__world_author__status)
const types = await call(tools.mcp__world_author__types)
const ship = await call(tools.mcp__world_author__describe, { object_type: "ship" })
const targets = await call(tools.mcp__world_author__targets, {
  edge_type: "visits", source_type: "ship"
})
if (!ship.required_in_properties.includes("crew") || !targets.items.includes("port"))
  throw Error("Expected harbor fixture")

const input = { expected_revision, object_type: "ship", name: "Wren", properties: { crew: "3" } }
try {
  await call(tools.mcp__world_author__insert, input)
  throw Error("Unexpected acceptance")
} catch (e) {
  if (e.code !== "invalid_node" ||
      !e.fields?.some(f => f.key === "crew" && f.code === "type_mismatch")) throw e
  text(e.fields)
  input.properties.crew = 3
}

const ids = []
for (const node of [input, { expected_revision, object_type: "port", name: "Bay", properties: {} }]) {
  ids.push((await call(tools.mcp__world_author__insert, node)).committed)
}
const [from, to] = ids
await call(tools.mcp__world_author__connect, { expected_revision, from, to, edge_type: "visits" })
const edges = await call(tools.mcp__world_author__edges, { id: from })
if (!edges.items.some(e => e.from === from && e.to === to && e.edge_type === "visits"))
  throw Error("Missing visit")
return { types: types.items, ids, edges: edges.items }
```

Each call reopens the pinned world and verifies its active release, trading
some package I/O for fresh definitions. After an external migration, call
`status` again, then `types`, `describe` and `relationship` for changed rules
and icons. Reconsider pending edits rather than just swapping their revision.
In this default mode only `insert` and `connect` mutate facts. A failed
connection doesn't roll back earlier inserts. No tool selects paths,
initializes worlds, runs scripts or opens a listener.

## Schema sessions

Use a disposable **existing** scratch world and a separate trusted package
directory. Choose one adapter; do not restart it between preview and apply.

```bash
out=$(mktemp -d)
target/debug/u-forge-author --workspace "$world" session --author-schema "$out"
# or, as the command and args in the disposable Pi registration:
target/debug/u-forge-author-mcp --workspace "$world" --author-schema "$out"
```

Omit `--author-schema` for data-only access. MCP then omits the eight
schema tools. The shared Rust `Session::launch(binding, None)` also rejects
direct schema operations with `denied`. Neither protocol accepts an output
path, world selection or permission switch in an operation.

The CLI reads one JSON request per line, replies with one JSON object and
continues after errors (check `error.code`; EOF ends the session). Use
the same names and arguments as MCP. For example on harbor v1, substituting
each returned ID as you go:

```jsonl
{"operation":"status","arguments":{}}
{"operation":"start_draft","arguments":{"expected_revision":"REVISION","version":2}}
{"operation":"edit_draft","arguments":{"draft":"D1","change":{"kind":"property","object":"ship","field":"flag","declaration":{"type":"string"}}}}
{"operation":"inspect_draft","arguments":{"draft":"D2"}}
{"operation":"validate_draft","arguments":{"draft":"D2"}}
{"operation":"preview_draft","arguments":{"draft":"D2"}}
```

- Start pins the active revision and accepts only the consecutive version.
  A second start cannot overwrite work. Each successful edit returns a new
  `draft` UUID, invalidating old edits and approvals. An incomplete draft
  never changes insert validation. Inspect compares the full external
  declarations, assets and rules (`before`, `after`, changed declaration
  labels and whether the base is still current). If an edit reply was lost,
  call `inspect_draft` with `{}` in the same authorized session to recover
  the current UUID. An explicit stale UUID still fails. A rejected migration
  default reports `invalid_draft` with the offending key in `error.fields`.
- Edit `change.kind` is `object` (replace a complete external declaration
  at an internal `object` label), `property` (replace one `field` on it),
  `remove_object`, `remove_property`, or `relationship` (replace the
  property's relationship declaration; null clears). Use `icon` with
  `object`, `key` and optional polygon `points`; null key clears the binding.
  Replacing points affects **every** binding to that key. Use `rules` with
  a complete `rules` array of [package operations](ontology-packages.md#downstream-contracts).
  Validate checks the resulting package, not compatibility with existing lore.
- Show the exact preview, including the draft and preview IDs, base revision,
  installed and target identities, steps, affected IDs, before/after values
  and conflicts. Wait for explicit approval of that preview. To decline, use
  `discard_draft` with `{"draft":"D2"}`. To approve, use **only**
  `apply_draft` with `{"draft":"D2","preview":"PREVIEW_UUID"}`.
  This consumes the retained preview on its original handle. No automatic
  approval, regeneration or retry. After a fact change preview again;
  after a base change inspect and discard the obsolete draft, then start
  over. A blocked or failed apply leaves the draft for inspection.
- After commit read `status` and rediscover definitions. Use
  `export_release` with `{"expected_revision":"NEW_REVISION"}` to publish
  the active chain, never an unaccepted draft. To replay in another
  populated v1 workspace launch against that export directory and include
  `"exported_sha256":"EXACT_V2_DIGEST"` in `start_draft`. This loads the
  exact successor **instead** of copying v1. Verify the preview target
  matches before approving. For a fresh empty installation use `init`
  with the v2 identity instead.

Previews use temporary package directories. On approval the complete
chain is published under `packages/<target-sha256>/` before the guarded
SQLite commit. The persisted marker selects the active chain; earlier
flat `packages/` installations remain readable. A failed commit can leave
an unreferenced chain, not a reserved version. Never select by filename
order or copy the entire scratch layout as a release. Keep trusted paths
stable for the lifetime of the session.

### Reproduce the Pi migration without a model

With both binaries built, Node 26 and an installed Pi SDK (tested with
`@earendil-works/pi-coding-agent` 1.10.0), from the checkout:

```bash
sdk=/absolute/path/to/node_modules/@earendil-works/pi-coding-agent
env -i PATH=/usr/bin:/bin node scripts/scratch-pi.mjs "$sdk"
```

[The smoke script](../scripts/scratch-pi.mjs) creates a disposable home,
MCP registration, in-memory Pi session and synthetic assistant call to the
real codemode extension. It never prompts a model. The `village` function
is the sandbox program: it inserts Ford and Iva, links them by ID, then
finds that Ash cannot have `on_duty`. The new watch starts today, so the
old roster gets boolean false **only on upgrade**. It verifies the preview,
applies, checks the original ID, edge and icon, rejects stale, missing and
mistyped writes, and retries Ash with true. The host reopens the world
then replays just the exported package in a fresh CLI process. Temporary
files are removed on exit. Adapt the fixture and sandbox function for
another disposable setting; keep the preview checks specific to its facts.

## Calling from another host

For a future native host, reuse the Rust operations and paired fixtures
in-process, not the MCP server or a CLI subprocess. The host owns world
selection, authorization, confirmation, execution limits and runtime choice.
Development write access grants no GUI permissions. For a long session use
`u_forge_author::WorkspaceBinding::bind` once on the approved scratch root
and `reopen` for each operation (including `status`).
Only the host handles paths and `Initialize`; deserialize operation inputs
as `Types`, `Describe`, `Relationship`, `Targets`, `Find`, `Node`, `Edges`,
`Insert` or `Connect`. Only the last two of these mutate facts. For schema
work retain a `Session` and pass typed `SchemaOperation` values to `execute`;
`ApplyDraft` can migrate facts too. A workspace holds one
verified definition snapshot; reopen on external schema changes. Graph edits
also check the persisted revision inside the transaction.

For adapter parity use `tests/fixtures/harbor` in `crates/u-forge-author`,
add the current `expected_revision` to `insert.json` and `reject.json`, and
compare each committed ID to its reopened node and the type error at `crew`
to the direct `Issue`. See `tests/author.rs` for direct/CLI parity and
`tests/stdio.rs` for real protocol calls, including rediscovery and stale
revision rejection in one session. Run both offline with cached crates
(no Pi or inference; the Pi recipe above is a separate smoke check):

```bash
make test-ci WORKSPACE_TESTS='cargo test --offline --locked -p u-forge-author --'
```
