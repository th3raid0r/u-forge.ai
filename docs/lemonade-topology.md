# Lemonade physical topology and routing evidence

`LemonadeServerCatalog::topology()` is a read-only view of the same `/models`,
`/system-info`, and `/health` reads used for model discovery. Recheck by
rediscovering against the same connection. An external URL (even loopback)
uses the serving runtime's evidence, never the client's PCI, RAM, or device
inventory. The endpoint scopes IDs for the lifetime of a serving connection;
URLs are not host fingerprints and different URLs do not prove different
hosts. This view does not change scheduling, load options, vector-space
identity, or graph-only operation.

| Evidence | What it can establish | What it cannot establish |
| --- | --- | --- |
| Catalog model, capability label, `downloaded` | A listed model, advertised operation, and reported cached weights | Installed engine, successful activation, or vector-space compatibility |
| `/system-info` backend state and `devices` | Installed vs installable/unavailable engine and supported **device classes** | Assignment to a particular adapter, instance, or dedicated pool |
| `/system-info` device records | Candidate host-memory and discrete-VRAM domains when explicit IDs and memory type are present | Placement of weights, KV cache, scratch buffers, CPU offload, or staging during load |
| `/health` resident model and recipe options | A point-in-time name-scoped resident profile and configured per-type slot limit | A durable lease, placement trace, selectable inference instance, or concurrent bandwidth |

For FLM chat, compare the **same chat model** on each server. Check its
`chat` label and `downloaded` flag in `/models?show_all=true`, then the
`flm:npu` backend and available `amd_npu` device in `/system-info`. A private
runtime and an external server may see different weights. Neither an installed
engine nor a successful FLM embedding proves that chat weights are present.
If inventory is incomplete, refresh it before diagnosing missing hardware.
Only a successful load and chat request verify inference on that server.

CPU, explicitly integrated AMD GPU, XDNA, and Apple Silicon Metal map to the
same host-RAM fabric. A reported discrete adapter with a PCI bus ID or vendor
UUID can identify a *candidate* VRAM fabric. ROCm and Vulkan read the same
adapter inventory and cannot manufacture separate fabrics. Names, ordinal
positions, reported memory sizes and free bytes are not physical identity.
Device eligibility expires 30 seconds after discovery begins. This is not a
polling interval or a connection timeout. Settings keeps file identities and
download controls visible; a download checks the selected artifacts against
fresh discovery before pulling. A failed catalog read or an unexpectedly
empty inventory gets one read-only confirmation, never a replay of a send,
install or pull. A newer observation with identical routing inputs does not
cancel a queued turn. Upstream caches hardware detection without a detection
timestamp, so fresh HTTP reads do not prove hardware hotplug was observed.

