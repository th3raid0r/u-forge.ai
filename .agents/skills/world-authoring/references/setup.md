# Connect the world authoring server

Already connected? [Check the connection](#check-the-connection).
Otherwise, build first. You don’t need a world path to compile the server.

## Build the server

Run from the repository root. Use the executable Cargo prints, normally
`target/debug/u-forge-author-mcp`. This also works with a custom target
directory. Don’t ask for an install path, copy the binary or run `cargo install`.

```bash
set -eo pipefail
cargo build --locked -p u-forge-author --bin u-forge-author-mcp --message-format=json |
  jq -ser 'first(.[] | select(.target.name == "u-forge-author-mcp" and .executable) | .executable)'
```

For a build-only request, report the path and you’re done.

## Add a project connection

Set `command` to the absolute path printed above. `--workspace` points to
an existing test world, not the build directory. Reuse the approved world
path if known. Ask which world to use only if that’s unresolved. The server
can’t create a world. Never use a personal profile or a shipped world.

With permission to configure the project, pick a free name such as
`world_author`. Don’t print secrets or overwrite entries, even disabled ones.

```json
{
  "command": "/home/alex/u-forge.ai/target/debug/u-forge-author-mcp",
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

Check `isError` and the package and revision in `structuredContent`. Report
errors or a mismatched world before writing. Remove only your own unchanged
entry, and only with approval.
