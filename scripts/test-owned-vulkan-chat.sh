#!/usr/bin/env bash
# Offline-only proof. Never inspect or contact an operator's Lemonade endpoint.
set -euo pipefail
umask 077
if [[ $(uname -s -m) != 'Linux x86_64' ]]; then
    echo 'The pinned Vulkan chat proof requires x86-64 Linux.' >&2
    exit 1
fi
: "${UFORGE_VULKAN_PROOF_ROUTER_ARCHIVE:?set the cached Lemonade 2026.50.10 archive}"
: "${UFORGE_VULKAN_PROOF_BACKEND_ARCHIVE:?set the cached llama-b12973-bin-ubuntu-vulkan-x64.tar.gz}"
: "${UFORGE_VULKAN_PROOF_GGUF:?set the cached Gemma-4-E4B-it Q4_K_M GGUF}"

root=$(mktemp -d "${UFORGE_VULKAN_PROOF_TMPDIR:-${XDG_CACHE_HOME:-$HOME/.cache}}/u-forge-owned-vulkan.XXXXXXXX")
trap 'rm -rf -- "$root"' EXIT
root=$(realpath -- "$root")
cp --reflink=auto -L -- "$UFORGE_VULKAN_PROOF_ROUTER_ARCHIVE" "$root/router.tar.gz"
cp --reflink=auto -L -- "$UFORGE_VULKAN_PROOF_BACKEND_ARCHIVE" "$root/vulkan.tar.gz"
cp --reflink=always -L -- "$UFORGE_VULKAN_PROOF_GGUF" "$root/model.gguf"
printf '%s\n' \
    '56deab304c058da23d435bb090baa3ea5af731d76d72b9e68b3798479e357909  router.tar.gz' \
    '85a896a047553e842f25297ee5b031d64ff30147d9c4af17b1e4b394cd1fab87  model.gguf' | (cd "$root"; sha256sum -c)

router=lemonade-embeddable-2026.50.10-ubuntu-x64
asset=llama-b12973-bin-ubuntu-vulkan-x64.tar.gz
# Hash the private archive snapshot against the versioned router's manifest
# before extracting any backend members. Check the expected pin as well.
pin=$(tar -xOf "$root/router.tar.gz" "$router/resources/backend_versions.json" |
    jq -er --arg asset "$asset" '
        select(.llamacpp.vulkan == "b12973") |
        [.. | objects | .[$asset] // empty] |
        select(length == 1) | .[0] | select(startswith("sha256:")) | ltrimstr("sha256:")')
[[ $pin == aadbc4fdc0ea7fea4ed613768fa225f8fe2742b6d85c3cfb8363a8748b2297fa ]]
printf '%s  vulkan.tar.gz\n' "$pin" | (cd "$root"; sha256sum -c)
mkdir "$root/router" "$root/vulkan"
tar --no-same-owner -xzf "$root/router.tar.gz" -C "$root/router" --strip-components=1
tar --no-same-owner -xzf "$root/vulkan.tar.gz" -C "$root/vulkan" --strip-components=1

# Run in fresh network and PID namespaces, with only loopback. The PID
# namespace is also a crash safety net: exiting its init kills every member.
# User namespaces need no sudo, group changes or pre-existing service.
env -u LEMONADE_URL -u LEMONADE_API_KEY -u LEMONADE_ADMIN_API_KEY \
    -u UFORGE_LEMOND_PATH -u UFORGE_REQUIRE_EMBEDDED_LEMONADE \
    UFORGE_SKIP_EMBEDDED_LEMONADE=1 UFORGE_INTEGRATION_TESTS=skip \
    UFORGE_VULKAN_PROOF_ROOT="$root" UFORGE_VULKAN_OUTER_NETNS="$(readlink /proc/self/ns/net)" \
    unshare --user --map-root-user --net --pid --fork --mount-proc --kill-child \
    bash -ec 'ip link set lo up; exec "$@"' bash "$@" 2>&1 | tee "$root/live.log"

# Cargo accepts a filter matching zero tests, e.g. for a different build target.
if ! grep -Fxq 'running 1 test' "$root/live.log" ||
    ! grep -Eq '^test result: ok\. 1 passed; 0 failed; 0 ignored;' "$root/live.log"; then
    echo 'Expected exactly one executed and passing Vulkan chat proof.' >&2
    exit 1
fi
