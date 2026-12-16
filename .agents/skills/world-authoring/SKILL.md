---
name: world-authoring
description: Create a disposable scratch world, add and verify facts via CLI or Pi codemode over MCP, or preview and replay user-approved schema migrations.
---

# Author a scratch world

Use only trusted scratch paths and synthetic data. Never edit SQLite, personal
profiles or shipped worlds. No desktop, inference or persistent Pi configuration.
If already connected, skip setup and verify the binding below.

## Start from the repository root

In Bash with jq, create a new harbor and discover what a ship requires:

```bash
set -euo pipefail
cargo build --locked -p u-forge-author
world=$(mktemp -d)/harbor
author() { target/debug/u-forge-author --workspace "$world" "$@"; }
author init '{"source":"legacy","directory":"crates/u-forge-author/tests/fixtures/harbor","ontology":"harbor"}'
author status
author describe '{"object_type":"ship"}' | jq -e '.required_in_properties | index("crew") != null'
```

Expect a package and revision, then `true`. If init fails, inspect the error
and choose a fresh nonexistent child directory; never clear or adopt one.

## Use Pi or continue with the CLI

For an existing approved scratch connection, discover the namespace with
`return await api("harbor")` in codemode (substitute its registered name).
Confirm the intended scratch workspace with the host. Stop if unsure.
Try `return await tools.mcp__harbor__status({})` and check package and revision.
Check `isError` before reading `structuredContent`; inspect its `error` or
fall back to `content` for protocol failures.

If disconnected, use the [stdio registration and examples](../../../docs/scratch-authoring.md)
only in a disposable trusted Pi project. Give Pi absolute binary and workspace
paths, then reload before starting work. Let Pi own the process. Remove the
temporary registration when done. Alternatively keep using `author` above.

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
