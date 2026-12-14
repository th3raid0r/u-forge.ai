# Native CPU standard embedding pilot

The existing [native CPU chat opt-in](manual-routing-policy.md) is chat-only
unless the profile also requests the exact standard model. Add to the existing
XDG `u-forge.toml` tables (do not duplicate a table):

```toml
[embedding]
native_cpu_standard_model = "ggml-org/embeddinggemma-300M-GGUF"

[embedding.standard]
llamacpp_device = "cpu"
```

This key has no effect on ordinary routing. It does not change the embedding
lane settings, replace a model, or authorize an accelerator, HQ, reranking,
speech, Rig, external-server use, or downloads. It requires x86-64 Linux, CPU
allowed for standard embedding, a 768-dimensional index, no conflicting model
classification/preferences or load options, and the existing exact chat
profile. Remove just `native_cpu_standard_model` and restart to return the
pilot to chat plus keyword search; the Settings opt-out still takes effect on
the next launch. Neither operation rebuilds or resets an index.

## Qualification and fallback

Supply `embeddinggemma-300M-Q8_0.gguf` in the same XDG
`u-forge/cpu-routing-inputs/` directory as the pinned chat inputs. Qualified
revision: `0f741b5a6585bd53aeb15cd1372c56f2a0f65e12`, SHA-256
`b5ce9d77a3fc4b3b39ccb5643c36777911cc4eb46a66962eadfa3f5f60490d63`.
The launcher verifies its independent copy and uses a local registry for
exactly that checkpoint in the same private offline Lemonade 2026.50.10 /
llama.cpp b12973 session as chat. It does not copy a user catalog or consult
other caches. The verified embedding profile uses context 2048 and the
matching micro-batch, not additional application workers or a new global
residency setting.

A populated lane without recognizable provenance or with a different known
model/checkpoint is rejected before embedding activation. After admission,
attest the executing backend, compare the full #110 space before probing, and
validate the dimension probe before exposing the lane. An empty lane binds at
its first successful publication, not at startup. Recheck the space at query
and publication time; a distinct model, checkpoint, effective profile or
unidentified populated lane never silently replaces vectors. Missing or
incompatible evidence is reported in the desktop and leaves Words/FTS and
existing vectors intact. If the physical terminal itself is uncertain, retire
or fence the private tree rather than opening an alternate session.

## Scheduling and retirement

Only the typed standard embedding queue reaches the desktop. Startup, import,
manual sweeps and eligible rechunks use ordered batches of up to 32 texts
(16 with Balanced or 8 with Responsive at launch), including a partial tail.
They retain one bounded outstanding bulk submission and the existing atomic
lane publication contract. Existing HQ rows are not deleted by a standard-only
rechunk. Search takes the independent user origin and requires a resident
profile. Under same-session contention, it skips semantic work rather than
waiting behind bulk or interrupting chat; Best Match can still use FTS even
with a saved semantic-only weight. Rig is not allowed to borrow the slot.

The #146 transport's server-exclusive claim is the physical boundary. The
#152 first-send policy slot is also shared: it admits a fixed, attested
companion without turning chat preference into an embedding model selector.
Mode requests revoke prepared sends and stop new batches; an active bounded
sequence (including fallback) retains its physical claim to trusted terminal
or fence. A mode cannot persist between batches of an atomic sweep or during
its publication. If a request interrupts that sweep before its tail starts,
the partial results are discarded. Logical cancellation can end the wait
before wire drain, but cannot write stale vectors, release the physical claim
or advance the mode. Retirement detaches the joint gate, joins active native
transport lifetime, and releases only the fenced attempt whose exact owned
tree was proven gone. The private snapshot is removed after that proof and
the last artifact reader, even if an old queue or its executor remains alive.
If retirement cannot be confirmed, keep the snapshot as evidence. There is
no retry to an unmanaged queue or server.

The [combined cached proof](../BUILD.md#desktop-cpu-embedding-pilot-proof) is
functional evidence for this cohort only, not a claim of calibrated overlap,
throughput, energy, or readiness for broader cutover.
