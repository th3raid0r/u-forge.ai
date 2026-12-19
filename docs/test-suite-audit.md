# Test suite ownership audit

**Executive summary.** `34d6dd3a` → `f922557e`: **1,445 → 1,266 Rust tests
(−179, 12.4%)**. Removed two single-case executables and 13 of 19 shared
live probes. Reusing the shipped campaign for import, reopen and export cut
stdio suite time from 15.69 to 6.78 seconds.
No production behavior, dependency versions or CI jobs changed.
The graph is useful for finding tests, **not safe for excluding them**.

## Inventory and decisions

Counts are first-party functions, not assertions, rows in a parameter table,
subprocesses or benchmark samples. A temporary `syn` scan of tracked Rust
sources counted `#[test]`, Tokio and GPUI attributes, including ignored cases.
Cargo metadata, libtest results, Make, scripts and source filled gaps in the
worktree-specific Codebase Memory index. Rows below are disjoint.

| Surface | Before | After | Boundary retained |
| --- | ---: | ---: | --- |
| Core: AI, Lemonade, test helpers | 356 | 278 | Identity, discovery, selection, credentials, request/stream mapping, owned process lifecycle |
| Core: queue | 122 | 107 | Admission, correlation, retry, cancellation, draining, accounting |
| Core: config and routing | 84 | 80 | Persisted profiles, migration, activation, explicit device policy |
| Core: graph, schema, ingest, library tests | 200 | 169 | Transactions, validation, migrations, projection, persistence, vector lanes |
| Core: search, text and types | 60 | 30 | Typed evidence, ranking, fallback, text/count boundaries |
| Core: integration targets | 76 | 75 | Public graph, ontology, import and shutdown contracts |
| Core: test-enabled examples | 32 | 32 | Checkpoint (13), fabric verdicts (14), speech preparation (5) |
| Agent | 93 | 86 | Tool validation, budgets, evidence, mutation safety, scripted Rig turns |
| Author | 30 | 28 | CLI/MCP grants, atomic edits, replay, portable worlds |
| Graph view | 23 | 18 | Layout invariants, anchored positions, culling, transforms |
| Desktop | 369 | 363 | Editor, setup, panel state, refresh and Assistant interactions |
| **Total** | **1,445** | **1,266** | **186 → 181 files containing tests** |

- Ordinary/Tokio/GPUI: **738/488/219 → 608/440/218**. Function spans including
  attributes: 57,751 → 54,297 lines. All changed Rust including fixtures and
  benches: +739/−5,255 lines. Cargo integration targets: 18 → 16. Six rustdoc
  cases (five compile, one compile-fail) are separate. The ignored illustration
  in the test-only helper module isn't a runnable doctest.
- **Disposition of the original 1,445:** 1,199 untouched; 40 edited in place;
  11 rewritten under new names; 2 moved (agent keyword and core FTS evidence);
  77 folded into 14 newly named checks and existing cases; 116 retired outright.
  Primary reasons for those 116: 21 upstream/engine checks, 12 unwired
  `DuplicateGuard` cases, 58 trivial, mock-only or implementation checks, 25
  duplicates. This counts each input once: 116 deletions + 63 net merges = 179.
- **12 ignored → 12:** 11 private runtime, route, model or hardware proofs
  (core 7, desktop 3, agent 1) and the separate Make-driven migration rollback.
  No new ignores. The six non-ignored live guards now cover three speech
  factory/queue paths, FLM embedding identity and two CPU attestation paths.

## Ownership and infrastructure

- **Lemonade and model engines:** removed tests of model loading in isolation,
  plausible text, audio quality and router-versus-child float equivalence.
  Retained exact selection, credential isolation, terminal/error handling,
  batch ordering/fallback, persisted space checks and restart retrieval.
  Removed WAV mock checks, ffmpeg decoding and stale runner/prefetch names. The [pinned route fixture](../crates/u-forge-core/src/test_helpers/route_contract/2026.50.10.json)
  checks the API subset we consume, not the upstream catalog.
- **Libraries:** `sse-stream` handles ordinary event syntax (`fb638830`); the
  shared decoder still owns bounds, UTF-8 and termination. `text-splitter` and
  tiktoken own split choices (`ab60bf50`, `b870aa84`); keep stored counts, long
  prose citations and reopening old projections. GPUI Kit/Base owns primitive
  editing and window behavior (`d26ff141`); keep app submit, dirty-state,
  persistence and icon fallback. Test persisted formats and query results
  rather than generic serde and SQLite round trips.
- **Local code:** combined [vector contracts](../crates/u-forge-core/src/graph/storage.rs) across both lanes, tested malformed
  reranks against the full fallback order and mixed selector candidates against
  device policy. Replaced private iteration values, pointer identity and exact
  tokenizer invocation counts with output, notification and bounded-work checks.
  The exported duplicate guard has no workspace consumer; no API was removed.
- **Infrastructure:** removed redundant mock providers and adapters. No orphan
  Cargo dev dependency was found: Criterion, SQLite hooks/backup, virtual time,
  async traits, tempdirs, GPUI support and cross-crate fixture features still
  have callers. Preserve isolated databases, fake loopback services, shared
  world builders, legacy SQL/config, route JSON, ontology and release fixtures.
  Three excluded GPUI patch crates are upstream snapshots, not workspace tests.
