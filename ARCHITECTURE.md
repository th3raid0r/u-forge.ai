# u-forge.ai — Architecture Reference

High-level architecture, data model, storage schema, and inference design.
See [Integration boundaries](.rulesdir/project-structure.mdc) for capability
wiring and the separation between graph and inference.

---

## Workspace Layout

| Crate | Kind | Status | Purpose |
|-------|------|--------|---------|
| `u-forge-core` | lib | Complete | Storage, AI traits, Lemonade integration, queue, search, schema, ingest |
| `u-forge-graph-view` | lib | Complete | Graph snapshots, force-directed layout, R-tree queries, viewport transforms and zoom levels |
| `u-forge` | lib + bin | Alpha | Authoritative application package; currently the GPUI native desktop app — DM workspace, World Canvas, Details editing, search, chat, and managed setup |
| `u-forge-agent` | lib | Complete | Rig-based LLM agent with six graph tools and streaming event loop |
| `u-forge-author` | lib + bins | Development only | [Scratch graph operations and opt-in schema drafting, JSON CLI and stdio MCP for Pi](docs/scratch-authoring.md); not a desktop dependency |

All first-party crates are internal workspace packages with `publish = false`.
Their Rust visibility supports workspace boundaries and is not a stable SDK
compatibility promise. `defaults/` (schemas + sample data) lives at the
workspace root.

---

## Core Data Model

### KnowledgeGraph

The public facade, composed from two `Arc`-wrapped subsystems:

```rust
pub struct KnowledgeGraph {
    storage: Arc<KnowledgeGraphStorage>,
    schema_manager: Arc<SchemaManager>,
}
```

`KnowledgeGraph` has **no** embedding fields, no `InferenceQueue`, and no server dependency. Storage and schema operations are fully synchronous; AI capabilities are opt-in and constructed separately. This decoupling means the graph works in tests without any running server.

Facade mutations enforce every loaded schema and emit `GraphChange` only
after storage commits. `subscribe_changes()` drives incremental UI snapshots,
including agent and import writes. Import node and edge batches are atomic per
phase.

**Constructor:** `KnowledgeGraph::new(db_path: impl AsRef<Path>)` — one
path-like argument. Creates `<db_path>/knowledge.db` automatically.

**Bulk access methods** (added for UI performance):
- `get_all_edges()` — single `SELECT * FROM edges`; use instead of repeated `get_relationships()` when building a snapshot.
- `get_nodes_paginated(offset, limit)` — `ORDER BY name LIMIT ? OFFSET ?` for incremental snapshots.

### Domain Types

- `ObjectMetadata` — `object_type: String` + `properties: serde_json::Value`. Dynamic schema; no compile-time enforcement.
- `EdgeType` — transparent newtype `struct EdgeType(pub String)`. Construct with `::new(s)`; read with `.as_str()`. No enum variants — relationship labels are open-ended strings.
- `ObjectId`, `ChunkId` — newtype structs wrapping `Uuid` (`#[serde(transparent)]`). The compiler rejects passing a `ChunkId` where an `ObjectId` is expected. Construct with `::new_v4()`; parse with `::parse_str(s)`.
- `TextChunk` — content + token count (`len.div_ceil(3)` ≈ 3 chars/token, conservative for dense prose). Types: `Description`, `SessionNote`, `AiGenerated`, `UserNote`, `Imported`.

---

## Storage (SQLite)

Single SQLite database file via `rusqlite` with the `bundled` feature — no system SQLite required. `parking_lot::Mutex` wraps the connection; no async locking.

### Opening and upgrading a world

SQLite `user_version` belongs to `rusqlite_migration` for `knowledge.db`.
An empty version-zero database starts at the frozen baseline. An existing
version-zero world must match one of two complete catalogs: released
**v0.1.1** (`31acc767`) or the later development baseline (`35eac3e`). The
only difference is `pending_import_index`: step 1 creates an empty journal
for the release and preserves existing development tickets. Both require
matching triggers, FTS, both vec0 definitions and both stored widths.
The baseline step (1), explicit chunk identity/ownership step (2),
Assistant mutation receipts (3), embedded endpoint selectors (4) and local
property visibility (5) commit together. Recognized versions 2–4 apply only
later steps. Step 4 copies existing edges as plain node relationships,
preserving raw payloads and rowids. Step 5 adds an empty override map without
rewriting property values. Only version 5 reopens as current.
Unknown, incomplete or newer schemas stop without attempted repair.
Connection pragmas, sqlite-vec registration and embedding compatibility
are separate from ordered DDL.

Before upgrading, follow the [offline recovery drill](docs/graph-checkpoint.md)
with this checkout; v0.1.1 did not include the tool. Keep the original and
its sealed checkpoint. Upgrade only a disposable restored copy. To roll back,
use `restore-original` on the **pre-upgrade** checkpoint and open that fresh
copy with the source build. Never open upgraded data with older code.
The migration copies chunk rowids verbatim and does not rebuild indexes
or repair any pre-existing inconsistency.

### Tables

**`nodes`**
```
id TEXT PRIMARY KEY, object_type TEXT NOT NULL, schema_name TEXT,
name TEXT NOT NULL, properties TEXT NOT NULL DEFAULT '{}',
created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
visibility_overrides TEXT NOT NULL DEFAULT '{}'
```
`properties` is a JSON object storing all schema fields including `"description"` and `"tags"`. No separate columns. Atomic single-property updates use SQLite's `json_set()` via `set_node_property()`.

**`edges`**
```
source_id TEXT REFERENCES nodes(id) ON DELETE CASCADE,
target_id TEXT REFERENCES nodes(id) ON DELETE CASCADE,
edge_type TEXT NOT NULL, weight REAL DEFAULT 1.0, metadata TEXT DEFAULT '{}',
created_at TEXT NOT NULL,
source_collection TEXT NOT NULL DEFAULT '', source_key TEXT NOT NULL DEFAULT '',
target_collection TEXT NOT NULL DEFAULT '', target_key TEXT NOT NULL DEFAULT '',
UNIQUE(source_id, target_id, edge_type, source_collection, source_key, target_collection, target_key)
```

**`chunks`**
```
rowid INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
object_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
chunk_type TEXT NOT NULL, content TEXT NOT NULL, token_count INTEGER NOT NULL,
created_at TEXT NOT NULL, projection_slot INTEGER, UNIQUE(object_id, projection_slot)
```

**`schemas`** — `name TEXT PRIMARY KEY, definition TEXT NOT NULL` (JSON)

**`chunks_fts`** — FTS5 virtual table mirroring `chunks(content)`. Auto-populated and auto-updated via `AFTER INSERT/UPDATE/DELETE` triggers on `chunks`. Never manually insert.

**`chunks_vec`** — sqlite-vec `vec0` table using the standard model’s native dimensions (initial width 768) and cosine distance.
```
rowid INTEGER (maps to chunks.rowid), embedding float[768] distance_metric=cosine
```
Populated via `upsert_chunk_embedding()`. Not every chunk has an entry immediately. Cleaned by `chunks_vec_ad` trigger on `AFTER DELETE ON chunks`.

**`chunks_vec_hq`** — sqlite-vec `vec0` table using the HQ model’s native dimensions (initial width 2560) and cosine distance.
```
rowid INTEGER (maps to chunks.rowid), embedding float[2560] distance_metric=cosine
```
Optional — populated only when a high-quality embedding model (e.g. `Qwen3-Embedding-4B-GGUF`) is available, `embedding.high_quality_embedding: true` in config, and the corresponding chunk already has a standard embedding. HQ augments the standard retrieval signal; it does not replace the standard lane.

**`node_positions`** — canvas layout positions.
```
node_id TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE, x REAL, y REAL,
layout_version INTEGER DEFAULT 1
```
Written by `save_layout()` after drag. Read by `build_snapshot()` to restore user-arranged positions.

**`schema_metadata`** — open-time validation key/value store.
```
key TEXT PRIMARY KEY, value TEXT NOT NULL
```
Holds `chunks_vec_dims` and `chunks_vec_hq_dims`. The first open creates both
tables without requiring inference. Later opens validate the SQLite catalog
against the **stored** widths. Missing, invalid or inconsistent width metadata
still prevents opening or migrating the world. Opening never resizes a table.
The verified model determines the width at indexing time, not a TOML setting.
Ordinary edits and deletes still invalidate obsolete vectors.

### Storage Design Notes

