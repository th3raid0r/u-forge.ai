# Measure indexing and search contention

Run `make inference-fabric-test` for offline harness checks. Live measurements
require an isolated owned runtime. Queue mocks don't measure hardware.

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
   Keep engine settings fixed. The CPU fixture uses context and microbatch
   2048; omitted overrides leave engine defaults alone. Engine token batch
   sizes aren't the application's 32-text requests. Changed arguments are a
   separate cohort and can invalidate [attestation](embedding-attestation.md).
   Verify device selectors and material offload independently.
4. Run **at least five** repetitions per configuration. Preserve stdout JSONL,
   this exact config, the source revision (`git rev-parse HEAD`, clean tree),
   runtime/backend/driver versions, and meter/sensor provenance. Keep stderr
   local; it can include runtime diagnostics. The runner intentionally changes
   residency/capacity only inside its owned disposable runtime/cache.

   ```sh
   cp benchmarks/inference-fabric-cpu.toml "$run_dir/cpu.toml"
   # Edit the copy for this host and verify sensors before continuing.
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

## Compare backfills

Keep the manifest and **all** repetitions, including failed, skipped and
excluded ones. The [multi-route fixture](../benchmarks/inference-fabric.toml)
uses a different profile with unsupported CPU attestation options; don't use
it as a runnable reference. Preflight must verify a persisted space before
timing. Exclude concurrent workloads even if the harness accepts the run.

Compare `single` (production `lemonade_service`) with `generic_single`
(wrapped provider, `generic_worker`) at identical pins, corpus, probe cadence
and conditioning. Require five accepted pairs at each size. Check
`sample.embedding_paths`, `requests_match_calls` and
`published_standard_by_graph`. Expect one or 32 batches of 32 respectively,
plus interactive probes. Exchange attempts must match successful calls.
Fallback singletons invalidate the sample. A successful control doesn't
replace a missing production measurement.

Cold means nonresident, not an empty OS page cache. Separate load, dimension
probe and first-batch latency. Warm wall time includes SQLite publication;
provider time includes admission and live checks. A closed-loop probe's queue
wait ends at provider start, not completion. A short run can have no probes.
For multi-route controls, `shared_fifo` can use one worker; `overlap` forces
partitioned sweeps with separate commits. Check actual route counts. Overlapping
provider spans don't prove concurrent HTTP requests or independent hardware.

## Calibrate the user-search interruption budget

Use the real service paths for both embedding and reranking. On the fixed
64-chunk graph, compare chat alone against chat with one search, then repeated
searches. Keep prompt, seed, model, output cap and workload shape identical
within a pair. Vary `query_repetitions` and `candidates_per_lane` between
pairs. Keep cold results separate. This measures user search, not Rig tool wait.

Reject the **whole pair** unless:

- `matched_residency` holds: same starting devices and listener identities,
  no profile reload, no listener replacement even on the same port. Corroborate
  with lifecycle traces before authorizing overlap.
- Nonempty SSE deltas match in order, content and framing with equal completion
  usage. A delta isn't a token. Report inter-delta p95/p99 and usage tokens/s.
- Every search finishes within the delivered stream. FTS, semantic and rerank
  must all apply, with one singleton embedding attempt, the requested candidate
  count and no retry or timeout. Deferred or unavailable work isn't overlap.

Sum positive treatment-minus-control gap differences intersecting each
operation. Faster gaps don't cancel stalls. Charge shared boundary gaps to
both operations, but count each once in a window union. Search wall time
isn't added interruption. A null verdict isn't zero violations.

Before changing defaults, record agreed throughput, wall-time, interactive
p95 wait, reload and metered J/chunk budgets in [#107](https://github.com/th3raid0r/u-forge.ai/issues/107).
Compare matched spreads and worst stall against the fixed [25/50 ms limits](fabric-admission.md#when-can-requests-overlap).
`admissible_sample` qualifies evidence, not performance.
