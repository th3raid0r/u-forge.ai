# Ordinary standard retrieval versus owned embedding attestation

For ordinary standard retrieval (#208), the interoperability boundary is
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

The [#208 live check](https://github.com/th3raid0r/u-forge.ai/issues/208)
compares FLM, Vulkan and CPU on a disposable 24-pair corpus. This is evidence
for the approved pair, not bitwise equivalence or a general transfer rule.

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

## Approved router artifacts

Both are from the upstream Ubuntu x64 embeddable tarball and implement
`lemond:openai-embedding-forward:v1`.

| Release (upstream source) | Archive SHA-256 | SHA-256 of extracted `lemond` |
| --- | --- | --- |
| [2026.50.5](https://github.com/lemonade-sdk/lemonade/tree/f8298d989b6b1141e9a23f766cccb8d3af29d90c) | `eea91c704f1aa83e88f1497a95f3cb4c394d480e1f67fa6dec436a3f3a499a7b` | `f54905410ea09ecb778fe4e10ddfd390a2cedc225fd53e771966722b9950dada` |
| [2026.50.10](https://github.com/lemonade-sdk/lemonade/tree/25e9884683b17591bf9c3c55cecde5b3dab16adc) | `56deab304c058da23d435bb090baa3ea5af731d76d72b9e68b3798479e357909` | `beffef2e73acffdf08afc3cf502da0fa07bb4e2890e6953260226954af28c03e` |

In both revisions, `src/cpp/server/routes/openai/text/embeddings.cpp`
validates the OpenAI fields, hands the JSON body to `Router::embeddings`,
and serializes the returned response. `src/cpp/server/router.cpp` selects
the backend and passes the same request to its embedding adapter.
`src/cpp/server/backends/llamacpp/llamacpp_server.cpp` forwards it to
`/v1/embeddings` using `WrappedServer::forward_request`
(`src/cpp/server/wrapped_server.cpp`). The router does not tokenize, change
string-array entries, pool or normalize successful float vectors; JSON
serialization need not preserve the wire bytes. Changing between approved
routers does not by itself alter the space. A changed child binary/argument
profile still needs its own compatibility evidence. Runtime or lane metadata
that predates router attestation is not proof of this contract.

When changing the pin, verify the archive and extracted executable hashes,
review the exact source's routing and output paths, and run the owned
`lemonade::embedding_identity::tests` with only the private EmbeddingGemma
model and CPU backend fixture. The live test compares both single and batch
OpenAI string-array requests with the directly attached child
(per-coordinate absolute tolerance `1e-6`) and checks retrieval after a
backend restart. The override fixture changes a real executable's bytes
without changing its reported version and requires attestation to fail.
Never add a version-only fallback.
