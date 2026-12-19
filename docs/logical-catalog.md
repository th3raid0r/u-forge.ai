# Logical choices over the Lemonade catalog

`u_forge_core::lemonade::catalog` projects one discovery snapshot. It makes no
requests and does not select a winner. There are three different strings:

- **Logical ID**: persist `LogicalModel.id` (a transparent string), scoped to
  the intended capability. A saved ID may be absent from today's snapshot.
- **Display name**: `display_name` is presentation only. An unrelated custom
  registration may have the same text as a canonical model.
- **Wire registration**: only `candidate.model.id`, including original case
  and any `user.` prefix. Never generate it from the other two strings.

Use `catalog.logical_models(capability)` for all choices, including unavailable
weights. `catalog.logical_model(capability, saved.as_str())` returns `None` for
an unavailable identity, not a substitute or Auto. `catalog.logical_id_for(capability,
registration)` maps a unique, exact registration in the current catalog back to
its logical ID. This does **not** release an exact pin, device constraint, or
artifact consent. Keep those separately. Ordering by ID is deterministic, not a
preference. Reproject after discovery rather than retaining a candidate index.

## Portable backend drafts

[Backend Settings](manual-routing-policy.md) edits a picker per profile and
shared logical retrieval choices. On first picker edit, copy old shared chat
intent into **both** modes before editing one. Don't mix profile pickers with
legacy shared chat keys. Distinguish absent (factory choices where applicable)
from an explicitly empty lineup. Retain unavailable IDs and their positions.

Never infer permission from a logical match. Keep legacy exact registrations,
dormant device pins, model-only Auto constraints, preferred devices and remote
consent separate. A saved `registration:` choice remains exact even if its
catalog row now groups several files. Promotion requires a unique reverse
mapping for that capability and explicit release of the source slot. Promote
a lineup as a whole, keeping first occurrences and order; unresolved or
conflicting entries leave the draft unchanged. Device release is separate.
Use the [pair writer](../ARCHITECTURE.md#backend-profile-file). To downgrade,
restore the complete previous file with the app stopped; deleting a table
cannot restore released constraints.

## Device evidence

Use the serving host's [topology](../crates/u-forge-core/src/lemonade/topology.rs),
even for external loopback. Device eligibility expires 30 seconds after
discovery **begins**. A fresh GET can't prove hardware hotplug. Confirm an
empty or failed catalog once, read-only. Never replay a send, install or pull.
Recheck exact artifacts before downloading. A newer observation with unchanged
routing inputs doesn't invalidate queued work.

`update_available` counts as installed for Setup; `update_required` blocks
readiness. Automatic llama.cpp GPU choice still requires `installed`. Even
a cold load can update an engine under Lemonade's latest policy. A backend's
device classes don't prove [physical placement](fabric-admission.md#when-can-requests-overlap):
ROCm and Vulkan can address the same card. Require an explicitly integrated
GPU for `amd_igpu`. The additional [Gufo XDNA requirement](https://github.com/th3raid0r/u-forge.ai/issues/109#issuecomment-7664700831)
is u-forge policy, not inferred from upstream labels, FLM installation or
observed NPU activity.

## Capacity

[Fit](../crates/u-forge-core/src/lemonade/selector/fit.rs) checks each possible
device against 90% of reported capacity. Never sum devices or add shared GPU
aperture to host RAM. A known artifact or minimum residency over budget
excludes a route. Speculative chat context headroom can make a fit unknown,
not disqualify it. Auto ranks estimated GPU fits ahead of uncertain ones.
Don't override an explicit model's engine preference with a speculative KV
estimate. The model ceiling alone doesn't describe allocated context.

## Grouping evidence

The [chat projection](../crates/u-forge-core/src/lemonade/catalog/logical/chat.rs)
matches recipe and complete main checkpoint, including artifact selector.
Repository, display name and installed siblings aren't unique. Preserve size,
tuning, revision and significant variants. Only the pinned built-in exceptions
can group without a checkpoint. For FLM check the original wire spelling
before following one pinned base link. Never invent missing tuning or assume
a similar Flash suffix denotes a draft. Unproven registrations stay exact;
duplicates, indirect routes and collections aren't direct candidates.
Grouping doesn't prove [embedding identity](embedding-attestation.md).

### Refresh chat evidence

From the repository root with `pin` pointing to the pinned release's
`resources/server_models.json`, regenerate **only upstream metadata**, not
logical names or a local installation's registrations:

```sh
jq -r 'to_entries[] | select(.value.labels | index("chat")) |
  [.value.recipe, .key, (.value.checkpoints.main // .value.checkpoint)] | @tsv' \
  "$pin" > crates/u-forge-core/src/lemonade/catalog/logical/chat.tsv
```

With `flm_pin` pointing to [the pinned model_list.json](https://github.com/FastFlowLM/FastFlowLM/blob/521bcbe47d9b10564810b51aa2c4df94942205f9/src/model_list.json), regenerate FLM links separately:

```sh
jq -r '.models | to_entries[] | .key as $family | .value | to_entries[] |
  select(.value.base_model) | [($family + ":" + .key), .value.base_model] | @tsv' \
  "$flm_pin" | LC_ALL=C sort > crates/u-forge-core/src/lemonade/catalog/logical/flm-bases.tsv
```

Use the [pinned server catalog](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/resources/server_models.json),
not local registrations. Check for new chains and changed target semantics.
Review persisted ID compatibility before accepting changes to the
[projection fixtures](../crates/u-forge-core/tests/logical_catalog.rs).
Run `make test-ci` and `make test-model-policy`.
