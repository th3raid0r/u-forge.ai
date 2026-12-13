#!/usr/bin/env bash
# Provision only an ephemeral local fixture from explicitly supplied caches.
set -euo pipefail

: "${UFORGE_CHAT_PROOF_ROUTER_ARCHIVE:?set the cached Lemonade 2026.50.10 archive}"
: "${UFORGE_CHAT_PROOF_CPU_ARCHIVE:?set the cached upstream llama.cpp b12973 CPU archive}"
: "${UFORGE_CHAT_PROOF_GGUF:?set the cached Gemma-4-E4B-it Q4_K_M GGUF}"
tmp_base=${UFORGE_CHAT_PROOF_TMPDIR:-${XDG_CACHE_HOME:-$HOME/.cache}}

check_hash() {
    local actual
    actual=$(sha256sum < "$2")
    if [[ ${actual%% *} != "$1" ]]; then
        printf 'Unexpected SHA-256 for cached fixture: %s\n' "$2" >&2
        exit 1
    fi
}

root=$(mktemp -d "$tmp_base/u-forge-owned-chat.XXXXXXXX")
trap 'rm -rf -- "$root"' EXIT
root=$(realpath -- "$root")

# Hash and extract the same private snapshots, not a second open of either
# shared cache path. Copy where an archive cannot be reflinked.
cp --reflink=auto -L -- "$UFORGE_CHAT_PROOF_ROUTER_ARCHIVE" "$root/router.tar.gz"
cp --reflink=auto -L -- "$UFORGE_CHAT_PROOF_CPU_ARCHIVE" "$root/cpu.tar.gz"
check_hash 56deab304c058da23d435bb090baa3ea5af731d76d72b9e68b3798479e357909 "$root/router.tar.gz"
check_hash ab43171d0d7abe93d89c5eb87f4e0979ed1f576a151e60ffda3562d6fd347b04 "$root/cpu.tar.gz"
mkdir -p "$root/router" "$root/cache/bin/llamacpp/cpu" "$root/cache/local" "$root/xdg" "$root/xdg-data"
tar --no-same-owner -xzf "$root/router.tar.gz" -C "$root/router" --strip-components=1
tar --no-same-owner -xzf "$root/cpu.tar.gz" -C "$root/cache/bin/llamacpp/cpu" --strip-components=1
printf b12973 > "$root/cache/bin/llamacpp/cpu/version.txt"
cp --reflink=always -L -- "$UFORGE_CHAT_PROOF_GGUF" "$root/cache/local/owned-chat-fixture.gguf"
check_hash 85a896a047553e842f25297ee5b031d64ff30147d9c4af17b1e4b394cd1fab87 "$root/cache/local/owned-chat-fixture.gguf"
cp -a --reflink=always -- "$root/router" "$root/wrong"
printf '\0' >> "$root/wrong/lemond"

# Do not adopt a running endpoint or resolve the application's normal cache.
exec_env=(env -u LEMONADE_URL -u LEMONADE_API_KEY -u LEMONADE_ADMIN_API_KEY
    -u UFORGE_LEMOND_PATH -u UFORGE_REQUIRE_EMBEDDED_LEMONADE -u LD_PRELOAD -u LD_AUDIT
    -u http_proxy -u HTTP_PROXY -u https_proxy -u HTTPS_PROXY -u all_proxy -u ALL_PROXY
    "XDG_CACHE_HOME=$root/xdg" "XDG_DATA_HOME=$root/xdg-data"
    "HF_HUB_OFFLINE=1" "LEMONADE_BACKEND_WATCHDOG=0" "UFORGE_CHAT_PROOF_ROOT=$root"
    "UFORGE_SKIP_EMBEDDED_LEMONADE=1" "UFORGE_INTEGRATION_TESTS=skip")
"${exec_env[@]}" "$@"
