# Ordinary Lemonade retrieval: service boundary

Use `LemonadeConnection::serving_admission()` for ordinary retrieval, including
constructors that start from a URL. A provider, queue, lane, endpoint alias or
replacement generation is **not** an independent execution domain. The
[transport driver](fabric-admission.md) owns the claim, not the result handle.
This contract does not replace the stricter staged native CPU protocols.

- Hold one reservation from live profile inspection through dependent load,
  probe or inference. Do not use the catalog's `already_loaded` IDs as profile
  evidence. Neither a routing handoff nor a completed batch unloads a model.
  Concrete profiles use the [ordinary alias and registration checks](ordinary-generation-admission.md)
  when the selected name is absent. Keep the request ID, check the public
  health row, and use a verified canonical alias target for load replies and
  automatic-load refusals only within this reservation. For a qualified
  `builtin.X` alias target, check the downloaded `/models/builtin.X` row,
  recipe and checkpoint. The [pin uses the bare cache key](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/models/entry_identity.cpp#L65-L83)
  `X` in replies even when a shadowed built-in appears as `builtin.X` in health.
  Direct constructors have no catalog checkpoint. When a load acknowledgement
  or a typed refusal names a different model, verify the alias chain and target
  registration before settling the exchange. This adds no metadata requests
  to ordinary successful batches. Without that evidence require the requested
  name. No alias lookup establishes a vector space.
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
- A 32-text batch, a tail and its singleton fallback are all bulk. Backoff
  holds no execution grant. Never give a retry or a candidate its own allowance
  to interrupt a stream. Independent queries and unbound tool searches get no
  speculative overlap and no right to borrow a paused chat reservation. Limit
  admission wait and preserve lexical/RRF results on unavailable stages.
- Scheduler eligibility is not embedding identity. Require the existing live
  attestation and lane checks before persistent publication or ANN. Unknown
  spaces remain available only for ad-hoc inference. Keep standard-before-HQ,
  ordered batch assembly and cancellation-ordered atomic lane publication.

## Queue and failure policy

`queue/retrieval.rs` hands the concrete service adapter directly to the
builder's Tokio executor. Select the first eligible registration only **after**
checking the entire cohort's identity. Custom providers (including benchmark
wrappers) keep the generic worker lifecycle; their EWMA and stealing cannot
select or steal a concrete service job. Retire that compatibility path when
those adapters have a typed admission and measurement contract of their own.

There is one outstanding bulk submission, one ad-hoc submission and one
foreground stage across ordinary queues. Excess foreground/ad-hoc work gets
`FabricBusy`, not an unbounded queue. Ordinary query inputs stop at 64 KiB;
reranking accepts at most 128 documents totalling 2 MiB. These are safety
ceilings, not throughput targets. The shared owner allows a foreground stage
to wait up to 250 ms for admission, not including service. A denied semantic
stage does not renew the wait for HQ or reranking. Unbound search cannot borrow
a retained turn. No limit here grants any overlap with conflicting generation.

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
