# Manual inference routing — staged core contract

This is the inert policy/configuration slice of [#114]. The desktop continues
using existing routing. There is no Settings or Setup control, supported
manual-routing configuration, default cutover, OS integration, or runtime
behavior change here. The two names below describe route preferences, not
measured energy or throughput.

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

## Configuration and rollback boundary

The staged code and fixtures model a single optional top-level
`manual_routing_preference` value (`performance` or `power_saver`). No value is
seeded or inferred, and even a present value is not consumed by existing
routing. An absent key is Legacy for fresh and migrated profiles. The dedicated
edit targets only an already existing regular config file; clearing it removes
only that key. It does not edit weights, lane flags, or pins, create an
unseeded profile, or update an owned or external Lemonade server. Existing
Settings and first-run saves leave the staged key alone. Unknown keys remain
preserved by the document editor but are still rejected by the strict runtime
loader. Older binaries with strict TOML parsing require the staged key to be
removed before downgrade if it was written during staging.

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
[cutover checks]: https://github.com/th3raid0r/u-forge.ai/issues/114#issuecomment-7665396920
