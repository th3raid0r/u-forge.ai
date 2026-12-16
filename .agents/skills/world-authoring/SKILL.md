---
name: world-authoring
description: Create a disposable scratch world, add and verify facts via CLI or Pi codemode over MCP, or preview and replay user-approved schema migrations.
---

# Author a scratch world

Use only trusted scratch paths and synthetic data. Never edit SQLite, personal
profiles or shipped worlds. Offer to build the tools and set up a fresh harbor
or reconnect to an approved one. No desktop or inference needed.

## First run from the trusted repository root

Use Bash, stable Rust/Cargo and jq. Build both binaries locally (no `cargo install`).
Read Cargo's actual executable paths even with a custom target directory:

```bash
set -euo pipefail
bins=$(cargo build --locked -p u-forge-author --bins --message-format=json |
  jq -s 'map(select(.reason == "compiler-artifact" and .executable) |
    {key:.target.name,value:.executable}) | from_entries')
cli=$(jq -er '."u-forge-author"' <<<"$bins")
mcp=$(jq -er '."u-forge-author-mcp"' <<<"$bins")
world=$(realpath "$(mktemp -d)")/harbor
printf 'cli=%q\nmcp=%q\nworld=%q\n' "$cli" "$mcp" "$world"
author() { "$cli" --workspace "$world" "$@"; }
author init '{"source":"legacy","directory":"crates/u-forge-author/tests/fixtures/harbor","ontology":"harbor"}'
author status
```

Record the three absolute paths, package and revision. In later shells restore
the printed assignments and redefine `author`; variables and functions don't
persist. On init failure inspect the error and choose a new nonexistent child;
never clear or adopt one. **Reconnect:** reuse the recorded paths and run
`author status`, not `init`. Confirm the workspace with the user if uncertain.

## Optional standalone Pi connection

Offer CLI-only via `author` if declined or Pi's built-in MCP is unavailable.
For T3 Code managed servers use `t3_mcp_server_update`, never edit settings.
In standalone Pi, check names in `/mcp` and both configs without printing
secrets. Never replace or shadow an entry (including disabled servers);
agree on an unused name if needed. `--local` writes the trusted repo's
`.pi/mcp.json`; omitting it changes global `~/.pi/agent/mcp.json`.

**Only with explicit consent**, from that root with the recorded paths restored:

```bash
pi mcp add harbor --local -- "$mcp" --workspace "$world"
```

Let Pi launch it data-only. Only with separate approval append
`--author-schema "$out"` at launch using the absolute export path below.
Preserve unrelated configuration and never commit it. Ask the user to run
`/reload` then `/mcp` (reconnect there for an existing binding). In codemode
run `return await api("harbor")`, then `return await tools.mcp__harbor__status({})`
using the agreed name. Check `isError` and compare `structuredContent` package
and revision with CLI status before writes. Stop on mismatch or error; inspect
`structuredContent.error` or `content`. For approved cleanup remove only your
unchanged entry with `pi mcp remove harbor --local` from the same root, then reload.

## Author facts

- Discover `types`, `describe`, `relationship` and `targets`. For harbor, insert
  Wren with a separate name and numeric `crew: 3`, then a port and a directed
  `visits` edge using the returned IDs. Pass the current `expected_revision`
  on each `insert` and `connect`. Only `committed` confirms a write.
- Inspect `error.code` and field or endpoint details. Earlier inserts survive
  failed connections. For lost replies, page through `find` candidates and
  verify `node` and `edges` by ID before continuing. Names can repeat; ask
  on ambiguity. Never blindly repeat an insert. A revision tracks definitions,
  not facts. On stale revision, refresh status and rules and reconsider the edit.

## Change the schema only with permission

Use the [schema session examples](../../../docs/scratch-authoring.md) with a
trusted export directory outside the world (`out=$(mktemp -d)`). Start
`author session --author-schema "$out"` for JSON lines, or have the host pass
`--author-schema` and the absolute directory at MCP launch. Missing schema
tools mean no grant; don't escalate. Keep the same process alive throughout.

1. `start_draft` with the current `expected_revision` and next consecutive
   `version`. Use the newest `draft` UUID after each `edit_draft`; edits
   invalidate approvals. Recover a lost edit result with `inspect_draft {}`.
2. Use `inspect_draft` to review the diff, then `validate_draft` and `preview_draft`. Validation
   alone doesn't check existing facts. Show the user the exact preview,
   including both UUIDs, base revision, installed and target identities,
   steps, affected IDs, before/after values and conflicts. **Stop and wait
   for explicit approval of that preview.** On decline use `discard_draft`.
3. Only after approval, call `apply_draft` once with that exact `draft` and
   `preview` pair. Never auto-retry. For changed facts preview again and
   obtain fresh approval; for a changed base inspect, discard and start over.
   On failure or lost reply check `status`, affected facts and any surviving
   draft before deciding what remains.
4. After commit read `status`, rediscover types and rules, and verify IDs
   and edges. Use
   `export_release` with the new `expected_revision` for the active
   [package chain](../../../docs/ontology-packages.md), **not graph JSONL**
   or a backup of facts. To replay on another populated matching base, bind
   its session to that export directory and include the exact target digest
   as `exported_sha256` in `start_draft`. Verify the target and repeat preview
   and approval there. For an empty world use package `init` with that identity.
