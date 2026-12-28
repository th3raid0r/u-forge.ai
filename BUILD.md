# Build, test and release

See [platform support and hardware](COMPAT.md) for the Linux AppImage.
The commands below target x86_64 GNU/Linux.

## Prerequisites

Install [stable Rust](https://rustup.rs), GNU Make, a C toolchain, `curl`,
`sha256sum` and `tar`. On Debian/Ubuntu include the GPUI libraries and fonts
for headless tests:

```bash
sudo apt-get update
sudo apt-get install --yes \
  build-essential curl fonts-dejavu-core make pkg-config tar \
  libasound2-dev libfontconfig1-dev libudev-dev libwayland-dev \
  libx11-xcb-dev libxcb-xfixes0-dev libxkbcommon-dev libxkbcommon-x11-dev
```

## Build and run

[Checkpoint existing worlds](docs/graph-checkpoint.md) before launching
a new build. The desktop opens and can migrate its configured graph before
showing the window. From the checkout root:

```bash
make build
cargo run --locked -p u-forge
```

The [desktop build](crates/u-forge/build.rs) stages defaults beside the
executable. On the packaged target it also provisions the [pinned runtime](packaging/lemonade-embeddable.sha256),
marks supported Gemma 4 GGUF entries as reasoning-capable and keeps the
upstream backend manifest. On Linux x86_64 GNU the build also downloads the
[pinned Docling layout model and notices](packaging/docling-layout.sha256)
into `.models/` beside the executable. Subsequent builds reuse the verified
files. The AppImage includes them in `usr/bin/.models/`, so PDF import works
offline. Other targets don't get automatic provisioning.

To skip Lemonade provisioning, set `UFORGE_SKIP_EMBEDDED_LEMONADE=1` for **both**
commands. This doesn't skip Docling model staging, remove an already staged
runtime or prevent Cargo fetches. For cached Cargo dependencies set
`CARGO_NET_OFFLINE=true`. See [runtime
selection and paths](.rulesdir/environment-config.mdc).

### Native Pi Code Mode (Linux x86_64)

`make build` selects the pinned `rpi-codemode` package alongside every
workspace member. Cargo then publishes `librpi_codemode.so` beside `u-forge`.
Keep the two files together when relocating the application. The native
loader looks beside the running executable, not in the working directory.

A plain `cargo run --locked -p u-forge` from a clean target builds dependencies
but doesn't install their shared libraries beside the binary. Run `make build`
first, or `make pi-plugin` to stage or refresh just the debug library, using
**the same `CARGO_TARGET_DIR`** for both commands. Repeat after changing the
plugin pin. The Make UI driver targets stage the library automatically.
`make release` selects the plugin in the release build and packages it in
`usr/bin/` next to the desktop.

For manual Linux x86_64 builds, select the desktop and plugin explicitly
with the same profile and target:

```bash
cargo build --locked --release -p u-forge -p rpi-codemode
```

**Tool** skips the plugin. If it is missing or cannot load, **Hybrid** keeps
the ordinary tools and **Code** reports an error. See [Assistant scripts](ARCHITECTURE.md#assistant-scripts)
for usage and limits.

`make test-pi-code-mode` uses Cargo’s exact plugin artifact (via `jq`) for
offline Assistant and saved program tests. `make test-appdir` needs `jq` and
an executable temporary filesystem. It checks that staging rejects a missing
plugin or layout model, then loads the real plugin and imports PDFs through
`AppRun` in a relocated AppDir. It doesn't start Lemonade or build the final
AppImage.

## Verification

Follow the [verification stages](.rulesdir/development-workflow.mdc#verification-by-stage)
to choose focused PR checks, hosted gates or the full release-candidate suite.

`make fmt-check` verifies formatting. `make check` includes the inference
benchmark example, benches and workspace Clippy;
`make clippy` denies warnings. `make test` is the full local suite. It requires
x86_64 GNU/Linux and a cached or downloadable pinned runtime. The runner owns
one private Lemonade process tree and stops it afterward. Don't substitute
an external service. It shares the user's model/backend cache.

`make test-ci` is the graph-only gate. It disables provisioning, strips
external credentials and skips the Lemonade namespace and selected live tests,
**including some offline coverage**. Neither it nor a filtered run replaces
`make test`. See [test selection and fixtures](.rulesdir/testing-debugging.mdc).

Use `TEST_THREADS=8` to bound independent tests, `TEST_THREADS=1` for unsplit
serial execution, `V=1` for full output. `make test TEST_FILTER=whispercpp`
selects one literal substring, including speech preparation. `make help`
lists focused checks. Generate the API reference with
`cargo doc --locked --workspace --no-deps`; run the examples and compile
checks with `cargo test --locked --workspace --doc`. Start with the [UI driver](docs/ui-driver.md) for layout,
[checkpoint drill](docs/graph-checkpoint.md) for storage changes and
[benchmark protocol](docs/inference-fabric.md) for contention measurements.

### Owned speech tests

Only `make test` prepares selected speech fixtures. It can download missing
weights for `whisper-v3-turbo-FLM`, `Whisper-Tiny` and `kokoro-v1` through
the owned server; it doesn't install engines. Unsupported backends may skip.
On a ready backend, missing registrations, cold offline caches, competing
jobs and unconfirmed downloads fail preparation. Check Downloads before
retrying. Fresh inventory must confirm weights within 15 minutes per fixture.
Use `RUST_TEST_NOCAPTURE=1 make test V=1` to distinguish requests from skips.
`make test-flm-preparation` checks selection offline.

### Lemonade pin review

```bash
make test-route-contract
UFORGE_ROUTE_RUNTIME="$PWD/target/debug/lemonade" make check-lemonade-routes
```

The second target uses verified private copies of `lemond`, `resources/defaults.json`
and `resources/backend_versions.json`, empty model storage and one read of
`/internal/routes`. It checks the [consumed API subset](crates/u-forge-core/src/test_helpers/route_contract/2026.51.5.json),
not a successful inference call.

1. Check the current pin. Verify the candidate archive's published SHA-256.
   Change only [fixture INPUTS](crates/u-forge-core/src/lemonade/management/route_contract.rs)
   to the candidate file digests. Run against the extracted candidate and
   **unchanged** baseline without broadening application trust.
2. Investigate new required inputs and lost or changed consumed fields,
   including optional ones removed from the specification. Ignore unrelated
   additions and ordering. Adapt the caller or verify fallback before upgrading.
3. Review [release notes](https://github.com/lemonade-sdk/lemonade/releases)
   and tagged API docs. Test undocumented sampling and stream usage, numeric
   embeddings, audio encodings, rerank index correlation, live device/options,
   split-key authorization and exact load, unload and job terminals separately.
   Route schemas alone don't prove [admission](docs/fabric-admission.md).
4. On acceptance replace the projection, name it for the pin and update
   `BASELINE`. Keep only consumed facts, never raw manifests or diagnostics.
   Review [catalog evidence](docs/logical-catalog.md#refresh-chat-evidence)
   and [embedding compatibility](docs/embedding-attestation.md). Repeat both checks,
   relevant hardware proofs and targeted live tests for the accepted pin.

### Private CPU proofs

Use cached Cargo dependencies, `CARGO_NET_OFFLINE=true`, `CARGO_BUILD_JOBS=8`
or fewer and preferably a loopback-only network namespace. Allow room for
private copies of the [pilot inputs](docs/native-cpu-embedding.md). No running
server is needed.

- Set `UFORGE_CPU_ROUTER_DIR` and `UFORGE_CPU_BACKEND_DIR` to the extracted
  router and CPU backend directories, `UFORGE_CPU_GGUF` to the chat file and
  optionally `UFORGE_CPU_TMPDIR` to scratch space. `make test-desktop-cpu-chat`
  checks Settings, first send, drain and rollback. Add `UFORGE_CPU_EMBEDDING_GGUF`
  for `make test-desktop-cpu-embedding`.
- With the chat inputs, `make test-desktop-cpu-search` and
  `make test-owned-pi-search` exercise the staged keyword-only tool route,
  not a UI feature. `make test-native-cpu-turn-seam`, `make test-native-pi-search`
  and `make test-isolated-retirement` use offline fixtures.
- `make test-owned-chat` and `make test-owned-embedding` instead take the
  original Ubuntu x64 archives (`lemonade-embeddable-2026.51.5-ubuntu-x64.tar.gz`
  and `llama-b12973-bin-ubuntu-x64.tar.gz`). Set `UFORGE_CHAT_PROOF_ROUTER_ARCHIVE`,
  `UFORGE_CHAT_PROOF_CPU_ARCHIVE`, `UFORGE_CHAT_PROOF_GGUF` and optionally
  `UFORGE_CHAT_PROOF_TMPDIR`. The chat fixture requires a reflink on the GGUF
  filesystem. For embedding use the `UFORGE_EMBEDDING_PROOF_` prefix and the
  embedding GGUF instead.

## Build the AppImage

Install `desktop-file-utils` and `patchelf`. Run `make release` with Cargo's
normal `target/release` directory or set `CARGO_TARGET_DIR` to relocate
`target`. Packaging requires the desktop, native Pi plugin, Docling layout
model and embedded runtime. It checks the pinned `linuxdeploy` download
and writes the AppImage and SHA-256 file to `dist/`. The filename uses the
desktop crate version by default;
`RELEASE_VERSION` can override it. For a release, keep the crate version,
artifact version and tag in sync.

Follow the [release branch workflow](.rulesdir/development-workflow.mdc#release-branches).
If using the [manual release workflow](.github/workflows/release-ubuntu-x64.yml),
pass the verified release commit SHA as `source_ref`, not `main` or a branch name.
The workflow creates a **draft** GitHub release. Use the version's release
notes and publish RCs as prereleases, with the AppImage and checksum together.
