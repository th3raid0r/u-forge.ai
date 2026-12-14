# Ordinary Lemonade generation and speech

`LemonadeConnection::serving_admission()` is the execution owner. A fresh URL,
client, provider, queue, model or device preference is **not** an independent
fabric. This is an application ordering guarantee, not proof of engine idle,
placement, user-search overlap or a performance improvement. The stricter
[owned routes and recovery checks](fabric-admission.md) remain separate.

## Request order

1. For coordinated chat, wait for the profile gate **before** requesting the
   generation grant. Under that grant, consult live health and, if necessary,
   change the profile through the service. Same-model changes use `/load`;
   changing the model can release the previous owned slot. A live snapshot
   that no longer lists the old model skips unload. If eviction races the
   request, only the exact model-specific not-loaded reply counts as a no-op.
   A scheduling handoff alone never requests an unload. Startup and picker
   activation end here; replacing the picker operation supersedes its wait.
2. Pass the grant along with the profile lease into queued generation or the
   typed direct/Rig run. An unprofiled provider takes its own grant. Do not
   wrap these providers in another worker-level acquire. Each POST has a
   separate handoff to the existing bounded transport driver. Speech uses
   the same table; whispercpp tries once instead of waiting behind generation.
3. Logical cancellation or receiver loss stops publication. The transport
   retains the claim while draining the **same** exchange. Acknowledged slot
   changes still count during drain, but do not authorize another request.
   Missing or ambiguous completion, including drain expiry, fences conflicting
   work. There is no ordinary automatic fence reset: a fresh connection,
   health response or elapsed time cannot establish recovery.

### Local models only

Backend Settings defaults **Local models only** to On in each profile, including
old profiles. To use a cloud provider or another Lemonade behind an
OpenAI-compatible provider, configure it on the serving Lemonade, refresh,
turn the option off, select an explicit Remote chat row and Save. Messages,
history, system instructions and tool results may leave the server. Auto and
non-chat inference remain local. Turning it back on retains but disables the
pin; choose Auto or a local row to resume local chat. A live switch cancels
remote work; already transmitted data cannot be recalled.

Remote chat takes the same generation grant without a local lease, load or
download. Before each POST, including Rig continuations, the adapter rechecks
the exact registration, checkpoint, provider, chat/tool capabilities, OpenAI
wire and a configured key. Lemonade reports environment and runtime keys
separately; either `env_var_set` or `runtime_key_set` must be true.
Alias metadata must prove this is not an alias.
Routing collections are not direct leaves. No provider URL or secret is needed
by the client. These observations cannot bind a subsequent request atomically
or establish the ultimate destination behind a provider name.

### Live profile evidence

Catalog discovery and activation decode the same `/health` rows. Discovery
can browse `/models` without health; its loaded IDs are hints only. Activation
requires a fresh `ok` response with a residency list. Reuse requires one
serving row with the requested identity, exact device classes and explicit
options, including the backend and generated llama.cpp arguments. `gpu|npu`
and legacy `npu gpu` describe the same set, not two slots or a qualified
GPU-only profile. Unknown or missing classes cannot satisfy a device
requirement. Inventory eligibility, native-process qualification and stored
embedding identity remain separate checks.

