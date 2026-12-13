# Ordinary Lemonade retrieval: service boundary

Use `LemonadeConnection::serving_admission()` for ordinary retrieval, including
constructors that start from a URL. A provider, queue, lane, endpoint alias or
replacement generation is **not** an independent execution domain. The
[transport driver](fabric-admission.md) owns the claim, not the result handle.
This contract does not replace the stricter staged native CPU protocols.

- Hold one reservation from live profile inspection through dependent load,
  probe or inference. Do not use the catalog's `already_loaded` IDs as profile
  evidence. Neither a routing handoff nor a completed batch unloads a model.
  Lemonade owns backend selection at load, busy protection and residency.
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

This is an application ordering contract, not evidence of physical placement,
calibrated overlap, speedup, or quiescence of unrelated clients. Replace the
single shared demand bound only with independently addressable, verified
placements and matched workload evidence.
