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
The view drops a locally held `/system-info` observation after 30 seconds;
upstream also caches hardware detection without a detection timestamp. Fresh
HTTP reads therefore do not prove hardware hotplug has been observed.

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

Every claim emitted by this adapter covers the **whole serving host**, not a
second “unknown” pool alongside specific pools. The candidate set does not
narrow this claim, even for known distinct PCI cards, an explicitly configured
split, or a fully downloaded CPU route. This is the admission contract for a
future scheduler, not a claim that the existing queue has already adopted it.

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