If the first read is unavailable or does not match, the ordinary path can
still issue one [declarative load](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/routes/lemonade/load/load.cpp#L292-L305).
Lemonade owns same-name replacement, including CPU ↔ GPU. An acknowledgement
settles that POST and preserves release ownership, but does not report the
effective options. After a change, read health again under the same grant
before publishing the profile or continuing a tool run. Missing or conflicting
evidence fails activation without a second load or an inference request.

A synchronous service response must be complete and decoded. The pinned
`/load` route's exact pre-load `403 admin_required` denial of backend arguments
and model-correlated refusals (missing or unsupported model, pinned capacity,
residency conflict or explicit pre-start refusal) fail activation without
claiming the slot or fencing later work. A status, error code or partial body
alone is not evidence of refusal. Generic load failures remain uncertain.

For a concrete picker profile not listed by name in health, read the pin's
`GET /internal/aliases` mapping with the management client. Keep the selected
ID on the request. A [real registration wins](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/models/store.cpp#L64-L95)
even when the alias list still contains that name. The pin [rewrites only aliases](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/model_manager.cpp#L767-L770):
for `story → Writer`, a winning `user.Writer` registration makes both the load
acknowledgement and a typed refusal name `user.Writer`. Direct `Writer` loads
still echo `Writer`. Verify the registration with the inference credential:
[`GET /v1/models/user.Writer`](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/routes/openai/models/models_id.cpp#L40-L49)
must return the downloaded public `Writer` row with the selected recipe and
checkpoint. Require those fields on the corresponding successful load too.
[Health](https://github.com/lemonade-sdk/lemonade/blob/25e9884683b17591bf9c3c55cecde5b3dab16adc/src/cpp/server/router.cpp#L1603-L1616)
reports `Writer`; reuse that profile but retain `user.Writer` for release.
[`/unload` resolves the supplied name again](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/router.cpp#L1517-L1525).
Release a verified built-in by `builtin.X`, never by its bare alias reply
key `X`, which can now address a different registration. If `builtin.X`
is already shadowed, [reject aliases targeting it](ordinary-retrieval-admission.md)
before reuse, unload or load. A direct `builtin.X` selection still works.
Missing alias or registration evidence cannot authorize a name change.
Neither matching weights nor a prefix alone proves identity.

Streaming requires an ordered final choice, `[DONE]` and clean response-body
end. The pinned proxy can append one duplicate canonical marker when the
original was split. Neither
Rig's final logical delta nor dropping a stream is settlement. Device choice
does not create an independent slot. The factory selects fail-fast admission
for whispercpp at provider entry (after any worker backlog); direct and queued
calls preserve `FabricBusy`. Other transcription and TTS wait for admission.

## Ordinary stream decoding

Direct and Rig chat and management progress use
[`sse-stream` 0.3.0](https://docs.rs/sse-stream/0.3.0/sse_stream/struct.SseByteStream.html)
for SSE fields and multiline data. The transport supplies one complete LF or
CRLF block at a time, at most 1 MiB including comments and framing, independent
of HTTP read boundaries. Reject invalid UTF-8, bare CR and unfinished blocks.
Management needs a named job terminal, not 100% progress, chat's `[DONE]` or
EOF. Closing the progress receiver ends observation, not the durable job.

The locked `eventsource-stream` 0.2.3 silently ignores unknown fields and
non-data blocks. Neither library reports unfinished input on clean EOF or
provides a hard block limit and exact wire bytes for Rig and duplicate-marker
validation. Retire the guard when upstream exposes these together with strict
chat field validation. The isolated native transports still check their own
qualified delimiters, fields and exact trailers. Replace those checks only
with equivalent raw-frame evidence, never a decoder's end-of-stream.

[The pinned API](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/api/openai.md#post-v1chatcompletions)
uses flat sampling extensions. Rig supplies its typed temperature, token
limit and streaming usage request; direct chat requests usage only on streams.
[`async-openai` 0.41.3 BYOT](https://docs.rs/async-openai/0.41.3/async_openai/struct.Chat.html)
would still need the custom request and result, and the shared SDK config
sends a placeholder bearer for keyless connections. Keep direct JSON POST
until the SDK removes local mapping without changing optional authorization,
timeout or retry policy. Never reconnect and replay a chat POST.

## Tools

Rig builds the OpenAI request, runs hooks and correlates the full tool set.
Its HTTP adapter keeps the service body under core ownership while forwarding
bounded SSE events. Nonempty tool names or argument fragments switch Rig from
the first-token deadline to the stream idle timeout. Role, ID and keepalive
events do not. Replace this adapter when the upstream run API exposes
cancellable, backpressured delivery **and** independent transport settlement.

The ordinary route cannot yet prove an eligible resident child on a paused
reservation. Hybrid and semantic tools therefore use the existing FTS-only
pipeline, say so in their results, and never start a cold load or wait on
that reservation. Resume checks live profile authority again. Replace this
fallback only with a qualified, explicitly lent child, not an independent
user search. Mutations commit through their normal validated tools and report
indexing as deferred. Changed IDs are coalesced for cancellable reindexing
after Rig releases its grant, before the joined run ends. Cancellation or a
failed index can leave committed edits awaiting indexing; this is not a
persistent job queue.
