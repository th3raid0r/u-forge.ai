# Fabric admission: staged core integration

The [topology adapter](lemonade-topology.md) currently proves only a
server-exclusive claim. Different endpoint URLs are not evidence of disjoint
hosts. Keep one admission owner above the serving queue generations and do not
use a target, a provider, or a queue handle as an independent admission domain.
Routing admission is separate from model residency and the chat profile lock.

## Bulk producer demand (#112)

`InferenceQueue::embed_many`, standard and HQ sweeps, and edit/rechunk all
use `embed_bulk_with_cancellation`. Persistent lanes first check the verified
embedding space (#110); a matching dimension, worker name or recipe is not proof.
Lemonade has no proven independent compatible pools. All bulk producers share
one process-local submission slot across lanes, endpoints and queue rebuilds.
Other adapters without topology evidence use the same conservative bound.
Interactive single embeddings and other capabilities keep their existing paths.

A producer takes demand before constructing the next request from its text
snapshot. A healthy producer sends 32 ordered inputs per batch (32 provider
requests for 1,024 inputs), plus an unpadded tail if needed. Even a one-input
`embed_many` is a bulk batch. Queue counters and service times count one job
per batch, not per text or fallback request. Batch timings do not train the
legacy single-request EWMA.

Persistent lanes stage the snapshot and completed vectors for atomic
publication rather than writing each batch. Standard completes before HQ in
a sweep; a rechunk publishes the replacement text, FTS and eligible vectors
together. A malformed Lemonade batch index/count can fall back to sequential
single requests in the same bulk job. Per-job retry limits are unchanged.
Dropping or cancelling a producer doesn't free its outstanding demand slot.
A worker retires the job locally, or the last worker to exit closes the
embedding dispatcher and retires any pending jobs, even if old queue handles
are retained. While a worker survives, it can still steal pending work.

**This is an enqueue bound, not a fabric lease.** Local job or worker
retirement does not establish backend quiescence. It does not admit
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
it is not authority to reset the conflict table. Ordinary embedded shutdown
remains best-effort and does not certify the tree. The staged native CPU chat
route has an explicit teardown handoff, described below. Without proof,
callers must fail closed/degrade, not use an external health or residency
snapshot, a PID change, proxy EOF, disconnect, or elapsed time as a substitute.

## Staged owned Strix Halo Vulkan chat (#160)

`lemonade::vulkan_chat` compiles outside tests on x86-64 Linux but has no
application caller. It launches a private offline 2026.50.10 router from
verified files, with a generated catalog/configuration and exclusive serving
claim. It publishes neither credentials nor a general connection. The
adapter verifies single-UID-owned network and PID namespaces, loopback-only
networking, and procfs matching the PID namespace. The cached live runner
creates these without elevated host privileges and owns namespace init as a
process-crash backstop. The trust base includes the host kernel, system
Vulkan loader and RADV ICD, stable private files and a cooperating runner
with no other clients inside its namespace. It is not containment against
hostile same-UID code with access to that namespace (in particular, the
native child listener).

- **Artifacts and residency:** #161's static checks pin the release manifest,
  full b12973 Vulkan archive layout and Gemma-4-E4B-it Q4_K_M GGUF. One
  acknowledged `/load` under the claim binds the private model entry to
  Vulkan0, 2048 context, one resident model and one execution slot. Health
  corroborates the loaded row; argv, executing bytes, mappings, the exact
  listener and explicit device / 43-of-43-layer cold-load diagnostics must
  also agree. A descriptor on the pinned Strix Halo `amdgpu` render node
  (`0000:c3:00.0`) and its DRM client bind the allocation. Preflight and
  residence are not evidence of work. CPU fallback, stale profile, changed
  owner, child or allocation do not qualify; the owner never reloads a
  replacement behind its caller.
- **One exchange:** the claim spans cold load and first chat, with a separate
  possibly-sent attempt for each POST. Each chat preconnects a fresh
  single-use HTTP/1 socket, verifies the exact router's accepted peer and
  rejects residual child connections before the inference-authenticated
  POST. No caller-provided
  model, overrides, tools, or history are accepted. A single plain ASCII
  user message is capped at 512 bytes with a 96-token completion limit;
  the framed usage must fit the pinned context.
- **Work and terminal:** the exact response's first non-whitespace text
  requires the still-owned caller socket to be the sole established caller,
  the owned forward to the same child, and a fresh per-client compute
  sample. On that body's exact final choice, usage, `[DONE]` and clean
  chunked HTTP completion, require increased compute time on the same
  descriptor/client and revalidate resident identity. This does not rely on
  a stop signal or reuse GPU work from load, another chat or an abandoned
  exchange. The API buffers bounded text and returns it only after the full
  witness; requests too short to observe live compute fail closed. It does
  not offer token-by-token application delivery or a reusable work seal.
- **Cancellation and recovery:** one private supervisor drives startup,
  transport and exact retirement independently of the caller's executor.
  Cancellation or loss of the reply waiter discards text, but the owned task
  retains the profile guard and admission through the same bounded drain.
  Retirement closes ingress at the same gate used to grant a Vulkan fabric
  reservation and arm each load or chat POST. If close wins, queued calls
  leave without a reservation, and even a previously granted call cannot arm
  another POST. If arm wins, the exchange stays owned through completion or
  bounded drain; closure is not request cancellation. Retirement waits for
  the profile guard. The ingress gate protects only synchronous transitions,
  never I/O. Missing work/terminal or identity after possible dispatch is
  conservatively uncertain. No retry, healthy replacement, socket close or
  unconfirmed retirement clears the fence. The private launcher retains only
  the exact attempt's recovery handle and can settle it after confirmed
  retirement of its owned serving tree. A new launch must qualify itself.

Before an application opt-in, establish equivalent caller exclusion on the
real serving environment, verify attribution without relying on a dedicated
cooperating lab namespace, and fit/support real chat inputs and delivery.
The private stage makes no changes to activation, Settings, dispatch, pins,
Legacy/default behavior or Rig, and says nothing about Gufo, performance,
energy or overlapping work.

## Staged embedding HTTP and activation (#112)

The crate-internal `AdmittedEmbedding` path takes one selected CPU profile at
a time, not a set of warm-up candidates or an `already_loaded` hint. The same
Lemonade owner spans dedicated load, live #110 attestation, and dimension
probe. Its embedding-only queue registers no legacy workers. Standard, HQ,
and replacement queues use the same owner. On use, validate the live backend
against the lane's pinned space. Bulk may explicitly reload an evicted model
under its claim and must prove the same space before sending input. Independent
user search waits up to 250 ms at admission and needs a resident profile;
there is no cold activation or overlap. It goes straight to the owner rather
than waiting behind its own lane's bulk worker. One process-wide search slot
bounds that path across staged queues; excess submissions degrade without
predispatch fan-out. Unbound search (including the existing
Rig tool entry) cannot borrow or wait behind a retained chat reservation and
must degrade on the staged path. Desktop search uses a separate typed entry.
`embed_many` takes the bulk path even for one input. A malformed tail keeps
one bulk claim across its sequential singleton fallback; each POST separately
wins send eligibility. A receiver can stop waiting while the HTTP body drains;
no new exchange or graph publication follows logical cancellation.

Eligibility and terminal rules are deliberately narrow:

- **Authority:** require the exact Linux loopback connection from the live
  launcher, not an endpoint/PID pair, and require its inference credential.
  Before any credentialed metadata or POST bytes, connect a fresh HTTP/1
  socket and verify the exact accepted TCP tuple belongs to the process that
  executes pinned **2026.50.10** and holds the expected listener. Metadata
  never borrows the general client's pool. Use the inference credential for
  metadata and vectors, and the admin credential for a `/load` carrying
  backend arguments. Missing required credentials fail before send. Recheck
  the installed candidate, checkpoint and pinned CPU cache before explicit
  load. Keep the existing `ModelLoadOptions` payload and argument precedence;
  no new engine, batching or residency defaults. External, unattested and
  FLM routes are not eligible (even `/embeddings` can implicitly load).
- **Completion:** accept only a completely length-framed, correlated 200
  success envelope on that same HTTP exchange, with no proxy, pool, redirects
  or client retries. Recheck router process and listener at the terminal.
  Reject proxy environment overrides in the router as well: the native
  router-to-child HTTP client is a distinct hop. Bind the exact CPU child
  to its owned process group, actual executable and backend listener; require
  the listener and its port to match the child's executing command. Recheck
  that evidence and the profile before dispatch and at the terminal. For a
  dedicated non-collection load, the pinned
  [load route](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/routes/lemonade/load/load.cpp#L293-L304)
  emits the model/checkpoint/recipe acknowledgment after synchronous
  `Router::load_model`. Also require the newly loaded child proof before
  accepting that acknowledgment. For inference, the pinned router forwards a
  [completed non-streaming backend success](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/wrapped_server.cpp#L718-L747).
  The attested CPU llama.cpp **b12973**
  [embedding handler](https://github.com/ggml-org/llama.cpp/blob/59b716523/tools/server/server-context.cpp#L6844-L6885)
  waits for every request task's result before producing this success; the
  [CPU embedding path](https://github.com/ggml-org/llama.cpp/blob/59b716523/tools/server/server-context.cpp#L4808-L4816)
  publishes each vector after the [CPU embedding read synchronizes](https://github.com/ggml-org/llama.cpp/blob/59b716523f1ba73be12a9f0f51eb4c072b7fa523/src/llama-context.cpp#L4744-L4754).
  The archive SHA-256 is
  `ab43171d0d7abe93d89c5eb87f4e0979ed1f576a151e60ffda3562d6fd347b04`
  from the router's pinned backend manifest. The native execution proof
  shares #149's manifest and process-artifact checks; it does not change the
  #110 vector-space fingerprint. Health reports residency and the claimed
  child route, not provenance by itself. Width, finite values, model and
  ordered indexes still gate logical results.
- **Uncertainty/retry:** incomplete or uncorrelated responses, non-success
  statuses, ambiguous terminals, timeout, panic and drain expiry fence the
  exact armed exchange. There is no positively identified retryable HTTP
  terminal for this route yet; the worker does not retry staged attempts.
  Future verified retryable failures must release, back off, re-admit and
  revalidate via admission; never nest the legacy worker retry loop. Wait,
  load, probe and embedding service are logged separately without text or keys.
- **Recovery handoff:** keep the opaque attempt handle with the local exchange
  ID, normalized route, exact router listener/process witness and any
  predispatch child binding across queue replacements. The local exchange ID is not a Lemonade request ID or
  operator reset token. During the five-second drain a matching trusted body
  can still settle the exchange. After fencing, wire/late-result recovery is
  not implemented. The combined runtime owner must correlate any proposed
  recovery with that exact attempt, for example via certified teardown of the
  full owned serving tree, not just the router PID. External recovery remains
  operator-owned. Never clear all fences by scope or use a ready health check.

## Combined cutover gate (#112 / #113)

The [native CPU desktop pilot](native-cpu-embedding.md) opts in one exact
standard lane only inside its isolated serving cohort. It does not enable
these adapters on the ordinary desktop connection.

Do not point `ProviderFactory::build_embedding`, `build_hq_embed_queue_with_connection`,
or desktop startup/picker/rebuild at this staged lane while direct chat, Rig,
rerank, queued generation or another enabled capability/activation can still
send without a claim. In the combined cutover, make the root choose only
eligible installed profiles for a lane and defer HQ/alternatives on one-slot
servers; install the proved space before allowing ANN or vector writes. Pass
one launcher-owned connection with distinct inference/admin authority and the
attested runtime provenance to each typed path. Rig needs its own proved
paused-child handoff, not a call to the independent user-search entry. Stage
uncertainty must degrade rather than falling through to legacy HTTP. Queue
replacement, API credentials or endpoint changes cannot recover a fence.
Current desktop construction, external-server behavior and defaults are
unchanged. Embedding uses #145's owned transport driver with a typed admission
selector, not a separate transport owner or `ProviderFactory`/runtime/chat
path.

## Staged direct-chat adapter (#113)

`StagedDirectChat` and its routed controller are private, with no user/config opt-in. The root
`ProviderFactory::prepare_llm` builds its profile without I/O; the candidate
activation-only method (for startup, the picker and root warming) and direct
stream use the same profile revalidation and load path. The profile lock is
acquired before admission and moved into the owned driver. One exclusive claim
covers health, any model-specific unload/load, verification, and generation;
there is no re-admission gap after activation. Each possibly-sent exchange has
its own dispatch permit and fence identity. Health is for residency only. A
cancelled caller cannot start the next exchange after an acknowledged drain.
Bounded event delivery keeps backpressure while the caller is present; the
wire driver cannot keep the logical event channel alive while it drains.

**Source-verified scope:** the pinned [Lemonade 2026.50.10 router at `25e9884`](https://github.com/lemonade-sdk/lemonade/tree/25e9884683b17591bf9c3c55cecde5b3dab16adc)
and the [manifest's CPU llama.cpp `b12973`](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/resources/backend_versions.json#L494-L503),
not an arbitrary OpenAI-compatible endpoint. The owned route below additionally
checks the actual Linux launcher and executing artifacts; version and
residency never substitute for that evidence.

- [`/load`](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/routes/lemonade/load/load.cpp#L292-L308)
  returns concrete model/recipe/checkpoint success JSON after a synchronous
  router load; [model-specific `/unload`](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/routes/lemonade/load/unload.cpp#L63-L96)
  returns its own model acknowledgement. Match those bodies, not merely 2xx.
  Skip unloading a previous model absent from live residency. If eviction races
  the unload, only the pinned route's exact `404` / `Model not loaded: <model>`
  acknowledgement is a trusted no-op. Neither observation clears a fence.
  Omitted context or engine arguments require a declarative load so a previous
  request's transient options cannot masquerade as defaults. A load ack records
  slot ownership even during drain; the profile key is published only after
  health verifies the resident model, route and explicit options (including
  synthesized args). Virtual collection acknowledgements do not count.
- For normal, single-choice chat, llama.cpp [queues the final result when the
  stop condition has ended generation and releases its slot](https://github.com/ggml-org/llama.cpp/blob/59b716523f1ba73be12a9f0f51eb4c072b7fa523/tools/server/server-context.cpp#L4882-L4891).
  Its [final choice](https://github.com/ggml-org/llama.cpp/blob/59b716523f1ba73be12a9f0f51eb4c072b7fa523/tools/server/server-task.cpp#L454-L496)
  carries `stop` or `length`, with usage optionally following. Its [SSE
  writer](https://github.com/ggml-org/llama.cpp/blob/59b716523f1ba73be12a9f0f51eb4c072b7fa523/tools/server/server-context.cpp#L5496-L5545)
  emits `[DONE]` after consuming the results. The [Lemonade proxy](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/streaming_proxy.cpp#L265-L452)
  may forward `[DONE]` or append it after a clean upstream transfer. Its detection
  is per upstream write callback, so a split marker can yield two consecutive
  canonical markers. Allow exactly that duplicated suffix, but no other bytes
  after `[DONE]`. The proxy may terminate HTTP framing on error or abort on
  downstream disconnect, so still require the ordered final choice and clean
  end of the HTTP/1.1 chunked response with no protocol/error event. This is
  evidence of completed generation, not proof that router bookkeeping or
  watchdog maintenance has stopped, and not a general SSE rule.
- Missing/mismatched acks, SSE errors, unfinished framing and timeouts are
  uncertain. Cleanup expiry fences instead of admitting the next operation.
  There is no late backend acknowledgement endpoint. The owned teardown below
  can clear a native chat stream's fence; an uncertain load or unload still has
  no recovery handoff. Loopback barriers cover pre-send cancellation, held load
  and stream drains, bounded-sink cancellation, HTTP truncation, the duplicate
  marker, eviction races, and override removal.

**Cutover still required:** current desktop construction distributes a single
serving connection to callers that do not use the admission owner. See the
[desktop caller inventory and exclusion requirements](manual-routing-policy.md#native-cpu-controller-and-desktop-cutover-blockers).
The native CPU proof does not qualify another route or authorize mixing admitted
and legacy callers. No application-wide exclusion or interactive overlap is claimed.

### Owned runtime proof boundary

The staged Linux adapter requires the exact connection created by an
`EmbeddedLemonade` launch. `/live` is an unauthenticated hint on a separate,
non-pooling client; the launcher verifies the exact IPv4 loopback listener
belongs to its spawned process before returning the credentialed connection.
The staged adapter checks the executing `lemond` against the checksum-pinned
2026.50.10 package and keeps a process/artifact snapshot. Before sending
credentials it rechecks the process and listener and connects fresh, with no
shared pools, proxies, redirects, or HTTP retries. This checks the listener,
not the connected socket's peer: it assumes the verified local bind stays
exclusive and stable through connect, with no local socket handoff or traffic
redirection.

The preflight hashes executable/library members of a writable CPU cache
against the archived b12973 build before a load. It is a snapshot, not an
atomic restriction on what `/load` or a watchdog reload may execute. Only an
exact, downloaded native catalog entry with a single local GGUF under the
launcher cache is eligible. After activation, the router's live model record
is corroborated against its native child in the same process group: argv,
mapped checkpoint, actual socket owner, executable bytes from `/proc/<pid>/exe`,
and mapped libraries. Library digests reopen mapped pathnames, not the open
mapped file handles. This assumes stable local cache paths and artifacts with
no concurrent replacement or tampering; host loader/system libraries remain
part of the host trust base. Proxy environment overrides fail closed on both
hops. The same live child must still be present before publishing the first
output and when accepting the chat terminal. This borrows Linux artifact
primitives from [#110](embedding-attestation.md), not its embedding forwarding
equivalence.

On dispatch the launcher retains that chat exchange's opaque recovery handle.
Explicit recovery first waits for the transport's profile guard so the fence
has settled. It then retires only that launch and requires both a reaped router
and kernel-confirmed absence of its private process group before consuming the
handle. A failed teardown, live descendants, ordinary shutdown, external idle,
or a different launch are not recovery evidence. This group proof is scoped to
the pinned *native* router/child path; it does not cover containerized or
external backends. The pinned router can reload after a watchdog failure;
artifact qualification does not prove that fallback path. The staged stream
does not accept a terminal from a replaced child. Live watchdog fallback,
malformed HTTP framing (covered by loopback tests), and GPU/Gufo behavior are
not established by the native proof.

`make test-owned-chat` exercises the real staged stream and two distinct
cancellation cases. For clean drain, the test stops the warm CPU child before
generation, observes the request queued at the child's TCP socket (so no
terminal can have been generated), and checks that a conflicting admission
request is still waiting after logical cancellation. Resuming the child lets
the transport drain and admit the contender without teardown, and a new chat
completes on the same child. The separate after-first-output case keeps the
child stopped past cleanup expiry, checks quarantine and exact owned teardown,
and completes chat on a fresh launch. A modified cache member fails
preflight; a separate deliberate private load of the same-version modified
binary tests rejection at executing-child binding, independently of that
preflight. See [BUILD.md](../BUILD.md#private-owned-cpu-chat-proof) for the
offline fixture.

## Staged native CPU model tool-call bridge (#113)

This is a **test-only native wire proof, not a Rig feature**. The proof uses
`GraphAgent`'s existing tool name, `search_hybrid`, but advertises only the
required `query` string; it does not use the Rig tool registry or accept other
search options. The pinned CPU reader assembles one choice at index 0 and one
function call at index 0. Following [b12973's call-delta formatter](https://github.com/ggml-org/llama.cpp/blob/59b716523/tools/server/server-task.cpp#L159-L228),
it requires the first call delta to contain the complete ID, function type,
and exact name. Argument bytes may begin with that identity or follow in
argument-only deltas. Repeated IDs/names and arguments before identity are not
accepted. The reader bounds the SSE body, retained argument bytes, and query.

The validated call is not handed to search unless the stream provides the
pinned `tool_calls` final choice (empty delta), optional trailing usage,
`[DONE]`, and complete chunked HTTP framing. No application output is allowed
after `[DONE]`; the same one duplicate canonical marker exception applies.
The pinned CPU child can report its executing GGUF path as the streamed model
tag, not the router's catalog ID; the proof matches that path and a stable
SSE completion ID. The owned transport also reconfirms the exact executing
child before acknowledging the turn. A clean, same-child terminal with a
bad argument object or invalid query releases the fabric without lending or
resuming. A framed `length` terminal is a truncation error on either turn,
not a successful call or answer. An uncorrelated envelope, unsupported turn
state, incomplete framing, or lost child proof still fences. Load
acknowledgement, a Rig callback, a trusted error and a request known not sent
cannot open this handoff.

The proof driver holds the chat profile lock and the same fabric reservation
across the tool-call turn, its awaited graph search, and the answer turn.
The validated call lends once. The child borrows the parent in the owned
transport task and takes only its execution opportunity (not a new queue job).
Bulk and independent search cannot use the opening. The child fails fast on
other blockers or an uncertainty fence. It can only use the isolated launch's
fixed standard companion, on the exact same connection. The graph lane's
verified space gates dispatch, both profiles must be resident, and the admitted
embedding transport must separately attest the resident embedding child before
POST. There is no load, retry, HQ, or rerank. If that standard model cannot
co-reside, the same graph pipeline returns FTS and an explicit unavailable
semantic stage. Query input is capped at 1024 bytes; absent compatible
vectors or inference does not disable FTS.

Both exchanges use the existing possibly-sent handoff and bounded owned drain.
Logical cancellation/receiver closure cannot publish a tool result or resume
chat, even if the child subsequently drains successfully. A child fence also
blocks chat resume; a successful FTS result does not excuse uncertainty.
The continuation preserves the original messages and the assistant tool call,
and adds the graph result and explicit stage outcomes as a tool message with
the matching ID. The answer turn does not accept another tool. Before that
POST, check effective chat residency and the original executing child again
while still holding the reservation. Fail rather than loading a replacement.
Health is a residency check, never terminal or recovery evidence.

`make test-native-cpu-turn-seam` uses real loopback HTTP, the owned transport,
bulk submission, SQLite FTS/ANN and the admission owner; HTTP replies and
process attestation are fixtures. Tests fragment SSE records and argument
bytes independently, hold the final HTTP chunk after `tool_calls` and
`[DONE]`, and verify the next request's call/result history. They distinguish
clean rejected turns that release to bulk from ambiguous turns that must
fence before any follow-up connection. They also cover one-slot FTS, a stale
same-model profile, cancellation/drain in both tool turn and child search,
and unrelated chat, user search and bulk work.

`make test-owned-chat` also runs the actual pinned Gemma-4-E4B-it Q4_K_M
checkpoint on the private CPU child. With one required search and thinking
disabled, it observes a real `tool_calls` terminal, searches the test graph
using FTS, and requires the answer on the same child to name a distinctive
location known only from the graph result. This does
not qualify arbitrary tool selection, other models or templates, a live
co-resident semantic tool call, or native Rig.

### Staged GraphAgent integration

`GraphAgent::start_native_search` uses a real Rig 0.41.0 `AgentRunner`, a
custom streaming `CompletionModel` and one registered `Tool`. It accepts
only `StagedNativeSearch` from the qualified, private native CPU launch. The
normal `start_run` and `RankedSearchContext` are not used, even on error.
Ordinary desktop send, routing preferences, no-key Legacy, external, and Gufo
never select it.

Rig is the logical runner, not the wire owner. Its OpenAI SSE decoder consumes
`[DONE]` internally; neither its `StreamResponseFinish` nor a tool event can
establish quiescence. The staged model submits the fitted request to one
retained native driver, buffers that entire response, and constructs the Rig
stream only after the pinned reader and executing child have been checked.
The GraphAgent's registered `search_hybrid` JSON Schema and decoder run before
allowing a terminal to lend, and the native tool validates again at dispatch.
The existing completion, tool and repeat budget hooks still run. The route
allows at most one tool and one answer even if the logical budget permits more;
an unexpected second tool on the answer (which uses `tool_choice: none`) is an
unsupported wire state and fences, not an instruction to retry or lend again.
Before allowing a loan, the native owner validates the query, caps results at
eight, and fixes the FTS and resident ANN budgets at 20 chunk candidates each.
The policy can decode the tool options but cannot set candidate counts. The
owner also bounds the wire and rendered result, failing rather than silently
truncating arguments or output. It honors `limit` and `alpha`; no HQ or rerank
request can be sent.

Rig 0.41.0's `RawStreamingToolCall::new` generates an internal ID but leaves
`call_id` empty. The [pinned runner](https://github.com/0xplaygrounds/rig/blob/68b4eabb8c9cf749ca73c917b9306e97fb0eda24/crates/rig-agent/src/agent/runner.rs#L696-L704)
passes `call_id` to pre-tool hooks, so the adapter explicitly attaches the
provider ID while retaining Rig's correlation ID for tool events. The hook
arms only the one canonical call from this run. Only actual tool execution
can consume the move-only offer from the owner for that call; the offer cannot
be synthesized from a provider ID or sent to a different run. The owner
revalidates the incumbent and uses its own retained arguments. It returns a
move-only, run-bound answer capability with the exact rendered result. The
initial request channel is already closed, so even byte-identical history
cannot prequeue an answer. Rig's tool carries the capability to the real next
completion without serializing it into tool output. The owner checks the exact
normalized assistant call and tool result from the
[pinned OpenAI message conversion](https://github.com/0xplaygrounds/rig/blob/68b4eabb8c9cf749ca73c917b9306e97fb0eda24/crates/rig-core/src/providers/openai/completion/mod.rs#L601-L627),
allowing only an unchanged conversation suffix and independently fitted system
preamble. It revalidates residency and the executing child before dispatching
under the original reservation. Dropping the answer capability releases an
idle reservation; cancel or close the logical runner and the transport can
still drain (or fence) without a result or continuation.
The answer is published only after its trusted terminal and the retained
reservation is released. No live backend pause is inferred from a Rig event.

`make test-native-rig-search` exercises the actual GraphAgent on private
loopback with the retained native driver, admitted bulk work and SQLite.
It covers both turns' framing, cancellation and drain, clean registered-schema
rejection, owner-side result limits, rejected prequeue/cross-run answers with
matching bytes, stale capabilities after receiver drop, repeated-call fencing,
stale residency/replaced child, the agent budget hooks and one-slot FTS without
loading an embedding model. Process
identity and HTTP replies are fixtures. `make test-owned-rig-search` uses the
pinned CPU child and staged GraphAgent to retrieve a graph-only location via
FTS and replay the real Rig tool result on the same serving tree. This slice's
private launch has no embedding companion; the co-resident semantic path is
exercised by fixtures, not qualified live in Rig. There is no claim about
arbitrary tool choice, other models, route/picker cutover, or app-wide exclusion.

### Desktop staging boundary (#113)

`AppView::start_staged_cpu_search` is an explicit, unwired staging entry:
one validated read-only search and one answer on the already active native CPU
owner. No UI action calls it. It uses a fresh prompt (no chat history), fixed
bounded sampling, and the usual agent budget. It neither constructs a legacy
client or queue nor changes the desktop chat transcript or preference TOML.

The handoff takes the existing routing preparation and verifies the resident
profile without reloading it. A settings change can revoke a preparation before
its first send; after handoff it waits for trusted drain across both turns.
Dropping the event receiver or cancelling discards output and ends the logical
run, not the transport's possibly-sent exchange. Retirement detaches the gate,
cancels a staged run, and reaps only the exact isolated serving tree. Ambiguous
transport fails closed; there is no retry or transfer to another provider.
Restart qualifies the normal CPU owner again, not an automatic staged search.

Keyword retrieval is the only qualified search lane here: a semantic-only
tool call is unsupported. No HQ or rerank I/O occurs. The independently
qualified normal CPU indexing lane is unchanged and is not evidence of
resident semantics during this run. `make test-desktop-cpu-search` checks the
unwired entry against private cached CPU inputs; it is not a UI or overlap proof.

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

Default worker selection, batching, startup, direct chat and Rig dispatch
are unchanged. Before claiming app-wide exclusion, adapt all of these paths
and any load/unload/picker activation that can race with them:

- **#112 (standard/HQ, backfill and search):** wire the staged adapter with
  the complete serving cohort and one-slot profile policy above. Rerun the
  owned-runtime backfill benchmark before manual routing/policy rollout; the
  pinned CPU protocol test is not a latency or throughput calibration.
- **#113 (direct chat and Rig):** keep the run's profile lock separate. Take
  it before admission, recheck the live profile, and run activation/turns
  under owned execution. Carry the split logical/physical lifetime and the
  staged native wire proof into the retained Rig reservation and awaited child;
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
