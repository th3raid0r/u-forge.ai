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

Start with the setting brief and the questions the GM wants to answer.
Choose the object types, distinguishing fields and directed links. Use
creative latitude the user has given you. If the setting is genuinely
undecided, ask what kind of world they want. Use the
[selected ruleset workflow](../../../../docs/scratch-authoring.md#using-a-selected-ruleset)
only for an explicitly requested existing package or schema directory.

1. [Connect MCP](#add-a-project-connection) with `--create-workspace` and the
   approved new path under an existing parent. Don't create the directory.
2. Call `validate_world` with a new `ontology` ID (1–80 lowercase ASCII
   letters, digits or hyphens) and a nonempty `definitions` object. Map
   each type label to a [declaration](../../../../.rulesdir/schema-system.mdc#schema-file-contract)
   with `name: "add_<label>"` and typed `properties`. Declare relationships
   on source fields and include their targets. Send the rules, not facts.
   Correct any errors and validate the complete design again.
3. In the same connection call `create_world` with `{"sha256":"…"}` using
   the returned `package.sha256`. Check `node_count` and `edge_count` are zero.
   Compare `status` with the returned package and revision; verify `types`,
   `describe`, `relationship` and `targets` against the design.
4. For creation alone, report the path, package, revision and empty state.
   For requested facts, use this connection to insert, connect and read back.
   For future sessions use `--workspace` on the same path. If the creation
   reply is lost, check `status` before retrying. Never clear an existing path.

See [the Pi walkthrough](../../../../docs/scratch-authoring.md#creating-a-world)
for call shapes and a reproducible check.

## Add a project connection

Set `command` to the selected executable’s absolute path. Choose one:
`--create-workspace` for a new world or `--workspace` for an existing one.
Reuse the approved path from creation, the request or project context.
Ask which destination to use if it’s still unclear.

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

For rule changes on an existing world (`--workspace`), get **separate permission** before adding `--author-schema`
and the absolute path of an existing export folder outside the world to
`args`. This enables previews and exports. Each schema change needs separate
approval.

## Check the connection

Let the host start the server. Verify it through MCP. For example, in
Pi’s codemode, use the chosen connection name in these two calls:

1. `return await api("world_author")`
2. For a new destination, check that `validate_world` and `create_world` are
   available and follow the [creation steps](#create-a-scratch-world).
   For an existing world: `return await tools.mcp__world_author__status({})`.

Check `isError` and the package and revision in `structuredContent`. For requested
writes, proceed once the call succeeds and the world matches the intended target.
For cleanup, get approval to remove your own unchanged entry.
