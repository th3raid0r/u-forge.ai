use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    sync::Arc,
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use u_forge_core::{
    KnowledgeGraph, embed_all_chunks,
    ingest::EmbeddingTarget,
    lemonade::{
        BuiltProvider, Capability, ChatMessage, ChatRequest, LemonadeChatProvider,
        LemonadeRerankProvider, LemonadeRuntime, LemonadeRuntimeProfile, LemonadeServerCatalog,
        ProviderSlot, StreamToken, rerank::RerankTrace, unload_all_models_with_connection,
    },
    queue::{CancellationToken, InferenceQueue, InferenceQueueBuilder},
    search::{
        HybridSearchConfig, SearchStageStatus, search_user_hybrid_response_with_cancellation,
    },
};

use super::metrics::{Call, Kind, Span, Spread, added_stall, ms};
use super::{
    Connection, Model, QUERY, ResidentModel, corpus, embedding_preflight, emit, residency,
    snapshot, stable_residency,
};

const PROMPT: &str = "Print the sentence 'Lantern maps mark the river crossing.' on 128 consecutive lines. Repeat the exact same sentence on every line. Do not number the lines or add any other text.";
const SEED: u64 = 123;
const OP_BUDGET_MS: f64 = 25.0;
const SEARCH_BUDGET_MS: f64 = 50.0;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    embedding_route: String,
    chat: Model,
    rerank: Model,
    candidates_per_lane: usize,
    #[serde(default = "one_query")]
    query_repetitions: usize,
    max_tokens: u32,
    repeated_searches: usize,
    first_search_after_deltas: usize,
    deltas_between_searches: usize,
}

fn one_query() -> usize {
    1
}

impl Config {
    pub fn validate(&self, parent: &super::Config) -> Result<()> {
        let embed = parent
            .embeddings
            .get(&self.embedding_route)
            .context("unknown search embedding_route")?;
        ensure!(
            embed.id != self.chat.id
                && embed.id != self.rerank.id
                && self.chat.id != self.rerank.id,
            "search requires three distinct model IDs"
        );
        ensure!(
            self.candidates_per_lane > 0
                && self.candidates_per_lane <= 16
                && (1..=16).contains(&self.query_repetitions)
                && self.max_tokens > 0
                && self.repeated_searches > 1
                && self.first_search_after_deltas > 0
                && self.deltas_between_searches > 0,
            "invalid bounded chat-search workload"
        );
        self.chat.validate()?;
        self.rerank.validate()?;
        Ok(())
    }
}

struct Stream {
    start: Instant,
    delivery: Vec<Instant>,
    // Match ordinal AND framing/content, never emit text or hashes.
    fingerprints: Vec<u64>,
    completion_tokens: Option<u32>,
    profile_reload: bool,
}

impl Stream {
    fn gaps(&self) -> Vec<f64> {
        self.delivery
            .windows(2)
            .map(|gap| ms(gap[0], gap[1]))
            .collect()
    }

    fn summary(&self) -> Value {
        let stream_seconds = self
            .delivery
            .last()
            .map(|end| (*end - self.start).as_secs_f64())
            .filter(|t| *t > 0.0);
        json!({
            "deltas": self.delivery.len(), "completion_tokens": self.completion_tokens,
            "completion_tokens_per_second_to_last_delta": self.completion_tokens.zip(stream_seconds).map(|(n, t)| f64::from(n) / t),
            "first_delta_ms": self.delivery.first().map(|t| ms(self.start, *t)),
            "inter_delta_gap_ms": Spread::of(self.gaps()),
            "delivery_offsets_ms": self.delivery.iter().map(|t| ms(self.start, *t)).collect::<Vec<_>>(),
            "profile_reload_performed": self.profile_reload,
        })
    }
}

struct Chat {
    provider: LemonadeChatProvider,
    runtime: Arc<LemonadeRuntime>,
    profile: LemonadeRuntimeProfile,
    max_tokens: u32,
}

impl Chat {
    fn new(connection: &Connection, config: &Config) -> Self {
        let model = &config.chat;
        Self {
            provider: LemonadeChatProvider::from_connection(connection.clone(), &model.id),
            runtime: Arc::new(LemonadeRuntime::from_connection(connection.clone())),
            profile: LemonadeRuntimeProfile::new(&model.id, false, model.options())
                .with_backend_profile(
                    &model.recipe,
                    (model.recipe == "llamacpp").then(|| model.backend.clone()),
                    None,
                )
                .with_checkpoint(model.checkpoint.clone()),
            max_tokens: config.max_tokens,
        }
    }

