#!/usr/bin/env bash
# Run the private pinned proof with copies of explicitly supplied cached files.
set -euo pipefail

: "${UFORGE_EMBEDDING_PROOF_ROUTER_ARCHIVE:?set the cached Lemonade 2026.50.10 archive}"
: "${UFORGE_EMBEDDING_PROOF_CPU_ARCHIVE:?set the cached llama.cpp b12973 CPU archive}"
: "${UFORGE_EMBEDDING_PROOF_GGUF:?set the cached EmbeddingGemma 300M Q8_0 GGUF}"
tmp_base=${UFORGE_EMBEDDING_PROOF_TMPDIR:-${XDG_CACHE_HOME:-$HOME/.cache}}

check_hash() {
    local actual
    actual=$(sha256sum < "$2")
    if [[ ${actual%% *} != "$1" ]]; then
        printf 'Unexpected SHA-256 for cached fixture: %s\n' "$2" >&2
        exit 1
    fi
}

root=$(mktemp -d "$tmp_base/u-forge-owned-embedding.XXXXXXXX")
trap 'rm -rf -- "$root"' EXIT
root=$(realpath -- "$root")
cache="$root/cache"
cpu="$cache/bin/llamacpp/cpu"
repo="$cache/models/models--ggml-org--embeddinggemma-300M-GGUF"
revision=0f741b5a6585bd53aeb15cd1372c56f2a0f65e12
gguf="$repo/snapshots/$revision/embeddinggemma-300M-Q8_0.gguf"

mkdir -p "$root/router" "$root/xdg" "$root/xdg-data" "$cpu" "$repo/refs" "$(dirname -- "$gguf")"
cp --reflink=auto -L -- "$UFORGE_EMBEDDING_PROOF_ROUTER_ARCHIVE" "$root/router.tar.gz"
cp --reflink=auto -L -- "$UFORGE_EMBEDDING_PROOF_CPU_ARCHIVE" "$root/cpu.tar.gz"
cp --reflink=auto -L -- "$UFORGE_EMBEDDING_PROOF_GGUF" "$gguf"
check_hash 56deab304c058da23d435bb090baa3ea5af731d76d72b9e68b3798479e357909 "$root/router.tar.gz"
check_hash ab43171d0d7abe93d89c5eb87f4e0979ed1f576a151e60ffda3562d6fd347b04 "$root/cpu.tar.gz"
check_hash b5ce9d77a3fc4b3b39ccb5643c36777911cc4eb46a66962eadfa3f5f60490d63 "$gguf"
tar --no-same-owner -xzf "$root/router.tar.gz" -C "$root/router" --strip-components=1
tar --no-same-owner -xzf "$root/cpu.tar.gz" -C "$cpu" --strip-components=1
printf '%s' b12973 > "$cpu/version.txt"
printf '%s' "$revision" > "$repo/refs/main"
printf '{"repo_id":"ggml-org/embeddinggemma-300M-GGUF","revision":"%s","snapshot_id":"%s","source":"huggingface","processed_models":{"user.ggml-org/embeddinggemma-300M-GGUF":{"selection":"llamacpp\\nmain=ggml-org/embeddinggemma-300M-GGUF:Q8_0","snapshot_id":"%s"}}}\n' "$revision" "$revision" "$revision" > "$repo/.lemonade_registry.json"
printf '%s\n' '{"ggml-org/embeddinggemma-300M-GGUF":{"checkpoint":"ggml-org/embeddinggemma-300M-GGUF:Q8_0","labels":["custom","embeddings"],"recipe":"llamacpp","size":0.311,"suggested":true}}' > "$cache/user_models.json"

exec_env=(env -u LEMONADE_URL -u LEMONADE_API_KEY -u LEMONADE_ADMIN_API_KEY
    -u UFORGE_LEMOND_PATH -u UFORGE_REQUIRE_EMBEDDED_LEMONADE -u LD_PRELOAD -u LD_AUDIT
    -u http_proxy -u HTTP_PROXY -u https_proxy -u HTTPS_PROXY -u all_proxy -u ALL_PROXY
    "XDG_CACHE_HOME=$root/xdg" "XDG_DATA_HOME=$root/xdg-data"
    "HF_HUB_OFFLINE=1" "LEMONADE_BACKEND_WATCHDOG=0"
    "UFORGE_EMBEDDING_PROOF_CACHE=$cache" "UFORGE_EMBEDDING_PROOF_LEMOND=$root/router/lemond"
    "UFORGE_SKIP_EMBEDDED_LEMONADE=1" "UFORGE_INTEGRATION_TESTS=skip")
"${exec_env[@]}" env http_proxy=http://127.0.0.1:1 "$@" owned_embedding_rejects_inherited_proxy -- --ignored --nocapture --test-threads=1
"${exec_env[@]}" "$@" owned_pinned_embedding_transport -- --ignored --nocapture --test-threads=1
