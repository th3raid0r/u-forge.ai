# Lemonade admission and cancellation

[Routing](manual-routing-policy.md) selects a candidate. The [serving owner](../crates/u-forge-core/src/lemonade/serving_admission.rs)
decides when it can execute. All Lemonade connections in this process share
one conflict table, including replacement queues. A second URL, credential,
model slot or device name doesn't buy independent capacity. This coordinates
our requests, not other clients of the server.

## Order and lifetime

Acquire the chat profile gate **before** generation admission. Serialize
activation, then allow [compatible chats](#parallel-chat) through the gate.
Hold each generation grant through streaming and the entire Pi tool loop.
Pass it into the provider; don't acquire it again at a worker. Unprofiled
providers acquire their own grant. Speech shares the table. Whispercpp tries once at
provider entry and reports `FabricBusy`; other speech waits.

[Conflicting waiters](../crates/u-forge-core/src/queue/admission.rs) normally
run FIFO. Generation may pass each older bulk waiter once at a released
attempt boundary. It cannot interrupt a running batch. Grant all needed
resources together and never hold the state lock across I/O.

Arm **each POST** before dispatch can send. Before that point a confirmed
unsent request can release its claim. Afterwards distinguish three outcomes:

- **Logical end:** cancellation or receiver loss stops publication. The
  transport retains the claim and drains the same exchange. Acknowledged
  profile changes still count. Don't replay a chat POST.
- **Confirmed completion:** a complete decoded synchronous result settles
  service even if its shape fails validation. Streaming chat requires the
  ordered final choice, `[DONE]` and clean body end. Allow the pinned proxy's
  single duplicate canonical marker, not arbitrary trailing events. A Pi
  finish event isn't transport completion.
- **Uncertain completion:** a disconnect, ambiguous reply or expired drain
  ends the ordinary request, not the whole service. Release its reservation
  after local cleanup without assuming Lemonade stopped. Never replay the
  turn. On the next request use the live profile check below; report a busy
  or unavailable response to that caller. The [isolated pilot](native-cpu-embedding.md)
  retains its separate fence and proof of retirement.

Ordinary SSE delegates field decoding to `sse-stream`. Keep the raw framing
guard: complete LF/CRLF blocks up to 1 MiB including comments, strict UTF-8,
no bare CR or incomplete tail. Tool name or argument content counts toward
first response; role, ID and keepalive alone don't. Management needs a named
job terminal, not 100%, EOF or chat's marker. Losing the progress observer
doesn't cancel a durable job. Keep the guard until the decoder exposes raw
bytes, strict fields, a hard size limit and unfinished input at clean EOF.
Keep direct JSON for [flat sampling extensions](https://github.com/lemonade-sdk/lemonade/blob/v2026.51.5/docs/api/openai.md#post-v1chatcompletions)
until the SDK preserves keyless authorization, timeout and no-retry behavior
without custom mapping. Pi's adapter also needs backpressure, cancellation
and independent transport settlement.

## Activation under the grant

Discovery can list models without health. Reuse requires fresh healthy
residency with matching identity, device classes and effective load options,
including generated backend arguments. Otherwise issue at most one declarative
load and recheck health before chat proceeds. An acknowledgement isn't evidence
of effective options. Lemonade owns same-registration replacement. A policy
handoff alone doesn't unload anything. A cold HQ load needs known spare
embedding capacity; don't speculate about eviction. A pinned occupant counts.
[FLM has one slot per type](https://github.com/lemonade-sdk/lemonade/blob/v2026.51.5/src/cpp/server/router.cpp#L1226-L1241)
even with a higher server limit. Reconcile a resident HQ model in its own slot.

Apply [local or remote consent](manual-routing-policy.md#local-models-only)
before content leaves the client, including continuations and singleton retries.
Keep request, health and release names distinct:

- Keep the selected ID on the wire. For a bare name [check](https://github.com/lemonade-sdk/lemonade/blob/v2026.51.5/src/cpp/include/lemon/canonical_id.h#L13-L29) `user.`, `extra.`,
  then `builtin.`; only a 404 advances. Require import evidence for `extra.`.
  Real registrations precede aliases. Only after excluding direct winners can
  a verified alias chain establish a downloaded target with matching recipe
  and checkpoint. Qualified direct selections stay exact.
  Resolve explicit loads under the grant before forming backend options.
  Use the verified recipe over suffix guesses. A direct embedding provider
  may retain an alias target's identity, not permission for reuse: check
  each declarative load acknowledgement.
- Health uses the public name. A direct load echoes the request; an alias
  load or refusal can name the target cache key (`user.X`, `extra.X`, or
  bare `X` for a built-in). Reject aliases to shadowed built-ins: resolving
  the [rewritten bare key](https://github.com/lemonade-sdk/lemonade/blob/v2026.51.5/src/cpp/server/model_manager.cpp#L767-L770)
  can select a different model. Release a built-in by
  `builtin.X`. Never accept a changed name on prefix or weight similarity.
- A complete, correlated refusal before execution (missing/unsupported model,
  capacity, residency or explicit pre-start rejection) makes that model
  unavailable without retry or fence. Match status, type, code, parameter and
  model. The pin's exact `403 admin_required` before resolving backend arguments
  applies **only** to `/load` with `llamacpp_args`. Don't retry without those
  options. Generic or truncated failures don't prove refusal.

## Indexing, search and tools

Ordinary embeddings and reranking enter admission directly. Custom providers
share a FIFO per compatible cohort. A worker count isn't a hardware budget.

**Bulk:** standard, HQ, rebuilds and rechunking share one producer window
across queue generations. Keep demand through retry and ordered assembly.
Full batches, tails and fallback singletons are all bulk. Release execution
between attempts, including before retrying malformed batch indices singly.
Recheck registration, live profile and [space](embedding-attestation.md)
each time. Only explicitly retryable, confirmed-quiescent failures get bulk
backoff (100 then 200 ms, three attempts total). Never publish a partial
replacement. Producer retirement can precede transport drain.

**Independent searches:** one foreground inference stage and one ad-hoc
submission can be outstanding across ordinary queues. Excess demand fails
fast. The [profile wait policy](manual-routing-policy.md#search-and-indexing)
bounds admission, not inference. A denied semantic grant skips later inference;
retain keyword and fused evidence. Ordinary ceilings are 64 KiB per query and
128 rerank documents totaling 2 MiB; adapters can impose smaller limits.

**Assistant:** after a successful chat terminal and clean HTTP body end,
Pi can await multiple searches before the next model request. Each configured
Standard, HQ or rerank stage uses its own provider claim and borrows only
from that run's paused reservation. Other conflicts still fail fast. This
isn't stream interruption and doesn't spend its allowance. The provider
keeps its normal activation and permission checks. The child holds the
parent through transport drain; close the pause before revalidating the
chat profile for continuation.

Coalesce committed mutation IDs for cancellable indexing after release;
missed work remains recoverable through [projection tickets](../ARCHITECTURE.md#from-commit-to-search).

## When can requests overlap?

### Parallel chat

When loading a chat model on owned Gufo, llama.cpp or Loom, request up to three
[simultaneous requests](https://github.com/lemonade-sdk/lemonade/blob/v2026.52.0/docs/guide/configuration/multi-model.md#parallel-requests)
on one registration. For an explicit context, divide the estimated available
KV budget by the requested window. Never shrink the window to fit more chats.
Leave automatic memory sizing to Lemonade. Don't override an external server
or explicit llama.cpp parallel arguments. Don't reload a matching resident
just to increase capacity.

A fresh matching health row must report per-request context and a request
count, with separate KV or queueing on overflow. Otherwise use serial admission.
The grant belongs to one run, including cancellation drain, not a conversation
ID or a reserved cache slot. A matching connection and load profile can share
that capacity across queues and the Assistant, including image parts on a
compatible vision registration. Every run has a separate stream, tool state
and cancellation token. A load or unload needs exclusive admission again.
Cache reuse depends on matching prompt prefixes, not the number of requests.

### Other workloads

**Placement.** Stock discovery doesn't prove isolation. CPU, integrated GPU
and XDNA can share host RAM; count staging and partial offload too. A trusted
[placement probe](../crates/u-forge-core/src/lemonade/topology.rs) must bind
each exact resident registration to a live worker incarnation and all material
memory domains. Use stable host identity and canonical PCI addresses for
dedicated memory. Restart on the same port invalidates evidence. Missing or
stale evidence means exclusive execution.

For [a two-worker deployment](https://github.com/th3raid0r/u-forge.ai/issues/277),
provision two direct `embeddings` registrations and enough slots on the
server. Attach `PlacementProbe` before building providers. Supply exact
`SelectedModel`s and load-time devices (`llamacpp_device`, e.g. `Vulkan0`,
only for llama.cpp). Don't send device flags in inference bodies or to FLM
or Loom. Changing device on one registration replaces its profile after drain;
a second device requires a second name.

A standard companion requires distinct downloaded registrations, the same
logical model and verified space, no exact pin, sufficient slots and disjoint
live claims. Two aliases aren't two registrations. One llama.cpp device and
enabled FLM can qualify; two llama.cpp devices require explicit integration.
Only a second real batch triggers a nonwaiting activation attempt. Fall back
to serial work if unavailable. Recheck both bindings at paired boundaries;
never load under a narrowed grant. Join in input order, cancel the sibling on
failure and keep search on the primary.

**Stream interruption.** There is no default live estimator. To admit a
competing warm standard query or rerank, bind expiring evidence to the exact
turn, claim, model, worker, profile and workload. Open on nonempty text or
reasoning, close on finish or drain. Recheck at dispatch; never load or retry
under this allowance. Only one stage at a time, each once per pipeline, up to
1,024 query bytes and 20 documents totaling 16 KiB. Charge positive estimates
of **added stall** at grant: at most 25 ms per operation and 50 ms across all
callers on the reservation. No refunds or resets on cancellation, pause or
evidence updates. A burst may pass only bulk already blocked by its stream.
HQ, indexing and unbound tools don't qualify. Require [matched measurements](inference-fabric.md#calibrate-the-user-search-interruption-budget)
before enabling overlap; request timing alone proves neither independence nor stall.
