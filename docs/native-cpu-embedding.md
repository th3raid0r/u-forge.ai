# Isolated CPU pilot

On x86-64 Linux, this opt-in replaces [ordinary routing](manual-routing-policy.md)
**before discovery**. It exposes direct chat and optionally one standard
embedding lane. No model switching, thinking, ordinary Rig, HQ, reranking,
speech, management or fallback to another server. Graph and keyword search
remain available. The [cached tests](../BUILD.md#private-cpu-proofs) don't
enable this path.

Close the app. In the [XDG profile](../.rulesdir/environment-config.mdc), add
the first key **before** any table. Edit existing sections, don't duplicate
them. This fragment shows flat settings; in a paired profile edit the active
backend's corresponding sections.

```toml
manual_routing_preference = "performance" # or "power_saver"

[chat]
preferred_device = "cpu"
reasoning_control = "request"

[chat.cpu]
model = "Gemma-4-E4B-it-GGUF"
```

Unset `LEMONADE_URL`. Both modes require this exact pin and device: context
2048, ubatch 128, `--threads 4 --parallel 1`, no custom batch size. Conflicting
options or missing evidence leave the pilot unavailable. To return to ordinary
routing, remove the top-level key with the app stopped and restart.

Supply read-only inputs under
`${XDG_CACHE_HOME:-$HOME/.cache}/u-forge/cpu-routing-inputs/`:

- `lemond`, `resources/defaults.json` and `resources/backend_versions.json`
  from the unmodified Lemonade 2026.50.10 Ubuntu x64 embeddable release.
- Extracted llama.cpp b12973 Ubuntu x64 CPU release under `cpu/`.
- `gemma-4-E4B-it-Q4_K_M.gguf` from `unsloth/gemma-4-E4B-it-GGUF`,
  revision `bfc15c382204943c3a8fff0c750b94ae2364d7a3`.

The launcher verifies private copies, constructs its own offline registry
and checks listener ownership before credentialed traffic. The [router and
child proofs](embedding-attestation.md#owned-lemonade-embedding-attestation)
are distinct. Never treat a PID, port, health reply or mutable cache alone
as authority. Don't expose the connection or a general queue.

## Optional standard lane

In the active profile's `models.load_params` entry for
`ggml-org/embeddinggemma-300M-GGUF`, **remove the shipped `batch_size = 2048`**.
The [pilot](../crates/u-forge-core/src/lemonade/cpu_chat/standard.rs) rejects
any explicit batch size or `llamacpp_args`. Keep `ctx_size` and `ubatch_size`
at 2048 or omit them. Then edit the corresponding embedding sections:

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
attest the executing backend, compare the full embedding space before probing, and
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

## Mode changes and recovery

Settings shows requested and effective modes after activation. A new request
revokes unsent work and stops new batches. Coalesce changes to the latest
request. Wait for trusted drain and atomic publication or abandonment of the
entire sweep before persisting. Revalidate the router before rename. If
evidence is lost after rename, report the mode as saved for restart, not
effective now.

Retire only the fenced attempt whose exact owned serving tree is proven gone.
Join transport lifetime and keep the private snapshot until the last artifact
reader exits. Preserve it if retirement is uncertain. Neither logical
cancellation nor an old queue's lifetime proves physical settlement.

## Test-only tool path

The staged desktop entry isn't a UI action. It exercises one read-only
`search_hybrid` call and a framed answer on the same owner. Rig runs the
logical loop; the native driver requires an ordered tool-call terminal,
`[DONE]` and complete HTTP framing before lending the retained reservation.
Validate tool identity, arguments and correlation before dispatch. Recheck
the chat profile before resuming. The live proof qualifies keyword retrieval
only. Don't infer semantic borrowing, broader desktop support or safe overlap.
