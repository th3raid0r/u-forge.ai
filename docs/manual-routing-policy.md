# Manual inference routing

## Ordinary chat

[File → Backend Settings…](../README.md#choose-a-chat-model) uses the [#114]
resolver for ordinary Assistant startup, including tools. **Performance** is
the default. To select **Power saver** outside the desktop, close the app
and edit `$XDG_CONFIG_HOME/u-forge/u-forge.toml` (default
`~/.config/u-forge/u-forge.toml`):

```toml
[chat]
routing_preference = "power_saver" # or "performance"
preferred_device = "auto"
```

This example is for a legacy flat file. After the first Backend Save,
change `[backend].active` instead. Never add a third flat copy of the
[paired fields](../ARCHITECTURE.md#backend-profile-file).
The **top-level** `manual_routing_preference`
is a separate isolated CPU pilot and still takes precedence.

- **Mode vs pin.** A mode ranks eligible profiles at startup and on Save, not on
  every turn. A profile’s chat pin filters eligible registrations; it grants
  no device or remote permission. Only an explicit GPU override permits GPU
  use in Power saver. That mode prioritizes battery life: absent a suitable
  NPU, ordinary chat uses CPU even when a discrete GPU is available.
  **Use Auto** clears this profile’s chat default. Release legacy registrations and
  device constraints separately. Switching modes restores each draft,
  including Vendor/Vulkan.
- **Assistant switching.** Check up to six chat models in Backend Settings
  and **Save**. Click the Assistant model name to save a ready favorite as
  the default or choose **Auto**. Both require a runnable route under the
  current constraints. Finish active turns and queued sends, wait for profile
  changes and save or discard Backend Settings drafts first. Change remote
  selections in Settings. An explicitly empty lineup opens Settings instead;
  it does not release a legacy pin.
- **Availability vs readiness.** You can select a registration before its
  weights are cached; only downloaded models with confirmed device and
  backend evidence qualify for activation. Refresh expired inventory before saving a
  new selection. With no eligible route, existing manual profiles leave chat
  unavailable, without falling through to an unrestricted picker. Choose a
  compatible model or click **Download** beside the exact registration.
  Backend Settings distinguishes the catalog choice from the model you
  consent to provision. It won't provision
  a substitute for a missing pin. Recheck expired choices before saving.
  Setup checks ID, recipe, checkpoint, named artifacts and origin again
  after discovery, even when a different fallback can run. Downloading a
  model does not prove it can run. A slow retrieval startup does not expire
  the Assistant selection made at discovery, but a newer catalog can revoke
  it. Lemonade checks the load profile on actual use.
- **FLM chat fallback.** Check the reason in Backend Settings. On the serving
  Lemonade instance, confirm XDNA in system-info, install or update the FLM
  backend if needed, and download the requested **chat** model. An FLM
  embedding download does not satisfy a chat pin. Refresh choices afterward.
  Auto can use an eligible CPU; an exact NPU pin cannot switch to CPU.
- **Save boundary.** Saving a profile change in Backend Settings blocks new
  sends and retries. An accepted turn (including tools and resume) and the
  current indexing batch finish first. The newest saved profile is checked against fresh
  discovery. Keyword search stays available. If the previous request's end
  is uncertain, serving remains fenced; changing profiles cannot clear it.
  Conflicts leave the draft open without affecting running work.
- **Install components** (expert controls under Engines). Save your edits
  first. Manual installation checks the selected chat model and Auto
  components without substituting defaults for explicit retrieval choices.
  It hands off to fresh discovery in the running session, without starting
  a second automatic install. External installation requires confirmation.
  Saving a managed model limit applies it after active work drains; u-forge
  does not change external server limits. Storage and agent prompt/budget
  settings are separate from this handoff.
- **Scope.** One profile applies to direct chat, Rig, indexing, retrieval and
  reranking. Tools require model support. Speech is independent.

## Ordinary indexing and retrieval

Existing chat modes now govern retrieval, too. Older `chat.route_retrieval`
flags, including `false`, have no effect and disappear on the next Settings
save. Missing mode means Performance. Device constraints, model pins and
explicit disables remain in effect. A mode change does not reset vectors.

- **Automatic placement is a setting, not a device.** Fresh standard and
  reranking lanes use `llamacpp_device = "auto"`. Performance considers
  eligible GPU, then enabled NPU, then CPU; Power saver considers enabled
  NPU, then CPU, without requesting a GPU backend. Only standard embeddings
  currently support NPU. Both provisioning and activation filter by the
  selected logical model before ranking. Lemonade receives a concrete
  llama.cpp backend, never `auto`. Saving or switching power profiles does
  not freeze that resolution. Previously saved `cpu`, `gpu` and `disabled`
  values remain constraints, even if they match an older factory default.
- **Device restrictions come first.** Exact selections override the seeded
  llama.cpp device for their own lane. No CPU ↔ GPU substitution for a pin.
  Disabled lanes stay disabled; a chat pin is not a retrieval pin. Vendor/Vulkan still
  selects the GPU runtime. Existing dispatch weights are retained for
  compatibility, not interpreted as user intent. Discovery leaves edited
  hardware tables intact even when first-run initialization was interrupted.
  Setup does not require unsupported or deferred
  embedding downloads. World import and FTS do not wait for these queues.
- **A model name is not a vector space.** [Standard EmbedGemma](embedding-attestation.md)
  shares a typed service space across eligible FLM/NPU and Q8_0 llama.cpp
  GPU/CPU profiles on managed or user-selected loopback Lemonade. Performance
  Auto prefers GPU, then NPU; Power saver Auto prefers NPU and defers GPU. The configured
  CPU path remains eligible. One standard candidate is probed. A compatible
  switch fills gaps rather than rebuilding. A typed pre-policy CPU profile
  with opaque input limits gets a transactional replacement; unidentified
  vectors and unrelated spaces stay untouched. The staged native protocol
  still requires the owned Linux CPU profile.
- **HQ and reranking.** Power saver Auto defers GPU-only work. An eligible
  exact HQ GPU choice permits both HQ writes and queries. An exact GPU
  reranker permits only reranking; it does not prove embedding compatibility.
  An enabled HQ lane waits for a verified standard lane, its own supported
  profile and successful activation. Keep HQ enabled to fill only missing
  coverage when a compatible route becomes available. No mode raises the
  residency limit or establishes independent execution slots.
- **After activation**, see **Backend Settings** for the
  session selection, exclusions and deferred HQ coverage at activation.
  Registration is not a guarantee that a future request will run. Best Match
  retains keyword hits even at the semantic-only slider endpoint if the
  selected lanes produce no hits. Words remains available without a service.
  An explicit Meaning-only query still requires a compatible lane.

Mode selection is not a hardware benchmark.
Runtime admission, profile reuse and capacity remain service-boundary work;
the selector is not a scheduler.

## Resolver boundary

`u_forge_core::routing_policy::resolve_route` receives eligible targets for
one operation, not a list of available devices. The caller must apply
configuration disables and check the model, runtime eligibility, and, for
embedding, the lane's evidenced space before passing candidates. Present but
ineligible hardware is indistinguishable from absent hardware at this boundary;
underlying exclusion reasons remain with the eligibility caller for diagnostics.
The resolver uses the caller-supplied execution class, not model suffixes, API
labels, legacy weights, or fabric IDs. The result is a preference, not a grant
of admission, per-device binding, or permission to load a model.

| Eligible ordinary targets | Performance | Power saver |
| --- | --- | --- |
| CPU, GPU, NPU | GPU | NPU |
| CPU, GPU | GPU | CPU |
| CPU, NPU | NPU | NPU |
| CPU | CPU | CPU |

An exact choice constrains **both** the model and device. If either is
unavailable, keep the saved choice and return no route until it recovers or
is changed. A device-only restriction is not consent to use GPU in Saver.
Stable target IDs break ties within an automatic rank; CPU-only is a normal
compatible route. Selection does not establish readiness or activation.

### Logical selection and capacity

`make test-model-policy` runs the offline resolver and recording-service
fixtures skipped by `make test-ci`. It does not require an accelerator.

`ChatProfiles::from_catalog` reads `AppConfig::chat_picker()` for the active
lineup, pin and per-row backend constraints. Ready favorites precede other
models, subject to device policy and capacity. Without a runnable inventory,
managed setup can rank its single eligible acquisition by that order. Empty
or wholly unavailable lists retain ordinary recommendation fallback. Project the active backend again after a mode switch;
do not save the resulting registration as a pin.
`ChatProfiles::for_logical(catalog, config, model, lineup, require_tools)` uses
that same resolver with borrowed [logical IDs](logical-catalog.md). A model
filters both ready and acquisition candidates, including compatible local
registrations with another name. Missing is not Auto. Requiring tools excludes
chat-only rows. A lineup, like the legacy lineup, is ordered preference among
**ready** choices on the winning device, not permission to install a new engine.
`None` does not cancel a legacy exact device/registration constraint. A portable
ID never creates one, grants a Saver exception or authorizes remote access.

`choices()` is an inventory, including inactive devices, not a dispatch list.
Use `resolve` for ready selection and `configured_target` for the predicted
managed operation. `preview` distinguishes those states. The selected profile
retains logical and wire identities, class, recipe, backend and `fit`;
`insufficient_capacity()` identifies excluded registrations and classes.
`selected_model` rechecks fresh inventory, backend, checkpoint, load options
and tool evidence. Rediscover and resolve again after management, changed
settings or stale discovery. Never walk the inventory on load failure: a load
refusal is an activation error, not evidence for another download or an
invitation to retry. Runtime health and admission remain separate authorities.

In Performance, rank GPU candidates with estimated fit ahead of uncertain
ones. Prefer Qwen4-35B-A3B, then gemma-4-E4B-it among those defaults. Vendor
prefers supported Gufo for Qwen and Loom for Gemma on AMD, and llama.cpp CUDA
on NVIDIA. It permits llama.cpp Vulkan fallback. Vulkan prefers the explicit
Vulkan implementation over AMD recipes and never selects CUDA/ROCm for
llama.cpp. Fixed recipes use their own options, not llama.cpp backend flags.
An oversized selected model can still use a fitting CPU implementation of
**that model**, with explicit `cpu`, unless the saved device forbids it.
Power saver does not test-load or warm a GPU to compare alternatives.

[Fit](../crates/u-forge-core/src/lemonade/selector/fit.rs) is a screening
estimate, not a free-memory reading. Compare the larger of the artifact
size and reported minimum residency against 90% of capacity (non-chat
reserves an additional 1 GiB alongside the artifact). For chat, 1 GiB
scratch and 1 GiB per 4096 tokens are **ranking allowances only**. If only
these allowances exceed the budget, fit is `Unknown`, not `Insufficient`.
A better-supported fit can win Auto, but the route remains eligible.
Actual KV depends on attention layers, head dimensions, cache precision
and the engine's allocation strategy. For example, [Gufo's Qwen4 layout](https://github.com/gufo-org/gufo/blob/v0.40.0/src/models/qwen4_35b_a3b/kernels/rocm/executor.cpp#L2053-L2107)
uses fixed recurrent state and half-precision K/V rows for attention layers,
plus index and optional draft state. Catalog size alone cannot predict it.

Use the requested positive `ctx_size` (except for Loom,
which owns its context), then a distinct positive `context_length`, then a
positive `recipe_options.ctx_size`. Cap the estimate at the model ceiling.
[Lemonade's models response](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/services/model_json.cpp#L31-L55)
can report `max_context_window` as `context_length` before any load. Equality
alone does not establish an allocation. With no stronger evidence, estimate
8192 tokens, not the entire window. This allowance is not sent to the server:
[Lemonade resolves automatic context at load](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/include/lemon/auto_tune.h#L527-L604)
and actual memory use may differ.
Treat reported GB as GiB for this heuristic. CPU, XDNA and known shared-memory
GPUs use host capacity. On integrated AMD GPUs, a positive `virtual_mem_gb`
(Linux GTT) also bounds accessible host memory. A small aperture can exclude
a route, but a large one cannot establish missing host capacity. Discrete
GPUs use their own VRAM only, even if GTT is reported. Never sum budgets
or assume the largest adapter is addressable. Missing capacity or artifact
size stays `Unknown` (a known minimum can still exclude a route). An unknown
route remains usable if nothing better is known. Stale device evidence is
not usable. No GPU residency, throughput, or battery measurement is implied.

`RetrievalPlan::for_logical` and `for_logical_repair` accept `LogicalRetrieval`
with optional `standard`, `high_quality` and `reranking` IDs. They filter
before slot deduplication and keep device, exact selection, lane, stored-space
and live attestation checks. Ordinary `for_startup` and `for_repair` use the
projected `logical_standard`, `logical_high_quality` and `logical_reranking`.
Repair may relax the stored-space check, not the logical identity. The
explicit-input APIs remain available for previews.

Desktop startup and live handoff use these projected inputs. Managed
retrieval preflight uses `configured_registration` for a selected lane,
without persisting the predicted device. Missing or conflicting pins never
trigger bootstrap downloads. On Save the active mode and shared choices
participate in the drain decision; a lineup-only edit can change Auto.
The prediction is distinct from the Assistant profile and from confirmed
retrieval activation. No change to companion admission (#112).

Unpinned Auto chat in Performance prefers `Qwen4-35B-A3B-Gufo` only when an
eligible target is classified as combined GPU + XDNA. Both a supported AMD GPU
and XDNA must be available; FLM is not a prerequisite. Gufo in Saver needs
an exact GPU choice. The [topology adapter] still owns the placement evidence and
conservative server-exclusive claim. Do not promote the combined class to an
independent fabric or change the claim based on this preference.

Saver Auto has no route when all eligible targets use a GPU. An otherwise
honored model-only pin or device preference pointing only to GPU work also
returns a distinct deferred reason, rather than treating a saved preference
as authorization to wake a GPU or silently changing the pin. HQ background
writes and foreground query embeddings are distinct roles in the result. A
deferred result leaves vector identity and stored coverage alone; it is not
an indexing failure and does not request a rebuild or model substitution.
Ordinary compatible CPU work must continue when no eligible NPU exists.

## Desktop opt-in and rollback

**Separate native CPU pilot only.** The first-send gate below does not
switch ordinary chat profiles.

The supported profile is x86-64 Linux, with a regular XDG `u-forge.toml` and
one exact local chat model. Close the app first. Add the top-level mode before
any table headers and edit the existing `[chat]` and `[chat.cpu]` tables:

```toml
manual_routing_preference = "performance" # or "power_saver"

[chat]
preferred_device = "cpu"
reasoning_control = "request" # default; reload-based reasoning is not supported

[chat.cpu]
model = "Gemma-4-E4B-it-GGUF"
```

Use only if choosing this CPU pin and device is intentional; do not change
other profiles to match the pilot. Existing settings and pins on other devices
are not migrated, overridden, or used to select a substitute. The verified
load options are context 2048, ubatch 128, `--threads 4 --parallel 1` and no
custom batch size. Conflicting load options, unsupported platforms, an
explicit `LEMONADE_URL`, missing inputs or failed activation leave the pilot
unavailable without contacting or falling back to the ordinary runtime.

Supply **already cached** inputs in `$XDG_CACHE_HOME/u-forge/cpu-routing-inputs`
(fallback `~/.cache/u-forge/cpu-routing-inputs`):

| Relative entry | Input |
| --- | --- |
| `lemond`, `resources/defaults.json`, `resources/backend_versions.json` | Unmodified Lemonade 2026.50.10 Linux Ubuntu x64 embeddable release files |
| `cpu/` | Extracted llama.cpp b12973 Ubuntu x64 CPU release |
| `gemma-4-E4B-it-Q4_K_M.gguf` | Text weights, `unsloth/gemma-4-E4B-it-GGUF` revision `bfc15c382204943c3a8fff0c750b94ae2364d7a3` |

Inputs are read-only sources. Startup copies and verifies only the required
files in a fresh private directory, constructs its own offline config/catalog
without downloads or shared credentials, and attests the owned listener and
native child. It does not borrow the packaged runtime, ordinary cache or
existing host service. No visual projector or raw endpoint is part of this
session. A separate [standard embedding opt-in](native-cpu-embedding.md) is
the only way to add a second model.

The live **Inference routing** selector is exposed only after admitted
activation. It shows requested and effective modes and reports previous/draining
policy, unavailable or unconfirmed state, and save errors. Both modes select
the same exact CPU profile in this cohort. A change revokes a preparation that
has not sent, then waits for trusted drain and for any optional standard-lane
bulk producer to finish atomic publication or abandon it. Changes coalesce to
the latest request. The owner stages only this TOML key and revalidates the
router immediately before the atomic replacement. Evidence lost before that check
leaves the profile alone. If rename commits but the router is lost by the
post-save check, Settings reports the saved mode for restart without making
it effective for the current session. A file-save rejection leaves the
incumbent policy available only if the router evidence is still valid.

u-forge profile writers take an advisory lock on the same `u-forge.toml.lock`
sidecar before reading and replacing `u-forge.toml`; the lock file stays in
place across writes. A busy sidecar rejects the routing save immediately;
retry the mode change when the other writer is done. Requests and retirement do
not wait for staging, and a request superseded or detached by the final check
is not renamed. The writer compares the observed contents with its session
snapshot again after staging the replacement. This is not a filesystem
compare-and-swap: editors or older binaries that ignore the lock can still
write between the final comparison and rename. Close the app before manually
editing the profile; do not delete the sidecar while writers might be using it.

To leave the pilot, close the app and remove the top-level
`manual_routing_preference` from TOML. The next launch uses ordinary routing
with the saved chat preference, or Performance if omitted.

### Handoff to the admitted consumer

1. Keep one [`RoutingActivation`][desktop gate] above the serving generations
   for the operation. Establish #112/#113 admission for the operation and its
   competing paths before exposing a live switch. The policy gate does not acquire
   a fabric claim or certify drain. Do not create a second controller to bypass
   a blocked gate, or attach controls based on catalog or runtime presence.
2. Initialize Legacy with `settle`. When `RoutingControl::changes()` reports
   `Pending`, settle from a current in-memory snapshot filtered by saved
   restrictions, runtime evidence and, for embeddings, compatible vector
   space. Use unique keys for exact dispatch profiles, not picker groups. Bind
   both the snapshot and the actual adapter to a non-reused `ProfileGeneration`.
   Invalidate under this gate **before** replacing that generation or making
   changed restrictions/eligibility visible to dispatch; settle only with
   current evidence, not the cached result of a superseded discovery. Do not
   probe, load, read SQLite, or reenter the gate inside `settle`.
3. Call `try_prepare` on consumption, not enqueue, for every entry point and
   every new batch, stream, or retry. In Legacy, supply the fixed choice from
   the existing selector or mark the scope `PerDispatch`. For generic
   embeddings, the consuming worker supplies its exact ID; the gate accepts
   that ID only if still eligible. In manual modes use only
   the exact returned route. On no route, deferral, or missing Legacy choice,
   block or use the existing typed degradation path (e.g. skip semantic search
   and keep FTS), never bypass the gate.
4. Follow the adapter ordering below. A `PreparedRoute` is revocable, including
   across a mode change that returns to the incumbent. It reserves no fabric
   by itself and can be dropped without fencing. `PossiblySentRoute` belongs to
   the admitted task, not the logical result or UI task. Confirm completion
   only on trusted quiescence of the whole operation; otherwise its drop
   fences this gate. This cannot clear or replace a real transport fence. No
   automatic gate reset is provided; integration needs exact-attempt recovery.
   For a waiting consumer, subscribe once to `changes()`, mark the current
   watch value seen and release the borrow **before** inspecting the gate or
   trying to prepare. Then wait on `changed()` only if blocked and recheck in
   a loop. Release (including ordinary completion and coalescence back to the
   incumbent) sends a new watch version even if the presentation is unchanged.
5. Only once the above is true, attach Settings to the actual serving owner.
   The CPU pilot exposes status and a typed request method, not a setter that
   bypasses persistence. The owner outlives Settings and retirement detaches
   it. Do not expand one operation's selector to imply app-wide routing.
   A future shared selector must switch all of its scopes safely.

### First possibly-sent boundary for the staged adapter

- Map the tentative exact route to the concrete adapter/profile. In staged
  direct chat, wait for the [profile guard and actual exclusive
  admission][staged direct chat] in that order. In the owned driver, finish
  read-only eligibility/profile/space checks and wait for any known local
  first-send barrier. Read-only evidence probes such as health are not
  activation or inference; stage their observations without mutating the
  runtime or publishing route-specific residency during preparation.
- At the first [transport handoff], after the cancellation dispatch permit and
  receiver-open check, call `PreparedRoute::first_handoff` with the actual
  admitted profile ID and generation (not values copied from the preparation).
  Put the synchronous `attempt.begin_dispatch()` inside its `arm` closure.
  Under one short policy lock this checks the still-current policy claim and
  profile generation, then arms and marks possibly sent. No `.await`, runtime
  state write, or dispatch factory under this lock. The lock order at the seam
  is cancellation permit → policy gate → fabric arm, never the reverse.
- If the check or arm fails, release the unused reservation and any profile
  guard before retrying or waiting on policy. Do not call the factory, poll
  an opaque send, mutate the runtime, or switch profiles under that old claim.
  If it succeeds, the first mutation may be `/unload` or `/load`, not just
  `/chat/completions`. Place the seam before any of them and before publishing
  local residency changes. A warm profile still needs the seam at the first
  chat send; a read-only warm activation that sends no mutation/inference can
  simply abandon the preparation without publishing a new profile.
- A change after arm cannot revoke the operation, even before the first poll.
  Keep the token in the owned driver over the bounded activation and request
  sequence and through any drain, with a separate fabric exchange handoff per
  wire operation. Do not add a retry, new batch, or stream under that token.
  A cancel/receiver drop may suppress output but is not trusted completion.
  Only after the transport has settled the physical attempt can the policy
  token confirm; on uncertainty retain the physical fence and fail the policy
  gate closed. The staged direct adapter now applies this seam to actual
  Lemonade HTTP dispatch. A rejected handoff does not update local residency.
  The transport retains the policy token through all exchanges, including
  drain, and settles the fabric attempt before releasing the policy gate.

GPU-only work stays deferred in Saver unless the user chose that exact
model and GPU target. Background HQ deferral is not a failed write. Keep existing
vectors, and when HQ writes are allowed again, schedule only missing compatible
work. Foreground HQ query deferral skips that stage independently; the existence
of an HQ index does not authorize a GPU query. The ordinary extension above
applies these conservative choices. The native pilot has no HQ capability.

## Native CPU controller and desktop cutover blockers

The desktop branches **before** ordinary discovery or provisioning. The
private launcher escapes only as typed `CpuChat` operations; no connection,
general capability queue, management client or mutable residency handle is
available to desktop callers. The separate
[standard embedding opt-in](native-cpu-embedding.md) can publish a single
attested lane under the same first-send and physical admission boundaries.
The fixed chat model is displayed only after verification; a picker/reload or
thinking switch is unavailable. Send and retry both use the same admitted
controller and do not fall through on busy, cancellation or error. On quit,
stop new work, join the UI run, then let admitted transport release its profile
guard through drain (or fence) before confirming exact native tree retirement.
There is no generic HTTP unload/shutdown or automatic retry after a fence.

| Outside this cohort | What the desktop does |
| --- | --- |
| Ordinary discovery, setup/load/probe, downloads, external management, capacity changes | Never constructed for an opted launch. Backend Settings points to the pilot status instead. Ordinary Settings save and vector reset are not available. |
| Model switches, reasoning reload, full Rig, speech, other model families including Gufo | Not selectable or dispatched in the pilot. The [one-search staging boundary](fabric-admission.md#desktop-staging-boundary-113) is not wired to ordinary Send or Settings. |
| Unrequested/incompatible standard lane; HQ and rerank | No providers for these operations; Best Match preserves FTS even on previously semantic-only profiles. Existing vector identity and coverage are untouched by route changes. |

The proof exercises a pending change with an actual request observed at the
paused native CPU child and reuse of that child after drain, along with saved
restart and rollback. Loopback tests force a stale first **load**, wrong
profile generation at first warm **chat**, mismatched acknowledgement and an
unconfirmed terminal. See [BUILD.md](../BUILD.md) for the cached desktop and
staged adapter proofs. This is not measured overlap, power, accelerator or
app-wide routing evidence.

## Integration and release gates

- [#112] and [#113] must wire the eligible-operation/activation boundary and
  shared admission first. Revoke pre-handoff work immediately; after handoff
  wait for trusted quiescence, coalesce requests, and revalidate once at the
  boundary. No caller may bypass the integrated safety path.
- Keep unknown placement server-exclusive; do not allow independent dispatch
  or conflicting search overlap without matching binding and calibration
  evidence. Bound any Performance residency reuse to the selected working set
  and observed runtime capacity; no speculative warming or global setting
  change follows from resolution.
- [#114] tracks live switching, warm-profile reuse and matched [cutover checks].
  The Performance default is a routing preference, not a measured speedup.
  Ordinary live Save has offline integration fixtures, not hardware rollout
  evidence. Retain graph-only and owned live verification at cutover and
  verify drain and revalidation on the supported hardware matrix.

[#114]: https://github.com/th3raid0r/u-forge.ai/issues/114
[#112]: https://github.com/th3raid0r/u-forge.ai/issues/112
[#113]: https://github.com/th3raid0r/u-forge.ai/issues/113
[topology adapter]: lemonade-topology.md
[desktop gate]: ../crates/u-forge-core/src/routing_activation.rs
[staged direct chat]: ../crates/u-forge-core/src/lemonade/chat/direct_admission.rs
[transport handoff]: ../crates/u-forge-core/src/lemonade/serving_admission/transport.rs
[cutover checks]: https://github.com/th3raid0r/u-forge.ai/issues/114#issuecomment-7665396920
