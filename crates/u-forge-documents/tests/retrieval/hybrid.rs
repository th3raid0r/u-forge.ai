use super::*;
use u_forge_core::{
    lemonade::{BuiltProvider, Capability, ProviderSlot, RerankDocument, RerankProvider},
    queue::InferenceQueueBuilder,
    search::{HybridSearchConfig, SearchCaller},
};
use u_forge_documents::PassageRequest;

#[derive(Default)]
struct Judge {
    calls: std::sync::Mutex<Vec<Vec<String>>>,
    pause: Option<(tokio::sync::Notify, tokio::sync::Notify)>,
}

fn judging_queue(standard: &Arc<Model>, judge: &Arc<Judge>) -> u_forge_core::queue::InferenceQueue {
    InferenceQueueBuilder::new()
        .with_provider(BuiltProvider {
            name: "watch".into(),
            capability: Capability::Embedding,
            provider: ProviderSlot::Embedding(standard.clone()),
            weight: 100,
        })
        .with_provider(BuiltProvider {
            name: "judge".into(),
            capability: Capability::Reranking,
            provider: ProviderSlot::Rerank(judge.clone()),
            weight: 100,
        })
        .build()
}

#[async_trait::async_trait]
impl RerankProvider for Judge {
    async fn rerank(
        &self,
        query: &str,
        documents: Vec<String>,
        top_n: Option<usize>,
    ) -> anyhow::Result<Vec<RerankDocument>> {
        assert_eq!(top_n, Some(documents.len()));
        self.calls.lock().unwrap().push(documents.clone());
        if let Some((started, resume)) = &self.pause {
            started.notify_one();
            resume.notified().await;
            anyhow::ensure!(query != "floodgate", "reranker failed");
        }
        Ok(documents
            .iter()
            .enumerate()
            .map(|(index, text)| RerankDocument {
                index: if query == "incomplete" { 0 } else { index },
                score: if text.contains("floodgate") { 1. } else { 0. },
                document: None,
            })
            .collect())
    }
}

