//! Opt-in, real ordinary Standard provider and exclusive assistant admission.
//! Use make test-owned-document-pdfs; no chat completion or model download.
use super::*;
use anyhow::{Context, Result};
use futures::FutureExt;
use u_forge_core::lemonade::{ChatRunContext, model_fixture};

#[tokio::test]
#[ignore = "requires the owned runner, cached Standard CPU model and Docling layout"]
async fn document_evidence_via_provider_factory() -> Result<()> {
    let connection = model_fixture::owned_connection()
        .await
        .context("requires the owned Make fixture")?;
    let profile = tempfile::tempdir()?;
    let root = profile.path().to_owned();
    let (writer, citations) = tokio::task::spawn_blocking(move || prepare(&root)).await??;
    let (model_id, queue, trace) = model_fixture::standard_embeddings(connection.clone())
        .await?
        .context(
            "requires cached Standard EmbeddingGemma GGUF and installed llama.cpp CPU backend",
        )?;
    compare_ferry(&queue).await?;
    let ferry = trace.take();
    eprintln!(
        "Ferry: {model_id} request batches {:?}",
        ferry.request_items
    );
    assert!(ferry.calls.iter().all(|call| call.succeeded));
    compare_unpaged(&queue).await?;
    let unpaged = trace.take();
    assert!(unpaged.calls.iter().all(|call| call.succeeded));
    eprintln!("unpaged: {model_id} batches {:?}", unpaged.request_items);
    let cancel = CancellationToken::new();
    for citation in &citations {
        let indexed = writer.index(&citation.source, &queue, &cancel).await?;
        let log = trace.take();
        eprintln!(
            "index {model_id} {:?} {:?}: {indexed} committed, request batches {:?}",
            citation.headings, citation.source, log.request_items
        );
        assert!(!log.request_items.is_empty());
        assert!(log.calls.iter().all(|call| call.bulk));
        assert_eq!(
            log.calls
                .iter()
                .filter(|call| call.succeeded)
                .map(|call| call.items)
                .sum::<usize>(),
            indexed
        );
        assert!(indexed > 0);
    }
    drop(writer);
    let root = profile.path().to_owned();
    let salt = citations[0].source.document_id;
    let reader = tokio::task::spawn_blocking(move || -> Result<_> {
        let world = uuid::Uuid::new_v4();
        let library = Library::open_in(&root)?;
        let coast = library.create_group("Salt Coast")?;
        library.move_document(salt, coast)?;
        library.set_subscription(world, coast, true)?;
        drop(library);
        Ok(Retrieval::for_world(Library::open_in(&root)?, world))
    })
    .await??;
    let citations = [&citations[0], &citations[1]];
    let requests = queries(citations);
    let mut baselines = Vec::new();
    for (query, scope) in requests {
        let words = reader.search(query, scope, LIMIT, Words, &cancel).await?;
        assert_eq!(words.outcomes.fts.status, Status::Applied);
        let no_inference = trace.take();
        assert!(no_inference.calls.is_empty() && no_inference.request_items.is_empty());
        if query == EXACT {
            assert_eq!(words.hits.len(), if scope.is_some() { 1 } else { 2 });
            for cited in citations
                .into_iter()
                .filter(|p| scope.is_none_or(|id| p.source.document_id == id))
            {
                assert!(words.hits.iter().any(|hit| hit.passage == *cited));
            }
        }
        let before = reader
            .search(query, scope, LIMIT, Semantic(Some(&queue)), &cancel)
            .await?;
        let log = trace.take();
        eprintln!(
            "before admission: request batches {:?}, evidence {}",
            log.request_items,
            serde_json::to_string(&before)?
        );
        assert_eq!(log.request_items, [1]);
        assert!(matches!(log.calls.as_slice(), [call] if call.succeeded && !call.bulk));
        check_ranked(&before, query, scope, citations);
        for cited in citations
            .into_iter()
            .filter(|p| scope.is_none_or(|id| p.source.document_id == id))
        {
            let rank = before
                .hits
                .iter()
                .find(|h| h.passage == *cited)
                .map(|h| h.rank);
            eprintln!(
                "query {query:?} scope {scope:?}: {:?} roll 73 rank in top {LIMIT}: {rank:?}",
                cited.headings
            );
        }
        let root = profile.path().to_owned();
        let words = tokio::task::spawn_blocking(move || -> Result<_> {
            let library = Library::open_in(&root)?;
            for hit in before.hits.iter().chain(&words.hits) {
                assert_eq!(library.resolve(&hit.passage)?.as_ref(), Some(&hit.passage));
            }
            Ok(words)
        })
        .await??;
        baselines.push(words);
    }

    assert_eq!(baselines.len(), 7);
    let run = ChatRunContext {
        profile: None,
        cancellation: cancel.clone(),
    }
    .start_assistant(move |mut sink| async move {
        let grant = sink
            .agent_chat(connection.clone(), "Gemma-4-E4B-it-GGUF")
            .await
            .unwrap();
        assert!(connection.wait_for_serving_drain().now_or_never().is_none());
        for words in baselines {
            let fallback = reader
                .search(
                    &words.query,
                    words.document_id,
                    LIMIT,
                    SemanticDuringGeneration,
                    &cancel,
                )
                .await
                .unwrap();
            assert_eq!(fallback.requested, PassageMode::Semantic);
            assert_eq!(fallback.query, words.query);
            assert_eq!(fallback.document_id, words.document_id);
            assert!(fallback.generation_slot_fallback);
            assert_eq!(
                fallback.outcomes.standard_semantic.status,
                Status::IntentionallySkipped
            );
            assert_eq!(fallback.outcomes.fts.status, Status::Applied);
            assert_eq!(fallback.fts, words.fts);
            assert!(fallback.standard_semantic.is_none());
            assert_eq!(fallback.hits.len(), words.hits.len());
            for (hit, expected) in fallback.hits.iter().zip(&words.hits) {
                assert_eq!(hit.passage, expected.passage);
                assert_eq!(hit.fts_score, expected.fts_score);
                assert!(hit.semantic_distance.is_none());
            }
            eprintln!(
                "generation grant held: {}",
                serde_json::to_string(&fallback).unwrap()
            );
        }
        drop(grant);
        connection.wait_for_serving_drain().await.unwrap();
        Ok(None)
    });
    run.completion.await.unwrap();
    let held = trace.take();
    assert!(held.calls.is_empty() && held.request_items.is_empty());
    eprintln!(
        "owned documents: 7 semantic queries; 7 held-grant Words comparisons; zero fallback requests"
    );
    Ok(())
}

