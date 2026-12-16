#!/usr/bin/env bash
# Keep one project registration before and after create_world. Stdout belongs to MCP.
set -eu
server=${1:?Expected the built u-forge-author-mcp path}
world=${2:?Expected the scratch world path}

# Existing paths must pass the server's scratch-world checks. Never retry them as new.
if [[ -e $world || -L $world ]]; then
    exec "$server" --workspace "$world"
fi
exec "$server" --create-workspace "$world"
