# Set up the world authoring server

**Install, configure, or set up** means do all four steps below in this
checkout. Don't ask where to install, which world to create, or whether to
write project config. Don't install globally, start the desktop, enable
inference or create a world. For a connection check or “reloaded”, go
straight to [verification](#check-the-connection).

## Build the server

1. Run from the checkout root. Capture Cargo's actual executable path
   (including custom target directories) and stop on failure:

   ```bash
   set -e
   cd "$(git rev-parse --show-toplevel)"
   server=$(make author-mcp)
   printf '%s\n' "$server"
   ```

   For **build only**, report the path and finish. Otherwise continue.

## Add a project connection

2. Use `world_author` and `<repo>/data/world-author` by default. Create only
   the parent (`mkdir -p data`); never use the desktop's `data/db`. The
   [launcher](../../../../scripts/world-author-mcp.sh) passes `--create-workspace`
   when the path is absent and `--workspace` on subsequent starts. It never
   clears or adopts an existing directory. Report invalid scratch paths
   rather than deleting them or silently switching worlds.

   Check project and user server names without printing credentials. Reuse
   a matching project registration. Preserve explicit scratch paths, custom
   options and disabled entries. If an unrelated server uses the name, pick
   the first free `world_author_2`, `world_author_3`, etc. (`-` and `_`
   collide). Use that name throughout. Don't work around a disabled tool.

   **Standalone Pi:** from the repo root use Pi's local command. This creates
   or updates the gitignored `.pi/mcp.json` under `mcpServers`. `add` replaces
   the named entry, so use it only for a free name or this exact registration.

   ```bash
   pi mcp add -l world_author -- "$PWD/scripts/world-author-mcp.sh" \
     "$server" "$PWD/data/world-author"
   ```

   Substitute the absolute path from step 1 if using a new shell. If the
   CLI is unavailable, merge the server object below into `mcpServers` in
   `.pi/mcp.json`. Don't overwrite malformed config or follow a symlink out
   of the checkout.

   **T3 Code:** use its project equivalent **instead** of writing Pi files.
   Find the current `projectId` with `t3_project_list` if needed, check names
   with `t3_mcp_servers_read`, then use `t3_mcp_server_update` with that
   `projectId`, `name` and this `server` (substitute absolute paths):

   ```json
   {
     "command": "<repo>/scripts/world-author-mcp.sh",
     "args": ["<server>", "<repo>/data/world-author"]
   }
   ```

## Reload Pi

3. Use the host's live reload if available. If the host already picked up
   the registration, go straight to verification. Otherwise ask once:
   **“Run `/reload` in Pi, then reply ‘reloaded’ so I can check the tools.”**
   If Pi reports the project isn't trusted, ask the user to start Pi at the
   repo root and review the trust prompt. In T3, if tools aren't refreshed live,
   ask for a fresh project session to verify the connection instead.
   Resume at step 4, not step 1. Don't claim success while reload is pending.

## Check the connection

4. In the **active session**, run `return await api("world_author")` in Pi
   codemode. Confirm `status`, `types` and `find` are visible, then run
   `return await tools.mcp__world_author__status({})`. With direct or deferred
   tools, discover the same names and call `status` through the host.

   - **Unused destination:** expect `isError` with
     `structuredContent.error.code` equal to `not_created` **and** both
     `validate_world` and `create_world` visible. That's ready for creation;
     don't create a test world to prove it.
   - **Existing world:** require a successful result with `package` and
     `revision` in `structuredContent`. Verify the intended world before writes.
   - **Anything else:** diagnose the registration, trust, executable or
     workspace error. A build, config file or separate `pi mcp list` process
     doesn't prove the current agent can see the tools.

   Report the connection name, scratch path, state and tools actually seen.
   Stop here for setup alone.

## Create a scratch world

Start with the setting brief and the questions the GM wants to answer.
Choose the object types, distinguishing fields and directed links. Use
creative latitude the user has given you. If the setting is genuinely
undecided, ask what kind of world they want. Use the
[selected ruleset workflow](../../../../docs/scratch-authoring.md#using-a-selected-ruleset)
only for an explicitly requested existing package or schema directory.

1. Reuse the verified unused destination or [set up MCP](#build-the-server).
   If the default is occupied and the user wants another world, choose an
   unused `data/world-author-2`, `data/world-author-3`, etc. with its own
   connection. Don't create the world directory yourself.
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
   If the creation reply is lost, check `status` before retrying. Never clear
   an existing path. The launcher reopens the world without a config change.

See [the Pi walkthrough](../../../../docs/scratch-authoring.md#creating-a-world)
for call shapes and a reproducible check.

For rule changes, get **separate permission** for schema authoring. Register
another connection using the built executable directly with `--workspace`,
its existing world path, `--author-schema` and an existing absolute export
folder outside the world (create `<repo>/data/author-exports` by default). Each apply
still needs explicit approval of the exact preview.