#[tokio::test]
async fn fused_passages_retain_their_original_exception_and_scoped_lane_ranks() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let book = library.stage("Harbor watch", b"Orders")?;
    let mut rules = partial(
        &book,
        "On alarm, seal the vault unless the warden holds court.",
    );
    rules.passages[0].text = "On alarm, seal the floodgate unless a ship is crossing.".into();
    rules.passages.push(Passage {
        item_ref: "#/texts/2".into(),
        text: "On alarm, seal the east quay until the watch returns.".into(),
        ..rules.passages[0].clone()
    });
    library.publish(&rules, &CancelToken::new())?;
    let world = uuid::Uuid::new_v4();
    let other = library.stage("Inland", b"Inland")?;
    library.publish(
        &partial(&other, "On alarm, seal the vault at once."),
        &CancelToken::new(),
    )?;
    let group = library.create_group("Inland")?;
    library.move_document(other.document_id, group)?;
    let reader = Retrieval::for_world(library, world);
    let standard = Arc::new(Model::default());
    let judge = Arc::new(Judge::default());
    let queue = judging_queue(&standard, &judge);
    let high = Arc::new(Model {
        version: 3,
        ..Default::default()
    });
    let hq = high.queue();
    let token = CancellationToken::new();
    for source in [&other, &book] {
        reader
            .index_for_meaning(source, &queue, Some(&hq), &token)
            .await?;
    }
    let config = HybridSearchConfig {
        limit: 2,
        fts_limit: 3,
        semantic_limit: 2,
        alpha: 0.5,
        hq_semantic_boost: 3.,
        rerank: true,
    };
    let mut request = PassageRequest {
        search: config.best_match(None, None, Some(false)),
        standard: Some(&queue),
        hq: Some(&hq),
        caller: SearchCaller::User,
    };
    let fused = reader.search_with("alarm", None, request, &token).await?;
    assert_eq!(fused.editions.len(), 1);
    assert_eq!(fused.semantic_coverage[0].high_quality, 3);
    assert_eq!(fused.fts.unwrap().count, 3);
    assert_eq!(fused.selected.end, WindowEnd::Truncated);
    assert_eq!(fused.hits[0].passage, rules.passages[1]);
    assert_eq!(fused.hits[0].hq_semantic_rank, Some(0));
    assert_eq!(fused.hits[0].semantic_rank, Some(1));
    assert_eq!(fused.hits[1].semantic_rank, Some(0));
    assert!(judge.calls.lock().unwrap().is_empty());
    request.search = config.best_match(None, None, None);
    let reranked = reader.search_with("alarm", None, request, &token).await?;
    let winner = &reranked.hits[0];
    assert_eq!(winner.rank, 1);
    assert_eq!(winner.passage, rules.passages[0]);
    assert_eq!(winner.rrf_score, fused.hits[1].rrf_score);
    assert_eq!(winner.rerank_score, Some(1.));
    assert_eq!(reranked.outcomes.reranking.status, Status::Applied);
    assert_eq!(judge.calls.lock().unwrap()[0].len(), 2);
    let invalid = reader
        .search_with("incomplete", None, request, &token)
        .await?;
    assert_eq!(invalid.outcomes.reranking.status, Status::Failed);
    assert!(invalid.hits.iter().all(|h| h.rerank_score.is_none()));
    let db = rusqlite::Connection::open(root.path().join("documents/library.db"))?;
    db.execute(
        "UPDATE passage_vectors SET hq_embedding=NULL WHERE passage_id IN
        (SELECT id FROM passages WHERE revision=?1 AND item_ref!='#/texts/1')",
        [&book.revision],
    )?;
    let no_judge = standard.queue();
    request.standard = Some(&no_judge);
    request.search = config.best_match(Some(1), None, None);
    let partial = reader.search_with("alarm", None, request, &token).await?;
    assert_eq!(partial.semantic_coverage[0].high_quality, 1);
    assert_eq!(partial.standard_semantic.unwrap().count, 2);
    assert_eq!(partial.hits.len(), 1);
    assert_eq!(partial.hits[0].passage, rules.passages[1]);
    assert_eq!(partial.outcomes.reranking.status, Status::Unavailable);
    let calls = high.inputs.lock().unwrap().len();
    let incompatible = Arc::new(Model {
        version: 1,
        ..Default::default()
    })
    .queue();
    request.standard = Some(&incompatible);
    request.search = config.meaning(None);
    let fallback = reader.search_with("alarm", None, request, &token).await?;
    assert!(fallback.fts.is_some() && fallback.high_quality_semantic.is_none());
    assert_eq!(high.inputs.lock().unwrap().len(), calls);
    request.standard = Some(&queue);
    request.hq = Some(&incompatible);
    let standard_only = reader.search_with("alarm", None, request, &token).await?;
    assert_eq!(
        standard_only.outcomes.standard_semantic.status,
        Status::Applied
    );
    assert_eq!(
        standard_only.outcomes.high_quality_semantic.status,
        Status::Unavailable
    );
    assert_eq!(standard_only.hits[0].passage, rules.passages[0]);
    Ok(())
}

#[tokio::test]
async fn reranking_rechecks_subscriptions_on_success() -> anyhow::Result<()> {
    check_scope_after_reranking("alarm", Status::IntentionallySkipped).await
}

#[tokio::test]
async fn reranking_rechecks_subscriptions_on_failure() -> anyhow::Result<()> {
    check_scope_after_reranking("floodgate", Status::Failed).await
}

async fn check_scope_after_reranking(query: &str, expected: Status) -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let world = uuid::Uuid::new_v4();
    let group = library.create_group("Canal watch")?;
    let canal = library.stage("Canal", b"Canal orders")?;
    let harbor = library.stage("Harbor", b"Harbor orders")?;
    let token = CancellationToken::new();
    let reader = Retrieval::for_world(Library::open_in(root.path())?, world);
    let judge = Arc::new(Judge {
        pause: Some(Default::default()),
        ..Default::default()
    });
    let queue = judging_queue(&Arc::new(Model::default()), &judge);
    for (book, rule) in [
        (&canal, "On alarm, close the floodgate."),
        (
            &harbor,
            "On alarm, leave the floodgate open until the ferry clears the chain.",
        ),
    ] {
        library.publish(&partial(book, rule), &CancelToken::new())?;
        reader.index(book, &queue, &token).await?;
    }
    library.move_document(canal.document_id, group)?;
    let config = HybridSearchConfig {
        limit: 1,
        fts_limit: 1,
        semantic_limit: 1,
        alpha: 0.5,
        rerank: true,
        ..Default::default()
    };
    let request = PassageRequest {
        search: config.best_match(None, None, None),
        standard: Some(&queue),
        hq: None,
        caller: SearchCaller::Unbound,
    };
    library.set_subscription(world, group, true)?;
    let change = async {
        let (started, resume) = judge.pause.as_ref().unwrap();
        started.notified().await;
        assert!(judge.calls.lock().unwrap().last().unwrap()[0].contains("close the floodgate"));
        library.set_subscription(world, group, false).unwrap();
        resume.notify_one();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(reader.search_with(query, None, request, &token), change)
    })
    .await?;
    let result = result?;
    assert_eq!(result.hits.len(), 1);
    let hit = &result.hits[0];
    assert_eq!(hit.passage.source, harbor);
    assert_eq!(
        (hit.rank, hit.fts_rank, hit.semantic_rank),
        (1, Some(0), Some(0))
    );
    assert!(hit.rerank_score.is_none());
    assert_eq!(result.editions.len(), 1);
    assert_eq!(result.editions[0].source, harbor);
    assert_eq!(result.semantic_coverage.len(), 1);
    assert_eq!(result.semantic_coverage[0].source, harbor);
    assert_eq!(result.fts.unwrap().end, WindowEnd::Exhausted);
    assert_eq!(result.selected.end, WindowEnd::Exhausted);
    assert_eq!(result.outcomes.reranking.status, expected);
    Ok(())
}

