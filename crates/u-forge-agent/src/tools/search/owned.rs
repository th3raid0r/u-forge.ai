//! Focused `make test TEST_FILTER=owned_graph_evidence_via_provider_factory`
//! comparison. Real embeddings and generation admission, no chat completion.

use super::*;
use futures::FutureExt;
use serde_json::json;
use tempfile::TempDir;
use u_forge_core::{
    AppConfig, ChunkType, ObjectBuilder,
    lemonade::{
        Capability, ChatRunContext, LemonadeServerCatalog, ModelSelector, ProviderFactory,
        ProviderSlot, QualityTier, embedding::EmbeddingTrace, model_fixture,
    },
    queue::InferenceQueueBuilder,
};

#[tokio::test]
async fn owned_graph_evidence_via_provider_factory() -> anyhow::Result<()> {
    let Some(connection) = model_fixture::owned_connection().await else {
        return Ok(());
    };
    let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone()).await?;
    let config = AppConfig::default();
    let selector = ModelSelector::new(&catalog, &config.models, &config.embedding);
    let Some(model) = selector.select_embedding_models().into_iter().find(|m| {
        m.quality_tier == QualityTier::Standard
            && m.checkpoint == "ggml-org/embeddinggemma-300M-GGUF:Q8_0"
            && m.backend.as_deref() == Some("cpu")
            && catalog.has_installed_backend("llamacpp", "cpu")
    }) else {
        eprintln!("SKIP: cached Standard EmbeddingGemma GGUF and CPU backend required");
        return Ok(());
    };
    let mut built = ProviderFactory::build_with_connection(
        &model,
        Capability::Embedding,
        connection.clone(),
        1,
        &[],
    )
    .await?;
    let ProviderSlot::Embedding(provider) = &built.provider else {
        anyhow::bail!("expected an embedding provider");
    };
    let trace = EmbeddingTrace::default();
    let provider = provider
        .as_lemonade()
        .unwrap()
        .clone()
        .with_trace(trace.clone());
    built.provider = ProviderSlot::Embedding(Arc::new(provider));
    let queue = Arc::new(InferenceQueueBuilder::new().with_provider(built).build());
    let space = queue.embedding_space().expect("registered Standard space");
    let tmp = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(tmp.path())?);
    let query = "A lighthouse shines beside the harbor at night";
    let texts = [query, "A dragon sleeps beneath the forest"];
    let vectors = queue.embed_many(texts.map(String::from).into()).await?;
    assert_eq!(vectors.len(), 2);
    let mut records = Vec::new();
    for (text, vector) in texts.into_iter().zip(vectors) {
        let id = ObjectBuilder::location("Echo [North]".into()).add_to_graph(&graph)?;
        let chunk = graph.add_text_chunk(id, text.into(), ChunkType::UserNote)?[0];
        graph.upsert_chunk_embedding(space, chunk, &vector)?;
        records.push((id, chunk));
    }
    let indexing = trace.take();
    assert_eq!(indexing.request_items.iter().sum::<usize>(), 2);
    let tool = SemanticSearchTool::new(graph, queue);
    let args = json!({"query":query,"limit":2});
    let before = tool.evidence(args.clone()).await?;
    let lookup = trace.take();
    assert_eq!(lookup.request_items, [1]);
    assert!(matches!(lookup.calls.as_slice(), [call] if call.succeeded && !call.bulk));
    assert_eq!(before.requested, GraphSearchMode::Semantic);
    assert_eq!(before.query, query);
    assert!(!before.generation_slot_fallback);
    assert_eq!(
        before.outcomes.standard_semantic.status,
        SearchStageStatus::Applied
    );
    assert_eq!(
        before.outcomes.fts.status,
        SearchStageStatus::IntentionallySkipped
    );
    assert_eq!(before.hits.len(), 2);
    let mut distances = Vec::new();
    for (index, hit) in before.hits.iter().enumerate() {
        let chunk = &hit.matched_chunks[0];
        assert_eq!(hit.name, "Echo [North]");
        assert_eq!((hit.id, chunk.id), records[index]);
        assert_eq!(hit.rank, index + 1);
        assert_eq!(chunk.semantic_rank, Some(index));
        assert_eq!(chunk.fts_rank, None);
        distances.push(chunk.semantic_distance.unwrap());
    }
    assert!(distances[0].abs() <= 1e-5 && distances[1] > distances[0] + 0.01);
    eprintln!(
        "before admission: {} CPU, indexing {:?}, query {:?}, {:?}, records {records:?}, distances {distances:?}",
        model.model_id, indexing.request_items, lookup.request_items, before.outcomes
    );

    // Acquire the ordinary exclusive serving grant. Keep it alive across the
    // tool call without generating text or changing model residency settings.
    let cancellation = CancellationToken::new();
    let run = ChatRunContext {
        profile: None,
        cancellation: cancellation.clone(),
    }
    .start_assistant(move |mut sink| async move {
        let grant = sink
            .agent_chat(connection.clone(), "Gemma-4-E4B-it-GGUF")
            .await
            .unwrap();
        assert!(connection.wait_for_serving_drain().now_or_never().is_none());
        let fallback = tool
            .during_generation(cancellation)
            .evidence(args)
            .await
            .unwrap();
        assert_eq!(fallback.query, before.query);
        assert_eq!(fallback.requested, before.requested);
        assert!(fallback.generation_slot_fallback);
        assert_eq!(fallback.outcomes.fts.status, SearchStageStatus::Applied);
        for stage in [
            &fallback.outcomes.standard_semantic,
            &fallback.outcomes.high_quality_semantic,
            &fallback.outcomes.reranking,
        ] {
            assert_eq!(stage.status, SearchStageStatus::IntentionallySkipped);
        }
        assert_eq!(fallback.hits.len(), 1);
        let hit = &fallback.hits[0];
        let chunk = &hit.matched_chunks[0];
        assert_eq!((hit.id, chunk.id), records[0]);
        assert_eq!(chunk.fts_rank, Some(0));
        assert!(chunk.semantic_distance.is_none());
        eprintln!(
            "generation grant held (no completion): {:?}, keyword record {} chunk {}",
            fallback.outcomes, hit.id, chunk.id
        );
        drop(grant);
        connection.wait_for_serving_drain().await.unwrap();
        Ok(None)
    });
    run.completion.await.unwrap();
    let fallback = trace.take();
    assert!(fallback.calls.is_empty() && fallback.request_items.is_empty());
    eprintln!("fallback: zero embedding requests");
    Ok(())
}
