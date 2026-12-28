#!/usr/bin/env bash
set -euo pipefail

# Use Cargo's exact outputs, including for a custom target directory.
root=$(mktemp -d)
# mktemp can return a relative path for a relative TMPDIR. We cd before launch.
[[ $root = /* ]] || root="$PWD/$root"
trap 'rm -rf -- "$root"' EXIT
profile="$root/Cargo profile"
app="$root/u-forge.AppDir"
mkdir -p "$profile/lemonade" "$profile/defaults/config"
touch "$profile/defaults/config/u-forge.toml"
install -m 0755 /bin/true "$profile/lemonade/lemond"
install -m 0755 /bin/true "$profile/u-forge-js-worker"

"$@" --message-format=json-render-diagnostics >"$root/artifacts"
probe=$(jq -ser 'first(.[] | select(.target.name == "pi_appdir" and .executable) | .executable)' "$root/artifacts")
plugin=$(jq -ser 'first(.[] | select(.target.name == "rpi_codemode") | .filenames[] | select(endswith(".so")))' "$root/artifacts")
install -m 0755 "$probe" "$profile/u-forge"

if bash scripts/stage-appdir.sh "$profile" "$app" 2>"$root/error"; then
  echo "AppDir accepted a missing Pi plugin" >&2
  exit 1
fi
grep -q 'librpi_codemode.so' "$root/error" || { cat "$root/error" >&2; exit 1; }
test ! -e "$app"

install -m 0644 "$plugin" "$profile/librpi_codemode.so"
bash scripts/stage-appdir.sh "$profile" "$app"
install -m 0755 packaging/AppRun "$app/AppRun"
rm -rf -- "$profile"
mv "$app" "$root/relocated AppDir"
cd /
env -u UFORGE_TEST_PI_PLUGIN "$root/relocated AppDir/AppRun" --ignored