/// Use a separate subscribed group to leave the Salt/Iron comparison intact.
/// Check the real semantic lane and citation resolution, not a particular rank.
async fn compare_unpaged(queue: &u_forge_core::queue::InferenceQueue) -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = profile.path().to_owned();
    let world = Uuid::new_v4();
    let (reader, editions) = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut library = Library::open_in(&root)?;
        let coast = library.create_group("Estuary")?;
        library.set_subscription(world, coast, true)?;
        let mut editions = Vec::new();
        for name in ["Tides.epub", "Signal.md", "Patrols.xlsx"] {
            let edition = formats::import(&mut library, name)?;
            library.move_document(edition.source.document_id, coast)?;
            editions.push(edition);
        }
        Ok((Retrieval::for_world(library, world), editions))
    })
    .await??;
    let cancel = CancellationToken::new();
    for edition in &editions {
        let count = reader.index(&edition.source, queue, &cancel).await?;
        assert_eq!(count, edition.coverage.as_ref().unwrap().passage_count);
    }
    let result = reader
        .search(
            "How do we signal the crew at dusk?",
            None,
            12,
            Semantic(Some(queue)),
            &cancel,
        )
        .await?;
    assert_eq!(result.outcomes.standard_semantic.status, Status::Applied);
    let root = profile.path().to_owned();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let library = Library::open_in(&root)?;
        for edition in editions {
            let hit = result
                .hits
                .iter()
                .find(|h| h.passage.source == edition.source)
                .context("missing indexed edition")?;
            assert!(hit.semantic_distance.is_some() && hit.passage.regions.is_empty());
            let reading = library
                .read_markdown(&edition, Some(&hit.passage))?
                .context("missing conversion")?;
            let range = reading.location.context("missing location")?;
            eprintln!(
                "Meaning {}: {:?}, {}",
                edition.title, hit.passage.location, &reading.text[range]
            );
        }
        Ok(())
    })
    .await?
}

/// Keep this book out of the combined Salt/Iron rankings. Log the actual
/// bulk inputs with a recording provider before replacing its index with
/// Standard. Compare citations, not a model-dependent expected winner.
async fn compare_ferry(queue: &u_forge_core::queue::InferenceQueue) -> Result<()> {
    let profile = tempfile::tempdir()?;
    let root = profile.path().to_owned();
    let (library, source) = tokio::task::spawn_blocking(move || -> Result<_> {
        let pdf = FERRY;
        let mut library = Library::open_in(&root)?;
        let source = library.stage("Ferry", pdf)?;
        let token = CancelToken::new();
        let import = PdfImporter::new()?.import(source.document_id, pdf, &token, None, None)?;
        assert!(library.publish(&import, &token)?.is_complete());
        eprintln!(
            "Ferry passages: {}",
            serde_json::to_string(&import.passages)?
        );
        Ok((Retrieval::from(library), source))
    })
    .await??;
    let cancel = CancellationToken::new();
    let recorder = Arc::new(Model::default());
    let count = library.index(&source, &recorder.queue(), &cancel).await?;
    eprintln!("Ferry inputs: {:?}", recorder.inputs.lock().unwrap());
    assert!(count > 0);
    assert_eq!(library.index(&source, queue, &cancel).await?, count);
    for query in [
        "How much does the ferry cost after dark?",
        "Can I avoid the night fare with a shrine lantern?",
        "What should we do if the red flag is flying?",
    ] {
        let result = library
            .search(
                query,
                Some(source.document_id),
                LIMIT,
                Semantic(Some(queue)),
                &cancel,
            )
            .await?;
        assert_eq!(result.outcomes.standard_semantic.status, Status::Applied);
        eprintln!("Ferry retrieval: {}", serde_json::to_string(&result)?);
    }
    Ok(())
}

fn prepare(root: &std::path::Path) -> Result<(Retrieval, Vec<Passage>)> {
    let mut importer = PdfImporter::new()?;
    let mut library = Library::open_in(root)?;
    let token = CancelToken::new();
    let mut citations = Vec::new();
    for (name, pdf, answer) in [
        ("Salt", SALT, "Open the floodgate"),
        ("Iron", IRON, "Seal the vault"),
    ] {
        let source = library.stage(name, pdf)?;
        let import = importer.import(source.document_id, pdf, &token, None, None)?;
        assert!(import.is_complete(), "{:?}", import.issues);
        let row = import
            .passages
            .iter()
            .find(|p| p.table.as_ref().is_some_and(|r| r.cells == ["73", answer]))
            .context("missing fixture row 73")?;
        assert_eq!(row.headings, [format!("{name} Harbor")]);
        assert_eq!(row.regions[0].page_no, 2);
        assert!(library.publish(&import, &token)?.is_complete());
        citations.push(row.clone());
    }
    Ok((Retrieval::from(library), citations))
}
