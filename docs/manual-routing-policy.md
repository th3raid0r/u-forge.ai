# Manual inference routing

## Ordinary chat

[Settings → Chat profile](../README.md#choose-a-chat-model) uses the [#114]
resolver for ordinary Assistant startup, including tool-capable models.
No opt-in is needed for the original **Legacy** behavior. To opt in outside
Settings, close the desktop and edit the existing section of
`$XDG_CONFIG_HOME/u-forge/u-forge.toml` (default `~/.config/u-forge/u-forge.toml`):

```toml
[chat]
routing_preference = "power_saver" # or "performance"
preferred_device = "auto"
```

**Rollback:** choose Legacy and save, or remove only `chat.routing_preference`
with the app closed. Restart. Do not set the **top-level**
`manual_routing_preference`: that opts into the separate private CPU pilot
below and takes precedence over ordinary startup.

- **Mode vs pin.** A mode ranks eligible profiles again at startup, not on
  every turn. The two suggestions compare devices independently; pinning one
  sets a specific device and model, not the mode. The next-launch preview
  includes your constraints. Auto uses the GPU model pin if present. The
  **Auto** action explicitly clears it; CPU/NPU pins still influence model
  choice on their respective devices. Vendor/Vulkan remains independent.
- **Availability vs readiness.** Only downloaded models with confirmed device
  and backend evidence qualify. Refresh expired inventory before saving a
  new selection. With no eligible route, existing manual profiles leave chat
  unavailable, without falling through to an unrestricted picker. Choose a
  compatible model, use Setup, or roll back. Setup distinguishes the current
  catalog choice from the model you consent to provision. It won't provision
  a substitute for a missing pin. Recheck expired choices before saving.
  Setup checks the requested registration (ID, recipe and checkpoint) again
  after discovery, even when a different fallback can run. Downloading a
  model does not prove it can run. A slow retrieval startup does not expire
  the Assistant selection made at discovery, but a newer catalog can revoke
  it. Lemonade checks the load profile on actual use.
- **Restart boundary.** Finish or stop active chat before Save. Conflicting
  saves leave the draft open. Setup edits only its own fields and refuses
  competing routing, pin or provisioning changes in Legacy and manual modes.
  While a manual mode is active or staged,
  inference settings are saved together for the next process, including
  device/pin edits, Setup changes and rollback. The current Assistant,
  queues and reconnects retain the launch policy. Further Settings saves
  replace the pending draft; restart before changing Setup again. There
  is no hot cutover or speculative warm load. Legacy-only Settings saves
  retain the original rediscovery path.
- **Scope.** This selects one ordinary chat profile for both direct and Rig
  use. Tool use still requires the model's advertised capability. Without a
  separate retrieval opt-in, indexing, search and reranking can still use a
  GPU. Speech never follows the chat mode.

## Ordinary indexing and retrieval

**Off by default**, including on profiles that already have a chat mode.
In **Settings → Chat profile**, select Performance or Power saver, turn on
**Use chat mode for indexing and retrieval**, save and restart. Alternatively,
edit the existing XDG profile with the app closed:

```toml
[chat]
routing_preference = "power_saver"
route_retrieval = true
```

This is one mode, not a second device preference. The same restart boundary
applies to changes, second saves, Setup and rollback. Setup and Settings reject saves against
stale inference preferences. **Rollback to chat only** by switching the
extension off or removing `chat.route_retrieval` and restarting. Selecting
Legacy in Settings clears both preferences. Without a chat mode the flag is
inert. Remove the new key before downgrading to a build that predates it.
The separate native CPU pilot below still takes precedence.

- **Device restrictions come first.** Standard, HQ and reranking keep their
  own llama.cpp device settings. No CPU ↔ GPU substitution. Disabled devices
  stay disabled; a chat pin is not a retrieval pin. Vendor/Vulkan still
  selects the GPU runtime. Existing dispatch weights are retained for
  compatibility, not interpreted as user intent. If hardware discovery has
  not initialized an opted-in profile, it keeps the configured restrictions
  instead of reseeding them. Setup does not require unsupported or deferred
  embedding downloads. World import and FTS do not wait for these queues.
- **A model name is not a vector space.** Only the [owned Linux CPU
  llama.cpp profile](embedding-attestation.md) currently has a live identity
  proof. Check that `[embedding.standard].llamacpp_device` is `"cpu"` if you
  intend to use that device. FLM, GPU and external embeddings cannot replace
  an eligible CPU lane. For a bound lane the existing registration must
  still be in the right tier; for a fresh lane model preferences order the
  candidates. At most one standard profile is probed. Before exposing it to
  indexing or search, check the complete attested space (including revision,
  profile and dimensions) against the graph. Unidentified or incompatible
  vectors are left alone. A mode change never resets or reindexes a lane.
- **HQ and reranking.** Power saver defers GPU-only work for both HQ writes
  and foreground HQ queries, and skips GPU reranking. Performance may select
  a confirmed GPU reranker; this does not prove GPU embedding compatibility.
  An enabled HQ lane waits for a verified standard lane, its own supported
  profile and successful activation. Keep HQ enabled to fill only missing
  coverage when a compatible route becomes available. No mode raises the
  residency limit or establishes independent execution slots.
- **After restart**, see **Settings → Embedding and Retrieval** for the
  launch selection, exclusions and deferred HQ coverage at activation.
  Registration is not a guarantee that a future request will run. Best Match
  retains keyword hits even at the semantic-only slider endpoint if the
  selected lanes produce no hits. Words remains available without a service.
  An explicit Meaning-only query still requires a compatible lane.

This opt-in is not a hardware benchmark, a new default or a live handoff.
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

For explicit device/model choices, the resolver follows chat startup:
use the pin on the preferred device if eligible; if they conflict, prefer an
eligible route on the requested device, else keep an eligible pin. With neither
eligible, rank the remaining eligible candidates and report the fallback. Keep
saved choices unchanged. Stable target IDs break ties within a rank; typed
statuses distinguish a missing pin, a device conflict, an ineligible preferred
device, and an ordinary compatible fallback. CPU-only is a normal compatible
route. These diagnostics describe selection, not readiness or activation.

Unpinned Auto chat in Performance prefers `Qwen4-35B-A3B-Gufo` only when an
eligible target is classified as combined GPU + XDNA. Both a supported AMD GPU
and XDNA must be available; FLM is not a prerequisite. Gufo is never an ordinary
Saver route. The [topology adapter] still owns the placement evidence and
conservative server-exclusive claim. Do not promote the combined class to an
independent fabric or change the claim based on this preference.

Saver has no ordinary route when all eligible targets use a GPU. An otherwise
honored explicit pin or device preference pointing only to GPU work also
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

**Remove opt-in on restart** atomically removes the key after the boundary.
Settings confirms ordinary routing for the next restart separately from the
admitted CPU route still serving this launch. If qualification failed, close
the app and remove the key from TOML before restarting. Remove it before
downgrading to a binary that does not recognize it. Removal preserves unrelated values (including
pins, lane policies and weights) but can normalize formatting and remove
comments attached to the key. Without either opt-in, startup uses Legacy.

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
   the existing selector or mark the scope `PerDispatch`. For weighted
   embeddings, the chosen worker passes its exact ID after the existing
   weighted placement/work stealing; the gate accepts that ID only if still
   eligible. Do not elect a single replacement for the weighted worker pool
   or move its weight/EWMA accounting into the gate. In manual modes use only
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
  direct chat, wait for the [profile and GPU guards and actual exclusive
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
- If the check or arm fails, release the unused reservation and any profile/GPU
  guards before retrying or waiting on policy. Do not call the factory, poll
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

GPU-only work stays deferred in Saver pending an explicit decision, including
an explicit GPU pin. Background HQ deferral is not a failed write. Keep existing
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
| Legacy discovery, setup/load/probe, downloads, external management, capacity changes | Never constructed for an opted launch. Lemonade Setup points to the pilot status instead. Ordinary Settings save and vector reset are not available. |
| Model switches, reasoning reload, full Rig, speech, other model families including Gufo | Not selectable or dispatched in the pilot. Legacy behavior is unchanged outside it. The [one-search staging boundary](fabric-admission.md#desktop-staging-boundary-113) is not wired to ordinary Send or Settings. |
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
  boundary. Legacy must not bypass the integrated safety path.
- Keep unknown placement server-exclusive; do not allow independent dispatch
  or conflicting search overlap without matching binding and calibration
  evidence. Bound any Performance residency reuse to the selected working set
  and observed runtime capacity; no speculative warming or global setting
  change follows from resolution.
- Open decisions: permitted GPU-only foreground work and pin-vs-Saver
  conflicts, optional background HQ deferral/resumption and foreground HQ
  participation, AC warmth bounds, and any future change to the Legacy
  default. Keep live switching and any default change off until integration
  and the matched current-pin [cutover checks] pass. Retain graph-only and owned
  live verification at cutover; offline policy fixtures are not that evidence.

[#114]: https://github.com/th3raid0r/u-forge.ai/issues/114
[#112]: https://github.com/th3raid0r/u-forge.ai/issues/112
[#113]: https://github.com/th3raid0r/u-forge.ai/issues/113
[topology adapter]: lemonade-topology.md
[desktop gate]: ../crates/u-forge-core/src/routing_activation.rs
[staged direct chat]: ../crates/u-forge-core/src/lemonade/chat/direct_admission.rs
[transport handoff]: ../crates/u-forge-core/src/lemonade/serving_admission/transport.rs
[cutover checks]: https://github.com/th3raid0r/u-forge.ai/issues/114#issuecomment-7665396920