    async fn sample(&self, progress: watch::Sender<usize>) -> Result<Stream> {
        let start = Instant::now();
        let lease = self.runtime.acquire(&self.profile).await?;
        let profile_reload = lease.reload_performed;
        let mut request = ChatRequest::new(vec![ChatMessage::user(PROMPT)])
            .with_temperature(0.0)
            .with_max_tokens(self.max_tokens)
            .with_thinking(false);
        request.seed = Some(SEED);
        request.top_k = Some(1);
        // The acquired lease already owns generation. Reuse its session rather
        // than waiting for a second grant behind ourselves.
        let mut events = self.provider.complete_stream_with_lease(request, lease);
        let mut stream = Stream {
            start,
            delivery: vec![],
            fingerprints: vec![],
            completion_tokens: None,
            profile_reload,
        };
        while let Some(event) = events.recv().await {
            let event = event?;
            let kind = std::mem::discriminant(&event);
            match event {
                StreamToken::Content(text) | StreamToken::Thinking(text) if !text.is_empty() => {
                    stream.delivery.push(Instant::now());
                    stream.fingerprints.push(delta_fingerprint(kind, &text));
                    progress.send_replace(stream.delivery.len());
                }
                StreamToken::Usage(usage) => {
                    stream.completion_tokens = Some(usage.completion_tokens)
                }
                _ => {}
            }
        }
        ensure!(
            stream.delivery.len() > 1,
            "chat did not produce a usable stream"
        );
        Ok(stream)
    }
}

fn delta_fingerprint(kind: std::mem::Discriminant<StreamToken>, text: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    kind.hash(&mut hash);
    text.hash(&mut hash);
    hash.finish()
}

fn matches_delivery(base: &Stream, treated: &Stream) -> bool {
    base.completion_tokens.is_some_and(|n| n > 0)
        && base.completion_tokens == treated.completion_tokens
        && base.fingerprints == treated.fingerprints
}

struct Search {
    graph: KnowledgeGraph,
    queue: InferenceQueue,
    config: HybridSearchConfig,
    query: String,
    reranks: RerankTrace,
    embeddings: super::EmbeddingTrace,
}

struct Observation {
    window: Span,
    calls: Vec<Call>,
    fts: SearchStageStatus,
    semantic: SearchStageStatus,
    rerank: SearchStageStatus,
    embedding_requests: Vec<usize>,
    timeouts: u64,
    retries: u64,
    expected_candidates: usize,
}

impl Search {
    async fn one(&self) -> Result<Observation> {
        self.reranks.take();
        self.embeddings.take();
        // This fixture owns the queue and runs exactly one search at a time.
        let before = self.queue.stats().counters;
        let start = Instant::now();
        let response = search_user_hybrid_response_with_cancellation(
            &self.graph,
            &self.queue,
            None,
            &self.query,
            &self.config,
            CancellationToken::new(),
        )
        .await?;
        let end = Instant::now();
        let after = self.queue.stats().counters;
        let embeddings = self.embeddings.take();
        let mut calls = embeddings
            .calls
            .into_iter()
            .map(|call| Call::embedding(0, call))
            .collect::<Vec<_>>();
        calls.extend(self.reranks.take().into_iter().map(|call| Call {
            span: Span {
                start: call.start,
                end: call.end,
            },
            kind: Kind::Rerank,
            route: 0,
            items: call.items,
            text_bytes: call.text_bytes,
            ok: call.succeeded,
        }));
        calls.sort_by_key(|call| call.span.start);
        Ok(Observation {
            window: Span { start, end },
            calls,
            fts: response.outcomes.fts.status,
            semantic: response.outcomes.standard_semantic.status,
            rerank: response.outcomes.reranking.status,
            embedding_requests: embeddings.request_items,
            timeouts: after.timed_out - before.timed_out,
            retries: after.retries - before.retries,
            expected_candidates: self.config.limit,
        })
    }

    async fn during(
        &self,
        mut progress: watch::Receiver<usize>,
        config: &Config,
        count: usize,
    ) -> Result<Vec<Observation>> {
        let mut next = config.first_search_after_deltas;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            if progress.wait_for(|&i| i >= next).await.is_err() || progress.has_changed().is_err() {
                break;
            }
            out.push(self.one().await?);
            next = *progress.borrow() + config.deltas_between_searches;
        }
        Ok(out)
    }
}

