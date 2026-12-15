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

## Evidence

The [equivalence table](../crates/u-forge-core/src/lemonade/catalog/logical.rs)
uses the pinned [Lemonade 2026.50.10 `server_models.json`](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/resources/server_models.json), the
[models response contract](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/services/model_json.cpp)
and the [Setup pull specifications](../crates/u-forge-core/src/lemonade/management.rs).

| ID | Recognized artifacts (not an engine support list) |
| --- | --- |
| `Qwen4-35B-A3B` | Gufo and llama.cpp with the pinned Unsloth artifact, Loom and Halogen |
| `gemma-4-E4B-it` | Loom, llama.cpp GGUF Q4_K_M and RyzenAI NPU |
| `embeddinggemma-300M` | FLM `embed-gemma:300m` and llama.cpp `ggml-org/embeddinggemma-300M-GGUF:Q8_0` |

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

The pin includes Halogen and RyzenAI variants even where the application cannot
activate those recipes. Grouping never authorizes a download or concurrent execution. In particular,
standard and HQ lanes still require independent [embedding evidence](embedding-attestation.md).

`make test-ci` runs the offline [projection fixtures](../crates/u-forge-core/tests/logical_catalog.rs).
The catalog unit fixture `projected_artifact_and_device_evidence_comes_from_discovery`
additionally exercises the three GETs against a recording loopback server.
