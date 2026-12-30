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
/// Explicit opt-in with three already cached registrations. Do not assert a
/// particular winner: the test is about dispatch, coverage and source identity.
#[tokio::test]
#[ignore = "requires owned CPU + GPU, two embedding slots, EmbeddingGemma, Qwen3 Embedding 4B and BGE"]
async fn passage_best_match_via_provider_factory() -> Result<()> {
    use u_forge_core::{
        AppConfig, LlamaCppDevice,
        lemonade::{
            Capability, LemonadeServerCatalog, ModelSelector, ProviderFactory, QualityTier,
        },
        queue::InferenceQueueBuilder,
        search::{HybridSearchConfig, SearchCaller},
    };
    use u_forge_documents::{Format, PassageRequest, UNGROUPED};

    let connection = model_fixture::owned_connection()
        .await
        .context("requires the owned Make fixture")?;
    let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone()).await?;
    anyhow::ensure!(catalog.has_installed_backend("llamacpp", "cpu"));
    let mut config = AppConfig::default();
    config.embedding.high_quality_embedding = true;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Gpu;
    let selector = ModelSelector::new(&catalog, &config.models, &config.embedding);
    let models = selector.select_embedding_models();
    let standard = models
        .iter()
        .find(|m| {
            m.quality_tier == QualityTier::Standard
                && m.checkpoint == "ggml-org/embeddinggemma-300M-GGUF:Q8_0"
                && m.backend.as_deref() == Some("cpu")
        })
        .context("cached Standard")?;
    let judge = selector
        .select_reranker(LlamaCppDevice::Cpu)
        .context("cached reranker")?;
    let queue = InferenceQueueBuilder::new()
        .with_provider(
            ProviderFactory::build_with_connection(
                standard,
                Capability::Embedding,
                connection.clone(),
                1,
                &[],
            )
            .await?,
        )
        .with_provider(
            ProviderFactory::build_with_connection(
                &judge,
                Capability::Reranking,
                connection.clone(),
                1,
                &[],
            )
            .await?,
        )
        .build();
    let hq =
        u_forge_core::ingest::build_hq_embed_queue_with_connection(&catalog, &config, connection)
            .await
            .context("requires verified Qwen GPU HQ and two embedding slots")?;
    eprintln!(
        "Best Match: {}, {}, {}",
        standard.model_id,
        hq.embedding_space().context("HQ identity")?.model,
        judge.model_id
    );

    let profile = tempfile::tempdir()?;
    let root = profile.path().to_owned();
    let (reader, book) = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut library = Library::open_in(&root)?;
        let rules = b"Signal,Order,Exception\nRed lantern,Seal the floodgate,Let ships already crossing clear the gate\nTwo bells,Seal the floodgate,Leave it open for the rescue boat\nWhite lantern,Open the floodgate,Wait for the miller to lower the chain\n";
        let format = Format::from_path(std::path::Path::new("Watch.csv")).unwrap();
        let token = CancelToken::new();
        let source = library.stage_with_cancellation(None, UNGROUPED, "Harbor watch", format, rules, &token)?;
        let edition = library.editions()?.pop().unwrap();
        let import = edition.convert(rules.to_vec(), &mut None, &token, None)?;
        library.publish(&import, &token)?;
        Ok((Retrieval::from(library), source))
    }).await??;
    let token = CancellationToken::new();
    let count = reader.index(&book, &queue, &token).await?;
    let coverage = reader
        .index_for_meaning(&book, &queue, Some(&hq), &token)
        .await?;
    assert_eq!((coverage.standard, coverage.hq), (count, Some(count)));
    let request = PassageRequest {
        search: HybridSearchConfig::default().best_match(None, Some(0.5), Some(true)),
        standard: Some(&queue),
        hq: Some(&hq),
        caller: SearchCaller::User,
    };
    let result = reader
        .search_with("floodgate", Some(book.document_id), request, &token)
        .await?;
    eprintln!(
        "Best Match: {:?}; {:?}; selected {:?}",
        result.outcomes, result.semantic_coverage, result.selected
    );
    for stage in [
        &result.outcomes.fts,
        &result.outcomes.standard_semantic,
        &result.outcomes.high_quality_semantic,
        &result.outcomes.reranking,
    ] {
        assert_eq!(stage.status, Status::Applied, "{stage:?}");
    }
    assert_eq!(result.semantic_coverage[0].high_quality, count);
    assert_eq!(result.hits.len(), 3);
    let winner = &result.hits[0];
    assert!(winner.rerank_score.is_some());
    assert_eq!(winner.passage.source, book);
    let library = Library::open_in(profile.path())?;
    let reading = library
        .read_markdown(&result.editions[0], Some(&winner.passage))?
        .context("missing conversion")?;
    let range = reading.location.context("missing winning passage")?;
    eprintln!(
        "Winning citation: {:?}, {}",
        winner.passage.location, &reading.text[range]
    );
    Ok(())
}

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
