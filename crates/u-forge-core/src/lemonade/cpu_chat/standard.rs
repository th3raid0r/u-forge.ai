//! One optional, fixed standard embedding profile for the isolated CPU session.
//! Never inspect or provision the ordinary Lemonade catalog/cache here.

use std::{fs, path::Path, sync::Arc};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use super::native::copy_verified;
use crate::{
    AppConfig, EMBEDDING_DIMENSIONS, EmbeddingProvider, EmbeddingTarget, KnowledgeGraph,
    LlamaCppDevice,
    lemonade::{
        EmbeddedLemonade, ModelLoadOptions, QualityTier, SelectedModel,
        chat::direct_admission::routing::OwnedChatRouting, embedding::admitted::AdmittedEmbedding,
    },
    queue::{CancellationToken, InferenceQueue, InferenceQueueBuilder},
};

const MODEL: &str = "ggml-org/embeddinggemma-300M-GGUF";
const CHECKPOINT: &str = "ggml-org/embeddinggemma-300M-GGUF:Q8_0";
const GGUF: &str = "embeddinggemma-300M-Q8_0.gguf";
const REVISION: &str = "0f741b5a6585bd53aeb15cd1372c56f2a0f65e12";
const SHA: &str = "b5ce9d77a3fc4b3b39ccb5643c36777911cc4eb46a66962eadfa3f5f60490d63";

pub(super) fn select(config: &AppConfig) -> Result<Option<ModelLoadOptions>> {
    let Some(requested) = config.embedding.native_cpu_standard_model.as_deref() else {
        return Ok(None);
    };
    ensure!(
        requested == MODEL,
        "the requested native CPU embedding model is not qualified"
    );
    ensure!(
        config.embedding.cpu_enabled
            && config.embedding.standard.llamacpp_device == LlamaCppDevice::Cpu,
        "the profile does not permit CPU for standard embeddings"
    );
    ensure!(
        !config
            .models
            .high_quality_embedding_models
            .iter()
            .any(|name| name == MODEL)
            && (config.models.embedding_model_preferences.is_empty()
                || config
                    .models
                    .embedding_model_preferences
                    .iter()
                    .any(|name| name == MODEL)),
        "the pinned model is not allowed as a standard embedding model by this profile"
    );
    ensure!(
        config.storage.embedding_dimensions == EMBEDDING_DIMENSIONS,
        "the pinned model requires a {EMBEDDING_DIMENSIONS}-dimensional standard lane"
    );
    let options = config.models.load_options_for(MODEL);
    ensure!(
        options.ctx_size.is_none_or(|v| v == 2048)
            && options.ubatch_size.is_none_or(|v| v == 2048)
            && options.batch_size.is_none()
            && options.llamacpp_args.is_none(),
        "custom embedding load options conflict with the verified native CPU profile"
    );
    // Match the #146 profile, including the synthesized 2048 ubatch. The 32
    // text request size is a producer limit, not a llama.cpp engine option.
    Ok(Some(ModelLoadOptions {
        ctx_size: Some(2048),
        ..Default::default()
    }))
}

pub(super) fn stage(
    inputs: &Path,
    data: &Path,
    options: ModelLoadOptions,
    graph: &KnowledgeGraph,
) -> Result<SelectedModel> {
    // Reject unknown populated spaces and known different checkpoints before
    // any embedding load. The full verified space is checked again below.
    if let Some(space) = graph
        .storage
        .stored_embedding_space(EmbeddingTarget::Standard)?
    {
        ensure!(
            !space.legacy_cpu_gemma(),
            "legacy CPU index: turn off the CPU pilot and restart with Standard EmbedGemma to rebuild the index"
        );
        ensure!(
            space == crate::EmbeddingSpace::standard_gemma(),
            "the stored standard embedding lane has a different model or checkpoint"
        );
    }
    let repository = data.join("models/models--ggml-org--embeddinggemma-300M-GGUF");
    let snapshot = repository.join("snapshots").join(REVISION);
    fs::create_dir_all(&snapshot)?;
    copy_verified(&inputs.join(GGUF), &snapshot.join(GGUF), SHA, false)
        .context("the pinned EmbeddingGemma cache input is missing or unverified")?;
    fs::create_dir_all(repository.join("refs"))?;
    fs::write(repository.join("refs/main"), REVISION)?;
    // Minimal local registry for the already staged checkpoint. Never copy
    // the mutable user catalog or let the router resolve a remote revision.
    fs::write(
        repository.join(".lemonade_registry.json"),
        serde_json::to_vec(&json!({
            "repo_id": MODEL, "revision": REVISION, "snapshot_id": REVISION,
            "source": "huggingface",
            "processed_models": { (format!("user.{MODEL}")): {
                "selection": format!("llamacpp\nmain={CHECKPOINT}"), "snapshot_id": REVISION
            }}
        }))?,
    )?;
    fs::write(
        data.join("user_models.json"),
        serde_json::to_vec(&json!({
            (MODEL): { "checkpoint": CHECKPOINT, "labels": ["custom", "embeddings"], "recipe": "llamacpp", "size": 0.311, "suggested": true }
        }))?,
    )?;
    Ok(SelectedModel {
        model_id: MODEL.into(),
        recipe: "llamacpp".into(),
        backend: Some("cpu".into()),
        load_opts: options,
        quality_tier: QualityTier::Standard,
        checkpoint: CHECKPOINT.into(),
        max_context_window: None,
        tool_capable: false,
        reasoning_capable: false,
        diagnostics: Vec::new(),
    })
}

