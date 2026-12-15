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

## Settings inventory contract

Chat checkboxes edit the ordered Assistant lineup. They never set or clear a
pin. **Set default** pins one logical model independently of membership; **Use
Auto** releases that logical pin without removing favorites or legacy constraints.
Embedding and reranking each use single-choice controls. None of these clicks
download weights. Keep the columns independent of
name length and artifact count. Show download state in a separate column;
when a model has multiple implementations, list the exact registration beside
each file action. A downloaded registration is not a promise that the active
policy can run it. In particular, never pick the first catalog entry as a
preferred download. File actions must not edit the draft, change the lineup,
or Save. Confirmation and revalidation apply to the captured artifact, not
the logical group.

## Portable backend drafts

Desktop startup, Settings and the
[backend pair writer](../ARCHITECTURE.md#backend-profile-file) share this
optional table alongside the two complete profiles. No existing file needs
editing. An unavailable selection remains saved, not unrelated Auto.

```toml
[backend.logical]
chat = "Qwen4-35B-A3B"
standard = "embeddinggemma-300M"
high_quality = "registration:user.my-hq"
reranking = "registration:user.my-ranker"
lineup = ["gemma-4-E4B-it", "registration:user.missing", "Qwen4-35B-A3B"]
```

`BackendProfiles.logical` is shared across Performance / Power saver and
Vendor / Vulkan. `project` exposes `chat.logical_model`, `logical_standard`,
`logical_high_quality`, `logical_reranking` and `logical_lineup` on the active
configuration. A missing ID in discovery stays selected. Omit a field for
Auto **only when there is no legacy constraint**. Never persist a capacity
recommendation, temporary fallback, backend, download or worker as an ID.
The saved lineup supplies the [Assistant menu](../README.md#choose-a-chat-model)
and ranks ready candidates for unpinned Auto. Membership neither pins a model
nor authorizes acquisition. An empty logical lineup opens Backend Settings,
even with a legacy pin. With a nonempty lineup, a current logical default
outside it appears as a read-only **Current** entry.
Explicit chat choices bypass the activity preset's Auto acquisition preferences,
not the separate download, local-only or remote consent rules.

### Import and intentional release

- Opening or switching modes does not convert aliases. Flat files retain
  their effective mode; old pairs keep both profiles. Keep each mode's exact
  registrations, model-only Auto pin (the GPU slot, **not** GPU consent),
  dormant CPU/NPU/GPU slots, device restrictions and sampling. A remote pin
  and its local-only switch remain separate per-mode controls, never a
  portable fallback. Disabled lanes stay disabled. Existing exact constraints
  still apply: if they conflict with shared intent, require a decision rather
  than ignoring either. Show both modes and the original registration even
  when offline.
- To adopt an old pin as a shared choice, explicitly confirm the source mode
  and `LegacyModelSlot`, then call `draft.promote_legacy_model(mode, slot,
  catalog)`. This uses only `logical_id_for` for that capability, writes the
  shared ID and releases **that slot** (including an exact retrieval target).
  A different existing shared ID, ambiguous registration or missing row stops
  the edit. To discard a pin without promotion, use
  `draft.get_mut(mode).release_legacy_model(slot)`. Neither operation clears
  remote consent or other slots. Chat keeps its preferred device; separately
  confirm `chat.release_device()` to return to Auto. It refuses to turn a
  selected or dormant GPU pin into a model-only pin. Do not use legacy
  `chat.select(None)` for this conversion.
- `promote_legacy_lineup(mode, catalog)` converts a complete per-mode list,
  retaining the first occurrence of equivalent aliases, then clears only
  that source list. A missing or ambiguous entry or different shared order
  leaves the draft unchanged. Retain unresolved per-mode lists in their
  original order until reconciled; do not concatenate, reorder or drop them.
  New logical lists accept up to six unique IDs. Missing saved IDs keep
  their position across offline edits and later rediscovery.
- Discard by dropping the draft. Save against the original baseline under
  the existing file lock. The writer checks shared choices as well as both
  modes before replacement. No discovery, downloads, serving handoff, vector
  changes or reindex occur here. Only a successful Save can feed the existing
  latest-revision handoff once desktop integration is enabled.

**Rollback:** Before the first portable Save, quit the application and copy
`$XDG_CONFIG_HOME/u-forge/u-forge.toml` (default `~/.config/u-forge/u-forge.toml`)
to a private backup. Older paired readers reject unknown backend fields.
To downgrade, quit, retain a separate copy of the new file and restore the
complete previous file before starting the old build. Removing just the table
cannot restore released pins. This procedure changes no world or model cache.

## Evidence

The [equivalence table](../crates/u-forge-core/src/lemonade/catalog/logical.rs)
uses the pinned [Lemonade 2026.50.10 `server_models.json`](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/resources/server_models.json), the
[models response contract](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/services/model_json.cpp)
and the [Setup pull specifications](../crates/u-forge-core/src/lemonade/management.rs).

| ID | Recognized artifacts (not an engine support list) |
| --- | --- |
| `Qwen4-35B-A3B` | Gufo and llama.cpp with the pinned Unsloth artifact, Loom and Halogen |
| `gemma-4-E4B-it` | Loom, llama.cpp GGUF Q4_K_M, RyzenAI NPU and FLM `gemma4-it:e4b` |
| `embeddinggemma-300M` | FLM `embed-gemma:300m` and llama.cpp `ggml-org/embeddinggemma-300M-GGUF:Q8_0` |

The dynamic Lemonade row `gemma4-it-e4b-FLM` reports recipe `flm` and
main checkpoint `gemma4-it:e4b`. [FastFlowLM's catalog](https://github.com/FastFlowLM/FastFlowLM/blob/521bcbe47d9b10564810b51aa2c4df94942205f9/src/model_list.json#L475-L521)
maps that key to `FastFlowLM/Gemma4-E4B-IT-NPU2` at `flm_1.0.16`. Its
[model card](https://huggingface.co/FastFlowLM/Gemma4-E4B-IT-NPU2/blob/flm_1.0.16/README.md)
identifies `google/gemma-4-E4B-it` as the base. Require the checkpoint, not
just the registration. Flash, E2B and 12B are separate. Previously saved
`registration:` chat choices, including `registration:gemma4-it-e4b-FLM`,
still match only the exact registration in the discovered candidates, not
every implementation of the base model. This applies to both pins and lineup
entries without adding a second inventory row.

An exact recipe and main checkpoint can identify an equivalent registration
under another name. With no checkpoint, only explicitly listed built-in chat
IDs with the matching recipe qualify. A conflicting main artifact or local-file
source is not equivalent. Other registrations use `registration:` followed by
the entire exact ID; no suffix, size, tuning or revision is stripped. Do not
parse this namespace to construct requests. Missing capability labels do not
imply chat. Duplicate wire IDs, indirect routes and collections are not direct
candidates; the original rows remain in `catalog.models` for diagnostics.

`candidate.backends()` lists alternative loads, not workers. `candidate.assess(backend)`
uses the existing [topology](lemonade-topology.md), including Gufo's simultaneous
AMD GPU and XDNA requirements. A candidate retains its labels, download flag,
recipe options, origin, named checkpoints (including quantization in artifact
names), model size in GB, effective context and model ceiling separately. A
minimum residency hint is optional; the pinned `/models` serializer does not
normally supply it. `catalog.topology().device_inventory()` pairs fresh inventory
with reported per-device VRAM when available. Neither size nor total VRAM proves
free capacity, residency or load success. Host RAM is not extra discrete VRAM.

Auto ranks estimated GPU fits ahead of unknown fits. For an explicit logical
chat choice, a speculative KV estimate does not override Vendor or Vulkan
engine preference. For example, a 1,048,576-token Gufo request can have unknown
fit while Qwen Loom has an estimated fit. Vendor keeps eligible Gufo and its
context request; known insufficient capacity still excludes a route.

The pin includes Halogen and RyzenAI variants even where the application cannot
activate those recipes. Grouping never authorizes a download or concurrent execution. In particular,
standard and HQ lanes still require independent [embedding evidence](embedding-attestation.md).

`make test-ci` runs the offline [projection fixtures](../crates/u-forge-core/tests/logical_catalog.rs).
The catalog unit fixture `projected_artifact_and_device_evidence_comes_from_discovery`
additionally exercises the three GETs against a recording loopback server.
