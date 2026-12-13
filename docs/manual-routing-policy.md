# Manual inference routing — staged resolver and desktop control

The [#114] resolver, session Settings control and activation gate are staged.
Production startup still uses existing routing and does not attach the control.
There is no Setup control, supported manual-routing configuration, default
cutover, OS integration, or runtime behavior change. The two manual modes are
route preferences, not measured energy or throughput.

## Resolver boundary

`u_forge_core::routing_policy::resolve_route` receives eligible targets for
one operation, not a list of available devices. The future caller must apply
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

For explicit device/model choices, the staged resolver follows chat startup:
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

## Prospective configuration and rollback fixtures

The proposed top-level `manual_routing_preference` value (`performance` or
`power_saver`) is exercised only in disposable migration fixtures. It is not a
supported profile key: the strict `AppConfig` loader rejects it, and first-run
setup and Settings do not seed or expose it. Leave real profiles unchanged.
Existing routing remains Legacy; at future cutover, absence must still mean
Legacy, without inferring a preference from older settings.

The fixture editor works on existing regular files. Rollback removes the
proposed key while retaining the **values** of unrelated fields, including
pins, lane restrictions, and weights. It is not a byte-for-byte restore:
`toml_edit` can normalize CRLF to LF, add a missing final newline, and drop
comments attached to the removed key (both preceding and inline). Unknown
fields remain in the document but are still rejected by the live loader.
Any future release that persists the key must remove it before returning the
profile to a binary whose strict loader does not recognize it.

## Desktop staging boundary

The staged **Inference routing** selector shows Existing preference (Legacy),
Performance, and Power saver for one named operation. Requests affect the
session only and do not participate in Save Settings, Setup, or TOML. Settings
shows requested and effective modes, the selected route (not model readiness),
and compatible fallback, unavailable, deferred, and unconfirmed states. Without
an attached `RoutingControl` the section is absent. During a switch, an
incumbent is labeled previous or draining, not effective or selected. Legacy
can have no eligible selection even when eligible candidates exist; it does
not fall back to a manual preference. Existing profile restrictions, pins,
and Legacy weights are untouched.

### Handoff to the admitted consumer

1. Keep one [`RoutingActivation`][desktop gate] above the serving generations
   for the operation. Establish #112/#113 admission for the operation and its
   competing paths before exposing a control. The policy gate does not acquire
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
5. Only once the above is true, pass `Some(consumer.control())` to
   `SettingsView::new` in `AppView::open_settings`. Existing startup passes
   `None`. The serving owner must outlive Settings and retiring it detaches the
   control; wire a fresh view association if a new owner is admitted. Do not
   expand one operation's selector to imply app-wide routing. A future shared
   selector needs to switch all of its scopes under the same safe boundary.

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
  gate closed. The offline fixture uses the actual policy gate with fake
  admission, readiness, transport, and trusted-terminal barriers; no
  Lemonade adapter or production entry point calls this seam yet.

GPU-only work stays deferred in Saver pending an explicit decision, including
an explicit GPU pin. Background HQ deferral is not a failed write. Keep existing
vectors, and when HQ writes are allowed again, schedule only missing compatible
work. Foreground HQ query deferral skips that stage independently; the existence
of an HQ index does not authorize a GPU query. This slice does not reschedule
any real work or validate persistence across a restart.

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
  default. Keep UI controls and runtime activation off until integration and
  the matched current-pin [cutover checks] pass. Retain graph-only and owned
  live verification at cutover; offline policy fixtures are not that evidence.

[#114]: https://github.com/th3raid0r/u-forge.ai/issues/114
[#112]: https://github.com/th3raid0r/u-forge.ai/issues/112
[#113]: https://github.com/th3raid0r/u-forge.ai/issues/113
[topology adapter]: lemonade-topology.md
[desktop gate]: ../crates/u-forge/src/app_view/routing_activation.rs
[staged direct chat]: ../crates/u-forge-core/src/lemonade/chat/direct_admission.rs
[transport handoff]: ../crates/u-forge-core/src/lemonade/serving_admission/transport.rs
[cutover checks]: https://github.com/th3raid0r/u-forge.ai/issues/114#issuecomment-7665396920
