# Set up the world authoring server

For a connection check, [verify the running server](#check-the-connection).
Builds and installs work independently of any world or connection.

## Build the server

Run from the repository root. Cargo reports the executable’s absolute path
even when the build uses a custom target directory.

```bash
set -eo pipefail
cargo build --locked -p u-forge-author --bin u-forge-author-mcp --message-format=json |
  jq -ser 'first(.[] | select(.target.name == "u-forge-author-mcp" and .executable) | .executable)'
```

## Choose the executable

Use the path Cargo printed by default (usually `target/debug/u-forge-author-mcp`).
If the user specifies an install destination, install the built executable
there and use its absolute path. For example, “install in `~/.local/bin`”
selects `$HOME/.local/bin/u-forge-author-mcp`.

For a build or install alone, report the resulting path and finish.

## Create a scratch world

Until MCP supports creation, use `u-forge-author init` to create the world
and install its starting rules. Use the requested new directory under an
existing parent and the chosen baseline or release. For a disposable Harbor
example, run from the repository root in Bash:

```bash
set -euo pipefail
scratch=$(mktemp -d)
world="$scratch/world"
printf 'Workspace: %s\n' "$world"
source_json='{"source":"legacy","directory":"crates/u-forge-author/tests/fixtures/harbor","ontology":"harbor"}'
cargo run --locked --quiet -p u-forge-author --bin u-forge-author -- \
  --workspace "$world" init "$source_json"
```

For [Sine Nomine or a versioned package](../../../docs/scratch-authoring.md#creating-a-world),
replace `source_json` with the matching input. If setup fails, inspect any
partial directory and use a fresh path for another attempt.

Report the path, package and revision for creation alone. To continue
authoring, [connect the server](#add-a-project-connection) to that exact path.
Compare MCP `status` with the package and revision from `init` before
continuing the request through MCP.

## Add a project connection

Set `command` to the selected executable’s absolute path. Set `--workspace`
to the existing, approved test world. Reuse the path from creation,
the request or project context. Ask which test world to connect if it’s still unclear.

When authorized to configure the project, pick an unused name such as
`world_author`. Preserve all existing entries, including disabled ones,
and keep credentials private.

```json
{
  "command": "/home/alex/u-forge.ai/target/debug/u-forge-author-mcp",
  "args": ["--workspace", "/absolute/path/to/test-world"]
}
```

- **T3 Code:** use `t3_mcp_server_update` with the current `projectId`,
  the chosen `name` and the object above as `server`.
- **Standalone Pi:** check `/mcp` and the project and user server names.
  In the project’s `.pi/mcp.json`, add the object under `mcpServers` using
  the chosen name. Keep this configuration local and ask the user to run
  `/reload` then `/mcp`.

For rule changes, get **separate permission** before adding `--author-schema`
and the absolute path of an existing export folder outside the world to
`args`. This enables previews and exports. Each schema change needs separate
approval.

## Check the connection

Let the host start the server. Verify it through MCP. For example, in
Pi’s codemode, use the chosen connection name in these two calls:

1. `return await api("world_author")`
2. `return await tools.mcp__world_author__status({})`

Check `isError` and the package and revision in `structuredContent`. For requested
writes, proceed once the call succeeds and the world matches the intended target.
For cleanup, get approval to remove your own unchanged entry.