impl Observation {
    fn stages_applied(&self) -> bool {
        [self.fts, self.semantic, self.rerank]
            .iter()
            .all(|&s| s == SearchStageStatus::Applied)
    }

    fn stages(&self) -> Value {
        let label = |status| match status {
            SearchStageStatus::Applied => "applied",
            SearchStageStatus::IntentionallySkipped => "intentionally_skipped",
            SearchStageStatus::Unavailable => "unavailable",
            SearchStageStatus::Failed => "failed",
        };
        json!({"fts": label(self.fts), "semantic": label(self.semantic), "rerank": label(self.rerank)})
    }

    fn report(&self, stream: &Stream, baseline: Option<&[f64]>, gaps: &[f64]) -> Value {
        // Missing, failed, or retried operations are not admissible calibration
        // samples. Report each actual call even when it did not fully overlap.
        let stall = |windows: &[Span]| {
            baseline.and_then(|base| added_stall(base, gaps, &stream.delivery, windows))
        };
        let ops = self.calls.iter().map(|call| {
            let added = stall(&[call.span]);
            let operation = match call.kind {
                Kind::Embed => "semantic",
                Kind::Rerank => "rerank",
                Kind::Batch => "unexpected_batch",
            };
            json!({
                "operation": operation, "succeeded": call.ok,
                "inputs": call.items, "text_bytes": call.text_bytes,
                "provider_ms": call.span.ms(), "start_offset_ms": ms(stream.start, call.span.start),
                "added_stall_ms": added, "violated_25_ms": added.map(|t| t > OP_BUDGET_MS),
            })
        }).collect::<Vec<_>>();
        let e2e = stall(&[self.window]);
        json!({
            "search_wall_ms": self.window.ms(), "agent_tool_wait_ms": null,
            "stages_applied": self.stages_applied(), "stages": self.stages(),
            "timeouts": self.timeouts, "retries": self.retries,
            "embedding_request_items": self.embedding_requests,
            "expected_rerank_candidates": self.expected_candidates,
            "start_offset_ms": ms(stream.start, self.window.start),
            "operations": ops, "end_to_end_added_interruption_ms": e2e,
            "violated_50_ms": e2e.map(|t| t > SEARCH_BUDGET_MS),
        })
    }

    fn valid(&self) -> bool {
        self.stages_applied()
            && self.timeouts == 0
            && self.retries == 0
            && self.embedding_requests == [1]
            && self.calls.len() == 2
            && self.calls[0].kind == Kind::Embed
            && self.calls[0].items == 1
            && self.calls[1].kind == Kind::Rerank
            && self.calls[1].items == self.expected_candidates
            && self.window.start <= self.calls[0].span.start
            && self.calls[0].span.end <= self.calls[1].span.start
            && self.calls[1].span.end <= self.window.end
            && self
                .calls
                .iter()
                .all(|call| call.ok && call.span.start < call.span.end)
    }
}

fn complete_overlap(stream: &Stream, observations: &[Observation], count: usize) -> bool {
    observations.len() == count
        && observations.iter().all(|obs| {
            obs.valid()
                && obs.window.start >= stream.delivery[0]
                && obs.window.end <= *stream.delivery.last().unwrap()
        })
}

struct TrialResidency {
    before: Vec<ResidentModel>,
    report: Value,
}

impl TrialResidency {
    fn matches(&self, other: &Self) -> bool {
        // Each snapshot follows the same [chat, embedding, rerank] order.
        // Stable endpoints within a trial don't rule out a restart during cooldown.
        stable_residency(&self.report)
            && stable_residency(&other.report)
            && self.before == other.before
    }
}

fn scoring_eligible(
    base: &Stream,
    treated: &Stream,
    complete: bool,
    residents_unchanged: bool,
) -> bool {
    matches_delivery(base, treated)
        && complete
        && residents_unchanged
        && !base.profile_reload
        && !treated.profile_reload
}

