# Author a scratch world

Start Pi at the repository root and ask it to **“install the world authoring
MCP server”**. The [skill](../.agents/skills/world-authoring/SKILL.md) builds
the server, runs `pi mcp add --local` and checks the connection. Pi reads
this checkout's gitignored `.pi/mcp.json` when it starts in the trusted
project root. Other projects don't inherit the server. No frontend or
global registration is needed.

If prompted, review Pi's project trust request or run `/reload` and reply
“reloaded”. [Setup](../.agents/skills/world-authoring/references/setup.md)
doesn't create a world. The first world defaults to `data/world-author`.
The [launcher](../scripts/world-author-mcp.sh) reopens it on later starts.

## Creating a world

After [setup](../.agents/skills/world-authoring/references/setup.md#create-a-scratch-world),
use the existing connection. If launching the binary **without** the project
launcher, supply an unused path under an existing parent, for example:

```json
{
  "command": "/absolute/path/to/u-forge-author-mcp",
  "args": ["--create-workspace", "/absolute/path/to/new-world"]
}
```

The argument selects the destination, not the rules. Starting the server
creates nothing. In Pi codemode, inspect `return await api("world_author")`.
Design the [declarations](../.rulesdir/schema-system.mdc#schema-file-contract)
from the setting, not a sample schema. For example, for a coast of moving
islands we want to know who lights each beacon and how it signals:

```js
async function call(tool, args = {}) {
  const result = await tool(args)
  if (result.isError) throw result.structuredContent?.error ?? result.content
  return result.structuredContent
}
const {package: target} = await call(tools.mcp__world_author__validate_world, {
  ontology: "drift-coast",
  definitions: {
    keeper: {name: "add_keeper", properties: {
      lamp: {type: "string", relationship: {edgeType: "lights", targetType: "beacon"}}
    }},
    beacon: {name: "add_beacon", properties: {signal: {type: "string", required: true}}}
  }
})
const created = await call(tools.mcp__world_author__create_world, {sha256: target.sha256})
const active = await call(tools.mcp__world_author__status)
if (created.node_count !== 0 || created.edge_count !== 0 ||
    active.package.sha256 !== target.sha256 || active.revision !== created.revision)
  throw Error("Check the active world before writing")
return {
  created, active,
  types: await call(tools.mcp__world_author__types),
  beacon: await call(tools.mcp__world_author__describe, {object_type: "beacon"}),
  lights: await call(tools.mcp__world_author__relationship, {edge_type: "lights"}),
  targets: await call(tools.mcp__world_author__targets, {source_type: "keeper", edge_type: "lights"})
}
```

`validate_world` compiles the complete original version 1 in memory.
For `invalid_ontology`, fix the reported field or target and resubmit the
whole design. Use the latest successful digest on this connection; after
a restart or `not_validated`, validate again. `create_world` installs that
release in the workspace, activates it and returns the package, revision
and actual node and edge counts. It never adopts or clears a directory,
even an empty one. No operation takes a path. If setup fails, inspect any
partial directory and choose a new path. If only the reply was lost, check
`status` on the same connection or reopen with `--workspace`.

Before inserting, verify the ontology ID, version, digest, required signal
and the direction keeper → lights → beacon. The same connection now accepts
fact operations. Pass the active revision to `insert`, then `connect` the
returned IDs. Only direct binary registrations need to change to
`--workspace` with the same path for later sessions. Confirm `status`, `node` and `edges`
after reopening. See the [reproducible Pi run](#reproduce-the-pi-workflow-without-a-model)
for the complete sequence.

## Using a selected ruleset

Only for a user-selected existing release or loose schema directory, use
the host’s file-based installer, then connect MCP with `--workspace`.
For a [release](ontology-packages.md), supply `source_json` with `source`
set to `package`, its release `directory` and the trusted `target` identity
(`ontology`, `version`, `sha256`). For selected loose schema files, use
`source` set to `legacy`, their `directory` and the selected `ontology` ID.

```bash
cargo run --locked --quiet -p u-forge-author --bin u-forge-author -- \
  --workspace "$world" init "$source_json"
```

## Search a scratch world

The MCP server uses the same generated chunks, FTS5 triggers and vector
indexes as the desktop. It never searches raw property JSON. `find` still
matches exact names. The host need not install or launch a model for graph
operations, indexing text or keyword search.

1. After committing facts or changing the rules, check `search_status({})`.
   `projection_pending` means the graph has edits not yet reflected in
   searchable text. `chunks`, `standard` and `hq` are physical row counts,
   **not** evidence of model compatibility.
2. Run `refresh_search({})` to replay the persisted work, even after a
   restart. This updates the core projection and FTS5 and invalidates obsolete
   vectors. Check the returned `index` again if interrupted or editing
   concurrently. Never repeat a committed insert to retry indexing.
3. Optionally call `backfill_embeddings({lane: "standard"})` and then
   `backfill_embeddings({lane: "hq"})`. Each reconciles **one** index. A changed verified model
   re-embeds all stored chunks and returns `rebuilt: true` after the atomic swap.
   Otherwise only missing rows are computed (`rebuilt: false`). HQ requires
   complete standard coverage. Retry interrupted work with the same call.
   Compare the returned `index` counts to `chunks`; recheck `search_status`
   after errors or concurrent edits. No query refreshes, backfills or repairs
   an index. Queries can return partial coverage until indexing is current.

### Optional inference

Launch with `--inference` and set **the server process's** `LEMONADE_URL`
to an explicitly selected local Lemonade API base (for example
`http://127.0.0.1:13305/api/v1`). Supply inference/admin credentials through
the normal environment if required. No automatic probing of other ports,
model downloads or changes to residency limits. Each capability is activated
on demand from downloaded models under core's selection and admission rules.
No tool accepts a URL, credentials, model choice or vector.

Use `--config /absolute/path/to/u-forge.toml` to read an existing profile
at launch; otherwise core defaults apply. Only the host's workspace argument
selects the database, **not** the profile's `db_path`. The verified model determines
the vector width. Old profile dimension keys are ignored.
HQ is opt-in: enable `[embedding].high_quality_embedding` and a permitted
HQ GPU backend, with at least two embedding residency slots. See
[HQ model compatibility and rebuilds](embedding-attestation.md#high-quality-qwen-embeddings).
A minimal example for a CPU standard model and an installed Vulkan HQ backend:

```toml
[embedding]
high_quality_embedding = true
[models]
default_gpu_runtime = "vulkan"
```

### Compose operations in code mode

- `search_fts({query: '"safe house"', limit: 5})` accepts FTS5 MATCH syntax,
  including terms and prefixes like `fugit*`. Lower native FTS5 `score` is better.
- `embed_query({lane: "standard", query: "a hiding place"})` returns a
  connection-local `embedding_id` and `dimensions`, not search results.
  Use `lane: "hq"` for the separate HQ space. The last 32 handles are
  reusable; a reconnect or eviction requires a new embedding.
- `search_semantic({lane: "standard", embedding_id, limit: 5})` reads only
  the requested index. Lower cosine `distance` is better. HQ results require
  corresponding standard vectors; they do not include standard hits.
- Both searches return `projection_pending` and `hits`, with `chunk_id`,
  `object_id`, matched `text`, one-based `rank` and the native metric.
  Limits are 1–50. Pass `object_id` to `node` or `edges` as `id`.
- `rerank({query, candidates: [{id: "my-key", text: "..."}]})` scores only
  these 1–32 documents. IDs are unique nonblank strings (≤128 bytes),
  texts ≤16384 bytes each. `results` retain IDs with one-based `rank` and
  `score` (higher is better). This explicit operation is independent of
  the desktop's automatic `chat.rerank` preference. All query strings are
  1–4096 bytes.
- An empty `hits` list is success. Check `isError` and
  `structuredContent.error.code` for `model_unavailable`, `incompatible_space`,
  `unknown_embedding`, `projection_pending`, `standard_incomplete`,
  `fts_failed`, `inference_busy` or `operation_failed`. Core admits one
  ad-hoc embedding at a time. The example gets handles sequentially and
  runs the index lookups together. No automatic fallback or fusion.

[Run the shelter example](../scripts/scratch-search.mjs) with the
[offline Pi smoke](#reproduce-the-pi-workflow-without-a-model) or paste
the `shelter` function (without `export`) into Pi codemode on a **fresh**
`--create-workspace` connection named `world_author`, then append:

```js
await api("world_author")
async function call(name, args = {}) {
  const result = await tools["mcp__world_author__" + name](args)
  if (result.isError) throw result.structuredContent?.error ?? result.content
  return result.structuredContent
}
return await shelter(call, {fts: true, lanes: [], rerank: false})
```

The example compares phrase and prefix lists, joins chunks to graph objects,
and checks whether the safe house's `service` made it into indexed text.
Compare the expected IDs (`safe`, `distractor`) with `lists`, `before` and
`after`. With inference enabled, change only the last line's options:
`{lanes: ["standard"], rerank: true}` adds semantic retrieval and reranks
two chunks; `{fts: false, lanes: ["hq"]}` searches only HQ. Use a fresh
destination per fixture run. The script owns all joins, selection and ranking.

## Narrative facts and viewpoint

These operations work over MCP and the scratch CLI. For example, in a fresh
[Sine Nomine proposal](drafts/sine-nomine/proposal/) world, `describe` actor.
Read `definition.properties.<field>.visibility` for the **schema default**.
A `node` can also carry `visibility_overrides` beside `properties`. A local
choice wins for that entity and field only. Public means available background,
not that everyone knows it. Private is available to the owner; Unmarked is
withheld. Name visibility gates identification of the entity. These are
Viewpoint annotations, not permissions: the GM still reads the full `node`,
`edges` and search results.

In **Details → Properties**, use the **Schema** or **Local** menu beside a
declared field. Choose **Public**, **Private**, or **Use schema default**
(including Unmarked). Save the tab to commit, or discard to cancel. An
explicit choice, even one matching today's default, stays with this field
through edits, clearing and refilling until reset. Reset before removing or
renaming the field in the schema. **Clear Schema** keeps choices inactive
until a matching definition returns. To drop one, use **Reset** beside the
inactive choice in Details and save, even if the property has no value.
[World handoff](world-handoff.md) preserves the choices; desktop data-only
JSONL is not a world handoff.

The scope is the **entire top-level value**. For unkeyed traits there is no
per-index setting. Making a keyed secrets list Public deliberately publishes
**all** its entries, including retired and future ones. There is no per-item
Public action. To tell one recipient about one secret, keep the list private
and use the stable item key with `shared_with` below. Changing the list back
to Private does not erase earlier disclosures.

Follow `incoming_rules` and `outgoing_rules` with `relationship`. For
`edgeRules`, use `definition.rule.endpoints` grouped by source type. Each
entry is one exact combination; an absent collection means the plain owner.
Use `anchored_pairs` for key and retirement fields, `targets` for plain
targets only. Read `inverseLabel`, outgoing `cardinality`, `visibility` and
`disclosure` on the rule. Read `definition.properties` for string-valued
metadata, including `validation.required`, enum choices and constraints.

For example, after resolving both actors and checking Mara's item key, call
`connect` with the real IDs, revision and a fresh request UUID:

```json
{"request_id":"UUID","expected_revision":"REVISION","from":"MARA_ID","to":"IVO_ID",
 "edge_type":"shared_with","from_anchor":{"collection":"secrets","key":"entrance"},
 "metadata":{"message":"Look beneath the mill’s third floorboard.","when":"During the siege."}}
```

Record what was said, not a copy of the private note. A field error names
its path, e.g. `metadata.message`. For a missing or retired anchor inspect the
owner's items; for an undeclared endpoint pair check the direction, types and
collections instead. Never drop a selector to make a rejected write pass.

Ask `viewpoint` with `{"viewpoint_id":"IVO_ID","subject_id":"MARA_ID"}`.
Omit the subject for the immediate neighborhood. Page `records` using
`next_offset` as `offset` until null. Read `kind: "speech"` separately from
properties and relationships: it identifies sender, recipient, message and
optional time, not the underlying private item. An unrelated actor can see
Mara’s public role but not this disclosure. No result proves belief, truth
or forgetting. This read changes no session state. Verify facts by ID and
full directed keys, not search hits.

## Update saved facts

Resolve names to IDs using `find`, then read `status` and the current facts.
An ontology `revision` is not a fact counter. Edits to saved rows require
`expected_revision` from `status` and `expected_fact_version` from the exact
row being edited. Keep the original arguments and generate a fresh UUID
(`request_id`) for each new intent.

### Correct a message or unlink

Read `edges` from either end. For `update_relationship`, use the same shape
as the `connect` example above with a **new** request UUID and add
`expected_fact_version` from that row. Give the complete desired `metadata`
map; include optional fields to keep. This preserves the key. For `unlink`,
use the same guards and exact directed key but omit `metadata`. It removes
only that row, not the source item, sibling links or either owner.

### Advance one actor’s objective

Read `node({id})` and confirm the objective and its current progress. For an
actor whose first objective is at 1/2, the following updates only progress:

```json
{
  "request_id": "6a4ea050-fe6e-4465-b51f-1f4a26473b69",
  "expected_revision": "REVISION_FROM_STATUS",
  "expected_fact_version": "FACT_VERSION_FROM_NODE",
  "id": "00f635f5-2489-4ae1-a524-7d39243c0e6d",
  "change": {"kind":"patch", "path":"/objectives/0/progress", "value":2}
}
```

`update_properties` with `patch` replaces **one existing value** at a
non-root JSON Pointer relative to `properties`. Array indices are zero-based;
`~0` escapes `~` and `~1` escapes `/`. A missing path is an error. The value
at the path is replaced, not merged, so point to the leaf to retain siblings.
For additions, deletions or several coordinated changes, use
`change: {kind: "replace", properties: {...}}` with the **complete** desired
properties object. Omitted fields are removed. `null` is a value, not a
removal instruction, and is accepted only where validation allows it.
Both forms validate the complete resulting node against the active rules.
The actor’s ID, name and type do not change. Read with `node` again to verify
the values. Record departure and hearing as separate Events, not duplicate
actor snapshots. Updating progress alone does not record completion evidence.

### Link an Event to one objective

Use an [opt-in ontology](edge-anchor-design.md#declare-the-endpoints).
An array alone does not enable links. Check `relationship({edge_type:"completes"})`
for `anchored_pairs`. Each entry is one legal combination of `source` and
`target`, each with `object_type`, `collection`, `key_field` and
`retired_field`. A null collection means the owner itself. Don't mix
endpoints from different pairs. `definition.anchor_only: true` excludes
plain links; otherwise check `targets` for plain pairs independently.

Read the owner's `node` and find the item in that collection. For example,
if `key_field` is `id`, copy the item's literal ID, not the word “id”,
the display text or the array index. For a hearing that completed two
objectives on Siv, call `connect` twice with distinct keys:

```json
{
  "expected_revision": "<status revision>",
  "from": "<hearing UUID>", "to": "<Siv UUID>", "edge_type": "completes",
  "to_anchor": {"collection": "objectives", "key": "seal"}
}
```

For an objective that targets a place, use Siv as `from`, the place as
`to`, `edge_type: "targets"` and **from_anchor** instead. Supply both
selectors if the pair requires both. Missing selectors mean plain endpoints,
never wildcards. Read `edges` on either owner; direction and selectors are
preserved across array reorder. No link changes numeric progress.

To correct only the hearing's `seal` link, use `replace_relationship`:

```json
{
  "request_id": "<fresh UUID>", "expected_revision": "<status revision>",
  "expected_fact_version": "<seal edge fact_version>",
  "from": "<hearing UUID>", "edge_type": "completes",
  "old_to": "<Siv UUID>", "new_to": "<Siv UUID>",
  "old_to_anchor": {"collection": "objectives", "key": "seal"},
  "new_to_anchor": {"collection": "objectives", "key": "gate"}
}
```

Copy any `from_anchor` unchanged. Source owner, source selector and label
are fixed. Set the full desired target, even if only its owner changes:
omitting `new_to_anchor` requests a plain target. Missing or retired items
cannot receive new links. Retiring an item keeps its history; removing a
referenced key is not a way to unlink it. Use `unlink` for explicit removal.
The same guards, defaults and receipts
as for carrier changes below apply.

### Replace a current carrier

Read the asset’s `edges` and identify the exact outgoing `carried_by` link
to replace. Resolve the new carrier’s ID and check `relationship` and
`targets`. For `replace_relationship`, pass `from` (asset), `old_to`
(current carrier), `new_to` (different carrier), `edge_type: "carried_by"`,
`request_id`, `expected_revision` and `expected_fact_version` from the **old
edge**. An already-present new key is rejected, not overwritten. Ordinary
replacements preserve metadata unless you supply a complete replacement
map. Core revalidates it at the destination. Legacy edges retain their
fresh-row weight default. Moving a disclosure without explicitly supplying
reviewed `metadata` returns `review_required`. Confirm the new recipient
and exact words first; the source selector cannot change.
Other edges, even others with the same label, are not removed. The old link's
full value and the new key's absence are protected; the graph validates the
current endpoints and final cardinality in the same transaction as the swap.
Read `edges` again to verify the removed and added keys and to confirm that
ownership and historical Event links are unchanged.

### Receipts and lost replies

Success returns `request_id`, `committed` (the node ID, directed key or `{removed, added}`
edge keys) and `replayed`. The receipt is stored with the edit in SQLite.
It records a commit, not what is currently in the graph or search index.
If the reply is lost, reconnect to the **same scratch world** and resend the
**same request ID and original arguments**, without refreshing the guards.
If committed, the tool returns the original identities with `replayed: true`
without applying anything again, even after later changes. Otherwise the
original request can commit only if its original guards still pass. Reusing
a committed ID with different arguments or a different edit tool returns
`request_conflict`. MCP cancellation prevents a pending edit from committing
if cancellation wins the commit boundary. It cannot undo a completed commit;
use the same lost-reply procedure if the outcome is unclear.

On `stale_revision`, rediscover the rules. On `stale_fact`, reread the node
or edge and reconsider the intent. A missing endpoint, invalid properties,
invalid edge or duplicate replacement also leaves the graph untouched. Never
refresh guards and automatically resubmit on conflict. If you decide on a new
edit after readback, use a new request ID. Use `refresh_search` separately;
never reapply an edit to retry indexing. `insert` and `connect` without a `request_id`
do not have replay receipts. Supply a UUID on `connect` for guarded replay.

## Hand off a whole world

For a **package-backed fresh Sine Nomine world**, launch with
`--workspace WORLD --export-world NEW_DIR` and call `export_world` with
`{}`. To receive it, launch with `--create-workspace NEW_WORLD --import-world DIR`
and call `import_world` with the sender's manifest `sha256`. This is a **full GM copy**.
See the [Eel Gate example, format and recovery notes](world-handoff.md).
`export_release` remains rules-only.

## What MCP cannot do yet

- **“Delete Iva.”** There is no tool to delete an individual node.
- **“Merge these campaigns.”** A world handoff always creates a new workspace.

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
  `expected_revision` on each fact write. Reopen and rediscover after activation;
  do not automatically retry a stale request.
- `types` includes icon keys; `describe` includes the resolved outline (null
  key means fallback), field rules and `required_in_properties`. Always pass
  the separate node `name`. `relationship` shows edge rules and directed ID
  pairs plus exact anchored pairs; `targets` checks plain type compatibility, not a specific node's remaining
  cardinality. Text evidence never resolves itself to an ID.
- `find '{"name":"Wren"}'` reports `missing`, `unique` or `ambiguous` across
  **all** exact matches. Duplicate names are legal. Each successful `insert`
  creates a new UUID, even on retry. Use IDs for `node`, `edges` and `connect`.
  A duplicate directed `(from,to,edge_type)` is rejected, never overwritten.
  `node` and each `edges` row also return an opaque `fact_version`. `edges`
  returns both directions with original orientation. Lists return
  at most 32 items; pass `next_offset` as `offset` until null (under
  `candidates` for `find`). Pages are not a snapshot across concurrent writes.
- Only `committed` reports a successful write. A rejection returns nonzero
  and JSON on stdout with `error.code`, `message`, and where applicable
  `fields`, `endpoint` or `edge`. No import coercion, dropping or inference.
  Inspect the graph before retrying if the process lost its response.

## Pi code mode over stdio

For ordinary `--workspace` connections, Pi opens one existing test world. The connection name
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
In this default mode `insert`, `connect`, `update_properties`, `update_relationship`,
`unlink` and `replace_relationship` mutate facts. A failed connection doesn't roll back
prior inserts. No tool selects paths,
runs scripts or opens a listener. Only the separate
`--create-workspace` mode exposes `validate_world` and `create_world`.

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
- For a single marker use `{"kind":"visibility","object":"actor","field":"stats","visibility":"private"}`
  (public/private; null clears). To set one source-side rule use
  `{"kind":"edge_rule","object":"actor","edge_type":"visits","declaration":{"endpoints":[{"targetType":"place"}],"visibility":"public","properties":{"since":{"type":"string"}}}}`.
  Supply the complete declaration for this label on this source; null
  removes it. Other labels and property declarations stay intact. Shared
  contracts must agree across sources. See [exact narrative relationships](../.rulesdir/schema-system.mdc#exact-narrative-relationships).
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

### Reproduce the Pi workflow without a model

From the checkout with `jq`, Node 26 and an installed Pi SDK (tested with
`@earendil-works/pi-coding-agent` 1.10.0), build and run the check with:

```bash
make test-author-mcp PI_SDK=/absolute/path/to/node_modules/@earendil-works/pi-coding-agent
```

[The smoke script](../scripts/scratch-pi.mjs) uses a disposable home and
fresh in-memory Pi sessions. Synthetic assistant calls run the real codemode
and MCP extensions. The project `.pi/mcp.json` uses the same launcher and
arguments before creation (`status` returns `not_created`) and after reopening.
A separate shelter session checks offline retrieval as
[described above](#compose-operations-in-code-mode). The coast session catches a missing beacon definition,
validates Drift Coast v1, creates the empty world and checks its package,
revision, counts, types and allowed link. It inserts Orra and Low Star, then
connects them. A new session verifies the same IDs, the signal “two amber
pulses” and the directed `lights` link.

The remaining sessions exercise schema authoring separately. Adding Venn
with `on_duty` fails under v1. The script checks the exact v2 preview,
applies the new rule with a migration default of false for Orra, checks
the icon, link and rejected writes, and adds Venn with true. It reopens
to verify both values and replays the exported upgrade against another
MCP-created v1 world with different IDs. Temporary files are removed on exit.

## Calling from another host

For a future native host, reuse the Rust operations and paired fixtures
in-process, not the MCP server or a CLI subprocess. The host owns world
selection, authorization, confirmation, execution limits and runtime choice.
Development write access grants no GUI permissions. For a long session use
`u_forge_author::WorkspaceBinding::bind` once on the approved scratch root
and `reopen` for each operation (including `status`).
Only the host handles paths. Use `Creation::new` with a new destination,
then `validate` and `create` with `ValidateWorld` and `CreateWorld` to get the
pinned binding and receipt. Use `Initialize` for file-based installs.
Deserialize fact and discovery inputs
as `Types`, `Describe`, `Relationship`, `Targets`, `Find`, `Node`, `Edges`,
`Insert`, `Connect`, `UpdateProperties` or `ReplaceRelationship`. Only the
last four mutate facts. For schema work retain a `Session` and pass typed
`SchemaOperation` values to `execute`;
`ApplyDraft` can migrate facts too. A workspace holds one
verified definition snapshot; reopen on external schema changes. Graph edits
also check the persisted revision inside the transaction.

For adapter parity use `tests/fixtures/harbor` in `crates/u-forge-author`,
add the current `expected_revision` to `insert.json` and `reject.json`, and
compare each committed ID to its reopened node and the type error at `crew`
to the direct `Issue`. See `tests/author.rs` for direct/CLI parity and
`tests/stdio.rs` for real protocol calls, including rediscovery and stale
revision rejection in one session. `tests/stdio/fact_edits.rs` exercises
nested patching, atomic carrier replacement, rejection, and receipt replay
on disposable worlds over stdio. Run offline with cached crates
(no Pi or inference; the Pi recipe above is a separate smoke check):

```bash
make test-ci WORKSPACE_TESTS='cargo test --offline --locked -p u-forge-author --'
```
