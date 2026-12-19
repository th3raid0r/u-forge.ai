# Build, Test, and Release

The root `Makefile` is the canonical interface for repeatable workspace builds,
checks, tests, and release packaging.

## Supported build target

The v0.1.1 release target is x86_64 GNU/Linux. Building on that target can
automatically download and verify the pinned Embeddable Lemonade runtime. On
other targets, embedded provisioning is unavailable; the build degrades to
graph-only mode or can connect to a separately managed Lemonade Server.

Hardware guidance is separate from compiler and packaging requirements; see
[COMPAT.md](COMPAT.md).

## Prerequisites

Install the stable Rust toolchain from [rustup.rs](https://rustup.rs), GNU Make,
a C compiler, `curl`, `sha256sum`, and `tar`. Debian and Ubuntu also need the
native libraries and a fallback font for GPUI, including its headless text tests:

```bash
sudo apt-get update
sudo apt-get install --yes \
  build-essential curl fonts-dejavu-core make pkg-config tar \
  libasound2-dev libfontconfig1-dev libudev-dev libwayland-dev \
  libx11-xcb-dev libxcb-xfixes0-dev libxkbcommon-dev libxkbcommon-x11-dev
```

SQLite is bundled and does not require a system SQLite development package.

## Build and run

From the repository root:

```bash
make build
cargo run -p u-forge
```

No environment variables are required. On x86_64 GNU/Linux, the first build
downloads and verifies the pinned upstream Ubuntu x64 Embeddable Lemonade
runtime into `target/`. The application starts that private runtime when needed
and opens Lemonade setup when backends or models are missing.

To build without downloading or staging the embedded runtime:

```bash
UFORGE_SKIP_EMBEDDED_LEMONADE=1 make build
```

Without a staged runtime, the desktop remains graph-only unless you set
`LEMONADE_URL` to select a compatible external server, even if it uses the
standard loopback port. Without that override, the desktop attempts to launch
its private runtime; only standalone discovery helpers and direct integration
tests probe an existing loopback server.

## Verification

For a focused [headless desktop check](docs/ui-driver.md), run
`make test-ui-driver`. It checks controls and captures PNGs without a display
server or inference runtime. Use `make ui-driver` for stdin commands.
On Linux, [`make test-ui-wayland`](docs/ui-driver.md#check-wayland-window-decorations)
opens a real window to capture client-side decorations.

For a substantial change, run the canonical local checks:

```bash
make fmt-check
make check
make clippy
make test
```

`make test` builds the workspace, provisions one checksum-pinned embedded
Lemonade server for the entire suite, and tears down the owned process tree
afterward. It requires x86_64 GNU/Linux and either network access or a cached
copy of the pinned runtime. A focused Cargo test does not replace this gate.

Both workspace targets (`make test` and `make test-ci`) use Cargo's target
runner to split each selected test binary. Live inference always runs one
test at a time. Independent offline tests run concurrently (default: `nproc`),
alongside a separate serial process for shared offline fixtures. Only live
tests get the owned connection. Cargo still runs doctests and builds each
harness once. Use `TEST_THREADS=8` to limit offline workers, `TEST_THREADS=1`
to run each binary unsplit and serially, or `V=1` for full output (split
offline logs print when the binary finishes).

### Owned speech tests

Only the owned suite prepares speech models. Before running the selected tests,
it checks each needed registration once and downloads missing weights through
Lemonade into the app's XDG cache. It never installs a backend or uses an
external server for preparation.

| Fixture | Required ready backend | Behavioral check |
| --- | --- | --- |
| `whisper-v3-turbo-FLM` | FLM NPU | Direct, one-worker and two-worker transcription |
| `Whisper-Tiny` | whispercpp | Direct and factory transcription |
| `kokoro-v1` | Kokoro CPU | Direct and factory synthesis |

A missing compatible backend is reported as unsupported. On a ready backend,
missing registrations, offline cold caches, existing jobs for the model,
pull failures or unconfirmed downloads fail preparation. Check Lemonade
Downloads before retrying. Each fixture has a 15-minute preparation limit;
fresh inventory must confirm downloaded weights, not model residency.
Silence may return an empty JSON text string. Buffered Kokoro tests require
`ffmpeg` on PATH to decode MP3 or WAV and check for non-silent samples.

Run `RUST_TEST_NOCAPTURE=1 make test V=1` to see service successes and
skips separately. For focused work, `make test TEST_FILTER=whispercpp`
passes one literal substring to libtest and prepares only matching speech
fixtures. Repeat with the same XDG cache to check warm reuse. A filtered run
does not replace the full gate. Direct Cargo tests remain cached-only, even
in require mode. Neither desktop startup nor graph-only CI invokes preparation.
`make test-flm-preparation` checks all three fixtures offline without a server.

CI uses the graph-only path:

```bash
make test-ci
```

That target disables embedded provisioning and skips live Lemonade tests.
For focused offline checks, `make test-canvas` runs the graph-view library
and desktop canvas tests with cached dependencies. Use
`make fmt` to apply Rust formatting and `make help` to list the remaining
targets.

### Offline graph checkpoint and recovery drill

`make test-graph-checkpoint` exercises the [graph-only checkpoint](docs/graph-checkpoint.md)
in disposable directories. To take a checkpoint and restore a separate copy,
provide explicit paths (absolute paths recommended) and cached Cargo dependencies:

```bash
make graph-checkpoint ACTION=backup SOURCE_DIR=/path/to/world DEST_DIR=/backups/pre-change
make graph-checkpoint ACTION=restore SOURCE_DIR=/backups/pre-change DEST_DIR=/scratch/recovered
```

Use this checkout for v0.1.1 worlds. `restore` upgrades the copy; for rollback,
use `ACTION=restore-original` on the **pre-upgrade** checkpoint with a new
destination. All destinations **must not exist**, and their parents must exist
outside the source. No operation selects, modifies or activates a desktop profile.
See the [recovery contract](docs/graph-checkpoint.md) before using the result:
chat and dock state are **not** included.

### Lemonade pin review

```bash
make test-route-contract  # synthetic comparisons, also run by make test-ci
UFORGE_ROUTE_RUNTIME="$PWD/target/debug/lemonade" make check-lemonade-routes
```

Use cached Cargo dependencies and a staged or extracted Ubuntu x64 Embeddable
Lemonade directory. The second target verifies private copies of `lemond`,
`resources/defaults.json` and `resources/backend_versions.json`, starts the
isolated offline fixture with empty model storage, reads
[`GET /internal/routes`](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/api/internal.md#L856-L958)
once after readiness and retires the process tree. No external URL, developer
credentials, model calls or application startup are involved.

1. Run the owned check for the current pin. The
   [reviewed projection](crates/u-forge-core/src/test_helpers/route_contract/2026.50.10.json)
   doubles as an allowlist. It covers the method and prefix actually used,
   argument location, requiredness, support, forwarding, formats, consumed
   schema fragments and selected errors. `{}` or `null` means format only.
   Model options here are `recipe_options` on catalog and live rows plus
   `/load` arguments, not the unused per-model options endpoints.
2. Verify the candidate release archive against its published SHA-256. Change
   only the [fixture's `INPUTS`](crates/u-forge-core/src/lemonade/management/route_contract.rs)
   to the three file digests from that archive. Point `UFORGE_ROUTE_RUNTIME`
   at its extracted directory and repeat against the **unchanged** baseline.
   Do not change application trust pins to make the probe run. Unknown routes,
   optional arguments, extra response fields and ordering are not blockers.
   A consumed optional field disappearing **from the specification** still
   warrants review; that is different from one valid reply omitting it.
   A new required argument or change to a consumed fact names the adapter to
   review. Hold the upgrade until the caller is adapted or fallback verified.
3. Read intervening [release notes](https://github.com/lemonade-sdk/lemonade/releases)
   and the tagged API docs. Schemas do not establish effective defaults,
   authentication, profile replacement, terminal stream events or exact
   acknowledgement bodies. For example, [2026.50.10](https://github.com/lemonade-sdk/lemonade/releases/tag/v2026.50.10)
   changes `vllm.rocm_bin` configuration, which this adapter does not send.
   Run `make test` separately for integration behavior. A route match is not
   evidence of hardware eligibility, safe reuse or a successful model call.
4. On acceptance, update the projection by hand, rename it for the new pin and
   update `BASELINE` and the link above. Remove retired cases rather than
   accumulating historical snapshots. Recheck both targets; never save raw
   manifests, examples, settings or diagnostic bodies. Keep general upstream
   feedback separate from application changes.

**2026.50.10 compatibility review.** These are limits on what the probe can
prove, not extra permissions or runtime fallbacks:

| Tagged reference / gap | Application behavior to preserve | Retire this review exception when… |
|---|---|---|
| [Models and chat](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/api/openai.md): `min_p`, `presence_penalty`, `stream_options` absent from the argument list | Keep configured sampling and request usage; ordinary streams can omit usage. Tool choice is partial, not proof of a particular tool call. | Each name appears with compatible support and a wire test verifies the setting or usage. Move it from `undocumented_args` to `args`. |
| [Embeddings and audio](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/api/openai.md): embedding usage is optional and vectors allow strings; transcription file and speech voice support are partial | The typed embedding client needs numeric vectors and usage; reject malformed replies rather than writing vectors. Check WAV/JSON transcription and buffered speech separately. | The contract distinguishes the actual output encodings and required fields, and provider tests confirm them. |
| [Rerank](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/api/llamacpp.md): `top_n`, `return_documents` and document echo not specified | Correlate by index and score; document text is optional. Do not infer a result limit from the schema. | The argument/field is specified and a ranked fixture confirms its behavior, or the caller no longer uses it. |
| [Health and system-info](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/api/lemonade.md): opaque recipe options and device details; [config](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/api/internal.md) is an open object | Catalog `data[].id` is essential. Missing context size supplies no ceiling; download defaults false. Optional discovery failures give diagnostics, no invented device or loaded state, capacity one. Verify live options before reuse and owned `max_loaded_models` separately. | Schemas expose the nested keys and live tests confirm profile, device and capacity semantics. Add only those consumed keys. |
| [Load, unload and downloads](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/api/lemonade.md): status codes alone do not prove correlation or terminal state | Check split-key load authorization and exact named unload/404 replies. Missing progress stays unknown; never infer completion from a percentage or retry a running job. | Typed errors and terminal events cover these cases and owned tests verify the replacement. Keep stronger transport and identity checks. |

### Desktop CPU routing pilot proof

`make test-desktop-cpu-chat` runs the [desktop opt-in](docs/manual-routing-policy.md)
against checksum-verified cached artifacts, using private XDG directories and
no existing server. Set `UFORGE_CPU_ROUTER_DIR` and `UFORGE_CPU_BACKEND_DIR` to
extracted directories of the pinned releases below and `UFORGE_CPU_GGUF` to
that same cached chat GGUF. `UFORGE_CPU_TMPDIR` selects the scratch directory;
allow space for an independent GGUF copy. Use `CARGO_BUILD_JOBS=8` or fewer.
This target exercises the real desktop Settings click and chat send, keyword
search on a semantic-only profile, saved mode change and rollback, exact
retirement, and first-send refusal. It does not qualify embeddings, Rig or
accelerator routing, and does not replace the canonical `make test` gate.

### Desktop CPU embedding pilot proof

`make test-desktop-cpu-embedding` adds the independently requested
[standard lane](docs/native-cpu-embedding.md) to the private desktop proof.
Set the same three cached CPU routing inputs plus
`UFORGE_CPU_EMBEDDING_GGUF` to the pinned EmbeddingGemma Q8_0 GGUF below.
Use `CARGO_NET_OFFLINE=true` and `CARGO_BUILD_JOBS=8` or fewer. A loopback-only
network namespace with no accelerator devices is sufficient. For example,
when Bubblewrap is available, run the target with
`bwrap --unshare-net --bind / / --dev /dev --proc /proc -- make test-desktop-cpu-embedding`
and isolated scratch space here (no host permissions or device changes).

The target checks same-launch chat and embedding exclusion in both directions,
real 32+1 bulk dispatch, active mode deferral, no writes after cancellation,
exact-attempt retirement with snapshot cleanup despite a retained queue,
and GPUI startup indexing and FTS degradation. Offline fixtures check
first-send revocation, rejection of a queued tail, snapshot lifetime through
the last reader, and preservation if retirement is unconfirmed.
This is not the broader owned-runtime suite or a performance calibration.

### Staged desktop CPU search proof

`make test-desktop-cpu-search` uses the same cached chat inputs as
`make test-desktop-cpu-chat` with fresh XDG directories and no operator endpoint.
It calls the unwired desktop staging entry explicitly, checks that one FTS
result supplies the answer on the already active CPU owner, then verifies
ordinary direct chat and exact retirement. It does not activate a UI route or
qualify resident semantics. Use `CARGO_NET_OFFLINE=true` and at most eight
build jobs.

### Private owned CPU chat proof

`make test-owned-chat` runs the staged admission path in a disposable Linux
loopback `EmbeddedLemonade` runtime. It does not use or modify a running server
or download models/backends. Supply paths to three already-cached inputs:

- `UFORGE_CHAT_PROOF_ROUTER_ARCHIVE`: `lemonade-embeddable-2026.50.10-ubuntu-x64.tar.gz`
- `UFORGE_CHAT_PROOF_CPU_ARCHIVE`: `llama-b12973-bin-ubuntu-x64.tar.gz`
- `UFORGE_CHAT_PROOF_GGUF`: `gemma-4-E4B-it-Q4_K_M.gguf`, revision
  `bfc15c382204943c3a8fff0c750b94ae2364d7a3`

The target makes private copies of both archives, verifies the SHA-256 pins,
and only extracts those copies. It also reflinks and verifies the GGUF. Set
`UFORGE_CHAT_PROOF_TMPDIR` to a writable directory on the GGUF's filesystem if
the default XDG cache directory cannot reflink it. Use `CARGO_BUILD_JOBS=8`
(or fewer) to limit builds; Cargo runs offline and needs cached dependencies.
Run inside a loopback-only network namespace when available (for example,
`unshare -Urn sh -ec 'ip link set lo up; make test-owned-chat'`). The fixture
disables the backend watchdog so it cannot send probe traffic during the
drain observation, and pauses only its private llama-server child via a Linux
pidfd. It also proves one real model-emitted `search_hybrid` call, awaited FTS,
and a result-bearing continuation on the same private CPU child. This is an
opt-in wire proof, not native Rig or a replacement for `make test`.

### Staged native Rig search proof

`make test-native-rig-search` runs the agent suite offline, including real Rig
completion and tool dispatch through the admitted native transport against
loopback fixtures. `make test-owned-rig-search` separately runs the real
pinned Gemma CPU checkpoint in a private offline serving tree, with the same
`UFORGE_CPU_ROUTER_DIR`, `UFORGE_CPU_BACKEND_DIR`, `UFORGE_CPU_GGUF` and optional
scratch directory as the desktop CPU chat proof above. Use cached inputs and
`CARGO_BUILD_JOBS=8` or fewer; no operator endpoint is used. The live proof is
one required read-only search with keyword retrieval, then a framed answer
from the same serving tree. It does not qualify live semantic borrowing or
activate the staged route in the desktop.

### Private owned CPU embedding proof

`make test-owned-embedding` checks staged embedding admission with the same
cached router and CPU archives as the chat proof. Set:

- `UFORGE_EMBEDDING_PROOF_ROUTER_ARCHIVE`: Lemonade 2026.50.10 Ubuntu x64 archive
- `UFORGE_EMBEDDING_PROOF_CPU_ARCHIVE`: llama.cpp b12973 Ubuntu x64 CPU archive
- `UFORGE_EMBEDDING_PROOF_GGUF`: `embeddinggemma-300M-Q8_0.gguf`, revision
  `0f741b5a6585bd53aeb15cd1372c56f2a0f65e12`

The target verifies the cached inputs and runs an offline, disposable
loopback runtime. It checks load/probe, a cold user-search miss followed by
bulk reactivation and a 32+1 batch, and a superseded sweep that drains before
a replacement queue is served without writing vectors. It also tests listener,
credential, proxy and executing-artifact rejection. Set
`UFORGE_EMBEDDING_PROOF_TMPDIR` to choose the scratch filesystem, and
`CARGO_BUILD_JOBS=8` (or fewer) to bound the offline build. This proof does not
enable staged routing or replace `make test`.

### Live inference fabric baseline

`make inference-fabric-test` checks the measurement logic offline.
`make inference-fabric FABRIC_CONFIG=<experiment.toml>` runs the real embedding
backfill and chat/search overlap matrix against an owned local runtime. See the
[baseline protocol](docs/inference-fabric.md) for the isolated cache, exact
hardware and model pins, optional whole-system energy meter, and result schema.

## Build the AppImage

AppImage packaging additionally requires `desktop-file-utils` and `patchelf`:

```bash
sudo apt-get install --yes desktop-file-utils patchelf
make release
```

`make release` performs a locked optimized build, requires the pinned embedded
runtime, downloads the checksum-pinned `linuxdeploy` tool when it is not cached,
and writes these artifacts to `dist/`:

```text
u-forge-0.1.1-x86_64.AppImage
u-forge-0.1.1-x86_64.AppImage.sha256
```

Release automation may override the artifact version with a tag:

```bash
RELEASE_VERSION=v0.1.1 make release
```

The resulting AppImage contains the application, packaged defaults, and private
Lemonade runtime.

## Optional environment overrides

- `LEMONADE_URL` — explicit external Lemonade Server URL; suppresses the desktop's embedded launch.
- `LEMONADE_API_KEY` — inference API key override.
- `LEMONADE_ADMIN_API_KEY` — management API key override.
- `UFORGE_SKIP_EMBEDDED_LEMONADE=1` — skip private runtime provisioning.
- `UFORGE_LEMOND_PATH=/path/to/lemond` — development binary override.
- `RUST_LOG=info` — application log verbosity.

These are overrides, not setup requirements.
