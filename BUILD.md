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

For a substantial change, run the canonical local checks:

```bash
make fmt-check
make check
make clippy
make test
```

`make test` builds the workspace, provisions one checksum-pinned embedded
Lemonade server for the complete serial suite, and tears down the owned process
tree afterward. It requires x86_64 GNU/Linux and
either network access or a cached copy of the pinned runtime. Keep the default
serial execution for the shared runtime; a focused Cargo test does not replace
this full gate after substantial code changes.

CI uses the graph-only path:

```bash
make test-ci
```

That target disables embedded provisioning and skips live Lemonade tests. Use
`make fmt` to apply Rust formatting and `make help` to list the remaining
targets.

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

### Private owned Vulkan chat proof (Strix Halo)

The staged core trust slice ([#160](https://github.com/th3raid0r/u-forge.ai/issues/160))
uses this exact cohort as a verification gate. Reusable checks verify pinned
cache artifacts, the exact loaded child and socket ownership. Only the test
harness verifies positive work on the exact chat exchange. There is no
reusable work candidate, routing capability or recovery receipt. Settings,
activation and defaults remain unchanged.

`make test-owned-vulkan-chat` qualifies one fixed x86-64 Linux laboratory
profile. It is test-only: it cannot activate an application route, override a
pin, or establish performance, energy, or multi-device eligibility. It uses
only explicitly supplied cached files:

- `UFORGE_VULKAN_PROOF_ROUTER_ARCHIVE`: `lemonade-embeddable-2026.50.10-ubuntu-x64.tar.gz`
- `UFORGE_VULKAN_PROOF_BACKEND_ARCHIVE`: `llama-b12973-bin-ubuntu-vulkan-x64.tar.gz`
- `UFORGE_VULKAN_PROOF_GGUF`: `gemma-4-E4B-it-Q4_K_M.gguf`, revision
  `bfc15c382204943c3a8fff0c750b94ae2364d7a3`

The target checks the archived Lemonade manifest and hashes private copies
before use. It requires cached Cargo dependencies, GNU coreutils, `jq`, `ip`,
and unprivileged user/network/PID namespaces; it starts its own loopback-only
network and never uses the operator runtime. Set `UFORGE_VULKAN_PROOF_TMPDIR`
to a writable directory on the GGUF's filesystem if needed for reflinks, and
use `CARGO_BUILD_JOBS=8` or fewer. No installation or device permission changes
are part of the proof.

This cohort requires RADV Strix Halo (`Vulkan0`, PCI `0000:c3:00.0`,
`/dev/dri/renderD128`) and unprivileged AMD per-client compute `fdinfo`. It
checks the spawned router and accepted client/child sockets, the mapped
Vulkan archive members, host Vulkan loader/ICD and exact staged GGUF. With
one slot at 2048 tokens, it requires 43/43 layers offloaded and increased
compute time on the same render descriptor **after** streamed text has
begun, sampled again once the same framed response reaches its validated
terminal. The harness owns the fresh socket, request, samples and terminal
in one armed attempt; a second established caller socket invalidates the
sample. It pauses the bound child, verifies logical cancel cannot admit a
contender before the same framed stream drains, and checks that both process
handles exit and both listeners close before a replacement completes the
same profile. Another run abandons an active body before terminal and checks
that competing admission fails closed until exact tree retirement. The `/load`
and chat POST use separate possibly-sent attempts under the **same**
server-exclusive reservation. A missing observation fails the test, rather
than qualifying from device inventory or falling back to another model.
`make test-owned-vulkan-fixtures` checks rejection paths without hardware,
including an unrelated accepted socket and an abandoned exchange followed
by later compute and a different exchange's terminal.
These proofs do not replace `make test`.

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
