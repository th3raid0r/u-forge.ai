# Author a fixed-schema scratch world

`u-forge-author` is a development tool, not a desktop command. Run from the
checkout with Bash and `jq`. This example uses the same tiny definitions and
insert fixture as the offline tests. No model, desktop profile or server is
needed. Every invocation after `init` reopens the world.

```bash
set -euo pipefail
cargo build --locked -p u-forge-author
world=$(mktemp -d)/harbor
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
partial directory and choose a fresh path. For the shipped baseline use
`{"source":"legacy","directory":"defaults/schemas/Sine Nomine","ontology":"sine"}`.
For a [released package](ontology-packages.md) pass `{"source":"package",
"directory":"releases","target":{"ontology":"harbor","version":2,
"sha256":"…"}}`, replacing the ellipsis with the trusted release digest.
The tool copies the verified chain into `packages/`, activates through core
migration, and records the scratch world ID. Keep those files with the DB.
Use trusted local scratch paths; this marker prevents mistakes, not hostile
filesystem changes. There is no schema edit or migration command.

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

Build and initialize a **fresh** harbor from the checkout as above (stop
after the `revision=...` line). The second development binary runs until
its client closes stdin:

```bash
target/debug/u-forge-author-mcp --workspace "$world"
```

Let Pi launch it instead of running a separate process. For example, in a
disposable trusted Pi project use this project-local `.pi/mcp.json`, replacing
both absolute paths (use the value of `$world`, not the shell expression):

```json
{
  "mcpServers": {
    "harbor": {
      "command": "/absolute/checkout/target/debug/u-forge-author-mcp",
      "args": ["--workspace", "/absolute/scratch/harbor"]
    }
  }
}
```

Start Pi there or use `/reload`. With Pi's default codemode exposure, try
`return await api("harbor")` in codemode, then use this script body **once**
(each successful insert creates a new ID). Pi gets MCP CallToolResults;
the helper throws structured operation errors. Invalid argument shapes or
protocol errors need not have an authoring error code.

```js
async function call(tool, args = {}) {
  const result = await tool(args)
  if (result.isError) throw result.structuredContent?.error ?? result.content
  return result.structuredContent
}

const { revision: expected_revision } = await call(tools.mcp__harbor__status)
const types = await call(tools.mcp__harbor__types)
const ship = await call(tools.mcp__harbor__describe, { object_type: "ship" })
const targets = await call(tools.mcp__harbor__targets, {
  edge_type: "visits", source_type: "ship"
})
if (!ship.required_in_properties.includes("crew") || !targets.items.includes("port"))
  throw Error("Expected harbor fixture")

const input = { expected_revision, object_type: "ship", name: "Wren", properties: { crew: "3" } }
try {
  await call(tools.mcp__harbor__insert, input)
  throw Error("Unexpected acceptance")
} catch (e) {
  if (e.code !== "invalid_node" ||
      !e.fields?.some(f => f.key === "crew" && f.code === "type_mismatch")) throw e
  text(e.fields)
  input.properties.crew = 3
}

const ids = []
for (const node of [input, { expected_revision, object_type: "port", name: "Bay", properties: {} }]) {
  ids.push((await call(tools.mcp__harbor__insert, node)).committed)
}
const [from, to] = ids
await call(tools.mcp__harbor__connect, { expected_revision, from, to, edge_type: "visits" })
const edges = await call(tools.mcp__harbor__edges, { id: from })
if (!edges.items.some(e => e.from === from && e.to === to && e.edge_type === "visits"))
  throw Error("Missing visit")
return { types: types.items, ids, edges: edges.items }
```

Each call reopens the pinned world and verifies its active release, trading
some package I/O for fresh definitions. After an external migration, call
`status` again, then `types`, `describe` and `relationship` for changed rules
and icons. Reconsider pending edits rather than just swapping their revision.
Only `insert` and `connect` mutate facts. A failed connection doesn't roll
back earlier inserts. No tool selects paths, initializes worlds, edits
schemas, runs scripts or opens a listener.

## Calling from another host

For a future native host, reuse the Rust operations and paired fixtures
in-process, not the MCP server or a CLI subprocess. The host owns world
selection, authorization, confirmation, execution limits and runtime choice.
Development write access grants no GUI permissions. For a long session use
`u_forge_author::WorkspaceBinding::bind` once on the approved scratch root
and `reopen` for each operation (including `status`).
Only the host handles paths and `Initialize`; deserialize operation inputs
as `Types`, `Describe`, `Relationship`, `Targets`, `Find`, `Node`, `Edges`,
`Insert` or `Connect`. Only the last two mutate facts. A workspace holds one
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