- `ON DELETE CASCADE` on both `edges` and `chunks` — node deletion is a single `DELETE FROM nodes WHERE id = ?`; the database removes all dependent rows automatically. O(log N), not O(N).
- [Embedded edge anchors](docs/edge-anchor-design.md) use owner-local, schema-declared item keys. Either endpoint can carry a collection/key pair. Empty pairs mean plain nodes; edge metadata and display labels never participate in identity.
- `ON CONFLICT DO UPDATE` on `chunks` — preserves the explicit SQLite `rowid` that `chunks_fts` and both vector lanes reference. Do not use `INSERT OR REPLACE` on chunks.
- `ON CONFLICT(id) DO UPDATE` on `nodes` preserves dependent edges and chunks. Do not use `INSERT OR REPLACE`: SQLite deletes the conflicting row before inserting its replacement, so the delete activates foreign-key cascades even though dependents reference the node by UUID rather than rowid.
- `add_text_chunk` and generated documents use `text-splitter` with ordinary `o200k_harmony` counts (≤1,024 tokens). Outer whitespace is trimmed once; interior whitespace and UTF-8 source ranges are preserved.
- All complex fields (tags, properties, metadata) stored as JSON text. UUIDs as hyphenated `TEXT`. Datetimes as RFC 3339 `TEXT`.
- FKs enabled at connection time: `PRAGMA foreign_keys = ON`.

---

## Hardware & Inference Architecture

### Catalog-Driven Selection Flow

```
LemonadeManagement::set_max_loaded_models(config.lemonade.max_loaded_models)
  └─ POST /internal/set     (owned embedded runtime only, idempotent)

LemonadeServerCatalog::discover(connection)
  ├─ GET /v1/models       (required catalog + download status)
  ├─ GET /v1/system-info  (optional installed recipe backends)
  └─ GET /v1/health       (optional live profile and capacity)

ModelSelector::new(catalog, config)
  ├─ select_embedding_models()  → ≤1 per (device_slot, QualityTier)
  ├─ select_llm_models()        → ≤1 per device_slot
  ├─ select_stt_models()        → ≤1 per device_slot
  ├─ select_tts()               → best downloaded TTS model
  ├─ select_reranker()          → best downloaded reranker
  └─ model_by_id(id, tier)     → exact lookup (bypasses preference lists)

ProviderFactory::build_with_connection(sel, capability, connection, weight, already_loaded)
  → BuiltProvider { name, capability, provider, weight }

InferenceQueueBuilder::new()
  .with_providers(built_providers)
  .build()  → InferenceQueue
```

`LemonadeServerCatalog::logical_models(capability)` projects the same snapshot
into [portable model choices and exact candidates](docs/logical-catalog.md).
Logical identity is not a wire alias, a route authorization or an embedding-space proof.

