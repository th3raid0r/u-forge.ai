# Embedding identity and index repair

For ordinary standard retrieval, the interoperability boundary is
Lemonade's model contract, not a claim about the executing binary. Accept
`embed-gemma:300m` via FLM and `ggml-org/embeddinggemma-300M-GGUF:Q8_0`
via llama.cpp for the same literal input, 768-component cosine space. Keep
the selected serving ID separate from this durable identity. A matching
width, a similar alias or an arbitrary replacement checkpoint is insufficient.
This policy trusts a user-selected local Lemonade service to truthfully report
its models; it is not proof of physical placement, residency or throughput.

A compatible device switch indexes missing chunks without resetting either lane.
On activation or a saved model change, the desktop compares each verified
space with its index, even when every chunk already has a vector. A different
space requires fresh embeddings for all stored chunks. That includes a change
of checkpoint at the same width and the old owned CPU v2 profile whose input
limits cannot be recovered. Never relabel existing vectors. HQ and the staged
native pilot do not inherit the ordinary EmbedGemma equivalence rule.

## Publication boundary

The first committed vector write binds a lane, never a query or probe.
Every eligible persisted worker must have the same verified space: checkpoint
and revision, preprocessing, pooling, normalization, effective execution
profile and width. Drop unknown workers; don't elect a winner among conflicting
known spaces. Unknown identities can still serve ad-hoc inference.

Recheck width, space and generation inside the read or write transaction.
Replacement rotates generation even when the model is unchanged. HQ also
depends on standard generation. A sweep needs complete standard coverage;
a per-node HQ write needs standard rows for its chunks. Filter HQ hits by
standard coverage before limiting results; retry with a rowid prefilter if
ineligible rows crowd out valid hits.

Stage inference outside SQLite. Before swapping a lane recheck inputs,
generation, dependencies and cancellation under the writer reservation.
A rechunk replaces derived chunks, FTS and vectors together; check both
lanes **before** delete triggers run. Don't discard protected HQ rows if
the job cannot replace them. Ordinary graph edits still invalidate stale
vectors. See [storage checks](../crates/u-forge-core/src/graph/vector_space.rs).

## High-quality Qwen embeddings

The GPU HQ default is `Qwen3-Embedding-4B-GGUF` (Q8_0, 16384-token context,
2560 native dimensions). The 2048 batch sizes in the template are not vector
widths. u-forge does not truncate vectors or convert stored indexes on open.

To keep a verified 8B index, keep `Qwen3-Embedding-8B-GGUF` selected
(32768-token context, 4096 dimensions). For Auto, use
`high_quality_embedding_models = ["Qwen3-Embedding-8B-GGUF"]` in the active
model configuration. To switch, select the 4B model and save. No separate
width setting, restart or rebuild confirmation is needed. Existing profiles
are not rewritten on upgrade. Legacy dimension keys are ignored.

The desktop rebuilds only the affected index once inference is available.
HQ waits for complete standard coverage. Keyword search and graph editing
remain available; standard search still works during HQ replacement.
Inputs and results must fit in memory, and SQLite needs space for the swap.
A conflicting edit, profile change, interruption or provider failure can
stop the rebuild. Old vectors stay intact until commit. The next eligible
activation retries. Authoring MCP retries on the next explicit indexing call.

## Explicit index repair

To force a fresh calculation even when the selected model already matches,
make an [offline checkpoint](graph-checkpoint.md), save the intended model
and wait for activation. In **Backend Settings → Show expert settings**, use
**Rebuild standard semantic index** or **Rebuild HQ semantic index**.
Check the model and width, then confirm to include every stored chunk,
including authored notes. Cancelling this manual request leaves the index
unchanged. Retry an interrupted forced refresh manually if the index still
matches the model.

## Owned Lemonade embedding attestation

The persisted vector lane verifies two different things:

- **Router contract:** u-forge reads the running owned `lemond` through
  `/proc/<spawned-pid>/exe` on Linux. Its SHA-256 must match a reviewed
  artifact. Before and after inference, its process start time, executable
  and mapped files must still match, and health's version must agree with
  the artifact. A version match alone is not evidence. `UFORGE_LEMOND_PATH`
  may select a byte-for-byte approved runtime; another build, even one
  reporting the same version, cannot assert a persisted space.
- **Backend profile:** health must describe an owned CPU llama.cpp child,
  verified against its process, effective options, mapped backend binaries
  and single GGUF. These prove the tokenizer, checkpoint and execution profile.
  Hashes of child binaries are not evidence for router preprocessing.

[Approved router hashes](../crates/u-forge-core/src/lemonade/embedding_identity.rs)
bind `lemond:openai-embedding-forward:v1`: literal inputs pass through without
retokenization, pooling or normalization by the router. JSON bytes needn't be
identical. Changing approved routers alone doesn't change this space. On a
[pin change](../BUILD.md#lemonade-pin-review), verify archive and extracted
executable digests, review request and result forwarding and rerun the owned
embedding proof. Never accept a version-only fallback.
