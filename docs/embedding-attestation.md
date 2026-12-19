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
limits cannot be recovered. Never relabel existing vectors. The CPU pilot uses
the same Standard registration. HQ remains a separate space.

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

## CPU embedding compatibility

The [CPU pilot](native-cpu-embedding.md) verifies its private inputs when
staging them. For serving, the selected connection supplies the catalog,
load acknowledgement, health and embedding responses. The registered
llama.cpp Q8_0 model with 2048 context uses the existing Standard identity;
keep its serving name distinct from the index key. Check the resident
checkpoint, recipe, device and effective options before reuse and after a
request. A missing resident may be loaded for indexing, not during pilot
search. Reject a mismatched reply model, invalid width or non-finite values.

An existing compatible Standard index needs no rebuild. The old CPU v2
digest does not disclose its preprocessing profile. The pilot leaves those
rows intact and offers chat and keyword search. To replace them, opt out
of the pilot, restart with ordinary Standard EmbedGemma retrieval and let
the desktop recompute the index. See [explicit repair](#explicit-index-repair)
for a manual refresh. Return to the pilot after the replacement commits.