fn pair_report(
    base: &Stream,
    treated: &Stream,
    observations: &[Observation],
    count: usize,
    control: &TrialResidency,
    treatment: &TrialResidency,
) -> Value {
    let residents_unchanged = control.matches(treatment);
    let base_gaps = base.gaps();
    let gaps = treated.gaps();
    let complete = complete_overlap(treated, observations, count);
    let admissible = scoring_eligible(base, treated, complete, residents_unchanged);
    // Gate the entire pair before scoring even one successful operation.
    let reports = observations
        .iter()
        .map(|obs| obs.report(treated, admissible.then_some(&base_gaps), &gaps))
        .collect::<Vec<_>>();
    let stalls = reports
        .iter()
        .flat_map(|s| s["operations"].as_array().unwrap())
        .filter_map(|op| op["added_stall_ms"].as_f64())
        .collect::<Vec<_>>();
    json!({
        "kind": "chat_search_pair",
        "requested_searches": count,
        "matched_delivery": matches_delivery(base, treated),
        "matched_residency": residents_unchanged,
        "complete_overlap": complete,
        "admissible_sample": admissible,
        "control": base.summary(), "treatment": treated.summary(),
        "searches": reports,
        "worst_operation_added_stall_ms": stalls.iter().copied().reduce(f64::max),
        "operation_violations": admissible.then(|| stalls.iter().filter(|t| **t > OP_BUDGET_MS).count()),
        "search_violations": admissible.then(|| reports.iter().filter(|r| r["violated_50_ms"] == true).count()),
        "total_added_interruption_ms": admissible.then(|| {
            let windows = observations.iter().map(|o| o.window).collect::<Vec<_>>();
            added_stall(&base_gaps, &gaps, &treated.delivery, &windows)
        }).flatten(),
    })
}