pub(super) async fn activate(
    launcher: Arc<EmbeddedLemonade>,
    routing: &OwnedChatRouting,
    graph: &Arc<KnowledgeGraph>,
    selected: &SelectedModel,
    queue_builder: InferenceQueueBuilder,
    cancellation: &CancellationToken,
) -> Result<InferenceQueue> {
    let before_probe = graph.clone();
    let provider = AdmittedEmbedding::activate_checked(
        launcher.clone(),
        launcher.connection(),
        selected,
        EMBEDDING_DIMENSIONS,
        cancellation,
        move |space| before_probe.check_embedding_space(EmbeddingTarget::Standard, space),
    )
    .await?;
    let space = provider
        .embedding_space()
        .context("standard embedding identity was not verified")?;
    graph.check_embedding_space(EmbeddingTarget::Standard, &space)?;
    let (target, generation) = provider.route_identity();
    let provider = provider.bind_fixed_companion(routing.fixed_companion(target, generation));
    Ok(queue_builder.build_admitted_lane("native-cpu-standard".into(), provider))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChunkType, EmbeddingSpace, ObjectBuilder};

    #[test]
    fn qualification_is_exact_explicit_and_respects_saved_restrictions() {
        let mut cfg = AppConfig::default();
        assert_eq!(select(&cfg).unwrap(), None);
        cfg.embedding.native_cpu_standard_model = Some("a different GGUF".into());
        assert!(select(&cfg).is_err());
        cfg.embedding.native_cpu_standard_model = Some(MODEL.into());
        assert!(select(&cfg).unwrap().is_some());
        for device in [LlamaCppDevice::Disabled, LlamaCppDevice::Gpu] {
            cfg.embedding.standard.llamacpp_device = device;
            assert!(select(&cfg).is_err());
        }
        cfg.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
        cfg.embedding.cpu_enabled = false;
        assert!(select(&cfg).is_err());
        cfg.embedding.cpu_enabled = true;
        cfg.models.high_quality_embedding_models.push(MODEL.into());
        assert!(select(&cfg).is_err());
        cfg.models.high_quality_embedding_models.clear();
        cfg.storage.embedding_dimensions /= 2;
        assert!(select(&cfg).is_err());
        cfg.storage.embedding_dimensions = EMBEDDING_DIMENSIONS;
        cfg.models.load_params.get_mut(MODEL).unwrap().llamacpp_args =
            Some("--threads-batch 8".into());
        assert!(select(&cfg).is_err());
    }

    #[test]
    fn compatible_standard_index_is_reusable_but_legacy_cpu_requires_rebuild() {
        for (space, expected) in [
            (EmbeddingSpace::standard_gemma(), "missing or unverified"),
            (
                EmbeddingSpace::old_cpu_fixture(),
                "restart with Standard EmbedGemma",
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let graph = KnowledgeGraph::new(root.path().join("db")).unwrap();
            let node = ObjectBuilder::location("Harbor".into())
                .add_to_graph(&graph)
                .unwrap();
            let chunk = graph
                .add_text_chunk(node, "Tidebeacon".into(), ChunkType::UserNote)
                .unwrap()[0];
            let vector = vec![1.0; EMBEDDING_DIMENSIONS];
            graph
                .upsert_chunk_embedding(&space, chunk, &vector)
                .unwrap();

            // Only the compatible lane should advance to staging the input file.
            let error = stage(
                &root.path().join("inputs"),
                &root.path().join("private"),
                ModelLoadOptions::default(),
                &graph,
            )
            .unwrap_err();
            assert!(error.to_string().contains(expected), "{error:#}");
            assert_eq!(
                graph
                    .storage
                    .stored_embedding_space(EmbeddingTarget::Standard)
                    .unwrap()
                    .as_ref(),
                Some(&space)
            );
            assert_eq!(
                graph.search_chunks_semantic(&space, &vector, 1).unwrap()[0].0,
                chunk
            );
            assert_eq!(
                graph.search_chunks_fts("tidebeacon", 1).unwrap()[0].0,
                chunk
            );
        }
    }

    #[test]
    fn missing_cache_and_incompatible_database_are_read_only_failures() {
        let root = tempfile::tempdir().unwrap();
        let graph = KnowledgeGraph::new(root.path().join("db")).unwrap();
        let inputs = root.path().join("inputs");
        let data = root.path().join("private");
        let opts = ModelLoadOptions {
            ctx_size: Some(2048),
            ..Default::default()
        };
        let absent = stage(&inputs, &data, opts.clone(), &graph).unwrap_err();
        assert!(absent.to_string().contains("missing or unverified"));
        assert!(!data.join("user_models.json").exists());
        let node = ObjectBuilder::location("Harbor".into())
            .add_to_graph(&graph)
            .unwrap();
        let chunk = graph
            .add_text_chunk(node, "Tidebeacon".into(), ChunkType::UserNote)
            .unwrap()[0];
        let old_space = EmbeddingSpace::fixture("existing model", EMBEDDING_DIMENSIONS);
        let vector = vec![1.0; EMBEDDING_DIMENSIONS];
        graph
            .upsert_chunk_embedding(&old_space, chunk, &vector)
            .unwrap();
        let incompatible = stage(&inputs, &data, opts, &graph).unwrap_err();
        assert!(
            incompatible
                .to_string()
                .contains("different model or checkpoint")
        );
        assert!(!data.join("user_models.json").exists());
        assert_eq!(
            graph.search_chunks_fts("tidebeacon", 1).unwrap()[0].0,
            chunk
        );
        assert_eq!(
            graph
                .search_chunks_semantic(&old_space, &vector, 1)
                .unwrap()[0]
                .0,
            chunk
        );
    }
}
