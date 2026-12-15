# Ordinary Lemonade retrieval: service boundary

Use `LemonadeConnection::serving_admission()` for ordinary retrieval, including
constructors that start from a URL. A provider, queue, lane, endpoint alias or
replacement generation is **not** an independent execution domain. The
[transport driver](fabric-admission.md) owns the claim, not the result handle.
This contract does not replace the stricter staged native CPU protocols.

- Hold one reservation from live profile inspection through dependent load,
  probe or inference. Do not use the catalog's `already_loaded` IDs as profile
  evidence. Neither a routing handoff nor a completed batch unloads a model.
  Keep the requested ID on the wire. A [snapshot name wins before alias resolution](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/models/store.cpp#L64-L95),
  even when the alias remains listed. Check qualified registrations for
  the request itself first: a bare lookup can echo either kind of name.
  A direct winner uses its own recipe and checkpoint and echoes the request
  in replies. Only after all requested registrations return 404 may the
  [alias chain](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/routes/internal/aliases_list.cpp#L64-L85)
  select a downloaded, checkpoint-bearing registration with the same recipe.
  The [pin's registration order](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/include/lemon/canonical_id.h#L13-L29)
  is `user.`, `extra.`, then `builtin.`. For a bare target, only a qualified
  lookup returning the bare public winner counts; only a 404 advances to the
  next source. Direct qualification selects that registration even when
  shadowed. Require [import metadata](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/include/lemon/models/scan_catalog.h#L15-L17)
  for `extra.` models. Use the [public ID](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/models/entry_identity.cpp#L57-L83)
  for health. [Alias load replies](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/model_manager.cpp#L767-L770)
  and automatic-load refusals instead name the cache key: `user.X`, `extra.X`
  or bare `X` for a built-in. A prefix alone proves nothing.
  If the public ID of an alias target is `builtin.X`, the pin rewrites the
  alias to `X` and [resolves it again](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/routes/lemonade/load/load.cpp#L190-L206)
  to the [public winner](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/models/store.cpp#L110-L116),
  not the selected built-in. Reject that alias before reuse or dispatch even
  when the built-in isn't downloaded: the alias listing can report the bare
  winner's download state. If discovered only after a POST, this ambiguity
  cannot verify a changed reply name.
- Direct explicit loads resolve under admission **before** forming backend
  options. Confirmed recipes override suffix inference, never a catalog
  selection. A direct embedding provider retains the expected name, recipe and
  checkpoint, not authority to reuse a resident alias. Each subsequent alias
  batch must still receive a matching declarative load acknowledgement,
  without repeating discovery. Direct inference without a load checks a
  changed refusal name under the same grant; successful batches need no
  lookup. Without proof require the requested name. No alias establishes a
  vector space.
  Lemonade owns backend selection at load, busy protection and residency.
  Before a cold HQ load, check live embedding occupancy under that same claim.
  Require a free slot rather than predicting an eviction; a pinned occupant
  still consumes a slot. [FLM has one slot per type](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/router.cpp#L1226-L1241)
  even with a higher server limit. Unknown capacity or occupancy defers HQ.
  Reconciling the same resident HQ model can use its own slot, but its ID
  alone still cannot authorize profile reuse.
- Arm each POST separately. For ordinary synchronous inference a complete,
  decoded operation response on the same request is service completion. Check
  result count, indices and vector shape separately from that completion.
  A possibly sent exchange lost to a disconnect, timeout or ambiguous response
  is not complete. Drain under the claim on logical cancellation and leave
  unresolved uncertainty fenced; another queue or a health read cannot clear it.
- A full batch, a tail and each fallback singleton are all bulk. If a decoded
  array has the wrong count or indices, release execution before fallback.
  Each singleton waits for a fresh bulk grant, so waiting generation can enter
  before the first singleton and between later ones. Recheck the live profile,
  embedding space and local registration under each grant. The original alias
  target constrains the result but cannot prove current residency. Keep one
  demand permit, job and provider-attempt measurement; assemble in input order
  and publish nothing on cancellation or failure. Backoff holds no execution
  grant. Never give a retry or a candidate its own allowance
  to interrupt a stream. Independent queries and unbound tool searches get no
  speculative overlap and no right to borrow a paused chat reservation. Limit
  admission wait and preserve lexical/RRF results on unavailable stages.
- Scheduler eligibility is not embedding identity. Require [service identity or native proof](embedding-attestation.md)
  and transactional lane checks before persistent publication or ANN. Unknown
  spaces remain available only for ad-hoc inference. Keep standard-before-HQ,
  ordered batch assembly and cancellation-ordered atomic lane publication.

## Queue and failure policy

`queue/retrieval.rs` hands the concrete service adapter directly to the
builder's Tokio executor. Select the first eligible registration only **after**
checking the entire cohort's identity. Custom providers (including benchmark
wrappers) share a FIFO within the eligible cohort. Service jobs never enter
that FIFO. The staged native adapter has its own singleton worker for bulk
and ad-hoc work, not a second route for ordinary service jobs.

Ordinary queues share one [bulk window](fabric-admission.md#bulk-producer-demand-112),
one ad-hoc submission and one foreground stage. Excess foreground/ad-hoc work gets
`FabricBusy`, not an unbounded queue. Ordinary query inputs stop at 64 KiB;
reranking accepts at most 128 documents totalling 2 MiB. These are safety
ceilings, not throughput targets.

Backend Settings → Search inference applies to independent desktop searches.
Each queue snapshots the active power profile's `workload.search_admission`.
The default (`bounded`) waits up to 250 ms for each serving grant. With
`immediate`, standard, HQ and rerank each try the same ordered grant once.
Busy means unavailable, not a provider failure or timeout. A denied semantic
stage skips subsequent inference. Completed evidence and reciprocal-rank
scores survive. The core pipeline honors alpha (no keywords at 1). The
desktop's separate Best Match retry for empty semantic-only results is
unchanged; Semantic mode does not retry. Unbound tools keep bounded
admission and cannot borrow a retained turn.

Neither option grants priority, permits overlap by itself or bounds total
latency. Only the [warm-stage budget](fabric-admission.md#added-stream-stall-policy)
can authorize a competing search. An exclusive grant can still involve model
activation and delay a later stream. Stream impact requires separate hardware
calibration.

One decoded result with invalid shape may fail the job or trigger the existing
bounded retry/fallback. A complete, correlated [Lemonade load refusal](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/services/model_loader.cpp#L111-L266)
(missing or unsupported model, residency conflict, pinned slots or explicit
pre-start refusal) makes that model unavailable without retry or fencing.
Require the expected status, error type, code, model parameter and requested
model on the same exchange. This includes [automatic loading before inference](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/core/api_route.cpp#L736-L756)
on embeddings and rerank. The shared [ordinary load contract](ordinary-generation-admission.md)
also accepts the pin's exact `403 admin_required` denial **only** on `/load`
with explicit or generated `llamacpp_args`. The server rejects those arguments
before resolving a model. Do not retry without the requested options. A generic
403, the same denial on an inference route, or an incomplete or oversized body
remains unconfirmed and fences conflicting service. A connection failure
before dispatch does not require a drain. The ordinary
adapter has no authoritative recovery signal for an ambiguous on-wire request;
it does not clear a fence on a health read, queue rebuild or timer.

This is an application ordering contract, not evidence of physical placement,
calibrated overlap, speedup, or quiescence of unrelated clients. Replace the
single shared demand bound only with independently addressable, verified
placements and matched workload evidence.
