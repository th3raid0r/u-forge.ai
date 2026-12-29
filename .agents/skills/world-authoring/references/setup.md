# Set up the world authoring server

**Install, configure, or set up** means execute the steps below in this
checkout, not just explain them. Use Pi's project config only, never a
frontend's server registry or a global install. Don't start the desktop,
enable inference or create a world. For a connection check or “reloaded”,
go straight to [verification](#check-the-connection).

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

   Check server names in `.pi/mcp.json` and `~/.pi/agent/mcp.json` without
   printing credentials. Don't overwrite malformed config or follow a
   symlink out of the checkout. Reuse a matching project registration.
   Preserve explicit scratch paths, custom options and disabled entries.
   If an unrelated server uses the name, pick the first free `world_author_2`,
   `world_author_3`, etc. (`-` and `_` collide). Use that name throughout.
   Don't work around a disabled tool.

   For a free name, run this from the repo root. `--local` writes this
   checkout's gitignored `.pi/mcp.json`. Never omit it. `add` replaces a
   named entry. Substitute the absolute path from step 1 if using a new shell.

   ```bash
   mkdir -p data
   pi mcp add --local world_author -- "$PWD/scripts/world-author-mcp.sh" \
     "$server" "$PWD/data/world-author"
   ```

   If the Pi CLI is unavailable, merge this object under
   `mcpServers.world_author` in `.pi/mcp.json` yourself (use absolute paths):

   ```json
   {
     "command": "<repo>/scripts/world-author-mcp.sh",
     "args": ["<server>", "<repo>/data/world-author"]
   }
   ```

## Reload Pi

3. Check discovery from the repo root with `pi mcp list --json` if available.
   Inspect the chosen entry for project scope, connection state and tools.
   An unrelated server can make the command exit nonzero. If Pi reports
   the project isn't trusted, ask the user to review the trust prompt in
   Pi at the repo root. Never grant trust on their behalf.

   Check the active Pi session next. If the tool is missing, use live reload
   if available. Only if a user action is still needed, ask once:
   **“Run `/reload` in Pi, then reply ‘reloaded’ so I can check the tools.”**
   Resume at step 4, not step 1. Distinguish a successful install from
   verification in the current session.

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
   with `name: "add_<label>"` and typed `properties`. Set `visibility` on any top-level property
   (including name and nested values) for viewpoint reads. Use source-side
   [edgeRules](../../../../.rulesdir/schema-system.mdc#exact-narrative-relationships)
   for exact pairs, payloads and disclosures, declaring anchors for item
   endpoints. Don't mix a label with legacy property relationships or
   anchoredEdges. Send the rules, not facts.
   Correct any errors and validate the complete design again.
3. In the same connection call `create_world` with `{"sha256":"…"}` using
   the returned `package.sha256`. Check `node_count` and `edge_count` are zero.
   Compare `status` with the returned package and revision; verify `types`,
   `describe`, `relationship` and `targets` against the design.
4. For creation alone, report the path, package, revision and empty state.
   For requested facts, use this connection to insert, connect and read back.
   If the creation reply is lost, check `status` before retrying. Never clear
   an existing path. The launcher reopens the world without a config change.

See [the Pi walkthrough](../../../../docs/scratch-authoring.md#creating-a-universe)
for call shapes and a reproducible check.

For rule changes, get **separate permission** for schema authoring. Register
another connection using the built executable directly with `--workspace`,
its existing world path, `--author-schema` and an existing absolute export
folder outside the world (create `<repo>/data/author-exports` by default). Each apply
still needs explicit approval of the exact preview.