`assess(model, capability, backend)` returns typed reasons for catalog-level
eligibility for **serial** use, plus the execution target and estimated union
of possible fabrics. `update_available` reports an existing installation;
Setup does not request a backend update for it. `update_required` blocks
readiness until the operator provisions the backend in Setup. Automatic llama.cpp
GPU selection still requires `installed`: a cold load can upgrade an existing
backend under Lemonade's `latest` policy even without an explicit install
request. Topology eligibility is not a guarantee that activation has no side
effects. A matching accelerator class alone yields class-only evidence, not
a confirmed adapter match; `amd_igpu` requires an explicitly integrated GPU.
Gufo and Loom apply their narrower shared chat hardware rules. An accelerator
estimate also includes host RAM for possible offload or staging.
`Qwen4-35B-A3B-Gufo` is the preferred Performance chat model on the maintainer's
system: u-forge requires a supported AMD GPU
**and** XDNA for Gufo. FLM installation is irrelevant to that requirement.
Gufo is still grouped under GPU in the legacy chat picker. On unified hardware
the two device requirements map to one host fabric. This rule is the maintainer's
route contract ([#109 decision](https://github.com/th3raid0r/u-forge.ai/issues/109#issuecomment-7664700831)),
not evidence of measured NPU activity or a claim that Lemonade reports it:
upstream's Gufo descriptor advertises only `amd_gpu` (`gfx1151`), with a GPU
device class.

Catalog claims cover the **whole serving host**, not a second “unknown”
pool alongside specific pools. Only a fresh resident binding can narrow one.

## Binding an operator deployment (#277)

On a server you administer, register two **direct local models**, e.g.
`gemma-cpu` and `gemma-gpu`, via Lemonade's user-model setup. Give both the
`embeddings` label, recipe `llamacpp` and the exact
`ggml-org/embeddinggemma-300M-GGUF:Q8_0` checkpoint, using the standard
2048-token preprocessing and default pooling. Check the two
`/models/user.<name>` rows independently. A routing alias to the first row is
not the second registration. Alternatively use one such GGUF registration
plus downloaded `embed-gemma-300m-FLM` (`embed-gemma:300m`) on a supported
NPU. A matching width alone never qualifies. The operator must provision
enough embedding slots for both; u-forge neither creates these registrations
nor changes server limits. The pinned FLM engine has one slot per type.

Pass the qualified IDs as exact `SelectedModel` inputs with explicit CPU and
e.g. Vulkan backends. `ModelLoadOptions::llamacpp_device` optionally selects
a supported adapter at load (e.g. `Vulkan0`); the backend and selector must
match effective health. These options do not appear in inference bodies.
Do not send llama.cpp flags to FLM or Loom. Normal load permissions still
apply, including the admin requirement for engine arguments on split-key
servers. Replacement of a backend on one registration waits for drain,
uses the router's explicit `/load` replacement and verifies live health.
A scheduling handoff does not cause replacement.

For a deployment with **authoritative live placement evidence**, attach a
`topology::PlacementProbe` to the connection before constructing providers.
The probe is a trusted serving-host integration, not an inference request
field. It must correlate the registration and health row with the current
worker (a restart on the same port changes its incarnation), confirm the
recipe's device support, and report all material traffic. Use one stable
incarnation namespace across registrations, canonical PCI BDFs for
dedicated memory, and `HostRam` for unified memory. Report host staging
and partial offload even when weights are in VRAM. Gufo needs GPU **and**
XDNA evidence; a supported independent NPU needs positive dedicated-memory
evidence, not just a card name. Return `None` on missing or stale evidence.
The stock pinned API has no such complete report; without an adapter the
normal default is exclusive, including on a machine with discrete cards.

After primary activation, `LemonadeProvider::activate_companion` checks
lane identity, distinct registration and spare residency under the existing
owner. It returns a second provider only after both live claims are disjoint.
`resident_claim()` is a scheduling hint, not permission to dispatch. Ordinary
embedding and coordinated chat reobserve live profiles and placement after
admission. An eviction, rediscovery, changed profile or worker invalidates
a pending narrow grant. Retry through admission; do not load under that
grant. A lost secondary cannot evict the primary to restore itself. This
does not guarantee exclusion of other clients.

Standard startup passes `RetrievalPlan::standard_companion` into
`InferenceQueueBuilder::with_standard_companion`. The selector requires
the same logical model and registered space, eligible downloaded routes,
no exact pin and at least two advertised slots. This is not activation.
The legacy standard device setting authorizes **one** llama.cpp device
class, so its automatic pair is llama.cpp plus enabled FLM. Two custom
llama.cpp registrations require an integration explicitly authorizing and
supplying both exact choices; the legacy setting does not grant that.

Only a second batch of real work triggers a companion attempt. Its optional
activation tries the ordinary bulk grant once rather than waiting behind a
stream that could run alongside the primary. If busy, retry at a later window;
if unavailable, continue serially. After successful activation, recheck both
claims at each paired boundary. Search and single requests stay on the
primary. See [bulk producer demand](fabric-admission.md#bulk-producer-demand-112).

## Recipes and device selection

In our setup, each backend has one active recipe (model profile) at a time.
llama.cpp chooses the device when it loads the recipe. Moving a GGUF from
CPU to GPU or back requires a full unload and reload, not a per-request
switch.

There are two ways to get multiple instances today:

- Run the same model or sufficiently similar models on distinct backends.
- Duplicate an existing recipe as a custom user recipe with a distinct alias.

On a shared server, **both approaches require distinct canonical model
names** so requests can address each instance separately. Loading the same
canonical name on another device replaces the resident profile. Distinct
names do not establish an identical embedding space, provide capacity to
keep both instances loaded, prove physical independence, or guarantee
parallel execution.

## Verified source: pinned Lemonade 2026.50.10

The superseded #109 version was 2026.48.3. The current stable release is
[v2026.50.10](https://github.com/lemonade-sdk/lemonade/releases/tag/v2026.50.10),
tag commit `25e9884683b17591bf9c3c55cecde5b3dab16adc`. The Ubuntu x64
embeddable archive matches the upstream release asset SHA-256 in
[`packaging/lemonade-embeddable.sha256`](../packaging/lemonade-embeddable.sha256).
The staged binary reports `2026.50.10`; staging only appends `reasoning` on eight
Gemma 4 GGUF entries and keeps the upstream backend manifest byte-for-byte.
The baseline configuration tracks the new control-plane pin; its CPU/Vulkan
backend build remains `b12973`. No performance baseline was rerun here.

- [System-info schema](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/routes/lemonade/system/system_info.cpp#L177-L185)
  exposes AMD `integrated`, optional PCI ID, HIP index and UUID, and NVIDIA
  inventory with optional UUID. [Inventory creation and caching](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/system_info.cpp#L4152-L4221)
  caches the hardware dictionary independently of recipe checks. Matching
  backend devices are class-level, not a cross-API device-index map.
- [Load route](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/routes/lemonade/load/load.cpp#L181-L216)
  consumes recipe options, including `llamacpp_device` (a selector such as
  `Vulkan0` or `ROCm<hip_index>`, not a generic physical ID). The
  [llama.cpp launcher](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/backends/llamacpp/llamacpp_server.cpp#L437-L461)
  forwards `--device` and resolves CUDA UUIDs via the visible-device list;
  upstream has [UUID selection tests](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/test/cpp/test_gpu_memory_selection.cpp#L69-L96).
  This is load-time device selection, not a prediction of all memory traffic.
  u-forge does not add this option to its load requests in this change.
- The [router load path](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/router.cpp#L1093-L1137)
  finds a resident by canonical model name; changing resolved options can
  evict and replace it, not create a second independently addressable copy.
  [Embedding routing](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/router.cpp#L1814-L1853)
  and [stream routing](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/router.cpp#L1921-L1962)
  select by request `model`. The internal instance ID is used for watchdog
  recovery, not a public request selector. u-forge embeddings also send a
  model name. `backend_url` in health is a process diagnostic, not an
  application routing contract across eviction, restarts, or a remote URL.
  Distinct registrations can point to the same checkpoint (as in the baseline
  harness), but they must resolve to distinct canonical names and still do not
  prove stable placement or physical independence.
- [Health serialization](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/router.cpp#L1603-L1691)
  reports live backend entries, coarse device class, options, busy/streaming
  status and per-type limits. The [router's capacity path](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/router.cpp#L351-L416)
  counts live processes in residency pools and may evict an unpinned LRU
  occupant or refuse a full pinned pool. Capacity does not guarantee per-card
  placement or protection against another client. The owned default of one
  standard slot per type cannot hold two distinct standard embedding models;
  raising it would not make two same-name instances selectable.

## Observed versus unmeasured

After staging the checksum-verified embedded pin, read-only GETs against an
already-running compatible host returned `2026.50.10`, CPU + integrated AMD
`gfx1151` + XDNA2, installed `gufo:rocm` with `devices: ["amd_gpu"]`, and
`Qwen4-35B-A3B-Gufo` downloaded. Health advertised three embedding and three
LLM slots but no resident models at the sample. No configuration, model
load, or eviction was requested on that server. The inventory shape is
represented in reduced test fixtures; IDs in fixtures are not request
selectors. The host reading does not demonstrate simultaneous residency or
an eviction. Same-name replacement and capacity semantics are verified in
pinned source, not claimed as live multi-device measurements.

APU + dGPU, two identical discrete adapters, Apple Metal, alternate backend
APIs, mixed/offloaded placement, missing/stale inventory, and external scope
are covered by deterministic fixtures, not by physical hardware throughput
measurements. Before allowing parallel dispatch, verify per-instance
activation **and** routing through the supported entry point, real placement
including host work, residency under pressure, and independent-device
concurrency on the actual hardware. Until then, retain the exclusive claim.