The catalog also exposes a read-only [physical topology and eligibility view](docs/lemonade-topology.md).
Its inventory alone cannot verify binding. Stock connections remain exclusive;
a trusted deployment probe can establish disjoint resident claims. Bulk producers
share one window across lanes and queue generations, normally one batch and at
most two with a verified compatible companion. Separately, the
[fabric admission boundary](docs/fabric-admission.md) coordinates ordinary
Lemonade generation, speech and retrieval across connections. The transport
retains its claim through drain even if the caller has already cancelled.
The stricter staged native proofs do not authorize independent dispatch.
The [manual routing policy](docs/manual-routing-policy.md) ranks eligible
targets. Ordinary Assistant startup, indexing and retrieval share one
effective mode (legacy `[chat].routing_preference`, Performance if absent;
`[backend].active` after [profile migration](#backend-profile-file)). An old
`[chat].route_retrieval` flag does not override the profile. Select one
eligible chat profile before activation. `RetrievalPlan` checks lane restrictions
and stored identity before choosing at most one standard probe. Only a
compatible attested standard queue can be followed by HQ. The ordinary
desktop uses these queues for indexing, search and Assistant tools. Setup
does not require downloads for deferred routes. The Backend Settings tab
owns profile and service controls. Chat checkboxes edit the active profile’s Assistant
lineup, not its pin. Each row’s Backend menu constrains that model alone.
Auto prefers eligible lineup models in device and capacity order. Standard embeddings, HQ embeddings and reranking each use a single
logical choice. Advanced shows execution details and engine switches without
replacing the grouped inventory or its lineup editor. Shared edits
use the same durable Save and admission drain as a mode switch. The **Download**
button requests an exact registration via the root management session, without
saving or activating a profile. **Downloaded** reflects disk inventory, not
serving readiness. Device expiry does not expire the listing or trigger a
timer. The picker retains its rows while refreshing; Save still checks fresh
evidence. A concurrent refresh can supersede an unsent turn on changed routing
inputs, not on a timestamp change alone. Application Settings shares
the editor with separate dirty state. Each Save rebases just that tab on the
latest saved configuration. Ordinary profile changes close new send and
bulk admission, retire cloned searches, then await the accepted turn, plan
acknowledgment and shared serving admission. The latest saved revision uses
fresh discovery on the same connection. Publish the agent, picker and both
retrieval queues together or keep unavailable capabilities offline. Rebase
on the current application paths; activation never writes the saved file.
An independent top-level XDG opt-in uses it for isolated native CPU
direct chat. That startup path owns an offline private runtime and never
publishes a general connection or Rig agent. A separate explicit
[standard embedding request](docs/native-cpu-embedding.md) can add one
attested CPU-only lane to the same owner without changing the chat-only
default. Settings changes share the first-send gate across both paths and
persist at trusted drain. Keyword search stays independent of the pilot.

**`already_loaded`:** catalog IDs are only a warm-start optimization. LLM requests acquire a runtime lease, compare their effective loaded profile against live health, and reload when live state differs. The lease remains held through direct stream completion or the complete Rig tool loop.

**Local execution (default):** Discovery is not permission to send content. Under service
admission, ordinary providers check current `/v1/models/{id}` evidence before
activation and again for each send, including Rig continuations and singleton
embedding retries. `load::local_model` checks registration precedence, explicit
alias targets, downloaded local recipes, operation labels and any bound
checkpoint. Dynamic FLM models can have only a public row. Cloud, routed,
conflicting or unverifiable models fail on local paths, without a substitute
or an uncertain-service fence. Metadata and inference do not follow redirects
or use proxies. External Lemonade remains a trusted service: the check is not
atomic with execution and does not attest operator logging or offline settings.
The staged native paths retain their separate process and transport proofs.

**Explicit remote chat:** Each profile defaults to Local models only, including
legacy configurations. Turning it off and saving a Remote chat pin permits
even loopback Lemonade to forward messages, history, system instructions and
tool results. Auto and non-chat routes remain local. Each direct or Rig POST
requires the pinned registration and an OpenAI-compatible provider with an
environment or runtime key. The client cannot attest the final destination.
Restoring Local models only disables the pin and cancels active remote chat;
it cannot recall sent content. See [generation admission](docs/ordinary-generation-admission.md#local-models-only).

**Device slots** — deduplication key in `ModelSelector`:
- `flm` recipe → `"npu"`
- `llamacpp` + `rocm`/`vulkan`/`metal` → `"gpu"`
- `llamacpp` + cpu → `"cpu"`
- `loom` and `gufo` chat recipes → `"gpu"` (legacy grouping, not a physical claim; no `llamacpp_backend` override)
- other recipes (e.g. `whispercpp`, `kokoro`) → recipe name

Fresh profiles keep the chat device on Auto across hardware discovery and leave
the GPU chat model unpinned. For GPU/Auto, Setup and
startup prefer `Qwen4-35B-A3B-Gufo`, which needs both a supported AMD GPU
and an XDNA NPU (not FLM), then `gemma-4-E4B-it-Loom` on eligible AMD GPUs. Both consult device
availability/family, the exact backend state and the chat catalog. Setup may
offer an installable choice; startup only activates an installed engine with
downloaded weights. On the app-owned runtime, startup, live profile changes
and demand reconcile missing configured weights through the same serialized
management session as explicit downloads. Discovery after a pull, not a
successful progress event, determines whether activation can proceed. External
servers still require explicit confirmation. Automatic acquisition never pins
a model or downloads the entire candidate list. If a saved pin disappears,
Setup waits for rediscovery or
explicit replacement rather than provisioning a substitute. CPU and NPU
Setup profiles cannot select chat recipes that require a GPU. If an existing pin conflicts
with its preferred device at startup, use a model on that device if possible,
otherwise keep the runnable pin. Report the effective choice without rewriting
the profile.

**Hardware capability mapping:**

| Hardware | Recipes | Capabilities |
|---|---|---|
| AMD NPU (XDNA2) | FLM | Embedding, Transcription, TextGeneration |
| AMD iGPU (ROCm/Vulkan) | llamacpp:rocm, llamacpp:vulkan, whispercpp:vulkan | TextGeneration, Transcription, Reranking, Embedding (via GGUF) |
| CPU | kokoro, llamacpp (cpu) | TextToSpeech, Embedding (via GGUF) |

### InferenceQueue Design

MPMC work queue built from `parking_lot::Mutex<VecDeque<T>> +
tokio::sync::Notify` per capability channel. Generation and generation
streaming both use workers; streaming workers remain occupied until completion
or cancellation.

Every capability has an await-only convenience method plus an explicit
submission API. `InferenceJob<T>` carries a `CancellationToken` and awaitable
`JobCompletion<T>`; streaming uses `StreamingInferenceJob<T>` with a receiver
and termination future. Parent operations clone one token across all child
jobs. Cancellation is observed while pending, in retry backoff, during model
activation and provider futures, before the first token, during stream reads,
and across bounded embedding fan-out.

Terminal results use `InferenceError`: cancelled, superseded, timed out with a
stable `TimeoutClass`, provider failed, worker dropped, or capability
unavailable. Cancelled work performs no later graph/vector writes.

`QueueStats` combines current per-capability pending counts with race-safe,
content-free lifecycle counters and bounded queue-wait/service-time summaries.
Per-job spans record the actual worker, retries, cancellation point,
timeout class, and outcome. Lemonade remains authoritative for server metrics
through its Prometheus/OTLP surfaces.

**Embedding route ownership.** A list of concrete Lemonade candidates is not
independent capacity. Device selection happens at recipe load. After checking
cohort identity, the first eligible service handles singles and the first batch
directly. Standard startup can also supply a cold companion for a second bulk
batch. Neither route is a background worker. The staged Linux adapter
instead uses one worker for ad-hoc and bulk requests and its admitted provider
for search and publication checks. Only opaque providers need a multi-worker
queue. The [matched CPU baseline](https://github.com/th3raid0r/u-forge.ai/issues/112)
compares one service with one generic worker, not competing devices. It cannot
justify predicting device availability from worker timings.

**Embedding FIFO** (`src/queue/embedding.rs`). Workers consume the same deque
in enqueue order, not necessarily completion order. No per-worker backlogs,
timing predictions or weight tiebreakers. The last worker to exit excludes
new submissions and retires pending jobs, returning bulk demand even when
old queue handles survive. A direct service has no worker lifetime to retire.

**Race-free wakeup:** workers enable `Notify::notified()` *before* checking the deque, preventing lost-wakeup when a push arrives between check and sleep.

### Speech and generation admission

[Service admission](docs/ordinary-generation-admission.md) serializes current
Lemonade requests across connections and devices. At provider entry, whispercpp
tries once and reports typed `FabricBusy` directly or through the queue.
Other transcription, TTS and generation wait. Stopping publication does not
release a live transport: settlement or explicit fence recovery is required.

---

## Backend profile file

`AppConfig::load` reads the same XDG `u-forge.toml` without migrating it on
open. `backend_profiles()` imports a flat file into its effective mode only,
after applying legacy device and runtime rules. The other mode gets independent
Rust defaults, not copied hardware choices or pins. A draft `BackendProfiles`
owns `performance`, `power_saver`, `active` and optional [shared retrieval and legacy chat
intent](docs/logical-catalog.md#portable-backend-drafts). Edit `get_mut(mode)` and use
`project(&application)` for a preview. The flat `AppConfig` is the active
projection plus only the inactive profile; serializing it is **not** a file save.

`baseline.persist_backend_profiles(&draft)` checks both profiles, shared IDs and mode
under the existing lock, patches `[backend]` atomically, and returns the new
projection over current application fields. Only then should the desktop
request a handoff. Legacy flat saves remain flat until cutover. Afterward
Setup, retrieval and ordinary same-mode saves preserve the pair; switch modes
through the pair API. Strict decoding rejects unknown fields, mixed owners or
incomplete pairs rather than guessing or overwriting them. Back up the flat
file before cutover if older builds must still read it.

- `[backend.performance]` and `[backend.power_saver]` each own `max_loaded_models`
  (live for managed Lemonade), `picker` (chat lineup, logical pin and backend choices after
  the first picker edit), `models` including load params/runtime, `embedding` including the
  native CPU veto and legacy weights, `reranking`, and `chat` device slots,
  sampling, reasoning, history/context/reserve and rerank. Weights are not new
  controls. `chat.select(Some(ExactSelection { model, target }))` writes the
  existing slot; `select(None)` clears the override. `legacy_auto_pin()` is a
  model-only constraint, not GPU consent. Under `selections`, standard,
  high_quality, reranking, transcription and speech each take an optional
  model + CPU/GPU/NPU target. Absence means no exact constraint, independent
  of any shared model choice or enablement.
  These are preferences, not evidence of eligibility or installed weights.
- Each profile's `workload` table defaults to `auto_chat = "recommended"`
  and `indexing = "throughput"` with `search_admission = "bounded"`,
  including when loading older pairs.
  `"prefer_ready"` uses the ordinary eligible, downloaded chat selection for
  unpinned Auto before considering provisionable routes. `"ready_only"`
  stops at that selection, even when empty. Managed demand skips chat
  installation and pulls in that case, not independent retrieval work.
  Neither policy overrides legacy pins, device choices or remote intent.
  `ChatProfiles` separates prediction from execution. Managed acquisition
  rechecks it after inventory changes; external servers do not auto-provision.
  Settings derives Activity from the pair: Default (recommended/throughput),
  Balanced (prefer_ready/balanced), Live session (ready_only/responsive),
  otherwise Custom. There is no persisted preset or third routing input.
  The queue snapshots the indexing policy at build time: `"balanced"` and
  `"responsive"` bound standard and HQ bulk requests to 16 and 8 texts
  respectively instead of 32. Even a one-text tail stays bulk.
  Search inference is independent of Activity. Choose **Only if available**
  (`search_admission = "immediate"`) to skip busy ordinary search stages
  rather than wait up to 250 ms per grant. This does not limit running
  inference or change Assistant tools. See [ordinary retrieval admission](docs/ordinary-retrieval-admission.md).
  Plan-only changes use the same live handoff; they do not change
  workers, priority, residency or embedding-space identity.
- UI, paths, both storage widths, prompt, agent/tool limits, search limits,
  alpha, HQ boost, hardware initialization and the separate native routing
  opt-in stay shared. The pair does not own a service, inventory or cache.

The ordinary Settings editor keeps a projected `AppConfig` draft. Switching
captures both profiles, changes the viewed mode and projects over unsaved
Application fields. The shared catalog supplies model/target rows; new choices
retain registration and capability evidence by mode for revalidation on Save.
Legacy Auto model constraints are displayed separately from exact consent.
A missing saved row is not a reason to discard it or block offline editing.

Backend Save uses the pair writer and hands off only a changed live projection.
That same decision gates online preview validation, including workload-only
changes. Before writing, Save compares the editor's concrete acquisition
proposal with current discovery. An expired preview needs refresh and another
Save. The approved proposal survives the write and drain; offline edits grant
no new acquisition approval. Managed residency changes use the runtime API
after drain; changing only the limit does not authorize a model pull. External
server limits remain operator-managed. Storage, prompt and agent limits stay
at launch values. Expert installation of engines or chat and Auto components
uses live rediscovery without a second acquisition. Setup never installs
a default retrieval registration over an exact choice. Use a row's
cache button for explicit downloads. Load parameter maps, stop sequences,
compatibility fields and speech selections remain file-only; the desktop does
not expose a second model editor.

## Search Pipeline

### Hybrid Search (`src/search/`)

`search_hybrid_response_with_cancellation(graph, queue, hq_queue, query,
config, token)` is the full response/cancellation boundary:

1. **FTS5** — `graph.search_chunks_fts(fts5_sanitize(query), fts_limit)`. Skipped when `alpha == 1.0`.
2. **Embed** — submit cancellable standard and/or HQ query embeddings. Skipped
   when `alpha == 0.0` or the compatible lane is unavailable.
3. **Semantic ANN** — query `chunks_vec` (standard) and `chunks_vec_hq` (HQ)
   independently. A lane is skipped if embedding was skipped/failed or its
   verified embedding space does not match the stored identity.
4. **RRF merge** — Reciprocal Rank Fusion (`score = weight / (k + rank)`,
   k=60). Deduplicates by `chunk_id` and sums contributions from all requested
   paths. Chunks found through multiple paths naturally outscore single-path
   results.
5. **Node aggregation** — group chunk scores by parent object and rank the
   winning node IDs.
6. **Hydration** — load winning metadata, chunks, edges, and connected-node
   summaries.
7. **Rerank** — submit cancellable node documents when requested and a
   reranker is registered. Successful cross-encoder scores replace RRF order.

`SearchResponse` carries results plus a `SearchStageOutcome` for FTS, standard
semantic, HQ semantic, and reranking: applied, intentionally skipped,
unavailable, or failed with a safe diagnostic. Missing capability and stage
failure preserve successful fallback results; parent cancellation terminates
the operation instead of becoming a degraded response. The older
`search_hybrid` convenience returns results only.

`fts5_sanitize` strips characters illegal in FTS5 query syntax before `MATCH`; the original query is passed verbatim to `embed()` and `rerank()` where punctuation is meaningful. Returns `None` for all-punctuation input (FTS stage cleanly skipped).

Vector access requires the stored and verified provider widths to agree
(`EmbeddingDimensionMismatch`). Equal widths alone do not establish identity. Search reports incompatible stages as
unavailable and retains keyword results when enabled. An incompatible HQ
lane does not disable standard. An unavailable standard lane prevents HQ
substitution; a transient failure of an eligible standard query does not.
HQ results require corresponding standard rows. If historical partial
coverage crowds an eligible hit out of top-k, retry within the same snapshot
using vec0's rowid IN prefilter. Normal searches check candidate rowids only.

Each lane binds an `EmbeddingSpace` on its first committed vector write.
The versioned record covers the checkpoint and revision (including
quantization), text processing, pooling/normalization, proven execution
profile, and dimensions. Queue order, worker count, scheduling weights, and
process IDs do not participate. All workers that can consume a
persisted lane job must provide the same verified space. A sole known space
can still run if unverified workers are dropped from its cohort; distinct
known spaces do not implicitly elect a winner.

Both batch publication and ANN recheck the lane under a SQLite transaction.
An HQ sweep also rechecks the standard generation and complete standard coverage;
per-node HQ only needs standard vectors for the chunks it publishes. Rechunk
stages inference before atomically replacing derived chunks, FTS and vectors.
It checks both affected lanes before the delete triggers run and does not
retire protected HQ rows if it cannot replace them. User-requested graph
deletes stay independent. A short commit permit orders SQLite publication
with the operation's cancellation and supersession; no inference holds it.
Readiness checks and query embeddings never bind an empty lane. Replacement
rotates a generation marker even for the same space. HQ also depends on the
standard generation. Handles re-read persisted widths in each transaction.

Desktop activation and live profile changes select an indexing provider
independently of stale vector rows. Authoring MCP uses the same decision on
explicit `backfill_embeddings`, never on a query. The provider must pass route,
identity and native-width verification. Reuse matching spaces and fill gaps;
even at full coverage, re-embed every stored chunk for a different space.
Unidentified vectors (including legacy fingerprints) cannot authorize ANN
or incremental writes. A verified replacement recomputes rather than relabels them.

Stage the complete replacement before an immediate transaction rechecks the
lane, standard dependency for HQ and input snapshot. Replace only the affected
rows (recreate that vec0 table from the recognized catalog on width changes),
width, identity and generation. Cleanup triggers remain on chunks. Interruption
before commit leaves no partial replacement. A later eligible activation or
explicit MCP indexing call retries from durable state. Settings also supports
an optional [forced rebuild](docs/embedding-attestation.md#explicit-index-repair).
Do not run older binaries against a world using
typed space metadata; downgrading does not establish compatibility.

Ordinary standard EmbedGemma uses the [Lemonade service contract](docs/embedding-attestation.md).
The approved FLM/NPU and Q8_0 llama.cpp/GPU or CPU registrations share one
identity, including on an explicitly selected loopback service. The serving
name and device stay in the live profile. Compatible switches fill only missing
chunks. Pre-policy typed CPU EmbedGemma profiles hash context and arguments
into an opaque digest: a standard sweep recomputes those vectors, then checks
the generation and input snapshot and swaps the entire lane in one transaction.
Cancellation or failure leaves the previous index intact for retry. This does
not authorize an automatic reset of unrelated, unidentified or HQ vectors.

Outside this exception, the supported single-file CPU llama.cpp profiles in
the owned Linux runtime still require process, mapped artifact, arguments and
router verification. This includes the staged native protocol. The live EmbeddingGemma
fixture checks same-profile batch versus query retrieval after a process
restart (cosine distance within `1e-5`; distractor separated by `>0.01`).
Approving another variant requires reproducible checkpoint/profile evidence
and fixed vector and retrieval fixtures with explicit tolerances.

---

## Schema System (`src/schema/`)

[Ontology packages](docs/ontology-packages.md) preserve editable external
declarations and immutable release ancestry separately from this runtime
view. Inspecting or publishing a package does not activate it.

`SchemaDefinition` holds named maps of `ObjectTypeSchema` and `EdgeTypeSchema`.
Both `KnowledgeGraph` constructors read all persisted definitions in one SQLite
query before accepting writes. An unreadable definition or a mismatch between
its name and the row key prevents the graph from opening. The error identifies
which schema to repair or restore. Only an empty `schemas` table opens in
schema-less mode.
Desktop startup uses the same graph and never creates or removes `default` on
open.

`KnowledgeGraph::ontology()` returns an immutable `Arc<EffectiveOntology>`
without I/O. `SchemaManager` publishes a new snapshot on schema changes.
A selected object or edge borrows both its definition and the source schema
from that snapshot. The snapshot identifies the active set even when a save
reuses a schema ID and version. As for GraphEdit, the persisted revision is
the complete unordered set of definition values, not a generation counter.
Restoring identical definitions restores that value. No extra table, migration
or durable history is involved.

File → Import Schema stages one compiled view, replacing `imported_schemas`
and removing the built-in `default` placeholder together. Review collisions,
affected facts and strict validation failures before applying. **Decline** leaves
the world unchanged. Any incompatible fact (including a legacy violation)
blocks replacement: correct the schema files or explicitly edit the facts
under current rules and preview again. No coercion, repair or change to
endpoint semantics is implied. Clear Schema removes rules, not lore.

Approval binds to the previewed definitions and node/edge values. An immediate
SQLite transaction checks both, applies the namespace delta and verifies its
readback. The graph publishes the compiled snapshot after commit, then notifies
observers. The Assistant captures the prompt snapshot before admission;
mutation tools check it against their edit baseline before the normal
transactional guard. Separate graph handles must reopen after a definition
change; they do not share notifications or automatically refresh caches.

For the latest desktop change, File → Import Schema → Preview previous checks
the prior definitions against **current** lore before a new approval. This is
session-only and never undoes intervening edits. Keep prior source files to
re-import after restart and use the offline checkpoint drill for a full backup.

A bound object requires its exact namespace and type. For an unbound label
the first defining namespace wins: `imported_schemas`, then `default`, then
other names in lexical order. Edges are unbound even between bound nodes.
Details captures a snapshot per draft, JSONL import per invocation and the
Assistant per run. New governed imports record the selected namespace;
reusing an existing node does not rebind it. Preflight and final writes
resolve against the current graph. Selection is independent of coercion,
import drop diagnostics, strict mutation rules and legacy endpoint checks.

Exact [narrative rules](.rulesdir/schema-system.mdc#exact-narrative-relationships)
are compiled from loose definitions and package source alike. Both endpoints
must belong to the selected relationship namespace. Edits, batch writes and
activation use the same metadata and selector contract. Retired items remain
valid references on retained edges, not on new or changed puts.

Details stages `visibility_overrides` in the tab's GraphEdit, separate from
values and captured definitions. The map participates in node equality,
revision digests and [world handoff](docs/world-handoff.md); empty maps are
omitted on the wire. `EffectiveOntology::property_visibility` checks the exact
binding and applies a local choice before the default for each declared
top-level property, including name and [whole collections](docs/scratch-authoring.md#narrative-facts-and-viewpoint).

`KnowledgeGraph::viewpoint(viewpoint, subject, offset, limit)` returns
serializable complete records from one read transaction checked against the
immutable ontology. Use IDs, not names. No viewpoint means public availability;
with a viewpoint but no subject the query pages the immediate neighborhood.
Availability precedes connectivity. Public background is not proof of knowledge;
attributed speech is not evidence for the underlying private note. The companion
`viewpoint_canvas(viewpoint)` returns complete GM rows (including anchored edges)
and non-transport cues by object, property and full EdgeKey. A connected speech
cue does not make the private row available. Neither query changes ordinary
reads, editing, search, layout or stored facts.

Assistant search results identify bound nodes. For duplicate object labels,
the new/unbound rule and all namespace-specific alternatives share a single
budgeted record. The Assistant never merges their fields. Agent schema
injection uses whatever room remains in the active model context.
`u-forge-agent::budget` selects complete object/edge records, with types named
in the current request or retained history first, recent tool-result types
second, and the remainder in stable name order. Omitted records are reported
explicitly; schema records and JSON are never sliced to fit.

---

## Agent Tool Dispatch (`crates/u-forge-agent`)

Tool arguments emitted by the LLM are validated against each tool's JSON Schema (derived via `schemars::JsonSchema` and strict against unknown fields via `#[serde(deny_unknown_fields)]`) before deserialization. Each tool accepts `serde_json::Value` as its rig `Args` type, calls `tool_validation::validate_tool_args` first, and only then runs `serde_json::from_value` into the typed struct. Validators are compiled once per process via `std::sync::LazyLock` and reused across all calls. Validation failures return a `ToolError` whose message names the offending field path (JSON Pointer format), so the LLM can self-correct without burning extra turns. See `crates/u-forge-agent/src/lib.rs` — `tool_validation` module.

For a question about fictional evidence, call `viewpoint` with a required
`viewpoint_id` UUID and optional `subject_id` UUID. Without a subject, the read
covers the immediate neighborhood only. Pass `next_offset` as `offset` to
continue the same question (1–16 complete records per page, default 16).
The tool serializes only core's `KnowledgeGraph::viewpoint` result, never
canvas rows or GM search chunks. Public context is an opportunity, not
proof of knowledge. Attribute speech to its sender, distinguish connections
from inference, and leave missing evidence unknown. This is not an access
mode: the three searches and two writes retain their ordinary GM behavior.

[Schema ingestion](.rulesdir/schema-system.mdc#schema-file-contract) translates
a selected schema directory into graph types and declared edge constraints.

A writable Assistant turn captures the graph's world ID, a random turn UUID,
the selected UUID and its value digest, the complete ontology digest and
write permission before waiting for model admission. Only the UUID is added
to budgeted guidance. Explicit UUIDs never fall back to name resolution.
The chat sidecar saves this binding before dispatch in the otherwise unused
user-row correlation column; tool rows retain Rig's IDs. Retry reuses the
binding even after restart. A fresh send gets a new turn. A legacy user row
without a binding cannot authorize a new graph write via Retry. If the route
can use tools (including pending activation), refusal leaves history intact.

Rig dispatch stays sequential. Both write tools share a zero-based sequence
of validated mutation calls, independent of search calls and provider IDs.
World + turn + slot identify a request; a different typed operation at a
committed slot conflicts, rather than guessing how to match reordered edits.
Standalone hosts can supply the same `MutationDelivery` in Rig's
`ToolContext`. The graph checks receipts before resolving live names and
again under the SQLite writer reservation. On first execution the same
transaction as `GraphEdit` records an intent digest and committed identities,
never arguments, transcripts or readiness. For the selected subject it also
records the committed node digest. The node tool advances the turn's working
baseline from that receipt on commit or replay, never from live state. The
saved user binding remains unchanged. A replay reports current index
state without repeating writes, notification or projection. Deleting the
subject does not delete its receipt. The run's cancellation token orders
revocation against commit, independently of UI generation filtering.

The [scratch authoring tools](docs/scratch-authoring.md#update-saved-facts)
use the same receipt transaction with a separate world-scoped delivery ID.
The authoring host compares the readback fact token and schema revision to
its `GraphEdit` baseline. Core rechecks the baseline under the writer
reservation. A matching receipt is returned before checking current facts;
it cannot authorize another write and does not cache search readiness.

The Rig loop carries request state through lifecycle hooks. Before each model
call, it fits the newest structurally valid history suffix to the configured
per-load Lemonade `ctx_size`, quietly capped by the model-specific catalog
`max_context_window`. That catalog value is a capability ceiling, not a second
application-wide budget. If neither value is available, Lemonade owns automatic
context resolution and u-forge imposes no finite token ceiling. There is no
cumulative token ceiling across valid tool turns. When older history is removed,
the model receives an explicit notice that it is seeing the newest portion of a
longer conversation. Validated tool calls use canonical name/JSON fingerprints;
unchanged results consume a configurable repeat allowance while changed
arguments/results and successful mutations count as progress. Tool results are
preserved intact; older conversation history yields first when a later model
turn needs room. Irreducible context overflow and repeat stops are distinct
`ChatRunError` outcomes, not provider errors, and aggregate token/turn diagnostics are emitted
without prompt content.

---

## World property validation (`src/schema/`)

Each immutable ontology namespace owns one compiled validator per object
and edge definition. A selection pairs the definition with its validator;
reused labels, IDs and versions are not cache keys. Open and replacement
compile the candidate before publication, and save compiles before writing.
An explicit preview of a detached definition never replaces the active view.

`compiled.rs` translates only the typed world dialect to Draft 2020-12.
Reference targets are world labels, never URIs for retrieval. Custom keywords
preserve UTF-8 byte lengths and Rust regex escapes until a dialect migration.
`validation.rs` handles source coercion and import drops before validation,
then maps validator failures to ordered world field diagnostics. Tool DTOs
remain separate from these runtime constraints; graph policy owns endpoints
and cross-record checks.

## Logical world handoff (`src/graph/handoff.rs`)

[World handoff](docs/world-handoff.md) moves committed GM facts and the pinned
initial Sine Nomine package together. Core captures both tables under one
schema-checked read transaction. MCP restores retained relationships, including
historical anchors, inside private staging, then reopens and checks the
world before no-replace publication. The host grants paths at launch;
tool calls cannot select them.

Desktop Create World uses the same reader only for the pinned [Eel Gate
starter](defaults/example_data/eel-gate/). It rechecks that the graph is
pristine, writes the selected definition snapshot with icons and the exact
facts, and verifies readback in one SQLite transaction. Search projection
follows commit. Omitting the manifest activates just the rules. Neither
path uses the name-matching JSONL importer.

## Data Ingestion (`src/ingest/`)

**JSONL exchange**: desktop export delegates to `ingest::export_json_data`,
which serializes the importer's `JsonEntry` records. Directed edges reference
the exported nodes' UUIDs, not display names. These are import-local aliases,
not a change to node matching or a recovery format. See the
[exchange contract](.rulesdir/json-data-formats.mdc#desktop-exchange).

**Schema-aware two-pass JSONL import** (`data.rs`): validate and collect nodes
→ create accepted objects with candidate indexes → validate and resolve edges
→ create accepted edges. Existing objects are preloaded for cross-session
references. With persisted schemas, unknown types, missing required fields,
undeclared properties, invalid endpoint pairs, and unresolved endpoints are
counted and written to a `.u-forge-import-diagnostics` JSONL sidecar rather
than silently widening the loaded schema.

The desktop UI disables data import until a non-default schema is persisted.
Core callers that need strict import must also persist a schema; otherwise
they may reach the importer's
[schema-less compatibility path](.rulesdir/schema-system.mdc#validation-boundaries).

**Three ingestion entry points:**
- `setup_and_index(graph, schema_dir, data_file)` — loads schemas AND imports data. Used for a full fresh setup only.
- `import_data_only(graph, data_file)` — imports and indexes data without
  loading or modifying schemas. It is strict when the caller has persisted
  schemas first; the function does not check that precondition.
- `import_schemas_and_data(graph, schema_dir, data_file)` — library helper
  for explicit schema import followed by strict data import. The current UI
  presents schema and data import as separate actions.

Each entry point has a `_with_cancellation` counterpart. Import indexing shares
one parent token with its embedding children and checks it before graph/vector
writes.

**Separate clear operations on `KnowledgeGraph`:**
- `clear_data()` — deletes nodes/edges/chunks/vectors; schemas intact. Used by "Clear Data".
- `clear_schemas()` — iterates `SchemaManager::list_schemas()` and calls `delete_schema` for each; node data intact. Used by "Clear Schema".
- `clear_all()` — still exists; wipes everything. Not exposed in the UI.

**Search projection** (`graph/projection.rs`): only the projector sets a
non-null `projection_slot` (the piece ordinal within one object's document).
Public upserts clear ownership. All legacy chunks, including `Imported` and
`Description`, remain independent text even if they look generated. This can
retain stale legacy terms; guessing which prose to delete would risk data loss.

Search and Assistant receive the owning object ID and matched text. The
renderer uses `/properties/...` JSON Pointers (sorted keys, array indices in
order), omits `_` keys at every depth and skips nulls and empty strings.
Relationships use `/relationships/type/source-id/target-id` plus optional
`/from/collection/key` and `/to/collection/key` segments, readable endpoint
labels and sorted public metadata. The reranker uses the same renderer.
For oversized generated documents, the splitter leaves 128 tokens for a
continuation citation. UTF-8 byte ranges recorded while rendering locate the
field without interpreting lore as a path. If the path itself exceeds the
reserve, the citation gives the rendered byte offset. Citation text counts
toward the 1,024-token cap. The desktop tooltip includes a matching line and
node/chunk IDs; Assistant tools retain the complete best matching chunk.

`schema_metadata.search_projection` binds the renderer, splitter, ordinary
tokenizer and budget. Pins and golden fixtures require review together. The
first offline refresh of pre-versioned owned output queues its owners and
records the revision atomically; open and checkpoint do neither. Existing
tickets survive. Unknown revisions block projection and enrichment rather
than silently rewriting output. For unchanged documents, contiguous owned
slots reconstructing the exact text retain their boundaries even if a
transitive dependency would choose others. Changing the contract requires
an explicit transition and replay policy, not just a lockfile update.

Graph commits record fresh random tickets in `pending_import_index` (the
historical name). Every graph connection installs the TEMP triggers in
`graph/projection/writers.sql` after catalog validation. This covers regular
edits, property writes and both import phases without a persisted layout change.
An edge put or removal dirties both endpoints; cascading deletes dirty only
survivors. Name changes also dirty incident neighbors because their rendered
edge lines contain that name. Other properties do not propagate. External SQL
writers bypass this policy and are not supported.

Details calls `refresh_search_after_save` **after** commit and before optional
model dispatch. Small edits return with current keyword results. More than
eight tickets, a document with more than 32 incident edges, or more than
16 KiB of properties goes to a cancellable background task; the status bar
distinguishes saved-but-pending from searchable. A failure is retryable,
never a failed Save. `refresh_search` is the model-free retry entry point.
Desktop startup calls it before building the workspace snapshot. Bare graph
open deliberately leaves tickets alone for checkpoint inspection. Import
projects only after its phased writes and diagnostics.

Replay traverses tickets by key, at most 32 documents per write transaction.
This bounds plans and fan-out per page, not bytes or time for one document.
A superseded ticket can remain for the next pass. Replay and per-node
enrichment snapshot the flattened text, chunks, ownership and ticket.
Publication rechecks the snapshot, retires only changed/removed owned slots
and consumes only the matching ticket in one transaction. Unchanged slots
retain UUID, rowid and vectors. A public chunk edit that changes text in
place invalidates both vector rows. Backfill rechecks input text and rejects
pending generated evidence before publishing, in addition to the existing
embedding-space, generation and parent cancellation checks.

**Per-node enrichment** (`embedding.rs`): `rechunk_and_embed` uses the same
projection and stages only missing standard and eligible HQ vectors outside
SQLite. The transaction also rechecks both lane guards and coverage. Agent
writes and desktop saves share this fence even with independent cancellation.

`EmbeddingPlan` is the declarative UI entry point:
`EmbeddingPlan::rechunk(ids)` performs per-node re-chunk + embed and
`EmbeddingPlan::embed_all()` reconciles both enabled indexes. The
queue sends bounded provider batches for missing vectors. Queue telemetry
counts each batch as one job, while sweep outcomes count chunks. A lane writes only after
all its batches succeed, and HQ still requires a complete standard lane.
`AppView::run_embedding_plan(plan, cx)` owns status formatting, the GPUI task,
one parent cancellation token, and stale-presentation guards. Superseded work
is cancelled through the token and observed through termination; child
embedding jobs inherit that token and publication checks it at commit. Desktop and agent per-node lists are semantic
priority hints from the projector, never the source of dirty documents.
Deferred tool work runs after chat releases admission. A missing-vector
sweep can recover after restart without those hints. Inference
settings changes retire the active desktop plan before admitting work on
replacement queues, even if activation finds no compatible writer. The spawned
future is instrumented with `info_span!("embedding_plan", plan_kind)`.

---

## Desktop Workspace (`u-forge`)

The desktop imports published GPUI Kit as `gpui` (including generated
absolute macro paths). `UiTheme::init` runs Kit once, before application
bindings. Component supplies the dark theme, Button (including icon actions),
Label, Tooltip and TabBar for Search, World Canvas and Details sections.
Views own state and intent; status and save buttons dispatch the same native
actions as menus and shortcuts. Details document tabs compose separate
pin, activate and close buttons around the retained tab scroll target.
The asset source resolves existing application SVGs first, then the bundled
Kit catalog, with no desktop network fallback.

`gpui::open_window` installs one Base Root with Component's presentation
plugin. It handles Tab/Shift+Tab across painted
controls and contains traversal inside the active focus trap. `AppView` owns
the F6 region cycle and restores the previous descendant on dock reopen.
Clipped panels stay mounted but invisible to traversal. Workspace actions
are not installed behind a blocking modal.

File/View, World, Details tabs, field and Assistant commands use Component
PopupMenu. `ui::popup` retains the invocation point, dispatch focus and
pointer shield; Component owns rows, navigation and dismissal. Resolve
World and Details context commands against the clicked object, not the
current tab or cursor. Chat snapshots selected text before further deltas.
`ConfirmationModal` opens a Component dialog through Root, closes its own
dialog ID once and returns focus to the caller. Cancel is first; only
explicit button activation can accept or choose a third outcome. Path and
world setup use `FormDialog` to mount their own Component Root dialogs.
Root owns backdrop shielding, traversal and Escape. The forms retain path
editing and native Browse, reject stale responses, and require explicit
actions for Preview, Next and Create. World setup keeps one dialog across
both pages; releasing the form after creation also closes its dialog.

`editable::TextFieldView` retains a Base input or textarea per field
(Search, Details including lists and relationship labels, composer, Settings
and inventory, path picker and world setup). The app owns validation, draft
identity, picker choices and submission. Component Input and Textarea render
those same state entities, without a second value or selection. Base owns
the document, selection, undo, IME, clipboard operations, wrapping,
auto-growth and caret. Silent
assignments are readable before mount and applied on the next render.
See [GPUI patterns](.rulesdir/gpui-patterns.mdc#editable-fields) for exceptions.

`AppView` composes a permanent World Canvas with four behavioral dock panels:
World and Search on the left, Assistant on the right, and Details at the
bottom. `DockState` owns open/active state, sizes, zoom, focus intent, and the
canonical placement contract; versioned state is persisted beside the graph at
`<db_path>/workspace-ui.json`. See `app_view/`, `dock_state.rs`, and
`panel_contracts.rs` for the composition boundaries. Kit's standalone resize handles
provide drag bands without owning docking. Component StatusBar pins workspace
actions around the readouts. In Backend Settings each model inventory shares
one scroll handle between filter reset, paging, wheel input and the Kit thumb.

World groups the current graph snapshot. World, Search and Assistant history
use Component `ListItem` inside GPUI `list`; each panel retains its `ListState`.
ObjectId and session ID determine selection, not the visible index or label.
World and history keep Delete separate from opening a node or conversation.

Selection opens a preview Details tab; editing pins it, and new objects remain
in-memory drafts until explicit save. Details owns pinned tabs, dirty state,
relationship validation, reorder/close behavior, and Save Changes/Save All.

For a saved object, **Details → Avatar → Choose avatar** applies a local
World Canvas preference immediately, without saving or discarding edits.
Choose a PNG, JPEG or GIF (static first frame), up to 16 MiB and 4096 pixels
per side. Reset restores the schema icon. The desktop center-crops a 128×128
PNG into `<db_path>/workspace-avatars/<ObjectId>.png` and forgets the source.
Background tasks load and replace thumbnails; Details and the full-detail
canvas share decoded images independently of graph snapshots. Missing or
unreadable thumbnails fall back to the schema. Neither the schema nor the
legend changes. Artwork is absent from graph facts, search, prompts, JSONL
and logical world exports.

Details uses Component Select for enum values and searchable relationship
targets on both subtabs. The visible controls belong to the active tab;
switching tabs drops their subscriptions, not the draft. A relationship
choice carries an ObjectId, not a name or row number. Confirm checks the
current snapshot and the tab's bound target type before updating the edge
draft. Filtering, navigation and Escape never create a relationship.
Evidence Confirm/Undo is a separate link-style Button below a wrapping Label
with the full name and ObjectId. It stages or withdraws confirmation for that
ID; only Save archives original evidence. Boolean Checkboxes update only the
draft and recompute dirty state.

The Details save unit is **one tab**, never one field or an entire workspace.
Capture `begin_patch` (including incident edges) or `begin_create` when opening
it. Submit properties and explicit relationship changes together via
`commit_edit`; use the committed snapshot as the next baseline. Only a receipt
cleans a saved tab. Save & Close must not close a failed draft.

Yellow indicates edits. Red with a warning and reason means the tab cannot
save: finish or remove incomplete rows, correct invalid input, or retry a
storage failure. For a stale draft, copy edits before deliberately discarding
and reopening to reconcile against current data. Never infer deletion from
an unfinished replacement. Save All continues with other tabs and reports
saved and unsaved counts; search publication is separate from save success.
`actions.rs` is the single descriptor source for menus, shortcuts, tooltips,
context actions, enabled state, and status toggles.

The World Canvas hosts Connections, Settings and Backend Settings. The
Assistant model button opens Backend Settings when the saved logical lineup
is empty. Otherwise it lists Auto and saved favorites, with **Manage models…**
for Settings. A switch revalidates readiness, persists the active profile’s logical chat
choice and uses the live profile handoff without provisioning. It never swaps
provider indices. Native CPU fixes the model and disables thinking. The thinking
Checkbox preserves the user's preference while unavailable or locked.
Connections stays mounted under both tabs. `GraphCanvas` retains
the force-directed layout, culling, local-coordinate paint path, spatial index,
selection, saved node positions, and Fit Connections behavior behind a center
item boundary that does not encode Connections as the only valid item type.

## Chat UI Component Model (`u-forge`)

### Component hierarchy

```
AppView
  └─ ChatPanel  (Entity<ChatPanel>)
       ├─ messages: Vec<Entity<ChatMessageView>>
       ├─ stream_task: Option<gpui::Task<()>>   — stored UI owner
       ├─ stream_cancellation: Option<CancellationToken> — backend parent token
       ├─ connecting: bool                       — true while do_init_lemonade is in-flight
       └─ list_state: ListState                 — virtualized list; reset() on any structural change
            └─ item builder closure (render-site action bar)
                 └─ Entity<ChatMessageView>
                      ├─ body: literal MessageBody (not used by ToolCall)
                      └─ answer: live or completed Assistant segment, lazy TextViewState
```

### Key design rules

**Chat owns both UI and inference lifetime.** Direct HTTP and Rig each return a
`ChatRunHandle`: ordered non-terminal events, a parent cancellation token and
an awaitable driver outcome. Driver completion need not mean transport settlement.
Direct finish reasons do not truncate trailing usage. Ordinary Rig retains
service admission through tool batches and revalidates before the next turn.
Stop or panel destruction cancels the parent (also passed to queue-backed
tools); hiding the dock is a visibility change, not destruction. Receiver
closure is a fallback. One GPUI observer drains events before awaiting
completion. Superseded observers finish without presenting into later
generations. The reducer admits one terminal transition and persists it;
panel release and application quit cancel and join any still-active producer.

**Action bar lives in the list item builder, not in `ChatMessageView`.** The ⟳ retry, × delete, and ⎘ copy buttons are rendered by the closure in `chat_panel/render.rs` that builds each list item — not inside `ChatMessageView::render`. This eliminates per-message `gpui::Subscription` vectors. See `.rulesdir/gpui-patterns.mdc` — "Render-site action bar pattern".

**Composer and message bodies have different lifetimes.** Enter sends when
“Enter to submit” is on and inserts a newline otherwise. Shift+Enter always
inserts a newline; Ctrl/Cmd+Enter and Send submit in either mode. Never send
marked text. `chat_message::body::MessageBody` is read-only: it retains the
selected byte range as tokens arrive and copies from the intended message
without running an idle caret timer. ToolCall rows skip the body entity.

**Markdown is a projection, not history.** The run reducer finishes an
Assistant segment before reasoning, a tool call or a terminal event.
`ChatMessageView` keeps the original string for SQLite, subsequent turns,
retry and whole-row copy. Diagnostics remain a literal suffix outside the
document, even after an open fence. Because history stores no boundary,
reopening recognizes known terminal strings. User, Thinking, tool and
pending rows stay literal.

`chat_message/markdown.rs` creates Kit's retained Markdown state on first
render. A mounted segment receives only new deltas via `push_str`; finishing
keeps the same document. Structural insertions notify the panel, but tokens
update only their row. Parser callbacks belong to that row, never to a list
index or the history store. The view disables raw HTML,
removes link targets and resolves images to a local icon for both measurement
and paint before receiving the source. An empty or failed projection falls
back to selectable source. Tables can scroll horizontally; the chat list
owns vertical scrolling. No parser or renderer runs on the inference path.

Base's Select All expands on append, and window drag endpoints can move
on reflow. For a settled live selection, keep the original source byte range.
Kit maps it to a rendered range on each parse; use that same range for the
highlight and Copy, without trimming code whitespace. Clear the old window
drag at handoff so it cannot paint a second selection. A literal fallback
waits for deselection before switching back to formatted text.

**`ConnectRequested` event bridges `ChatPanel` → `AppView`.** `ChatPanel` cannot call `do_init_lemonade` directly (it doesn't hold the full app state). Instead it emits `ConnectRequested`; `AppView` subscribes, calls `do_init_lemonade`, and calls `ChatPanel::set_connecting(false)` on completion or `set_connect_failed(msg)` on failure.

### File menu and path picker

The File menu exposes Save Changes, Save All, Backend Settings…, Import
Schema…, Import Data…, Export Data…, Clear Schema, and Clear Data. Availability
comes from the shared action descriptors rather than menu-local conditions.

"Import Schema…", "Import Data…", and "Export Data…" each open `PathPickerModal` (`src/path_picker.rs`) — a Component dialog (see `.rulesdir/gpui-patterns.mdc` — "Modal overlay") pre-populated from `AppConfig`. On confirm, the chosen path is used directly; there is no separate "Choose…" step.

`AppState.schema_loaded: bool` — initialized from the DB at startup (true if any non-default schema exists), set to `true` on successful schema import, `false` on `clear_schemas()`. Drives menu grey-out:
- "Import Data…" — greyed when `!schema_loaded`
- "Export Data…" and "Clear Data" — greyed when `node_count == 0`
- "Clear Schema" — greyed when `!schema_loaded`

The graph starts empty on a fresh install; there is no startup auto-import. Users import explicitly via the menu.

**Send button is four-state, width-pinned.** States: Connect (yellow) / Connecting… (grey) / Send (blue) / Stop (red). Width is pinned to 88 px so the input row doesn't reflow on state change.

### UI scaling and text hierarchy

Content text and interface geometry are independent settings. `[ui].font_size`
sets Component's theme font size; Root sets the window rem base for body
text, overlays and canvas labels. Search controls reserve interface-scaled
minimum space without capping their rem-based layout;
`[ui].interface_size` scales panel headers, controls, spacing, radii, and
semantic icons through `UiTheme`. The Settings dialog updates both while
keeping low-level model and queue controls behind advanced disclosure.

| GPUI size | Rem multiplier | Used for |
|-----------|---------------|----------|
| `text_xs()` | 0.75 rem | Menu bar buttons ("File", "View"), dropdown items, tiny hints ("Enter to submit") |
| `text_sm()` | 0.875 rem | Status bar, chat chrome (history list, model selector, send/new buttons), action bar icons (⟳ ⎘ ×), graph canvas legend |
| `text_base()` | 1.0 rem | **Main content** — node editor fields/values, search results, node panel, chat message bodies |

**Canvas painters must read `window.rem_size()` directly** — they bypass GPUI's layout text-size inheritance. Multipliers to use:

- `MessageBody`: `rem_size * 1.0` (text_base)
- Graph node labels: `(screen_radius * 0.75).clamp(7.0 * font_scale, 16.0 * font_scale)` where `font_scale = rem_size / 16.0` — label size is proportional to zoom, capped at text_base
- Graph canvas legend: `rem_size * 0.875` (text_sm)

**To add a new canvas text element**, use the appropriate rem multiplier from the table above rather than a hardcoded pixel value. Never use `px(N)` for font sizes in canvas paint closures.

---

## Window Decoration Boundary

Linux windows request client-side decorations at creation, then
`DecorationMode::negotiated(Window::window_decorations())` follows GPUI's
reported result. Component's Root plugin owns the only WindowBorder,
including platform inset, shadow, corners and free-edge resize. Tiling
suppresses visual insets at constrained edges; Linux GPUI reports all
edges tiled in fullscreen. The platform inset stays stable for restore.
Only windowed client mode adds the application's WindowTitleBar.
No desktop-name environment variable participates in the decision.

`window_chrome.rs` owns compositor-capability filtering, minimize/
maximize/restore/close actions, title-bar move/double-click/native menu,
and interface-scaled control placement.
Fullscreen suppresses client chrome. The `[ui].window_controls_left` setting is
persisted through Settings. Supported-session validation covers GNOME Wayland
and server-decorated Linux; GNOME X11 is unsupported.

---

## Current Design Boundaries

- **Chat uses two intentional adapters** — direct chat and Rig share flat
  Lemonade sampling and reasoning fields. Rig builds tool requests; direct
  chat uses the connection's HTTP client, including for keyless requests.
  Both share [bounded SSE decoding](docs/ordinary-generation-admission.md#ordinary-stream-decoding)
  with management, not its job semantics. Embeddings, TTS, and STT use
  `async-openai`; Lemonade management and reranking remain custom HTTP.
- **LLM runtime profiles are server-global** — `LemonadeRuntime` compares model,
  load options, and the configured reasoning strategy as one effective
  identity. A runtime execution lease covers live comparison, any required
  load/reload, and the complete direct stream or Rig tool loop. Request-scoped
  reasoning remains the default; the reload strategy is an explicit fallback.
- **`properties` as JSON text** — stored as an opaque string. Filtering inside
  the blob requires deserializing at the Rust layer or using
  `json_set`/`json_extract`; there is no general typed/indexed-property layer.
- **Schema naming `add_npc` vs `npc`** — `.schema.json` files are named after MCP tool actions. `SchemaIngestion` strips the `add_` prefix, but the file names leak an external convention.
- **`embedding_manager` not in `KnowledgeGraph`** — embedding is now a caller concern. Simplifies the core struct but means callers must manage the embedding lifecycle separately from storage.
- **Panel behavior is GPUI-local** — `DockState` and GPUI panel contracts own
  placement, resizing, activation, and focus. `u-forge-graph-view` has no
  GPUI dependency. The desktop’s `graph_canvas::scene` prepares owned visible
  geometry in canvas-local coordinates using the snapshot’s spatial queries.
  GPUI clips and paints it after the snapshot lock is released. The canvas,
  legend, node panel and search share `ui::graph_colors`.
- **Inference lifetime is explicit** — queue submissions return typed job
  handles, and multi-step operations share a parent token. UI task ownership
  prevents stale presentation; the inference token stops pending and active
  backend work. Dropped receivers remain fallback cleanup only.
- **Agent requests are fitted per turn** — model-aware limits bound whole-record
  schema summaries, retained history, individual tool results, and unchanged
  tool repeats while preserving the independent max-turn ceiling.
- **Linux decorations are negotiated** — the app requests client decorations
  on Linux and renders title bar/frame/resize geometry only when GPUI reports
  client-side mode. Server-decorated geometry remains unchanged; GNOME X11 is
  outside the supported configuration set.
- **No TypeScript runtime is shipped.** The sandbox design decision is tracked
  in [#73](https://github.com/th3raid0r/u-forge.ai/issues/73).

---

## Dependencies

| Crate | Version | Role |
|---|---|---|
| `rusqlite` | 0.40.1 | SQLite storage (`bundled` + `vtab` features) |
| `sqlite-vec` | 0.1.9 | ANN vector search via `vec0` virtual table |
| `tokio` | 1.53.1 | Async runtime |
| `tokio-util` | 0.7.18 | Cancellation token primitive used by queue lifecycle wrappers |
| `serde` / `serde_json` | 1.0.229 / 1.0.151 | Serialization (all layers) |
| `reqwest` | 0.13.4 | HTTP client — all Lemonade endpoints |
| `async-openai` | 0.41.3 | OpenAI-compatible embedding, TTS, and STT client |
| `parking_lot` | 0.12.5 | Non-async mutex (storage, queue) |
| `uuid` | 1.24.0 | ID generation |
| `anyhow` / `thiserror` | 1.0.104 / 2.0.19 | Error handling |
| `async-trait` | 0.1.91 | Trait-object async methods |
| `tracing` / `tracing-subscriber` | 0.1.44 / 0.3.23 | Structured logging |
| `rig` | 0.41.0 | LLM agent framework facade (`u-forge-agent`) |
| `gpui-kit` | =1.0.0 | Sole direct UI dependency (alias `gpui`); Base, Component and offline assets 1.0.0. Dev builds enable Kit `test-support`. |
| `gpui`, `gpui_platform` | 0.3.0 | Zed’s UI framework and native platform selection (Wayland and X11 on Linux); [local test-only Wayland capture patch](crates/gpui-patched/README.md) |
| `glam` | 0.33.3 | Vector math (`u-forge-graph-view`, `u-forge`) |
| `rstar` | 0.13.0 | R-tree spatial index (`u-forge-graph-view`) |
| `tempfile` | 3.27.0 | Test isolation (dev/test) |

---

## Linux text shaping

GPUI’s Linux backend uses `gpui_renderer_wgpu` with upstream `cosmic-text
0.19.0`. Its HarfRust shape-plan cache replaces the local Rustybuzz backport
previously needed to avoid a ~550 ms stall when scrolling back to a 4 KB
assistant message. GPUI also retains line layouts while a view holds them.
`MessageBody` shares the wrapped layouts for hit testing and keeps the
decorated lines only through paint.

See the [cold chat scroll check](.rulesdir/gpui-patterns.mdc#cold-chat-scroll-check)
when updating the renderer or text dependencies.

---

## Build Requirements

Standard Rust stable toolchain + a C compiler (`gcc`, `clang`, or MSVC) for
bundled SQLite compilation. No system SQLite, ONNX Runtime, or RocksDB is
required.

`cargo run -p u-forge` works with zero environment variables set. On x86_64 Linux with GNU libc, the application package's build step downloads the checksum-pinned upstream Ubuntu x64 Embeddable Lemonade 2026.50.10 artifact into `target/`, patches built-in Gemma 4 GGUF catalog entries with their verified `reasoning` capability, retains the release's upstream backend version manifest, and places `lemonade/lemond` beside the application executable. `make release` produces the Ubuntu 26.04-baseline x86_64 AppImage containing that runtime and the packaged defaults tree. With no `LEMONADE_URL`, the application launches its private runtime on the first available port in 13305–13315. Offline or explicitly skipped provisioning remains graph-only. Setting `LEMONADE_URL` selects an external server and suppresses embedded launch.

Application-owned persistent state follows the XDG base-directory contract.
The only desktop configuration is
`${XDG_CONFIG_HOME:-~/.config}/u-forge/u-forge.toml`; the database and editable
seeded defaults live under `${XDG_DATA_HOME:-~/.local/share}/u-forge`. The
packaged config template is transformed to those absolute data paths on first
launch. Schemas and example data are seeded once behind a revision marker, so
subsequent launches never overwrite or restore user-managed copies. The current
working directory is not a configuration source.

Mutable embedded state follows the XDG cache contract at
`${XDG_CACHE_HOME:-~/.cache}/u-forge/lemonade`. Models, backend executables,
and generated Lemonade configuration share that application-scoped cache;
model resolution does not use the global Hugging Face cache. Portable mode
keeps Lemonade's configuration in the same private root; new profiles store
only u-forge's overrides to the packaged runtime defaults. Older u-forge
cache entries under XDG data storage or a build profile's `lemonade/models`
directory are moved into this location on the next owned launch.
Before discovery or model activation, u-forge reconciles the owned runtime's
per-model-type `max_loaded_models` value with `[lemonade].max_loaded_models`
(default `1`) through Lemonade's atomic runtime configuration API. External
servers remain operator-owned and are not mutated by this setting.

New managed roots disable both telemetry and the independent [local usage
log](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/guide/telemetry.md#local-usage-log)
with usage content set to `none`. Existing privacy choices are not reset.

Ordinary local inference checks current downloaded-local model evidence before
sending content. This is not network isolation: Lemonade 2026.50.10 has no
per-request cache-only switch for those calls. Its [server-wide `offline`
setting](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/guide/configuration/README.md#L243)
would also block pulls. The shared runtime must still support configured
managed acquisition and explicit Setup, with external changes subject to
operator confirmation. The isolated native CPU snapshot instead
uses a dedicated offline runtime with executable fetching disabled.

Ordinary owned shutdown requests [`POST /internal/shutdown`](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/docs/api/internal.md#post-internalshutdown)
once with the admin credential. Lemonade unloads the models before replying;
`lemond` itself exits later. Cancelling a waiter does not cancel or retry the
request. On Linux the child must own the accepted socket before credentials
are sent. The owner waits a bounded time even after a lost reply and retains
the unreaped leader until private process-group cleanup. An already exited
router gets no HTTP request. This is not a transport retirement proof.
External servers receive no shutdown or implicit unload.
On Ctrl-C, Tokio notifies the GPUI foreground instead of shutting down
the server itself. The same synchronous quit observer joins chat and stops
user work before starting owned shutdown, so no new input is dispatched
while the router responds. Closing the last window also has an idempotent
entity-drop fallback. The canonical `make test`
target prebuilds against the same pinned artifact, launches one owned instance
for all test binaries, exports its private connection rather than probing or
adopting an external server, and invokes the same awaited shutdown path.
