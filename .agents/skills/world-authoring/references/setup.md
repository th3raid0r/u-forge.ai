# Connect the world authoring server

Already connected? [Check the connection](#check-the-connection).
Otherwise, confirm the existing test world and get permission to add a
project connection. Never use a personal profile or a shipped world.

**No test world yet?** Stop. The server needs one before it can start and
has no tool to create it. Don’t create or inspect world files yourself.

## Build the server

From the trusted repository root, use Cargo and `jq` to print the executable’s
absolute path, even with a custom build directory:

```bash
set -eo pipefail
cargo build --locked -p u-forge-author --bin u-forge-author-mcp --message-format=json |
  jq -ser 'first(.[] | select(.target.name == "u-forge-author-mcp" and .executable) | .executable)'
```

## Add a project connection

Pick a free name such as `world_author`. Check names without printing secrets
or overwriting entries, even disabled ones. Replace both paths below with the
build result and the absolute path the user approved.

```json
{
  "command": "/absolute/path/to/u-forge-author-mcp",
  "args": ["--workspace", "/absolute/path/to/test-world"]
}
```

- **T3 Code:** use `t3_mcp_server_update` with the current `projectId`,
  the chosen `name` and the object above as `server`. Don’t edit settings files.
- **Standalone Pi:** check `/mcp` and the project and user server names.
  In the project’s `.pi/mcp.json`, add the object under `mcpServers` using
  the chosen name. Preserve other entries, don’t commit it, and ask the
  user to run `/reload` then `/mcp`.

For rule changes, get **separate permission** before adding `--author-schema`
and the absolute path of an existing export folder outside the world to
`args`. This enables previews and exports. It does not approve any change.

## Check the connection

Let the host start the server. Check it through MCP only. For example, in
Pi’s codemode, use the chosen connection name in these two calls:

1. `return await api("world_author")`
2. `return await tools.mcp__world_author__status({})`

Check `isError` and the package and revision in `structuredContent`. Stop on
error, mismatch or uncertainty. Don’t assume a connection name identifies a
world. Remove only your own unchanged entry, and only with approval.
