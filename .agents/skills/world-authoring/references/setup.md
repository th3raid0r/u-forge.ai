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

For an explicitly selected existing ruleset, go straight to
[using that ruleset](../../../docs/scratch-authoring.md#using-a-selected-ruleset), then step 4.

Start with the setting brief. Identify the questions the GM wants to answer,
the kinds of things involved, their distinguishing properties and the links
between them. Use creative latitude the user has given you. If the setting
is genuinely undecided, ask what kind of world they want to build.

1. Choose a new ontology ID (1–80 lowercase ASCII letters, digits or hyphens).
   Choose a fresh workspace path under an existing parent. Keep the schema
   source and release directory separate from that workspace.
2. Author a new `definitions.json` object. Each key is an internal type label.
   Its value is a complete [schema declaration](../../../.rulesdir/schema-system.mdc#schema-file-contract)
   with `name` set to `add_<label>` and typed `properties`. Define relationships
   on their source types and include each target type. Keep story facts for
   the authoring step.
3. [Publish version 1 and initialize the workspace](../../../docs/scratch-authoring.md#creating-a-world).
4. For creation alone, report the empty world’s path, package and revision.
   For further work, [connect MCP](#add-a-project-connection) to that path.
   Match `status` to the `init` result and check `types`, `describe` and
   `relationship` against the design before adding requested facts.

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