pub async fn run(
    parent: &super::Config,
    config: &Config,
    connection: &Connection,
    catalog: &LemonadeServerCatalog,
) -> Result<()> {
    let embed = &parent.embeddings[&config.embedding_route];
    if let Some(reason) = embed.availability(catalog, "embeddings") {
        emit(
            json!({"kind": "chat_search", "status": "skipped", "stage": "preflight", "route": config.embedding_route, "reason": reason}),
        );
        return Ok(());
    }
    if let Some(reason) = [(&config.chat, "chat"), (&config.rerank, "reranking")]
        .iter()
        .find_map(|(model, label)| model.availability(catalog, label))
    {
        emit(json!({"kind": "chat_search", "status": "skipped", "reason": reason}));
        return Ok(());
    }
    let chat = Chat::new(connection, config);
    let profiles = [&config.chat, embed, &config.rerank];
    for repeat in 0..parent.repetitions {
        unload_all_models_with_connection(connection.clone()).await?;
        let cold_temp = parent.condition().await?;
        let reranks = RerankTrace::default();
        let prepared = embedding_preflight(
            connection,
            embed,
            &config.embedding_route,
            super::Dispatch::LemonadeService,
        )
        .await?;
        let chat_load = config.chat.load(connection).await?;
        let before_chat = snapshot(connection, &[&config.chat]).await?;
        let chat_cold = chat.sample(watch::channel(0).0).await?;
        let cold_chat_residency =
            residency(&before_chat, snapshot(connection, &[&config.chat]).await);
        let rerank_load = config.rerank.load(connection).await?;
        let before_search = snapshot(connection, &profiles).await?;
        let cold_embed_residency =
            residency(&prepared.resident, snapshot(connection, &[embed]).await);
        let rerank = BuiltProvider {
            name: config.rerank.id.clone(),
            capability: Capability::Reranking,
            provider: ProviderSlot::Rerank(Arc::new(
                LemonadeRerankProvider::from_connection(connection.clone(), &config.rerank.id)
                    .with_trace(reranks.clone()),
            )),
            weight: 1,
        };
        let queue = InferenceQueueBuilder::new()
            .with_providers(vec![prepared.provider, rerank])
            .build();
        let path = super::Dispatch::observed(&queue);
        ensure!(
            path == super::Dispatch::LemonadeService && queue.uses_lemonade_rerank_service(),
            "paired user search requires concrete embedding and rerank services"
        );
        let (_tmp, graph) = corpus(0..64, prepared.dimensions)?;
        ensure!(
            embed_all_chunks(&graph, &queue, EmbeddingTarget::Standard)
                .await?
                .stored
                == 64,
            "search fixture indexing failed"
        );
        let search = Search {
            graph,
            queue,
            reranks,
            embeddings: prepared.trace,
            query: std::iter::repeat_n(QUERY, config.query_repetitions)
                .collect::<Vec<_>>()
                .join(" "),
            config: HybridSearchConfig {
                fts_limit: config.candidates_per_lane,
                semantic_limit: config.candidates_per_lane,
                limit: config.candidates_per_lane,
                ..Default::default()
            },
        };
        let cold = search.one().await?;
        let cold_search_residency =
            residency(&before_search, snapshot(connection, &profiles).await);
        let cold_pins_confirmed = stable_residency(&cold_chat_residency)
            && stable_residency(&cold_embed_residency)
            && stable_residency(&cold_search_residency)
            && !chat_cold.profile_reload;
        emit(json!({
            "kind": "chat_search_cold", "embedding_path": path,
            "rerank_path": super::Dispatch::LemonadeService,
            "first_search_stages": cold.stages(), "repeat": repeat + 1,
            "start_c": cold_temp, "chat_load_ms": chat_load,
            "chat_first_request_delta_ms": ms(chat_cold.start, chat_cold.delivery[0]),
            "chat_profile_reload_performed": chat_cold.profile_reload,
            "pins_confirmed": cold_pins_confirmed, "first_search_shape_valid": cold.valid(),
            "embedding_load_ms": prepared.load_ms, "dimension_probe_ms": prepared.probe_ms,
            "rerank_load_ms": rerank_load, "first_search_wall_ms": cold.window.ms(),
        }));
        for count in [1, config.repeated_searches] {
            let (chat, search) = (&chat, &search);
            let trial = |searches| async move {
                let temperature = parent.condition().await?;
                let before = snapshot(connection, &profiles).await?;
                let (tx, rx) = watch::channel(0);
                let (stream, operations) =
                    tokio::try_join!(chat.sample(tx), search.during(rx, config, searches))?;
                parent.check_power()?;
                let report = residency(&before, snapshot(connection, &profiles).await);
                let resident = TrialResidency { before, report };
                Ok::<_, anyhow::Error>((stream, operations, resident, temperature))
            };
            // Interleave paired no-search controls and alternate their order.
            let (
                (base, _, base_resident, base_temp),
                (treated, observations, treated_resident, treated_temp),
            ) = if repeat % 2 == 0 {
                (trial(0).await?, trial(count).await?)
            } else {
                let treated = trial(count).await?;
                (trial(0).await?, treated)
            };
            let mut report = pair_report(
                &base,
                &treated,
                &observations,
                count,
                &base_resident,
                &treated_resident,
            );
            report["embedding_path"] = json!(path);
            report["rerank_path"] = json!(super::Dispatch::LemonadeService);
            report["repeat"] = json!(repeat + 1);
            report["query_bytes"] = json!(search.query.len());
            report["control_start_c"] = json!(base_temp);
            report["treatment_start_c"] = json!(treated_temp);
            report["control_residency"] = base_resident.report;
            report["treatment_residency"] = treated_resident.report;
            emit(report);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn stable_trial(inode: u64) -> TrialResidency {
        let workers = || {
            [(8001, 10), (8002, inode), (8003, 30)]
                .into_iter()
                .map(|listener| ResidentModel {
                    device: "cpu".into(),
                    listener: Some(listener),
                })
                .collect::<Vec<_>>()
        };
        let before = workers();
        let report = residency(&before, Ok(workers()));
        assert!(stable_residency(&report));
        TrialResidency { before, report }
    }

    #[test]
    fn scoring_requires_usage_that_matches_and_the_same_delta_kind() {
        let fingerprint = |event| delta_fingerprint(std::mem::discriminant(&event), "same text");
        let text = fingerprint(StreamToken::Content(String::new()));
        let reasoning = fingerprint(StreamToken::Thinking(String::new()));
        let sample = |completion_tokens, delta, profile_reload| Stream {
            start: Instant::now(),
            delivery: vec![],
            fingerprints: vec![delta],
            completion_tokens,
            profile_reload,
        };
        let base = sample(Some(1), text, false);
        assert!(scoring_eligible(&base, &base, true, true));
        assert!(!scoring_eligible(
            &base,
            &sample(Some(1), reasoning, false),
            true,
            true
        ));
        let missing = sample(None, text, false);
        assert!(!scoring_eligible(&missing, &missing, true, true));
        assert!(!scoring_eligible(
            &base,
            &sample(Some(1), text, true),
            true,
            true
        ));
        assert!(!scoring_eligible(&base, &base, true, false));
    }

    #[test]
    fn reduced_or_incomplete_search_never_yields_passing_verdicts() {
        let start = Instant::now();
        let t = |ms| start + Duration::from_millis(ms);
        let stream = Stream {
            start,
            delivery: vec![t(1), t(20)],
            fingerprints: vec![1, 2],
            completion_tokens: Some(2),
            profile_reload: false,
        };
        let window = Span {
            start: t(3),
            end: t(7),
        };
        let call = |kind, items| Call {
            span: if kind == Kind::Embed {
                Span {
                    start: t(3),
                    end: t(4),
                }
            } else {
                Span {
                    start: t(5),
                    end: t(6),
                }
            },
            kind,
            items,
            route: 0,
            text_bytes: 1,
            ok: true,
        };
        let sample = || Observation {
            window,
            calls: vec![call(Kind::Embed, 1), call(Kind::Rerank, 2)],
            fts: SearchStageStatus::Applied,
            semantic: SearchStageStatus::Applied,
            rerank: SearchStageStatus::Applied,
            embedding_requests: vec![1],
            timeouts: 0,
            retries: 0,
            expected_candidates: 2,
        };
        let base = stable_trial(20);
        let same = stable_trial(20);
        let valid = pair_report(&stream, &stream, &[sample()], 1, &base, &same);
        assert_eq!(valid["matched_residency"], true);
        assert_eq!(valid["searches"][0]["violated_50_ms"], false);
        assert_eq!(valid["operation_violations"], 0);
        assert_eq!(valid["total_added_interruption_ms"], 0.0);

        // Both operations intersect the same delayed gap; the union counts it once.
        let delayed = Stream {
            delivery: vec![t(1), t(80)],
            fingerprints: stream.fingerprints.clone(),
            ..stream
        };
        let slow = pair_report(&stream, &delayed, &[sample()], 1, &base, &same);
        assert_eq!(slow["operation_violations"], 2);
        assert_eq!(slow["search_violations"], 1);
        assert_eq!(slow["total_added_interruption_ms"], 60.0);

        let rejected = |report: Value| {
            assert_eq!(report["admissible_sample"], false);
            for field in [
                "operation_violations",
                "search_violations",
                "worst_operation_added_stall_ms",
                "total_added_interruption_ms",
            ] {
                assert_eq!(report.get(field), Some(&Value::Null));
            }
            for search in report["searches"].as_array().unwrap() {
                assert!(search["search_wall_ms"].is_number());
                assert_eq!(search["violated_50_ms"], Value::Null);
                assert_eq!(search["end_to_end_added_interruption_ms"], Value::Null);
                for op in search["operations"].as_array().unwrap() {
                    assert_eq!(op["violated_25_ms"], Value::Null);
                    assert_eq!(op["added_stall_ms"], Value::Null);
                }
            }
        };
        // Both trials were stable, but the embedding worker restarted on
        // the same port during cooldown. No operation in this pair may score.
        let replaced = pair_report(&stream, &stream, &[sample()], 1, &base, &stable_trial(21));
        assert_eq!(replaced["matched_residency"], false);
        rejected(replaced);
        rejected(pair_report(&stream, &stream, &[sample()], 2, &base, &same));
        rejected(pair_report(&stream, &stream, &[], 1, &base, &same));
        let mut degraded = sample();
        degraded.semantic = SearchStageStatus::Unavailable;
        degraded.rerank = SearchStageStatus::IntentionallySkipped;
        degraded.calls.clear();
        degraded.embedding_requests.clear();
        degraded.timeouts = 1;
        let pair = pair_report(&stream, &stream, &[sample(), degraded], 2, &base, &same);
        assert_eq!(
            pair["searches"][1]["stages"],
            json!({
                "fts": "applied", "semantic": "unavailable", "rerank": "intentionally_skipped"
            })
        );
        assert_eq!(pair["searches"][1]["timeouts"], 1);
        rejected(pair);

        let mut reduced = sample();
        reduced.calls[1].items = 1;
        let mut queued = sample();
        queued.window.end = t(25);
        queued.calls[1].span.end = t(24);
        let mut failed = sample();
        failed.calls[1].ok = false;
        for observation in [
            reduced,
            queued,
            failed,
            Observation {
                retries: 1,
                ..sample()
            },
            Observation {
                timeouts: 1,
                ..sample()
            },
            Observation {
                embedding_requests: vec![1, 1],
                ..sample()
            },
            Observation {
                rerank: SearchStageStatus::Failed,
                ..sample()
            },
        ] {
            rejected(pair_report(
                &stream,
                &stream,
                &[observation],
                1,
                &base,
                &same,
            ));
        }
        let mismatched = Stream {
            fingerprints: vec![1, 3],
            delivery: stream.delivery.clone(),
            ..stream
        };
        rejected(pair_report(
            &stream,
            &mismatched,
            &[sample()],
            1,
            &base,
            &same,
        ));
    }
}
