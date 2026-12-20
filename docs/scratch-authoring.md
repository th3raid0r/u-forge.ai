# Author a scratch world

Use a private test directory, **not** the desktop database. `u-forge-author`
provides a JSON CLI and a stdio MCP server. Both can inspect rules, read and
edit facts, query viewpoint and run explicitly enabled schema sessions. Only
MCP exposes blank creation, [campaign handoff](world-handoff.md) and search.
Neither adapter deletes individual nodes or merges campaigns. The host chooses
paths and permissions at launch. A tool cannot change them.

For Pi, follow [project setup](../.agents/skills/world-authoring/references/setup.md).
For another host, `make author-mcp` prints the executable path (requires jq).
Use `--help` on each binary for launch options. An in-process host should bind
one trusted root with `WorkspaceBinding` and reopen it per operation. Keep a
`Session` alive for schema approvals.

## Creating a world

Launch MCP with `--create-workspace NEW_PATH` under an existing parent.
Startup creates nothing. In Pi codemode inspect `return await api("world_author")`.
For a new design, call `validate_world` with all [declarations](../.rulesdir/schema-system.mdc#schema-file-contract),
for example:

```json
{
  "ontology":"drift-coast",
  "definitions":{
    "keeper":{"name":"add_keeper","properties":{"lamp":{"type":"string","relationship":{"edgeType":"lights","targetType":"beacon"}}}},
    "beacon":{"name":"add_beacon","properties":{"signal":{"type":"string","required":true}}}
  }
}
```

Review the compiled package. Pass its latest `sha256` to `create_world` on
that connection. Revalidate after restart or `not_validated`. No existing
directory, even an empty one, can be adopted. On failure inspect partial output
and choose a fresh path. On a lost reply check `status` before taking action.
Confirm identity, revision and zero counts. The connection can now edit facts;
reconnect with `--workspace PATH`. The project launcher handles reopening.

## Using a selected ruleset

Use CLI `init` for **user-selected** loose files or an existing release. For
example, from the checkout root, a rules-only installation of u-forge-default-v1:

```bash
world=$(mktemp -d)/world
pkg=defaults/example_data/asterion/ontology
source_json=$(jq -c --arg directory "$pkg" '{source:"package",directory:$directory,
  target:{ontology:.release.ontology,version:.release.version,sha256}}' "$pkg/u-forge-default.v1.ontology.json")
author() { cargo run --locked --quiet -p u-forge-author --bin u-forge-author -- --workspace "$world" "$@"; }
author init "$source_json"
author status
author describe '{"object_type":"actor"}'
author relationship '{"edge_type":"completes"}'
```

Trust the source before extracting its digest. For loose definitions pass
`{"source":"legacy","directory":"PATH","ontology":"my-setting"}` instead.
Use `--workspace` for subsequent MCP access. To include the starter's facts,
[import Asterion Station](world-handoff.md) into a **different new path**.

## Update saved facts

1. Take `expected_revision` from `status`. It binds the world and all active
   definitions, not the facts. After a change, repeat `types`, `describe` and
   `relationship`. Check `required_in_properties`; supply `name` separately.
   No import coercion or dropping applies.
2. `find` reports missing, unique or ambiguous across exact names. Page with
   `next_offset` as `offset` until null (under `candidates` for `find`). Pages
   don't freeze concurrent edits. Check UUIDs with `node` and `edges`. Each
   successful `insert` creates a new UUID, **even on retry**.
3. For a saved row copy its `fact_version` as `expected_fact_version`.
   Generate a fresh `request_id` UUID per edit. For example, after verifying
   the first objective's key, call `update_properties`:

```json
{
  "request_id":"<new UUID>", "expected_revision":"<revision>",
  "expected_fact_version":"<node version>", "id":"<actor UUID>",
  "change":{"kind":"patch","path":"/objectives/0/progress","value":2}
}
```

A patch replaces one **existing** value at a non-root JSON Pointer relative
to `properties` (`~0` escapes `~`, `~1` escapes `/`). For additions, removals
or coordinated changes use `{"kind":"replace","properties":{...}}` with the
complete desired map. Omission deletes; null doesn't. Neither changes ID, name
or type. Check the resulting node. Progress doesn't record completion.

### Link an event to one objective

`targets` checks plain types, not remaining capacity. For selectors inspect
`anchored_pairs` and the exact source/target tuple. Read the owner to copy the
literal item key, not its index. For example, `connect`:

```json
{
  "request_id":"<new UUID>", "expected_revision":"<revision>",
  "from":"<hearing UUID>", "to":"<actor UUID>", "edge_type":"completes",
  "to_anchor":{"collection":"objectives","key":"seal"}
}
```

Read `edges` from either end; keep the returned orientation and both selectors.
`connect` rejects a duplicate key. For `update_relationship` add the edge
version guard and the **complete** desired `metadata` map. For `unlink` use
the exact key and guards without metadata. Neither removes an owner or item.

`replace_relationship` swaps one target atomically. Keep `from`, `from_anchor`
and `edge_type`. Provide `old_to`, `new_to`, both applicable `old_to_anchor`
and `new_to_anchor`, and the old edge's guards. An omitted selector means
plain, not unchanged. Existing destination keys and retired targets block the
swap. Ordinary replacements can carry metadata forward; moving a disclosure
requires explicitly reviewed metadata. Verify both keys after commit.

### Lost replies

Only `committed` confirms a fact write. Inspect CLI stdout and exit status or
MCP `isError` and `structuredContent.error`. For a receipt-backed operation
resend **the original arguments and request ID to the same world**, even after
cancellation. If committed, `replayed` returns those identities without
writing again. The receipt doesn't describe current facts or index readiness.
Changed arguments or tools conflict. Without a receipt (`insert`, or `connect`
without `request_id`), inspect the world instead of replaying.

On `stale_revision` rediscover definitions; on `stale_fact` reread the row.
Reconsider the edit before choosing a new ID. Never refresh guards and
automatically resubmit.

## Narrative facts and viewpoint

For [Mara's tip](u-forge-default.md#tell-one-person),
inspect `definition.rule.endpoints` and `definition.properties`. Use `connect`
with the real IDs, revision, request UUID, `from_anchor` and reviewed message.
Ask `viewpoint` with `{"viewpoint_id":"<Ivo UUID>","subject_id":"<Mara UUID>"}`.
Read `speech` separately from properties. See [availability rules](../.rulesdir/schema-system.mdc#viewpoint).
Don't substitute GM search results.

## Search a scratch world

After changes check `search_status`. If `projection_pending`, run
`refresh_search` and recheck. This builds text and FTS5 offline. Never replay
a write to repair search. `search_fts` accepts MATCH syntax such as `"safe house"`
or `fugit*`. Lower scores rank first. Use `object_id` to inspect the fact.

For models, start MCP with `--inference` and set `LEMONADE_URL` explicitly
in its environment. The selected server can be on your LAN. It receives
queries and text for embedding or reranking; [local execution](manual-routing-policy.md#local-models-only)
means the model runs on that server. No automatic server probing, downloads
or residency-limit changes. Optional `--config PATH` selects retrieval settings, not the world
or vector width. Use downloaded compatible models. Queries never repair
indexes; physical counts don't prove [compatibility](embedding-attestation.md).

HQ is off by default. In a flat config set `[embedding].high_quality_embedding`
to `true` and `[embedding.high_quality].llamacpp_device` to `"gpu"`. Use a
profile that permits the GPU and a server reporting at least two embedding
slots. MCP's external connection can't attest CPU HQ.

- `backfill_embeddings` reconciles one lane, `standard` before `hq`. A changed
  verified model requires an atomic rebuild. Retry interrupted work with the
  same call. HQ requires complete standard coverage.
- `embed_query` yields a connection-local `embedding_id` (last 32 retained).
  Pass it to `search_semantic` for the same lane. Lower cosine distance wins.
  Searches can return partial coverage; no implicit fusion or fallback.
- `rerank` scores only the supplied candidates; higher scores win. It doesn't
  consult the desktop's automatic rerank switch.

For a fresh `world_author` creation connection, paste the `shelter` function
from [scratch-search.mjs](../scripts/scratch-search.mjs) without `export` into
Pi codemode, then append:

```js
async function call(name, args = {}) {
  const r = await tools["mcp__world_author__" + name](args)
  if (r.isError) throw r.structuredContent?.error ?? r.content
  return r.structuredContent
}
return await shelter(call, {fts: true, lanes: [], rerank: false})
```

## Schema sessions

Launch MCP with `--workspace WORLD --author-schema EXPORT_DIR` or the CLI
with `--workspace WORLD session --author-schema EXPORT_DIR`. Use an existing
world and separate trusted output directory. Without the flag schema tools
are disabled. Keep the session alive. The CLI reads one JSON request per
line, continues after errors and ends on EOF. Substitute each returned ID:

```jsonl
{"operation":"status","arguments":{}}
{"operation":"start_draft","arguments":{"expected_revision":"REVISION","version":2}}
{"operation":"edit_draft","arguments":{"draft":"D1","change":{"kind":"property","object":"keeper","field":"on_duty","declaration":{"type":"boolean"}}}}
{"operation":"inspect_draft","arguments":{"draft":"D2"}}
{"operation":"validate_draft","arguments":{"draft":"D2"}}
{"operation":"preview_draft","arguments":{"draft":"D2"}}
```

Start pins the base and next consecutive version. Every edit invalidates old
IDs and approvals. Recover a lost ID with `inspect_draft({})`. A `rules` edit
replaces the entire [migration list](ontology-packages.md#declared-migrations).
Validation checks the package; preview checks the actual world.

Show both IDs, revision, installed and target identities, steps, affected
facts, before/after values and conflicts. **Wait for explicit approval of that
exact preview.** Decline with `discard_draft`; approve only with `apply_draft`
using `{"draft":"D2","preview":"PREVIEW_UUID"}`. Never regenerate or retry
approval automatically. Re-preview changed facts. For a changed base, inspect,
discard and start again. Failed apply leaves the draft available.

The server publishes `packages/<target-sha256>/` before the guarded commit.
A failed commit can leave an unreferenced chain. The persisted marker selects
the active release, including older flat installations. Recheck `status` and
rediscover rules. `export_release` with the new `expected_revision` publishes
only the active chain. To replay on a matching populated base, launch against
that directory and pass `exported_sha256` to `start_draft`. Verify the exact
target and repeat approval in that world.

Run `make test-author-mcp PI_SDK=/absolute/path/to/node_modules/@earendil-works/pi-coding-agent`
with jq and Node 26 for the [disposable Pi smoke](../scripts/scratch-pi.mjs).
It covers creation, reopening, search, approval and replay without a model.
