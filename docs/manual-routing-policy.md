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
an attached `RoutingControl` the section is absent. During a switch the effective
route remains the incumbent until the serving boundary. Existing profile
restrictions, pins, and legacy weights are untouched.

### Handoff to the admitted consumer

1. Keep one [`RoutingActivation`][desktop gate] above the serving generations
   for the operation. Establish #112/#113 admission for the operation and its
   competing paths before exposing a control. The policy gate does not acquire
   a fabric claim or certify drain. Do not create a second controller to bypass
   a blocked gate, or attach controls based on catalog or runtime presence.
2. Initialize Legacy with `settle`. When `RoutingControl::changes()` reports
   `Pending`, call `settle` at the serving boundary. Supply an in-memory
   snapshot of current eligibility and the exact Legacy target, already
   filtered by saved restrictions, runtime evidence and, for embeddings,
   compatible vector space. Use unique keys for exact dispatch profiles, not
   picker groups. Do not probe, load, read SQLite, or reenter the gate inside
   `settle`; prepare or invalidate that evidence under the real serving
   contract. Call `invalidate` before changed restrictions, eligibility, or
   a serving-generation replacement could admit work with a stale selection.
3. Every dispatch for the shown operation, including Legacy, queued work,
   retries and any alternate UI entry point, must honor `try_start` just before
   the admitted attempt, not when a job is enqueued. Use only the returned
   exact target; do not fall through on `NoRoute`. Block or use the existing
   typed degradation path (e.g. skip the semantic stage, keep FTS). Do not
   wait for a policy transition while holding a serving claim required to
   finish the old work. Recheck live profile and space at actual activation.
4. Retain `RoutingWork` through the active batch or stream in the admitted
   driver, independently of the UI task and logical result. Call `finish`
   only after trusted completion/drain or known no-send. New requests coalesce
   while this token is held. Dropping without evidence blocks the staged gate;
   this does not clear or replace any real transport fence. No automatic gate
   reset is provided. A production recovery path needs its own exact-attempt
   recovery integration. Respect cancellation/publication guards independently.
5. Only once the above is true, pass `Some(consumer.control())` to
   `SettingsView::new` in `AppView::open_settings`. Existing startup passes
   `None`. The serving owner must outlive Settings and retiring it detaches the
   control; wire a fresh view association if a new owner is admitted. Do not
   expand one operation's selector to imply app-wide routing. A future shared
   selector needs to switch all of its scopes under the same safe boundary.

GPU-only work stays deferred in Saver pending an explicit decision, including
an explicit GPU pin. Background HQ deferral is not a failed write. Keep existing
vectors, and when HQ writes are allowed again, schedule only missing compatible
work. Foreground HQ query deferral skips that stage independently; the existence
of an HQ index does not authorize a GPU query. This slice does not reschedule
any real work or validate persistence across a restart.

## Integration and release gates

- [#112] and [#113] must wire the eligible-operation/activation boundary and
  shared admission first. Apply a preference change after an active batch or
  stream, coalesce requests, stop admitting old-policy work, and revalidate
  once at the boundary. Legacy must not bypass the integrated safety path.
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
[cutover checks]: https://github.com/th3raid0r/u-forge.ai/issues/114#issuecomment-7665396920
