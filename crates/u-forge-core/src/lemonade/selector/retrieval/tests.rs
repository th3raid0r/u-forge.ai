use super::*;
use crate::{
    GpuRuntimePreference,
    lemonade::{
        CatalogModel, InstalledBackend, system_info::AmdDevices, topology::TopologyObservation,
    },
    routing_policy::ManualRoutingPreference::{Performance, PowerSaver},
};
use serde_json::json;
use std::time::Instant;

fn fixture() -> (LemonadeServerCatalog, AppConfig) {
    let raw = json!({"devices":{
        "cpu":{"available":true,"family":"x86_64"},
        "amd_gpu":[{"available":true,"family":"gfx1151"}],
        "amd_npu":{"available":true,"family":"XDNA2"}
    }});
    let amd = AmdDevices::from_system_info(&raw);
    let catalog = LemonadeServerCatalog {
        topology_observation: TopologyObservation::from_system_info(&raw, &amd)
            .with_context(LemonadeOwnership::Embedded, Instant::now()),
        amd_devices: amd,
        models: [
            ("npu", "flm", "embeddings"),
            ("new", "llamacpp", "embeddings"),
            ("standard", "llamacpp", "embeddings"),
            ("hq", "llamacpp", "embeddings"),
            ("unknown", "other", "reranking"),
            ("rank", "llamacpp", "reranking"),
        ]
        .into_iter()
        .map(|(id, recipe, label)| CatalogModel {
            id: id.into(),
            recipe: recipe.into(),
            labels: [label.into()].into(),
            downloaded: true,
            ..Default::default()
        })
        .collect(),
        backends: [
            ("flm", "npu", "amd_npu"),
            ("llamacpp", "cpu", "cpu"),
            ("llamacpp", "rocm", "amd_gpu"),
            ("llamacpp", "vulkan", "amd_gpu"),
        ]
        .into_iter()
        .map(|(recipe, backend, device)| InstalledBackend {
            recipe: recipe.into(),
            backend: backend.into(),
            devices: vec![device.into()],
            state: "installed".into(),
            ..Default::default()
        })
        .collect(),
        ..Default::default()
    };
    let mut config = AppConfig::default();
    config.models.high_quality_embedding_models = vec!["hq".into()];
    config.embedding.standard.npu_enabled = true;
    config.embedding.high_quality_embedding = true;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Gpu;
    config.reranking.llamacpp_device = LlamaCppDevice::Gpu;
    config.models.default_gpu_runtime = GpuRuntimePreference::Vulkan;
    config.chat.routing_preference = Some(Performance);

    (catalog, config)
}

/// Explicit, disposable two-slot fixture only. Never resolve the default host,
/// provision missing weights, or modify the server limit.
#[tokio::test]
#[ignore = "requires an isolated cached CPU EmbedGemma + Vulkan Qwen loopback fixture"]
async fn cached_qwen_hq_typed_smoke() -> anyhow::Result<()> {
    use crate::{
        ChunkType, ObjectBuilder, build_hq_embed_queue_with_connection, embed_all_chunks,
        lemonade::{LemonadeConnection, ProviderFactory},
        queue::InferenceQueueBuilder,
    };
    use std::sync::Arc;

    let port: u16 = std::env::var("UFORGE_HQ_FIXTURE_PORT")?.parse()?;
    let connection = Arc::new(LemonadeConnection::with_credentials(
        &format!("http://127.0.0.1:{port}/v1"),
        LemonadeOwnership::External,
        None,
        None,
        Default::default(),
    )?);
    let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone()).await?;
    assert!(catalog.capacity_for("embedding") >= 2);
    let mut config: AppConfig = toml::from_str(include_str!(
        "../../../../../../defaults/config/u-forge.toml"
    ))?;
    config.embedding.high_quality_embedding = true;
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Gpu;
    config.models.default_gpu_runtime = GpuRuntimePreference::Vulkan;
    let tmp = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(tmp.path())?;
    let node = ObjectBuilder::character("Hardin".into()).add_to_graph(&graph)?;
    graph.add_text_chunk(node, "Seldon Vault".into(), ChunkType::UserNote)?;
    let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    let standard = plan.standard.as_ref().unwrap();
    assert_eq!(standard.backend.as_deref(), Some("cpu"));
    assert_eq!(plan.hq.as_ref().unwrap().backend.as_deref(), Some("vulkan"));
    let built = ProviderFactory::build_with_connection(
        standard,
        Capability::Embedding,
        connection.clone(),
        1,
        &[],
    )
    .await?;
    let standard = InferenceQueueBuilder::new().with_provider(built).build();
    let hq = build_hq_embed_queue_with_connection(&catalog, &config, connection)
        .await
        .unwrap();
    for (target, queue, width) in [
        (EmbeddingTarget::Standard, &standard, 768),
        (EmbeddingTarget::HighQuality, &hq, 2560),
    ] {
        plan.confirm_embedding(&graph, target, queue.embedding_space())
            .unwrap();
        assert_eq!(embed_all_chunks(&graph, queue, target).await?.stored, 1);
        assert_eq!(embed_all_chunks(&graph, queue, target).await?.total, 0);
        let vector = queue.embed("where?").await?;
        assert_eq!(vector.len(), width);
        let space = queue.embedding_space().unwrap();
        let hits = match target {
            EmbeddingTarget::Standard => graph.search_chunks_semantic(space, &vector, 1)?,
            EmbeddingTarget::HighQuality => graph.search_chunks_semantic_hq(space, &vector, 1)?,
        };
        assert_eq!(hits[0].2, "Seldon Vault");
    }
    Ok(())
}

