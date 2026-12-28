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

"$@" --message-format=json-render-diagnostics >"$root/artifacts"
probe=$(jq -ser 'first(.[] | select(.target.name == "pi_appdir" and .executable) | .executable)' "$root/artifacts")
plugin=$(jq -ser 'first(.[] | select(.target.name == "rpi_codemode") | .filenames[] | select(endswith(".so")))' "$root/artifacts")
corpus=$(jq -ser 'first(.[] | select(.target.name == "corpus" and .executable) | .executable)' "$root/artifacts")
desktop=$(jq -ser 'first(.[] | select(.target.name == "u_forge") | .filenames[] | select(endswith("/libu_forge.rlib")))' "$root/artifacts")
install -m 0755 "$probe" "$profile/u-forge"

if bash scripts/stage-appdir.sh "$profile" "$app" 2>"$root/error"; then
  echo "AppDir accepted a missing Pi plugin" >&2
  exit 1
fi
grep -q 'librpi_codemode.so' "$root/error" || { cat "$root/error" >&2; exit 1; }
test ! -e "$app"

install -m 0644 "$plugin" "$profile/librpi_codemode.so"
models="$(dirname "$desktop")/.models"
mkdir "$profile/.models"
cp "$models/LICENSE-Apache-2.0.txt" "$models/MODELS_NOTICE.md" "$profile/.models/"
if bash scripts/stage-appdir.sh "$profile" "$app" >"$root/error" 2>&1; then
  echo "AppDir accepted a missing Docling layout model" >&2
  exit 1
fi
grep -q 'layout_heron_int8.onnx' "$root/error" || { cat "$root/error" >&2; exit 1; }
test ! -e "$app"

cp "$models/layout_heron_int8.onnx" "$profile/.models/"
bash scripts/stage-appdir.sh "$profile" "$app"
install -m 0755 packaging/AppRun "$app/AppRun"
rm -rf -- "$profile"
mv "$app" "$root/relocated AppDir"
app="$root/relocated AppDir"
cd "$root"
env -u UFORGE_TEST_PI_PLUGIN "$app/AppRun" --ignored

# Exercise Docling's executable-relative lookup through AppRun with no overrides.
install -m 0755 "$corpus" "$app/usr/bin/u-forge"
run_case() {
  env -i DOCLING_RS_PDF_WORKERS=1 "$app/AppRun" --ignored --exact "$1" --nocapture | tee "$root/result"
  grep -Fxq "test $1 ... ok" "$root/result" || { echo "Expected staged test $1 to pass" >&2; exit 1; }
}
run_case packaged_import
rm "$app/usr/bin/.models/layout_heron_int8.onnx"
run_case missing_layout
