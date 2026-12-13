# Fabric admission: staged core integration

The [topology adapter](lemonade-topology.md) currently proves only a
server-exclusive claim. Different endpoint URLs are not evidence of disjoint
hosts. Keep one admission owner above the serving queue generations and do not
use a target, a provider, or a queue handle as an independent admission domain.
Routing admission is separate from model residency and the chat profile lock.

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
uncertainty, independent of the client result. The generic admission helpers
conservatively arm at the attempt factory; the staged transport below arms
only at dispatch eligibility. If an armed attempt ends or is dropped without
trusted evidence, the claim becomes a fence before conflicting work can enter.
The adapter gets an opaque recovery handle at arming and must retain it with
that attempt's transport identity when sending, including activation. The owner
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

## Staged serving context and transport drain

`LemonadeConnection::serving_admission()` derives an exclusive claim from the
connection's normalized API base and returns a handle on the process-wide
Lemonade conflict table. The API base describes the route; it never keys a
separate pool. Replacing or dropping all connections, changing credentials or
switching to an embedded port does not reset the owner. This deliberately
serializes unverified hosts and aliases and also propagates an unresolved
fence across them. It does not coordinate other clients or processes.

The private owned transport driver now exercises that context for one
exclusive exchange. Read-only preparation and any known local first-send wait
hold the reservation without arming an attempt. Cancellation, receiver drop,
panic or runtime task drop there releases the reservation; there is no exchange
to drain or fence. Readiness yields a dispatch factory. A short permit orders
the explicit possibly-sent transition with cancellation, and the driver checks
that the result receiver is still open at handoff. Neither the admission lock
nor the permit is held through transport calls or polls.

From that handoff, opaque dispatch may have sent even in its synchronous
factory. The adapter must establish trusted terminal evidence; neither a
logical result nor first poll is proof. On cancellation or receiver drop the
owned driver retains the execution claim, signals the adapter to stop publishing
(including blocked sends), and continues polling the same exchange for up to
five seconds for a cooperatively polled exchange. This is a cleanup bound,
not a provider timeout. The logical caller does not join the drain. Cleanup
never polls a known local first-send barrier, starts a replacement request or
retry, publishes a result, or writes to the graph. An unconfirmed terminal,
expired drain, panic or task drop
after arming installs the exact-attempt fence before competing work can enter.

Transport adapters must correlate completion with the exact on-wire exchange
and retain its recovery handle at dispatch. A fully torn-down **owned**
serving tree can be evidence for the attempts known to belong to that tree;
it is not authority to reset the conflict table. The existing embedded
shutdown is best-effort and does not certify the tree, so this slice does not
clear on shutdown, a PID change, or the `Embedded` ownership flag. There is
no live recovery adapter or verified completion rule for Lemonade HTTP/SSE in
this slice. Without proof, cutover callers must fail closed/degrade, not use
an external health or residency snapshot, proxy EOF, disconnect, or elapsed
time as a substitute. The included barriers use mock exchanges only.

## Staged direct-chat adapter (#113)

Do not switch just the desktop direct-chat button to admission. The profile
picker, startup activation, eager queue construction and queued generation can
still touch the same runtime; Rig, embedding, rerank and speech are other
unadmitted entrants. The direct HTTP adapter must be exercised in isolation
before those callers switch together or are excluded by construction.

For the app's pinned router, [Lemonade 2026.50.10 at `25e9884`](https://github.com/lemonade-sdk/lemonade/tree/25e9884683b17591bf9c3c55cecde5b3dab16adc),
[`/load` for a concrete model](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/routes/lemonade/load/load.cpp#L292-L308)
returns its success JSON after the synchronous router load. In contrast,
[the SSE proxy](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/streaming_proxy.cpp#L315-L452)
can terminate HTTP framing on error and can synthesize `[DONE]` after a clean
upstream transfer. Neither HTTP success/EOF nor the sentinel alone establishes
successful inference. Disconnect can abort forwarding without acknowledging
engine stop. The route must validate terminal choice data, the protocol end
marker and HTTP framing; all ambiguous failures must remain fenced.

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
Rig paths are unchanged. Before claiming app-wide exclusion, adapt all of
these paths and any load/unload/picker activation that can race with them:

- **#112 (standard/HQ, backfill and search):** consume the same connection
  context across worker generations, including build-time probes. Adapt the
  transport driver to the existing bulk and user-search admission paths, not
  a nested exclusive acquire. Keep real engine batches and the bulk label
  through retry and singleton fallback; re-admit between retry attempts, not
  during an in-flight drain. Verify residency and embedding attestation under
  admission and keep publication gated on the current logical job. If load and
  inference must share one claim, don't release it between the exchanges.
- **#113 (direct chat and Rig):** keep the run's profile lock separate. Take
  it before admission, recheck the live profile, and run activation/turns
  under owned execution. `run_exclusive_transport` is a single-exchange
  staging boundary, not a chat-run or reservation wrapper. Carry its split
  logical/physical lifetime into the retained reservation and awaited child;
  allow borrowing only at a trusted paused turn boundary, never just because
  the client got a terminal. Revalidate on resume. The direct SSE and Rig
  adapters must establish route-specific terminal evidence and be able to
  drain without publishing through a blocked or closed sink. Joining a local
  chat driver proves local teardown, not remote quiescence. STT still needs
  fail-fast admission before contending for conflicting execution.

At cutover report admission wait, activation and provider service separately
with content-free route/policy/active-count diagnostics. No calibrated overlap,
live performance/batching regression verification, or production routing
change is included.