#[test]
fn gpu_hq_requires_exact_qwen_registration_and_space() {
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let (mut catalog, mut config) = fixture();
    let id = "Qwen3-Embedding-4B-GGUF";
    let checkpoint = "Qwen/Qwen3-Embedding-4B-GGUF:Qwen3-Embedding-4B-Q8_0.gguf";
    config.models.high_quality_embedding_models.push(id.into());
    let mut row = catalog.models[3].clone();
    row.id = id.into();
    row.checkpoint = checkpoint.into();
    catalog.models.push(row);
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    config.chat.routing_preference = Some(PowerSaver);
    config.selections.high_quality = Some(ExactSelection {
        model: id.into(),
        target: ExecutionTarget::Gpu,
    });
    let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    let model = plan.hq.as_ref().unwrap();
    assert_eq!(model.model_id, id);
    assert_eq!(model.backend.as_deref(), Some("vulkan"));
    plan.confirm_embedding(
        &graph,
        EmbeddingTarget::HighQuality,
        Some(&crate::ai::embeddings::QwenProfile::DEFAULT.space()),
    )
    .unwrap();
    assert_eq!(model.load_opts.ctx_size, Some(16384));
    let mut capped = model.clone();
    capped.load_opts.ctx_size = None;
    capped.max_context_window = Some(8192);
    assert!(capped.registered_space().is_none());
    let wrong = EmbeddingSpace::fixture(id, 2560);
    assert_eq!(
        plan.confirm_embedding(&graph, EmbeddingTarget::HighQuality, Some(&wrong)),
        Err(Skip::Incompatible)
    );
    let mut disabled = config.clone();
    disabled.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
    disabled.embedding.standard.npu_enabled = false;
    assert!(configured_backend(&catalog, &disabled, Some(EmbeddingTarget::HighQuality)).is_none());
    for change in 0..5 {
        let mut catalog = catalog.clone();
        let row = catalog.models.last_mut().unwrap();
        match change {
            0 => row.checkpoint.push_str(".other"),
            1 => row.recipe = "flm".into(),
            2 => row.downloaded = false,
            3 => row.labels.clear(),
            _ => catalog.backends.retain(|b| b.backend != "vulkan"),
        }
        assert!(
            RetrievalPlan::for_startup(&catalog, &config, &graph)
                .unwrap()
                .hq
                .is_err()
        );
    }
}