- **Other targets:** kept graph layout Criterion at 128/4,096 nodes and the
  anchored case. Queue Criterion retains cold/warm FIFO and one/two-worker
  retry; removed three redundant or sleep-only scenarios including purported
  “load churn” that never loaded a model. Of five examples, conversion and
  handoff comparison are tools, not tests. Keep both fabric TOMLs for explicit
  runs. UI-driver smoke/Wayland/avatar/viewpoint/saved/streaming, startup
  profiles, private runtime wrappers, Pi/search smoke scripts, Sine Nomine
  release/stress checks and AppImage release checks are separate from libtest.

## Costs and verification

Single-run Linux observations, debug profile, 32 test threads. The same
`make test-ci V=1` took 164.51 s before (100 s build) and 82.28 s after the
pruning batches (28.84 s build). **Do not attribute cache/link differences to
pruning**: wall time less Cargo's reported build was approximately 64.5 → 53.4 s.
The final post-lint rerun spent 114 s just building.
The stdio binary went 15.69 → 6.78 s; core parallel tests remained about 20 s
and desktop about 15 s. Serial fixture processes overlap parallel ones.

Isolated libtest samples (one thread, not additive):

| Case | Before | After | Change |
| --- | ---: | ---: | --- |
| Handoff | 8.92 s oracle; 16.62 s transfer | 0.79 s | One shipped [Eel Gate round trip](../crates/u-forge-author/tests/stdio/handoff.rs), both Witness IDs and byte equality |
| Backfill | 2.42 s | 0.41 s | 1,024 → 64 initial chunks, still two batches plus 32+3 tail |
| Import/projection | 0.65 s | 0.38 s | 1,000 → 33 rows, over the inline limit |
| Rename refresh | 0.40 s | 0.12 s | 1,000 nodes/2,000 edges → 4/1; coalescing and fresh-state equivalence |
| Authored text | 0.59 s | 0.37 s | Narrower adapter case, includes tokenizer startup |

- **Passed:** `make fmt-check check clippy`, strict workspace Clippy with
  `--all-targets --no-deps` (fixed 19 test-only findings without allowances),
  `make test-handoff` (8+1), `make test-flm-preparation` (5+17 and lint),
  the opt-in offline migration rollback, shell/JS syntax, both Sine Nomine
  `verify.mjs` scripts and `git diff --check`. The final code rerun covered
  both offline lanes below and strict all-target Clippy.
- **Offline coverage:** `make test-ci` passed before and after. Unique passes
  1,036 → 932 (including five doctests; subtract the nested
  `fresh_process_round_trip` both times). Five ignored. With the same offline
  environment and [lane runner](../scripts/test-lanes.sh), selecting `lemonade`
  and the two startup exclusions added **321 functions + one doctest**, seven
  ignored. Excluded `lemonade::embedding_identity::tests::owned_`,
  `exact_dynamic_flm_embed_gemma_query` and `via_provider_factory`. Thus 927 + 321 + one explicit rollback = **1,249 of 1,266**
  functions reported passing, plus all six doctests. Focused runs aren't added.
- **Not exercised:** six guarded live cases, eleven ignored private proofs,
  canonical `make test`, inference, hardware/timing benchmarks, external Pi,
  UI driver and release workflows. No runtime provisioned. Libtest “ok”
  alone does not prove environment-conditional work ran.

## Graph-directed selection

Full Codebase Memory index in the assigned worktree, reindexed and checked
with `detect_changes` per batch. Baseline → final test-function matches by
file/name: 1,260 → 1,082. Only 34/218 GPUI tests were marked; 1,072/1,266
functions have outgoing `CALLS` from marked tests but only 54 have explicit
`TESTS` edges. Neither is runtime coverage. For example `prepare_llm` leads
to a factory check, a startup fixture, a private proof and a helper marked
as a test. `fts5_sanitize` reaches both search and agent tools; a direct
sanitizer filter misses consumers. Confirm graph hits in source and libtest.

The worktree index went from 15,826 nodes/95,187 edges to 15,594/92,434.
`detect_changes(scope=impact)` against `34d6dd3a` found 62 paths, 301 seeds
and 728 potential dependents, including vendored code. This overstates runtime
impact: even test-only instrumentation can seed production callers.
`scope=tests` returned **run_all** (inventory unknown, selection unavailable,
no coverage artifact or runnable filters). Make, migration SQL and WGSL have
partial parses; projection `writers.sql` is unusable. Macros, features, shared
fixtures, subprocesses and environment gates need explicit suite fallbacks.
Before excluding anything, map Cargo targets and exact libtest names to lanes,
compare predictions with full runs, and default to the full suite for
missing or stale data.

| Proposed tier | Use |
| --- | --- |
| Immediate | Changed module and direct caller tests, e.g. sanitizer + agent keyword, or factory + selector. Check that filters select cases. |
| Iteration | Affected crates and dependent integration/fixture lanes; use `test-model-policy`, `test-flm-preparation`, `test-canvas`, `test-handoff` as applicable. Broaden on shared helpers or uncertain edges. |
| Merge | Keep full CI format/check/Clippy/`test-ci`, plus applicable offline adapter suites. Preserve canonical pinned `make test` as a separate live gate. |
| Scheduled | Isolated cached CPU/GPU/NPU and route proofs, native Wayland/driver, startup profiling, Criterion and fabric runs. Also require relevant proofs on pin or hardware-policy changes. |

Residual risks: reduced scale is not throughput evidence; the handoff case no
longer constructs both story variants or tests a deliberately swapped oracle.
Raw backend parity and signal quality require upstream evidence. Live cases
can skip unsupported backends or absent weights; inspect actual requests.
No selector service, coverage database or CI filtering was introduced.
