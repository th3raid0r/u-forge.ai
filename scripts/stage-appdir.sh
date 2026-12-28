#!/usr/bin/env bash
set -euo pipefail

release_dir=${1:?expected Cargo profile directory}
app_dir=${2:?expected fresh AppDir path}
plugin="$release_dir/librpi_codemode.so"
app_binary="$release_dir/u-forge"
lemonade_dir="$release_dir/lemonade"
defaults_dir="$release_dir/defaults"
models_dir="$release_dir/.models"
checksums="$(cd "$(dirname "$0")/../packaging" && pwd)/docling-layout.sha256"

test -x "$app_binary" || {
  echo "missing release binary: $app_binary" >&2
  exit 1
}
test -f "$plugin" || {
  echo "missing native Pi Code Mode plugin: $plugin" >&2
  exit 1
}
test -x "$lemonade_dir/lemond" || {
  echo "missing embedded Lemonade runtime: $lemonade_dir/lemond" >&2
  exit 1
}
test -f "$defaults_dir/config/u-forge.toml" || {
  echo "missing staged defaults: $defaults_dir" >&2
  exit 1
}

# Only ship the pinned layout model and notices, not other local Docling assets.
(cd "$models_dir" && sha256sum --check --quiet "$checksums")

mkdir -p \
  "$app_dir/usr/bin/.models" \
  "$app_dir/usr/lib/u-forge" \
  "$app_dir/usr/share/u-forge"
install -m 0755 "$app_binary" "$app_dir/usr/bin/u-forge"
install -m 0644 "$plugin" "$app_dir/usr/bin/librpi_codemode.so"
while read -r _ name; do
  install -m 0644 "$models_dir/$name" "$app_dir/usr/bin/.models/$name"
done < "$checksums"
cp -a "$lemonade_dir" "$app_dir/usr/lib/u-forge/lemonade"
cp -a "$defaults_dir" "$app_dir/usr/share/u-forge/defaults"