#[test]
fn indexing_prefers_requested_native_hq_space_in_both_directions() -> anyhow::Result<()> {
    use crate::{ChunkType, ObjectBuilder, ai::embeddings::QwenProfile};
    let hq = EmbeddingTarget::HighQuality;
    for (old, wanted) in [
        (QwenProfile::LEGACY, QwenProfile::DEFAULT),
        (QwenProfile::DEFAULT, QwenProfile::LEGACY),
    ] {
        let tmp = tempfile::tempdir()?;
        let (mut catalog, mut config) = fixture();
        config.storage.db_path = tmp.path().into();
        config.storage.high_quality_embedding_dimensions = old.dimensions;
        let graph = KnowledgeGraph::with_storage_config(&config.storage)?;
        let node = ObjectBuilder::character("Hardin".into()).add_to_graph(&graph)?;
        let chunk = graph.add_text_chunk(node, "Vault".into(), ChunkType::Description)?[0];
        graph.upsert_chunk_embedding(&EmbeddingSpace::standard_gemma(), chunk, &[0.5; 768])?;
        graph.upsert_chunk_embedding_hq(&old.space(), chunk, &vec![0.5; old.dimensions])?;

        for profile in [&old, &wanted] {
            let mut row = catalog.models[3].clone();
            row.id = profile.model.into();
            row.checkpoint = profile.checkpoint.into();
            catalog.models.push(row);
        }
        config.models.high_quality_embedding_models = vec![old.model.into(), wanted.model.into()];
        config.models.embedding_model_preferences = vec![wanted.model.into(), old.model.into()];
        let read = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
        assert_eq!(read.hq.unwrap().model_id, old.model);
        let plan = RetrievalPlan::for_indexing(&catalog, &config, &graph).unwrap();
        assert_eq!(plan.hq.as_ref().unwrap().model_id, wanted.model);
        plan.confirm_repair_target(hq, Some(&wanted.space()))
            .unwrap();
        let mut wrong = wanted.space();
        wrong.dimensions = old.dimensions;
        for invalid in [
            old.space(),
            wrong,
            EmbeddingSpace::fixture(wanted.model, wanted.dimensions),
        ] {
            assert_eq!(
                plan.confirm_repair_target(hq, Some(&invalid)),
                Err(Skip::Incompatible)
            );
        }
        assert_eq!(
            plan.confirm_embedding(&graph, hq, Some(&wanted.space())),
            Err(Skip::Incompatible)
        );

        // Losing the preferred download is not a request to replace it
        // with another allowed, lower-ranked model.
        config.models.embedding_model_preferences.reverse();
        let bound = catalog.models.len() - 2;
        catalog.models[bound].downloaded = false;
        let outage = RetrievalPlan::for_indexing(&catalog, &config, &graph).unwrap();
        assert!(
            outage.hq.is_err(),
            "must not rewrite the missing model's index"
        );
        let mut missing = catalog.clone();
        missing.models.remove(bound);
        assert!(
            RetrievalPlan::for_indexing(&missing, &config, &graph)
                .unwrap()
                .hq
                .is_err()
        );
        catalog.models[bound].downloaded = true;
        let recovered = RetrievalPlan::for_indexing(&catalog, &config, &graph).unwrap();
        assert_eq!(recovered.hq.unwrap().model_id, old.model);

        // A changed sole Auto registration also applies without a preference list.
        config.models.embedding_model_preferences.clear();
        config.models.high_quality_embedding_models = vec![wanted.model.into()];
        let auto = RetrievalPlan::for_indexing(&catalog, &config, &graph).unwrap();
        assert_eq!(auto.hq.unwrap().model_id, wanted.model);

        // An explicit portable choice overrides Auto but cannot wake a deferred GPU.
        config.models.high_quality_embedding_models = vec![old.model.into()];
        config.logical_high_quality = catalog.logical_id_for(Capability::Embedding, wanted.model);
        let select = |catalog: &LemonadeServerCatalog, config: &AppConfig| {
            RetrievalPlan::for_indexing(catalog, config, &graph)
                .unwrap()
                .hq
        };
        assert_eq!(select(&catalog, &config).unwrap().model_id, wanted.model);
        config.chat.routing_preference = Some(PowerSaver);
        assert_eq!(select(&catalog, &config).unwrap_err(), Skip::DeferredGpu);
        config.selections.high_quality = Some(ExactSelection {
            model: wanted.model.into(),
            target: ExecutionTarget::Gpu,
        });
        assert_eq!(select(&catalog, &config).unwrap().model_id, wanted.model);
        let logical = config.logical_high_quality.take();
        assert_eq!(select(&catalog, &config).unwrap().model_id, wanted.model);
        catalog.models.pop();
        assert_eq!(select(&catalog, &config).unwrap_err(), Skip::NoProfile);
        config.selections.high_quality = None;
        config.logical_high_quality = logical;
        config.chat.routing_preference = Some(Performance);
        assert_eq!(select(&catalog, &config).unwrap_err(), Skip::NoProfile);
        config.embedding.high_quality_embedding = false;
        assert_eq!(select(&catalog, &config).unwrap_err(), Skip::Disabled);
        graph.check_embedding_space(hq, &old.space())?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn indexing_does_not_replace_a_missing_standard_device_with_an_unrelated_cpu_model()
-> anyhow::Result<()> {
    use crate::{ChunkType, ObjectBuilder};
    let tmp = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(tmp.path())?;
    let (mut catalog, mut config) = fixture();
    catalog.models[0].id = "embed-gemma-300m-FLM".into();
    catalog.models[0].checkpoint = "embed-gemma:300m".into();
    let node = ObjectBuilder::character("Hardin".into()).add_to_graph(&graph)?;
    let chunk = graph.add_text_chunk(node, "Vault".into(), ChunkType::Description)?[0];
    let original = EmbeddingSpace::standard_gemma();
    graph.upsert_chunk_embedding(&original, chunk, &[0.5; 768])?;
    catalog.backends.retain(|backend| backend.backend != "npu");
    let gguf = "ggml-org/embeddinggemma-300M-GGUF";
    let mut sibling = catalog.models[1].clone();
    sibling.id = gguf.into();
    sibling.checkpoint = format!("{gguf}:Q8_0");
    catalog.models.push(sibling);
    let compatible = RetrievalPlan::for_indexing(&catalog, &config, &graph).unwrap();
    assert_eq!(compatible.standard.as_ref().unwrap().model_id, gguf);
    compatible
        .confirm_embedding(&graph, EmbeddingTarget::Standard, Some(&original))
        .unwrap();
    catalog.models.pop();
    let plan = RetrievalPlan::for_indexing(&catalog, &config, &graph).unwrap();
    assert!(plan.standard.is_err());
    assert!(plan.standard_companion.is_none());

    config
        .models
        .embedding_model_preferences
        .insert(0, "new".into());
    let plan = RetrievalPlan::for_indexing(&catalog, &config, &graph).unwrap();
    let replacement = EmbeddingSpace::fixture("new", 768);
    let standard = EmbeddingTarget::Standard;
    plan.confirm_repair_target(standard, Some(&replacement))
        .unwrap();
    assert_eq!(
        plan.confirm_embedding(&graph, standard, Some(&replacement)),
        Err(Skip::Incompatible)
    );
    graph.check_embedding_space(standard, &original)?;
    Ok(())
}

#[test]
fn explicit_8b_retains_its_space_across_a_default_width_open() -> anyhow::Result<()> {
    use crate::{ChunkType, ObjectBuilder, ai::embeddings::QwenProfile};
    let tmp = tempfile::tempdir()?;
    let (mut catalog, mut config) = fixture();
    let legacy = QwenProfile::LEGACY;
    catalog.models[3].id = legacy.model.into();
    catalog.models[3].checkpoint = legacy.checkpoint.into();
    config.models.high_quality_embedding_models = vec![legacy.model.into()];
    config.storage.db_path = tmp.path().into();
    config.storage.high_quality_embedding_dimensions = 4096;
    let hq = EmbeddingTarget::HighQuality;
    let space = legacy.space();
    assert_eq!(space.preprocessing, "qwen3-embedding:literal:32768:v1");
    {
        let graph = KnowledgeGraph::with_storage_config(&config.storage)?;
        let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
        assert_eq!(plan.hq.as_ref().unwrap().model_id, legacy.model);
        plan.confirm_embedding(&graph, hq, Some(&space)).unwrap();
        let object = ObjectBuilder::character("Hardin".into()).add_to_graph(&graph)?;
        let chunk = graph.add_text_chunk(object, "Vault".into(), ChunkType::Description)?[0];
        graph.upsert_chunk_embedding(&EmbeddingSpace::standard_gemma(), chunk, &[0.5; 768])?;
        graph.upsert_chunk_embedding_hq(&space, chunk, &[0.5; 4096])?;
    }
    {
        let graph = KnowledgeGraph::new(tmp.path())?;
        assert!(
            graph
                .check_embedding_space(hq, &QwenProfile::DEFAULT.space())
                .is_err()
        );
        graph.check_embedding_space(hq, &space)?;
        assert!(!graph.needs_embedding_rebuild(hq, &space)?);
        assert!(graph.needs_embedding_rebuild(hq, &QwenProfile::DEFAULT.space())?);
        graph
            .check_embedding_space(EmbeddingTarget::Standard, &EmbeddingSpace::standard_gemma())?;
    }
    let graph = KnowledgeGraph::with_storage_config(&config.storage)?;
    assert_eq!(
        graph
            .search_chunks_semantic_hq(&space, &[0.5; 4096], 1)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn exact_saver_routes_survive_confirmation_without_authorizing_other_targets() {
    use ExecutionTarget::{Cpu, Gpu};
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let (mut catalog, mut config) = fixture();
    let gemma = "ggml-org/embeddinggemma-300M-GGUF";
    catalog.models[2].id = gemma.into();
    catalog.models[2].checkpoint = format!("{gemma}:Q8_0");
    catalog.models[5].checkpoint = "rank:Q8_0".into();
    let mut alternate = catalog.models[5].clone();
    alternate.id = "preferred".into();
    catalog.models.insert(0, alternate);
    config.chat.routing_preference = Some(PowerSaver);
    config.models.reranker_model_preferences = vec!["preferred".into()];
    config.reranking.llamacpp_device = LlamaCppDevice::Cpu;
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    let choice = |model: &str, target| ExactSelection {
        model: model.into(),
        target,
    };
    for (target, backend) in [(Gpu, "vulkan"), (Cpu, "cpu")] {
        config.selections.standard = Some(choice(gemma, target));
        config.selections.reranking = Some(choice("rank", target));
        let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
        let model = plan.standard.as_ref().unwrap();
        assert_eq!(model.backend.as_deref(), Some(backend));
        assert_eq!(model.model_id, gemma);
        let rank = plan.rerank.as_ref().unwrap();
        assert_eq!(rank.backend.as_deref(), Some(backend));
        assert_eq!(rank.model_id, "rank");
        plan.confirm_embedding(
            &graph,
            EmbeddingTarget::Standard,
            Some(&EmbeddingSpace::standard_gemma()),
        )
        .unwrap();
        assert_eq!(plan.hq.unwrap_err(), Skip::DeferredGpu);
    }
    for change in 0..5 {
        let mut catalog = catalog.clone();
        let mut config = config.clone();
        match change {
            0 => catalog.models.retain(|m| m.id != gemma && m.id != "rank"),
            1 => catalog.models.iter_mut().for_each(|m| m.downloaded = false),
            2 => catalog.backends.retain(|b| b.backend != "cpu"),
            3 => {
                config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
                config.chat.rerank = false;
            }
            _ => catalog
                .diagnostics
                .blocked_acquisitions
                .extend([gemma.into(), "rank".into()]),
        }
        let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
        assert!(plan.standard.is_err() && plan.rerank.is_err());
        let choices = selection_targets(&catalog, &config, Capability::Embedding);
        assert_eq!(
            choices.contains(&choice(gemma, Cpu)),
            matches!(change, 1 | 3)
        );
        assert_eq!(
            choices.contains(&choice(gemma, Gpu)),
            matches!(change, 1..=3)
        );
    }
}

#[test]
fn fresh_placement_follows_power_and_eligible_devices_across_both_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let (mut catalog, _) = fixture();
    let gguf = "ggml-org/embeddinggemma-300M-GGUF";
    catalog.models[0].id = "embed-gemma-300m-FLM".into();
    catalog.models[0].checkpoint = "embed-gemma:300m".into();
    catalog.models[1].id = gguf.into();
    catalog.models[1].checkpoint = format!("{gguf}:Q8_0");
    catalog.models[5].checkpoint = "rank:Q8_0".into();
    let mut config = AppConfig::parse_profile(include_str!(
        "../../../../../../defaults/config/u-forge.toml"
    ))
    .unwrap();
    assert!(config.initialize_hardware_profile(&catalog));
    let mut pair = config.backend_profiles();
    pair.logical.standard = Some(catalog.logical_id_for(Capability::Embedding, gguf).unwrap());
    pair.logical.reranking = Some(
        catalog
            .logical_id_for(Capability::Reranking, "rank")
            .unwrap(),
    );
    for (gpu, npu, mode, expected, rank) in [
        (true, true, Performance, RouteClass::Gpu, "rocm"),
        (true, true, PowerSaver, RouteClass::Npu, "cpu"),
        (true, false, PowerSaver, RouteClass::Cpu, "cpu"),
        (false, true, Performance, RouteClass::Npu, "cpu"),
        (false, false, Performance, RouteClass::Cpu, "cpu"),
    ] {
        let mut snapshot = catalog.clone();
        snapshot.backends.retain(|b| match b.backend.as_str() {
            "npu" => npu,
            "cpu" => true,
            _ => gpu,
        });
        pair.active = mode;
        let projected = pair.project(&config);
        let plan = RetrievalPlan::for_startup(&snapshot, &projected, &graph).unwrap();
        assert_eq!(embedding_class(&plan.standard.unwrap()), Some(expected));
        assert_eq!(plan.rerank.unwrap().backend.as_deref(), Some(rank));
        let (choice, _) =
            configured_registration(&snapshot, &projected, Some(EmbeddingTarget::Standard))
                .unwrap();
        assert_eq!(choice.target, expected.execution_target());
        assert_eq!(
            configured_registration(&snapshot, &projected, None)
                .unwrap()
                .1
                .backend,
            rank
        );
    }
}

#[test]
fn automatic_retrieval_rejects_an_undersized_discrete_gpu_before_provisioning() {
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let (mut catalog, mut config) = fixture();
    let raw = json!({"devices":{
        "cpu":{"available":true,"family":"x86_64"},
        "amd_gpu":[{"available":true,"integrated":false,"family":"gfx1201","vram_gb":4.}]
    }});
    catalog.amd_devices = AmdDevices::from_system_info(&raw);
    catalog.topology_observation =
        TopologyObservation::from_system_info(&raw, &catalog.amd_devices)
            .with_context(LemonadeOwnership::Embedded, Instant::now());
    catalog.memory_gb = 32.;
    let gguf = "ggml-org/embeddinggemma-300M-GGUF";
    catalog.models[1].id = gguf.into();
    catalog.models[1].checkpoint = format!("{gguf}:Q8_0");
    catalog.models[5].checkpoint = "rank:Q8_0".into();
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Auto;
    config.reranking.llamacpp_device = LlamaCppDevice::Auto;
    config.logical_standard = catalog.logical_id_for(Capability::Embedding, gguf);
    config.logical_reranking = catalog.logical_id_for(Capability::Reranking, "rank");
    for (size, backend) in [(1., "vulkan"), (5., "cpu")] {
        catalog.models[1].size_gb = Some(size);
        catalog.models[5].size_gb = Some(size);
        let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
        for (lane, model) in [
            (Some(EmbeddingTarget::Standard), plan.standard.unwrap()),
            (None, plan.rerank.unwrap()),
        ] {
            let (choice, provision) = configured_registration(&catalog, &config, lane).unwrap();
            assert_eq!(choice.model, model.model_id);
            assert_eq!(provision.backend, backend);
            assert_eq!(model.backend.as_deref(), Some(backend));
        }
    }
}

#[test]
fn shared_standard_identity_preserves_only_eligible_companions() {
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let (mut catalog, mut config) = fixture();
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Gpu;
    let mut pair = config.backend_profiles();
    let other = catalog
        .logical_id_for(Capability::Embedding, "standard")
        .unwrap();
    catalog.models[0].id = "embed-gemma-300m-FLM".into();
    catalog.models[0].checkpoint = "embed-gemma:300m".into();
    let gguf = "ggml-org/embeddinggemma-300M-GGUF";
    catalog.models[1].id = gguf.into();
    catalog.models[1].checkpoint = format!("{gguf}:Q8_0");
    pair.logical.standard = Some(catalog.logical_id_for(Capability::Embedding, gguf).unwrap());
    let plan = |slots, cfg: &AppConfig| {
        let mut snapshot = catalog.clone();
        snapshot.max_models.insert("embedding".into(), slots);
        RetrievalPlan::for_startup(&snapshot, cfg, &graph).unwrap()
    };
    let projected = pair.project(&config);
    let dual = plan(2, &projected);
    assert_eq!(dual.standard.unwrap().model_id, gguf);
    assert_eq!(
        dual.standard_companion.unwrap().model_id,
        "embed-gemma-300m-FLM"
    );
    assert!(plan(1, &projected).standard_companion.is_none());
    pair.performance.selections.standard = Some(ExactSelection {
        model: gguf.into(),
        target: ExecutionTarget::Gpu,
    });
    let pinned = plan(2, &pair.project(&config));
    assert_eq!(pinned.standard.unwrap().model_id, gguf);
    assert!(pinned.standard_companion.is_none());
    pair.logical.standard = Some(other);
    let conflict = plan(2, &pair.project(&config));
    assert!(conflict.standard.is_err());
    assert!(conflict.standard_companion.is_none());
}

#[test]
fn standard_gemma_routes_only_supported_live_classes() {
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    for owner in [LemonadeOwnership::External, LemonadeOwnership::Embedded] {
        let (mut catalog, mut config) = fixture();
        catalog.topology_observation = catalog
            .topology_observation
            .with_context(owner, Instant::now());
        catalog.models.truncate(2);
        catalog.max_models.insert("embedding".into(), 2);
        catalog.models[0].id = "embed-gemma-300m-FLM".into();
        catalog.models[0].checkpoint = "embed-gemma:300m".into();
        catalog.models[1].id = "ggml-org/embeddinggemma-300M-GGUF".into();
        catalog.models[1].checkpoint = "ggml-org/embeddinggemma-300M-GGUF:Q8_0".into();
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Gpu;
        for (mode, class) in [
            (Performance, RouteClass::Gpu),
            (PowerSaver, RouteClass::Npu),
        ] {
            config.chat.routing_preference = Some(mode);
            let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
            assert_eq!(
                embedding_class(plan.standard.as_ref().unwrap()),
                Some(class)
            );
            assert_eq!(
                plan.standard_companion
                    .as_ref()
                    .map(|m| m.model_id.as_str()),
                (class == RouteClass::Gpu).then_some("embed-gemma-300m-FLM")
            );
            plan.confirm_embedding(
                &graph,
                EmbeddingTarget::Standard,
                Some(&EmbeddingSpace::standard_gemma()),
            )
            .unwrap();
            let unrelated = EmbeddingSpace::fixture(&plan.standard.as_ref().unwrap().model_id, 768);
            assert_eq!(
                plan.confirm_embedding(&graph, EmbeddingTarget::Standard, Some(&unrelated)),
                Err(Skip::Incompatible)
            );
        }
        catalog.models[0].checkpoint = "unrelated".into();
        assert_eq!(
            RetrievalPlan::for_startup(&catalog, &config, &graph)
                .unwrap()
                .standard
                .unwrap_err(),
            Skip::DeferredGpu
        );
        config.chat.routing_preference = Some(Performance);
        catalog.backends.retain(|b| b.backend != "vulkan");
        assert_eq!(
            RetrievalPlan::for_startup(&catalog, &config, &graph)
                .unwrap()
                .standard
                .unwrap_err(),
            Skip::NoProfile
        );
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
        let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
        assert_eq!(
            embedding_class(&plan.standard.unwrap()),
            Some(RouteClass::Cpu)
        );
    }
}

#[test]
fn saver_uses_confirmed_cpu_when_npu_weights_or_backend_are_missing_and_refuses_external_hq() {
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let (mut catalog, mut config) = fixture();
    catalog.topology_observation = catalog
        .topology_observation
        .with_context(LemonadeOwnership::External, Instant::now());
    catalog.models[0].id = "embed-gemma-300m-FLM".into();
    catalog.models[0].checkpoint = "embed-gemma:300m".into();
    catalog.models[1].id = "ggml-org/embeddinggemma-300M-GGUF".into();
    catalog.models[1].checkpoint = "ggml-org/embeddinggemma-300M-GGUF:Q8_0".into();
    config.chat.routing_preference = Some(PowerSaver);
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Cpu;
    for downloaded in [false, true] {
        catalog.models[0].downloaded = downloaded;
        if downloaded {
            catalog.backends.retain(|backend| backend.recipe != "flm");
        }
        let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
        assert_eq!(
            embedding_class(plan.standard.as_ref().unwrap()),
            Some(RouteClass::Cpu)
        );
        assert_eq!(plan.hq.unwrap_err(), Skip::NoAttestation);
    }
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
    let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    assert_eq!(plan.standard.unwrap_err(), Skip::NoProfile);
}

#[tokio::test]
async fn direct_hq_build_rejects_shared_mismatch_before_contacting_server() {
    use crate::lemonade::{LemonadeConnection, serving_admission::SHARED_OWNER_TEST};

    let _guard = SHARED_OWNER_TEST.lock().await;
    let (mut catalog, mut config) = fixture();
    catalog.max_models.insert("embedding".into(), 2);
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Cpu;
    let selector = ModelSelector::new(&catalog, &config.models, &config.embedding);
    assert_eq!(selector.hq_candidate(&config).unwrap().model_id, "hq");
    let mut pair = config.backend_profiles();
    pair.logical.high_quality = Some(
        catalog
            .logical_id_for(Capability::Embedding, "standard")
            .unwrap(),
    );
    let projected = pair.project(&config);
    assert_eq!(
        selector.hq_candidate(&projected).unwrap_err(),
        Skip::NoProfile
    );

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let connection = LemonadeConnection::with_credentials(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        LemonadeOwnership::Embedded,
        None,
        None,
        Default::default(),
    )
    .unwrap();
    let queue = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        crate::build_hq_embed_queue_with_connection(&catalog, &projected, connection.into()),
    )
    .await
    .unwrap();
    assert!(queue.is_none());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn logical_lanes_filter_before_dedup_and_never_grant_a_saver_exception() {
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let (mut catalog, mut config) = fixture();
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Cpu;
    let mut extra = catalog.models.last().unwrap().clone();
    extra.id = "other-rank".into();
    catalog.models.push(extra);
    let standard = catalog
        .logical_id_for(Capability::Embedding, "standard")
        .unwrap();
    let hq = catalog.logical_id_for(Capability::Embedding, "hq").unwrap();
    let rank = catalog
        .logical_id_for(Capability::Reranking, "other-rank")
        .unwrap();
    let intent = LogicalRetrieval {
        standard: Some(&standard),
        high_quality: Some(&hq),
        reranking: Some(&rank),
    };
    let plan = |cfg: &AppConfig, intent| {
        RetrievalPlan::for_logical(&catalog, cfg, &graph, intent).unwrap()
    };
    let mut pair = config.backend_profiles();
    pair.logical.standard = Some(standard.clone());
    pair.logical.high_quality = Some(hq.clone());
    pair.logical.reranking = Some(rank.clone());
    let startup = |cfg: &AppConfig| RetrievalPlan::for_startup(&catalog, cfg, &graph).unwrap();
    let projected = startup(&pair.project(&config));
    assert_eq!(projected.standard.unwrap().model_id, "standard");
    assert_eq!(projected.hq.unwrap().model_id, "hq");
    assert_eq!(projected.rerank.unwrap().model_id, "other-rank");
    pair.logical.high_quality = Some(standard.clone());
    assert_eq!(
        startup(&pair.project(&config)).hq.unwrap_err(),
        Skip::NoProfile
    );
    pair.power_saver = pair.performance.clone();
    pair.active = PowerSaver;
    assert_eq!(
        startup(&pair.project(&config)).rerank.unwrap_err(),
        Skip::DeferredGpu
    );
    pair.power_saver.selections.reranking = Some(ExactSelection {
        model: "rank".into(),
        target: ExecutionTarget::Gpu,
    });
    assert_eq!(
        startup(&pair.project(&config)).rerank.unwrap_err(),
        Skip::NoProfile
    );

    let selected = plan(&config, intent);
    assert_eq!(selected.standard.unwrap().model_id, "standard");
    assert_eq!(selected.hq.unwrap().model_id, "hq");
    assert_eq!(selected.rerank.unwrap().model_id, "other-rank");
    config.chat.routing_preference = Some(PowerSaver);
    assert_eq!(plan(&config, intent).rerank.unwrap_err(), Skip::DeferredGpu);
    config.selections.reranking = Some(ExactSelection {
        model: "rank".into(),
        target: ExecutionTarget::Gpu,
    });
    assert_eq!(plan(&config, intent).rerank.unwrap_err(), Skip::NoProfile);
    config.embedding.high_quality_embedding = false;
    let denied = plan(
        &config,
        LogicalRetrieval {
            standard: Some(&hq),
            ..intent
        },
    );
    assert_eq!(denied.hq.unwrap_err(), Skip::Disabled);
    assert_eq!(denied.standard.unwrap_err(), Skip::NoProfile);
}

#[test]
fn explicit_devices_no_legacy_cpu_substitution_or_gpu_wake() {
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let (mut catalog, mut config) = fixture();
    let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    let rank = plan.rerank.unwrap();
    assert_eq!(rank.model_id, "rank");
    assert_eq!(rank.backend.as_deref(), Some("vulkan"));
    assert_eq!(plan.hq.unwrap_err(), Skip::NoProfile);
    config.chat.routing_preference = Some(PowerSaver);
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Gpu;
    let saver = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    assert_eq!(saver.standard.unwrap_err(), Skip::DeferredGpu);
    assert_eq!(saver.hq.unwrap_err(), Skip::DeferredGpu);
    assert_eq!(saver.rerank.unwrap_err(), Skip::DeferredGpu);
    config.reranking.llamacpp_device = LlamaCppDevice::Cpu;
    let cpu = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    assert_eq!(cpu.rerank.unwrap().backend.as_deref(), Some("cpu"));
    config.chat.routing_preference = Some(Performance);
    config.reranking.llamacpp_device = LlamaCppDevice::Gpu;
    catalog.backends.retain(|b| b.backend != "vulkan");
    let missing = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    assert_eq!(missing.rerank.unwrap_err(), Skip::NoProfile);
    config.reranking.llamacpp_device = LlamaCppDevice::Disabled;
    config.embedding.high_quality_embedding = false;
    config.embedding.standard.npu_enabled = false;
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
    let disabled = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    for operation in [disabled.rerank, disabled.standard, disabled.hq] {
        assert_eq!(operation.unwrap_err(), Skip::Disabled);
    }
    config.chat.routing_preference = None;
    let default_plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    assert_eq!(default_plan.standard.unwrap_err(), Skip::Disabled);
}

#[cfg(target_os = "linux")]
#[test]
fn keep_bound_cpu_ahead_of_unverified_npu_and_newer_model_without_reindex() {
    use crate::{ChunkType, ObjectBuilder};
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let (mut catalog, mut config) = fixture();
    let standard = EmbeddingTarget::Standard;
    let hq = EmbeddingTarget::HighQuality;
    let original = EmbeddingSpace::fixture("standard", 768);
    let extra = EmbeddingSpace::fixture("hq", 2560);
    let empty = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    assert_eq!(empty.standard.unwrap().model_id, "new");
    let object = ObjectBuilder::character("Hardin".into())
        .add_to_graph(&graph)
        .unwrap();
    let chunk = graph
        .add_text_chunk(object, "Seldon Vault".into(), ChunkType::Description)
        .unwrap()[0];
    graph
        .upsert_chunk_embedding(&original, chunk, &[0.5; 768])
        .unwrap();
    graph
        .upsert_chunk_embedding_hq(&extra, chunk, &[0.5; 2560])
        .unwrap();
    for mode in [Performance, PowerSaver, Performance] {
        config.chat.routing_preference = Some(mode);
        config.embedding.npu_weight = u32::MAX;
        let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
        let model = plan.standard.as_ref().unwrap();
        assert_eq!(model.model_id, "standard");
        assert_eq!(model.backend.as_deref(), Some("cpu"));
        assert_eq!(
            plan.confirm_embedding(&graph, standard, None),
            Err(Skip::NoAttestation)
        );
        let mut changed = original.clone();
        changed.checkpoint_revision.push('2');
        assert_eq!(
            plan.confirm_embedding(&graph, standard, Some(&changed)),
            Err(Skip::Incompatible)
        );
        plan.confirm_embedding(&graph, standard, Some(&original))
            .unwrap();
        assert!(plan.confirm_embedding(&graph, hq, Some(&extra)).is_err());
        let stats = graph.get_stats().unwrap();
        assert_eq!((stats.embedded_count, stats.embedded_hq_count), (1, 1));
        assert_eq!(graph.search_chunks_fts("Vault", 2).unwrap().len(), 1);
    }
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Cpu;
    let resumed = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    resumed.confirm_embedding(&graph, hq, Some(&extra)).unwrap();
    let mut pair = config.backend_profiles();
    pair.logical.standard = catalog.logical_id_for(Capability::Embedding, "standard");
    let pinned = pair.project(&config);
    catalog.models.retain(|model| model.id != "standard");
    let blocked = RetrievalPlan::for_repair(&catalog, &pinned, &graph, standard).unwrap();
    assert_eq!(blocked.standard.unwrap_err(), Skip::NoProfile);
    let missing = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    assert_eq!(missing.standard.unwrap_err(), Skip::Incompatible);
    let repair = RetrievalPlan::for_repair(&catalog, &config, &graph, standard).unwrap();
    let replacement = EmbeddingSpace::fixture("new", 768);
    assert_eq!(repair.standard.as_ref().unwrap().model_id, "new");
    assert!(repair.confirm_repair_target(standard, None).is_err());
    assert!(
        repair
            .confirm_repair_target(standard, Some(&original))
            .is_err()
    );
    repair
        .confirm_repair_target(standard, Some(&replacement))
        .unwrap();
    assert_eq!(
        repair.confirm_embedding(&graph, standard, Some(&replacement)),
        Err(Skip::Incompatible)
    );
    config.embedding.standard.npu_enabled = false;
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
    let disabled = RetrievalPlan::for_repair(&catalog, &config, &graph, standard).unwrap();
    assert_eq!(disabled.standard.unwrap_err(), Skip::Disabled);
    graph.check_embedding_space(standard, &original).unwrap();
    graph.check_embedding_space(hq, &extra).unwrap();
}
