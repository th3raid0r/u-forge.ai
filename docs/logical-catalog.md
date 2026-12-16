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

Chat checkboxes edit the active profile’s ordered Assistant lineup. Checked
rows lead the filtered inventory in lineup order, followed by groups with
any downloaded file, then the remaining catalog. A checked registration
stays exact even if it now shares a row with other files. **Restore defaults**
resets the current profile’s chat lineup, logical pin and backend overrides
in the draft only. The **Backend** menu chooses
an implementation for this model in this profile; Auto removes the constraint.
**Pin this model** sets a logical pin independently of membership; **Use Auto**
releases that pin without removing favorites or legacy constraints.
Embedding and reranking each use single-choice controls.
High Quality defaults to `Qwen3-Embedding-4B-GGUF`. The 8B variant remains
an explicit HQ choice. Neither belongs in Standard. Saving a different verified embedding space
[rebuilds that index automatically](embedding-attestation.md#high-quality-qwen-embeddings).
None of these clicks
download weights. Keep the columns independent of
name length and artifact count. Show download state in a separate column;
when a model has multiple implementations, list the exact registration beside
each file action. A downloaded registration is not a promise that the active
policy can run it. In particular, never pick the first catalog entry as a
preferred download. File actions must not edit the draft, change the lineup,
or Save. Confirmation and revalidation apply to the captured artifact, not
the logical group.

## Portable backend drafts

The [backend pair writer](../ARCHITECTURE.md#backend-profile-file) keeps
retrieval choices shared. The first picker edit copies legacy shared chat
intent into **both** profiles, then edits only the chosen one. Older files
with `chat` or `lineup` in `[backend.logical]` still open without a rewrite.
Do not mix these keys with profile pickers. Example after editing:

```toml
[backend.logical]
standard = "embeddinggemma-300M"
high_quality = "registration:user.my-hq"
reranking = "registration:user.my-ranker"

[backend.performance.picker]
chat = "Qwen4-35B-A3B"
lineup = ["Qwen4-35B-A3B", "gemma-4-E4B-it"]
backends = { "gemma-4-E4B-it" = "vulkan" }

[backend.power_saver.picker]
lineup = ["Qwen3.5-4B"]
backends = { "Qwen3.5-4B" = "flm" }
```

Use `AppConfig::chat_picker()` or `BackendProfiles::picker(mode)` to include
the factory lineup. When no picker, logical pin, shared lineup or exact lineup
is present, six size tiers are offered. Performance uses Auto for Gufo, Loom
and llama.cpp alternatives, largest first. Power saver requests FLM from
Qwen3.5-0.8B up to Qwen3.6-35B-A3B, smallest first. These are curated choices from the pinned catalog, not a
benchmark or evidence of local availability. Missing registrations, oversized
artifacts and incompatible backends cannot win. A missing ID in discovery stays selected. Omit a field for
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
  than ignoring either. Keep original registrations visible even offline.
- To adopt an old pin as a logical choice, explicitly confirm the source mode
  and `LegacyModelSlot`, then call `draft.promote_legacy_model(mode, slot,
  catalog)`. This uses only `logical_id_for` for that capability, writes the
  profile chat or shared retrieval ID and releases **that slot** (including an exact retrieval target).
  A different existing ID, ambiguous registration or missing row stops
  the edit. To discard a pin without promotion, use
  `draft.get_mut(mode).release_legacy_model(slot)`. Neither operation clears
  remote consent or other slots. Chat keeps its preferred device; separately
  confirm `chat.release_device()` to return to Auto. It refuses to turn a
  selected or dormant GPU pin into a model-only pin. Do not use legacy
  `chat.select(None)` for this conversion.
- `promote_legacy_lineup(mode, catalog)` converts a complete per-mode list,
  retaining the first occurrence of equivalent aliases, then clears only
  that source list. A missing or ambiguous entry or different profile order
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

The [chat projection](../crates/u-forge-core/src/lemonade/catalog/logical/chat.rs)
uses a [compact pin](../crates/u-forge-core/src/lemonade/catalog/logical/chat.tsv)
derived from [Lemonade 2026.50.10](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/resources/server_models.json).
The [models response](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/services/model_json.cpp)
has no universal model ID. The index is built once from embedded data, never
from installed siblings, network requests or files in the build directory.

1. Match the recipe and **entire main checkpoint**, including the file or
   quantization selector. This also recognizes custom aliases of a known
   artifact. An exact shared main can disambiguate abbreviated or test names;
   the repository alone cannot (DeepSeek Flash and Flash Vision).
2. For these trusted rows, remove only the recipe's anchored packaging
   suffix, including quantization and draft tags. Preserve the pinned display
   spelling as the ID, including `Qwen4-35B-A3B` and `gemma-4-E4B-it`.
   Only those two original groups retain the missing-checkpoint exception
   for an exact built-in recipe and registration.
3. Beyond the pin, require agreement between a non-custom registration and
   a recognized GGUF, Loom or RyzenAI publisher and package, or the FLM
   `family:variant` handle and its corresponding wire spelling. Normalize
   explicit tuning and version syntax, not omitted training. For example,
   `gemma4-it:e2b` matches `gemma-4-E2B-it`, but `llama3.2:3b` never implies
   Instruct. For FLM, check the original wire **before** following a pinned
   `base_model` link. Otherwise only trailing MTP, DFlash or DFlash2 tags
   identify draft implementations. Ordinary Flash, SG, Thinking, VL, size
   and revision remain significant. An unseen
   family uses its normalized lowercase key until added to the pin; review
   persisted ID compatibility when refreshing the data.
4. Conflicting main fields, a mismatched built-in registration or local
   source cannot establish equivalence. Unproven registrations use
   `registration:` followed by the exact ID. Never parse this namespace
   to construct requests. Duplicate IDs, indirect routes and collections
   remain in `catalog.models` for diagnostics, not direct candidates.

Embedding equivalence remains independent: only the FLM `embed-gemma:300m`
and llama.cpp `ggml-org/embeddinggemma-300M-GGUF:Q8_0` recipe/artifact pairs
identify `embeddinggemma-300M`. See the [Setup pull specifications](../crates/u-forge-core/src/lemonade/management.rs).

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

The [FLM projection](../crates/u-forge-core/src/lemonade/catalog/logical/flm-bases.tsv)
contains all nine direct `base_model` links in that FastFlowLM revision.
For instance, `gemma4-mtp:e4b` and `gemma4e-mtp-flash:e4b` both declare
`gemma4-it:e4b`; `gemma4e-flash:e4b` does not. Resolve one exact link, then
normalize the target as an ordinary handle (`qwen3.8-dflash2:27b` points to
`qwen3.8-mtp:27b`). No base registration needs to be installed. Do not infer
missing tuning for other sizes or treat the pin as proof of availability.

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

Check for new chains (the current pin has none) and changed target semantics.
Review the diff and run `make test-ci`. The pin fixture currently checks
257 chat rows, 253 direct candidates and 136 identities, including singleton
and reverse-order projections. Investigate changes before updating counts.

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