#[tokio::test]
async fn a_retry_during_hq_rejects_late_vectors_and_a_broken_hq_read_keeps_standard()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let book = library.stage("Harbor watch", b"Standing orders")?;
    let rules = partial(&book, "Seal the floodgate unless a ship is crossing.");
    library.publish(&rules, &CancelToken::new())?;
    let reader = Retrieval::from(Library::open_in(root.path())?);
    let queue = Arc::new(Model::default()).queue();
    let token = CancellationToken::new();
    let slow = Arc::new(Model {
        version: 1,
        pause: Some(Default::default()),
        ..Default::default()
    });
    let slow_queue = slow.queue();
    let retry = async {
        let (started, resume) = slow.pause.as_ref().unwrap();
        started.notified().await;
        library.publish(&rules, &CancelToken::new())?;
        resume.notify_one();
        Ok::<_, LibraryError>(())
    };
    let (stale, changed) = tokio::join!(
        reader.index_for_meaning(&book, &queue, Some(&slow_queue), &token),
        retry
    );
    changed?;
    assert!(matches!(stale, Err(LibraryError::IndexChanged)));
    let broken = Arc::new(Model {
        version: 2,
        ..Default::default()
    })
    .queue();
    let failed = reader
        .index_for_meaning(&book, &queue, Some(&broken), &token)
        .await;
    assert!(matches!(failed, Err(LibraryError::HighQuality(_))));
    let retained = reader
        .search(
            "release water?",
            None,
            1,
            u_forge_documents::PassageSearch::Semantic(Some(&queue)),
            &token,
        )
        .await?;
    assert_eq!(retained.hits[0].passage, rules.passages[1]);
    let high = Arc::new(Model {
        version: 1,
        ..Default::default()
    })
    .queue();
    reader
        .index_for_meaning(&book, &queue, Some(&high), &token)
        .await?;
    let db = rusqlite::Connection::open(root.path().join("documents/library.db"))?;
    db.execute("UPDATE passage_vectors SET hq_embedding = zeroblob(8)", [])?;
    let request = PassageRequest {
        search: HybridSearchConfig::default().meaning(None),
        standard: Some(&queue),
        hq: Some(&high),
        caller: SearchCaller::User,
    };
    let result = reader
        .search_with("release water?", None, request, &token)
        .await?;
    assert_eq!(result.outcomes.high_quality_semantic.status, Status::Failed);
    assert_eq!(result.outcomes.standard_semantic.status, Status::Applied);
    assert_eq!(result.hits[0].passage, rules.passages[1]);
    assert!(result.high_quality_semantic.is_none() && result.fts.is_none());
    assert_eq!(result.semantic_coverage[0].high_quality, 0);
    Ok(())
}

#[tokio::test]
async fn saved_meaning_slider_and_explicit_alpha_have_distinct_offline_fallbacks()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let book = library.stage("Harbor watch", b"Orders")?;
    library.publish(&partial(&book, "Seal the floodgate."), &CancelToken::new())?;
    let reader = Retrieval::from(library);
    let config = HybridSearchConfig {
        alpha: 1.,
        ..Default::default()
    };
    for alpha in [None, Some(1.)] {
        let request = PassageRequest {
            search: config.best_match(None, alpha, None),
            standard: None,
            hq: None,
            caller: SearchCaller::Unbound,
        };
        let result = reader
            .search_with("floodgate", None, request, &CancellationToken::new())
            .await?;
        assert_eq!(result.fts.is_some(), alpha.is_none());
        assert_eq!(result.hits.is_empty(), alpha.is_some());
    }
    Ok(())
}
