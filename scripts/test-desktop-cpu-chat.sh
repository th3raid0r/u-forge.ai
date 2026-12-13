#!/usr/bin/env bash
# Exercise the production CPU input layout using existing local artifacts only.
set -euo pipefail
: "${UFORGE_CPU_ROUTER_DIR:?set the extracted Lemonade 2026.50.10 archive directory}"
: "${UFORGE_CPU_BACKEND_DIR:?set the extracted llama.cpp b12973 CPU archive directory}"
: "${UFORGE_CPU_GGUF:?set the cached Gemma-4-E4B-it Q4_K_M GGUF}"
root=$(mktemp -d "${UFORGE_CPU_TMPDIR:-${XDG_CACHE_HOME:-$HOME/.cache}}/u-forge-desktop-cpu.XXXXXXXX")
trap 'rm -rf -- "$root"' EXIT
root=$(realpath -- "$root")
inputs=$root/cache/u-forge/cpu-routing-inputs
mkdir -p "$inputs/resources" "$root/data" "$root/config"
ln -s -- "$(realpath -- "$UFORGE_CPU_ROUTER_DIR/lemond")" "$inputs/lemond"
ln -s -- "$(realpath -- "$UFORGE_CPU_ROUTER_DIR/resources/defaults.json")" "$inputs/resources/defaults.json"
ln -s -- "$(realpath -- "$UFORGE_CPU_ROUTER_DIR/resources/backend_versions.json")" "$inputs/resources/backend_versions.json"
ln -s -- "$(realpath -- "$UFORGE_CPU_BACKEND_DIR")" "$inputs/cpu"
ln -s -- "$(realpath -- "$UFORGE_CPU_GGUF")" "$inputs/gemma-4-E4B-it-Q4_K_M.gguf"
if [[ -n ${UFORGE_CPU_EMBEDDING_GGUF:-} ]]; then
    ln -s -- "$(realpath -- "$UFORGE_CPU_EMBEDDING_GGUF")" "$inputs/embeddinggemma-300M-Q8_0.gguf"
fi
env -u LEMONADE_URL -u LEMONADE_API_KEY -u LEMONADE_ADMIN_API_KEY \
    -u UFORGE_LEMOND_PATH -u UFORGE_REQUIRE_EMBEDDED_LEMONADE \
    XDG_CACHE_HOME="$root/cache" XDG_CONFIG_HOME="$root/config" XDG_DATA_HOME="$root/data" \
    UFORGE_SKIP_EMBEDDED_LEMONADE=1 UFORGE_INTEGRATION_TESTS=skip "$@"
