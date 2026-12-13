# Fabric admission: staged core integration

The [topology adapter](lemonade-topology.md) currently proves only a
server-exclusive claim. Different endpoint URLs are not evidence of disjoint
hosts. Keep one admission owner above the serving queue generations and do not
use a target, a provider, or a queue handle as an independent admission domain.
Routing admission is separate from model residency and the chat profile lock.

## Bulk producer demand (#112, first slice)

`InferenceQueue::embed_bulk_with_cancellation` drives standard and HQ sweeps
and edit/rechunk. The persistent lane first checks the verified embedding
space (#110); a matching dimension, worker name or recipe is not proof.
Lemonade has no proven independent compatible pools. All bulk producers share
one process-local submission slot across lanes, endpoints and queue rebuilds.
Other adapters without topology evidence use the same conservative bound.
`embed_many` also uses that bound for its individual jobs; interactive single
embeddings and other capabilities still use their existing paths.

A producer takes demand before constructing the next request from its text
snapshot. A healthy sweep sends 32 ordered inputs per batch (including 32
provider requests for 1,024 inputs), plus an unpadded tail if needed. The
snapshot and completed vectors remain staged for the existing atomic lane
publication rather than writing each batch. Standard completes before HQ in
a sweep; a rechunk publishes the replacement text, FTS and eligible vectors
together. A malformed Lemonade batch index/count can fall back to sequential
single requests in the same bulk job. Per-job retry limits are unchanged.
Dropping or cancelling a producer doesn't free its outstanding demand slot
until the queue worker retires the job locally.

**This is an enqueue bound, not a fabric lease.** It does not guarantee backend
idle on cancellation, timeout, error or receiver drop. It does not admit
work against ongoing chat/search, activate providers differently, or enable
app-wide exclusion. The integration below concerns that physical routing and
transport boundary, not the local producer limit.

### Handoff to transport and activation

- At the worker/provider boundary, route the bulk job (including
  `embed_many`, tails and fallback singles) as bulk, not as user search. Keep
  submission pressure bounded while routing only inside the compatible
  #110 cohort. Replace the one-slot policy only when disjoint placement and
  capacity are established for eligible routes.
- Move actual embedding attempts behind the shared serving owner and
  transport drain from [#141](https://github.com/th3raid0r/u-forge.ai/pull/141)
  only once the adapter can classify transport outcomes. Keep the claim
  through the attempt, including any required activation; on logical
  cancellation let owned I/O drain separately, and fence uncertainty with
  the matching handle. A returned/dropped client future or ready health
  snapshot cannot discharge a claim. Move retry ownership from
  `queue::workers` to admission at cutover: no nested retry loops, release
  before backoff and re-admit each retry. Apply admission at each fallback
  wire request without recursively acquiring a claim already held by the
  same attempt; none of those singleton requests receive interactive priority.
- Defer the eager load/probe in `ProviderFactory::build_embedding` and HQ
  construction until activation can run under the claim. Select and
  revalidate a live effective profile and its vector-space evidence before
  dispatch, and do not warm every alternative on a one-slot runtime or change
  external residency limits. Use the existing model load-options path for
  any measured engine parallelism; verify effective llama.cpp arguments and
  user-argument precedence on the actual load payload, and never send
  llama.cpp flags to FLM. Request batching is not engine batch/ubatch or
  thread configuration. Rerun the owned-runtime backfill benchmark before
  the later routing/policy cutover.

## Implemented core behavior

`queue::admission::FabricAdmission` is cloned across adapters; each clone uses
one conflict table. A complete claim is granted or not granted under one short
state lock. The lock is never held across I/O. FIFO applies among conflicting
waiters except that pending generation may pass each older bulk waiter once
at a released batch/attempt boundary. It cannot preempt an active attempt.
Grants that consume a bulk bypass wake waiters after unlocking: a different,
now-ineligible generation may no longer be holding up disjoint bulk work.
Verified disjoint claim sets can progress independently in fixtures; there is
no production constructor for them. Different URLs, worker names and candidate
placement sets cannot narrow a Lemonade claim.

The staged owner, policy-selecting entry points, attempt outcomes, and chat
reservation are crate-private to `u-forge-core`. Trusted adapters choose
exclusive work, bulk embedding, or user-search stages; only the chat driver
holds the reservation and reports turn boundaries from actual backend work.
Future caller wiring must expose typed operations, not the owner, generic
provider closures, or borrow/recovery handles. Queue submitters do not pass
claims, priorities, estimates, or an agent exemption. Jobs served as bulk stay
bulk even if split into singleton requests. The 250 ms user-search limit is
only a per-stage **queue-wait** deadline; the caller may degrade that stage to
FTS/RRF. Provider timeouts and cancellation remain separate. A confirmed turn
boundary lets the chat driver lend execution to a single awaited search stage
while retaining its reservation. The child only ignores its own paused
parent, never an unrelated blocker or uncertainty fence, and fails fast rather
than waiting with a parent reservation. The driver must check residency under
admission and revalidate its chat profile before reuse.

Adapter outcomes distinguish confirmed quiescence, confirmed not sent, and
uncertainty, independent of the client result. The boundary is conservative:
once it calls the attempt factory, cancellation or task drop is ambiguous
unless the adapter has already established quiescence or reported `NotSent`.
The claim turns into a fence before waking conflicting work. The adapter gets
an opaque recovery handle before each attempt and must retain it with that
attempt's transport identity when sending, including activation. The owner
retains fences across rebuilds. Recovery must use that handle after correlated
backend completion, validated idle, or proven teardown of the affected serving
tree. There is no fence discovery or clear by scope. An old handle cannot clear
a newer fence, even for a later turn on the same retained reservation. A call
before fencing is a no-op: if evidence arrives while the attempt is still
unwinding, retain it with the handle until local completion or drop. Ordinary
health, disconnect, and elapsed time are not evidence.

Clearing an awaited child's fence removes only that child. A still-valid,
uncancelled parent remains reserved and may resume after profile revalidation.
Clearing a fence on the parent's own turn instead removes the parent
reservation. The driver must abandon that reservation and acquire anew before
running another turn or lending to a child.

The bulk helper retries only explicitly retryable quiescent failures, at most
three total attempts (100/200 ms backoff). It releases before each backoff and
re-admits for every attempt. This does not establish exactly-once execution.

## Added-stream-stall policy

The 25 ms per-operation and 50 ms semantic-plus-rerank limits are estimates
of **added stream stall**, not provider timeouts. The current executable
allowance for conflicting user-search overlap is **zero**. When a calibrated
path is considered, in addition to the 25/50 ms per-stage/per-search bounds,
cap the cumulative charge across **all** callers at 50 ms per retained chat
reservation. Allow at most one overlapping stage at a time, and do not reset
the allowance on the next query, retry, turn, or pause. A charge must include
expected retries and any activation; require matched warm route/shape evidence,
measured input/candidate caps, and unchanged residency. Missing or stale evidence
means wait/degrade, not an assumed zero estimate. An awaited child is not an
interruption of its own confirmed-paused stream; this gives it no authority to
interrupt other streams. See the [paired baseline](inference-fabric.md#calibrate-the-user-search-interruption-budget).

## Deferred integration

The existing dispatch, worker selection, batching, startup, direct chat and
Rig paths are unchanged. Integrate the #110/#138 worker set, attach the owner
above queue generations, and move real adapters to it before claiming
app-wide exclusion. #112/#113 own the caller and chat/profile wiring,
residency/capacity decisions, and STT fail-fast behavior. Wire transport-specific
drain under the claim where supported (independent of logical cancellation),
bounded cleanup, and correlated recovery; no live transport proof or recovery
adapter is included here. Report admission wait, activation and provider
service separately with content-free route/policy/active-count diagnostics at
that cutover. No calibrated overlap, live performance/batching regression
verification or production routing change is included.
