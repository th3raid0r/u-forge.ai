//! Focused `make test TEST_FILTER=owned_graph_evidence_via_provider_factory`
//! comparison. Real embeddings and generation admission, no chat completion.

use super::*;
use futures::FutureExt;
use serde_json::json;
use tempfile::TempDir;
use u_forge_core::{
    ChunkType, ObjectBuilder,
    lemonade::{ChatRunContext, model_fixture},
};

#[tokio::test]
async fn owned_graph_evidence_via_provider_factory() -> anyhow::Result<()> {
    let Some(connection) = model_fixture::owned_connection().await else {
        return Ok(());
    };
    let Some((model_id, queue, trace)) =
        model_fixture::standard_embeddings(connection.clone()).await?
    else {
        eprintln!("SKIP: cached Standard EmbeddingGemma GGUF and CPU backend required");
        return Ok(());
    };
    let queue = Arc::new(queue);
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
        model_id, indexing.request_items, lookup.request_items, before.outcomes
    );

    // A retained grant with no settled chat request cannot lend execution.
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
        let bound = SemanticSearchTool::new(
            tool.context.graph.clone(),
            Arc::new(grant.search_queue(&tool.context.queue)),
        );
        let unavailable = bound
            .with_cancellation(cancellation)
            .evidence(args)
            .await
            .unwrap();
        assert_eq!(unavailable.requested, before.requested);
        assert!(!unavailable.generation_slot_fallback);
        assert_eq!(
            unavailable.outcomes.fts.status,
            SearchStageStatus::IntentionallySkipped
        );
        assert_eq!(
            unavailable.outcomes.standard_semantic.status,
            SearchStageStatus::Unavailable
        );
        assert!(unavailable.hits.is_empty());
        drop(grant);
        connection.wait_for_serving_drain().await.unwrap();
        Ok(None)
    });
    run.completion.await.unwrap();
    let fallback = trace.take();
    assert!(fallback.request_items.is_empty());
    eprintln!("no settled chat request: zero embedding POSTs");
    Ok(())
}
