# Live inference fabric baseline (#108)

This experiment measures the current application paths before a scheduler
cutover. It does **not** change placement, retry policy, batch size, or defaults.
The timed mocks in `benches/inference_lifecycle.rs` remain useful for queue
mechanics, not for speed, memory bandwidth, or energy claims.

## Run on an idle machine

1. Build `u-forge` to provision the [pinned runtime](../BUILD.md#build-and-run).
   Use the provisioned `lemond` (and its adjacent resources) and stage the exact
   **cached** checkpoints and installed backend builds in a private benchmark
   cache. Do not use a desktop or external Lemonade server as the fixture. Do
   not run another inference workload during the experiment.
2. Copy the default [CPU fixture](../benchmarks/inference-fabric-cpu.toml)
   and confirm the sensor paths and immutable artifact pins. It uses one owned
   CPU EmbeddingGemma route, no concurrent routes, and no paired search.
   Verify each `artifact` against the staged file hash or immutable snapshot;
   these are operator attestations, while the runner checks runtime version and
   catalog checkpoint/backend pins and confirms load options in `/health`.
   The example assumes the CPU ID is already registered in the source cache:

   ```sh
   cache_home="${XDG_CACHE_HOME:-$HOME/.cache}"
   src="$cache_home/u-forge/lemonade"
   run_dir=$(mktemp -d "$cache_home/u-forge-fabric.XXXXXX")
   cache="$run_dir/cache/u-forge/lemonade"
   mkdir -p "$cache" "$run_dir/data" "$run_dir/runtime"
   touch "$run_dir/.u-forge-inference-fabric"
   # Stage the runtime and resources only; do not bring an adjacent models/ directory.
   cp -a "$PWD/target/debug/lemonade/lemond" "$PWD/target/debug/lemonade/resources" "$run_dir/runtime/"
   # Use copies or copy-on-write clones, not symlinks to mutable app state.
   mkdir -p "$cache/bin/llamacpp" "$cache/models"
   cp -a --reflink=auto "$src/bin/llamacpp/cpu" "$cache/bin/llamacpp/"
   cp -a --reflink=auto "$src/models/models--ggml-org--embeddinggemma-300M-GGUF" "$cache/models/"
   jq 'with_entries(select(.key == "ggml-org/embeddinggemma-300M-GGUF"))' \
     "$src/user_models.json" > "$cache/user_models.json"
   ```

3. Pin AC/battery, OS power mode, CPU affinity/governor, background activity,
   fan policy and thermal starting band. The harness waits for that band before
   cold and warm phases and checks AC and (if a probe is configured) power mode.
   It does not change the machine's settings. Keep the packaged backend defaults
   and per-model recipe files fixed. The CPU fixture uses the same `/load`
   profile as the owned production attestation test: CPU, context 2048, and
   the context-derived `--ubatch-size 2048`. The pinned runtime appends
   `--parallel 1` to that profile, which the runner confirms in `/health`.
   Optional overrides are separate: `threads` (engine threads),
   `threads_batch` (batch-processing threads),
   `parallel` (engine slots), `batch_size` (logical token batch) and
   `ubatch_size` (physical token microbatch, defaulting to `ctx`). Omitted
   overrides other than microbatch leave the pinned engine defaults alone.
   None of these settings changes the 32-input application request batch.
   For older copied llama.cpp configs, the previous runner implicitly used
   `threads_batch = threads`, `batch_size = ctx`, and `ubatch_size = ctx`.
   Set those values explicitly on each llama.cpp embedding, chat, or rerank
   entry to reproduce its old launch profile. The attestation gate still
   applies; treat changed arguments as a separate cohort.
   Verify explicit GPU device identifiers against the pinned backend's
   `--list-devices` and inventory the memory domains and actual offload; a
   backend name, device string or client RPC overlap is not proof of independent
   fabrics. A discrete GPU that uses host RAM for a material part of inference
   is not an independent memory domain for that workload.
4. Run **at least five** repetitions per configuration. Preserve stdout JSONL,
   this exact config, the source revision (`git rev-parse HEAD`, clean tree),
   runtime/backend/driver versions, and meter/sensor provenance. Keep stderr
   local; it can include runtime diagnostics. The runner intentionally changes
   residency/capacity only inside its owned disposable runtime/cache.

   ```sh
   # Use a sensor-checked local copy of benchmarks/inference-fabric-cpu.toml.
   for n in 32 1024; do
     sed "s/^chunks = .*/chunks = $n/" "$run_dir/cpu.toml" > "$run_dir/$n.toml"
     XDG_CACHE_HOME="$run_dir/cache" XDG_DATA_HOME="$run_dir/data" \
       UFORGE_LEMOND_PATH="$run_dir/runtime/lemond" \
       make inference-fabric FABRIC_CONFIG="$run_dir/$n.toml" \
       > "$run_dir/$n.jsonl" 2> "$run_dir/$n.log" || break
   done
   ```

   For energy, timestamp and sample a **whole-system** cumulative joule counter
   (e.g. from a wall meter), publishing a JSON reading atomically to
   `whole_system_joules_path`: `{"unix_ms": 1795669200000, "epoch": 1, "joules": 4123.5}`.
   Supply `meter_max_age_ms` and sample often enough to satisfy that freshness
   bound. Use the local clock for the acquisition timestamp; advance `epoch`
   after any meter restart, reset or rollover. The warm sweep reports the
   approximate counter difference without idle subtraction, only if both
   readings are fresh, newer at end, in the same epoch, and the sweep spans
   at least ten freshness windows. Otherwise the energy is `null`, not zero.
   GPU PPT, RAPL package energy and instantaneous watts are not whole-system energy.

## Cohorts and attestation

The [historical topology fixture](../benchmarks/inference-fabric.toml) keeps
its former implicit thread, batch-thread, batch and microbatch overrides
explicit, including for chat and rerank. It is a separate profile cohort,
not a comparison baseline for the CPU fixture. `--threads-batch` is not in
the existing CPU attestation allowlist. Vulkan and FLM do not attest for
persisted lanes, and external servers are not supported by this fixture. The
historical CPU/GPU IDs are distinct registrations of the same checkpoint;
registration alone does not make their vector spaces compatible.

For a CPU-only reference, run the same profile at `chunks = 32` and `1024`
(5 repetitions each, one and 32 application batches respectively). Exclude
any trial with other active workload even if the fixture reports it as
admissible. Keep failed and excluded evidence separately from measurements.

Do not use the historical schema-2 `single` timings as concrete queue
measurements. Its `Metered` wrapper hides the Lemonade service from the queue
builder, which selects a generic embedding worker instead. Compare dispatch
paths only with matching CPU pins, corpus size, probe cadence and conditioning.
Require one successful 32-input backfill call for 32 chunks, 32 such calls for
1024, and independent confirmation of publication in the standard lane. Count
interactive calls separately; a successful sweep alone is not that evidence.

## Comparison matrix

| Case | What to compare |
| --- | --- |
| `single` | Each verified route separately, via the production `lemonade_service` queue and its serving admission. This tests concrete dispatch, not desktop policy selection. |
| `generic_single` | Same provider, pins, admission below the provider, corpus and probes via `generic_worker` dispatch. Only this control and the generic multi-route experiments intentionally hide the concrete service. Single-route pairs alternate which runs first. Compare matching packages and precisions only. |
| `shared_fifo` | Generic worker control: one FIFO with eligible resident providers and one graph. Concrete registration would select one service, not this layout. |
| `overlap` | Generic worker control: same corpus, partitioned across one actual `embed_all_chunks` sweep per target. Each does its own SQLite transaction; unlike `shared_fifo`, all targets have forced work. Use returned batch counts and request overlap to reject cases that didn't exercise both providers. |
| One batched request | Repeat the matrix with `chunks = 32`. A single target has one 32-input call with engine-owned parallelism; partitioned overlap splits those same 32 inputs. The shared FIFO may use just one provider on this case; do not interpret it as simultaneous. |
| Discrete | Configure CPU + dGPU, or GPU0 + GPU1, using verified explicit device binding and separate model IDs for the same package. Run the single and simultaneous rows for each pair. Repeat on a unified host rather than extrapolating. |

For backfill, `cold_load_ms` and `dimension_probe_ms` are separate from warm
first-batch latency and warm wall throughput. Cold means not resident in the
runtime, not a dropped OS page cache. `warm_provider_window_chunks_per_second`
uses first provider batch start through last batch completion; it does not
mistake a burst of near-simultaneous completions for throughput. The warm wall window is the real sweep, through the lane-wide SQLite commit(s), not
just provider CPU time. Interactive probes use the same queue(s) as indexing;
queue wait is submission to provider start, not request completion. They run
closed-loop with one query outstanding, drained before the next case. Tiny
sweeps can have no probes. Batch shape is checked at the provider boundary;
a backend may internally serialize a batch. Provider spans include admission,
profile checks and possible fallback. They do **not** prove HTTP or kernel overlap.

Schema 4 replaces schema 3's `weighted` control with `shared_fifo`. Remove
`weight` from old fixture model tables; there is no per-worker placement.
The `single` and `generic_single` pair retains the same paths, probes and
publication checks as #212. Those pre-change observations are not measurements
of the new FIFO. Schema 4 records `sample.embedding_paths` per queue (one for `shared_fifo`,
one per route for overlap). It rejects unexpected dispatch before timing; skips
and preflight failures do not establish a path. `batch_calls` and
`interactive_calls` count successful provider operations. `embedding_requests`
counts embedding exchange attempts after preflight through probe drain, not
load/health traffic or guaranteed on-wire sends. `request_items_by_route`
records their sizes in route order. Extra singleton fallback exchanges, failed
calls or mismatched sizes invalidate `requests_match_calls` and the sample.
For accepted CPU runs expect `embedding_requests = batch_calls + interactive_calls`,
with 1 or 32 batches of 32 respectively. After the timed commit, each graph must
accept the queue's standard space and have no chunks missing standard vectors;
`published_standard_by_graph` reports those verified chunk counts. A successful
control cannot stand in for a missing concrete run. Require five accepted pairs
per size before comparing, even if the process exited successfully.

## Calibrate the user-search interruption budget

Starting with schema 5, paired search uses the desktop user-search entry point
and checks that both `embedding_path` and `rerank_path` are `lemonade_service`
before indexing. Earlier paired records used a generic embedding worker and
wrapped reranker; keep them as historical controls, not concrete admission
evidence. Backfill controls are unchanged.

The fixture indexes a fixed 64-chunk graph with the selected
embedding route and keeps chat, embed, and rerank resident. For each repetition
it measures chat alone paired with chat + one search, and chat alone paired
with chat + repeated searches. Both streams use their acquired chat profile
lease directly, without requesting a second generation grant. Search starts after a fixed number of delivered deltas;
repeated searches wait for more delivered deltas between requests. Repeat with
different `query_repetitions` and `candidates_per_lane` to bound admissible
inputs on that fabric. Keep the prompt/seed, model, output cap, and shape
identical within a pair. Recheck warm and cold eligibility independently; cold
loads/first results are reported separately, not counted as cheap warm work.

- Delivery timestamps are client-observed SSE **deltas**, which can contain
  multiple model tokens or arrive coalesced. Inter-delta p95/p99 and model usage
  tokens/s (stream start through last delta, including first-delta time) both
  matter. Do not equate an SSE event with an exhaustively sampled server token.
- Match nonempty delivered deltas by ordinal and content/framing (compared in
  memory, never printed), with the same completion-token usage. Reject
  divergent streams and workloads extending beyond the last observed delta as
  calibration evidence. For each operation, sum positive treatment-minus-control
  gap differences intersecting that provider's time window. Faster gaps do not
  erase stalls; a boundary gap shared by two operations counts conservatively
  against both. Full-search and whole-run totals count each intersecting gap
  once in their respective search window unions. Budget verdicts are null if the
  pair is not admissible; raw timings remain available. This is paired observational
  evidence, not proof that each individual gap was caused by the search.
- `search_wall_ms` measures completing the full hybrid pipeline, not added
  stream interruption. `agent_tool_wait_ms` is null: this workload does **not**
  run a synchronous Rig tool. Such a tool's wait should be separately measured,
  and never counted as interruption against the same already-paused stream.
- `first_search_stages` (cold) and `searches[].stages` (paired) report FTS,
  semantic and rerank separately as `applied`, `unavailable`, `failed` or
  `intentionally_skipped`. Require all three to apply with one singleton
  embedding exchange attempt and the exact requested rerank candidate count,
  without timeout or retry, entirely within the delivered stream. A single
  degraded, missing or late search invalidates the **whole pair**.
- The exclusive coordinator may defer work until chat ends or deny admission.
  Keep these records: inspect `timeouts`, `retries`, `embedding_request_items`,
  stage outcomes and operation `succeeded`. A provider span includes admission
  and can end before any HTTP request. An unavailable stage need not have a
  call at all. Neither a bounded wait nor a missing call measures interruption;
  null budget results are not zero violations.
  Inspect per-operation and end-to-end violations of **25 ms / 50 ms** and the
  worst observed stall. Do not widen the product targets to admit a workload.
- Verify all models resident before/after warm runs with unchanged backend
  listener socket identities and no chat profile reload. For paired searches,
  schema 6 adds `matched_residency`: both trials must start with identical
  reported devices and listeners, and retain their listeners through each
  run. A worker restart during cooldown on the same port
  changes its Linux socket inode and invalidates the pair. Older records
  without this flag do not establish cross-trial continuity. The fixture directly
  records app-initiated profile reloads, but boundary snapshots do not count
  every lifecycle event. Corroborate
  uninterrupted residency with backend lifecycle logs/traces when using the
  result to authorize overlap. Missing identity is not a residency pass.

## Evidence and rollout gate

The stdout schema is versioned in its `manifest` record. `backfill`,
`chat_search_cold`, and `chat_search_pair` records are independent observations
keyed by repetition and scenario. Skipped/failed records carry a reason. Schema
6 retains schema 2's route-specific embedding preflight failures by stable reason and
route key (the requested profile is in `manifest.models`); a failed shared
queue layout refers to the full set of scenario routes. Raw runtime errors stay
on stderr. Preflight checks the loaded embedding provider and its verified
space before corpus creation or sweep timing; paired search checks the embedding
route before timing chat. An invalid lane is not a provider-only datapoint.
Empty percentiles and unmatched interruption samples are null. `admissible_sample`
means the fixture checks passed, **not** that a latency target passed. A valid
`shared_fifo` row can use a single route; `provider_request_overlap_pairs` lists
which route-index pairs had overlapping provider spans. Raw
metrics comprise timings, counts, labels, configuration, and optional joules;
no corpus, query, responses, embeddings, credentials or endpoint URLs are
emitted. Preserve all repetitions, including excluded ones. For example, to
see warm-throughput spread across accepted repetitions (add p50/p95 and sample
counts for latency and energy when comparing revisions):

```sh
jq -s '[.[] | select(.kind == "backfill" and .sample.admissible_sample)]
  | group_by([.mode, .routes])
  | map({mode: .[0].mode, routes: .[0].routes,
         chunks_per_second: (map(.sample.chunks_per_second) | sort)})' results.jsonl
```

Before changing defaults, record the accepted baseline and **agreed numerical
regression budgets** in #107 for backfill throughput/wall time, interactive
p95 wait, reloads and whole-system J/chunk wherever metered. Preserve the fixed
25/50 ms limits. Rerun the matched matrix at cutover, compare repetition spread
and worst observed interruption, and report all gaps. There is no agreed
budget encoded by this baseline harness. Unverified hardware, placement, model
space, search shape, cold overlap and energy claims stay gated; none is a
reason to block the safe single-pool path.
