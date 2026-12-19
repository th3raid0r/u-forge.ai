//! The CPU lane uses the same registered embedding space as ordinary retrieval.
//! Residency is scoped to the selected Lemonade connection, not the index.

use super::{
    LoadedModelEntry, ModelLoadOptions, QualityTier, SelectedModel,
    client::{LemonadeConnection, LemonadeHttpClient, LemonadeOwnership},
    retrieval::RetrievalProfile,
    runtime::{LoadedProfileKey, health_matches},
};
use crate::EmbeddingSpace;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
struct Health {
    status: String,
    all_models_loaded: Vec<LoadedModelEntry>,
}

pub(super) struct EmbeddingIdentity {
    pub(super) space: EmbeddingSpace,
    client: LemonadeHttpClient,
    key: LoadedProfileKey,
    load_opts: ModelLoadOptions,
}

impl EmbeddingIdentity {
    pub(super) async fn attest(
        connection: Arc<LemonadeConnection>,
        model: &str,
        dimensions: usize,
        mut load_opts: ModelLoadOptions,
    ) -> Result<Self> {
        ensure!(
            connection.ownership() == LemonadeOwnership::Embedded,
            "CPU embedding lane requires the owned Lemonade runtime"
        );
        ensure!(
            load_opts
                .llamacpp_backend
                .as_deref()
                .is_none_or(|b| b == "cpu")
        );
        load_opts.llamacpp_backend = Some("cpu".into());
        let client = LemonadeHttpClient::from_connection(connection);
        let live = resident(&client, model)
            .await?
            .context("embedding model is not resident")?;
        let selected = SelectedModel {
            model_id: model.into(),
            recipe: live.recipe.clone(),
            checkpoint: live.checkpoint.clone(),
            backend: Some("cpu".into()),
            quality_tier: QualityTier::Standard,
            load_opts: load_opts.clone(),
            max_context_window: live.max_context_window,
            tool_capable: false,
            reasoning_capable: false,
            diagnostics: vec![],
        };
        let profile = RetrievalProfile::selected(&selected, load_opts.clone());
        let space = profile
            .space_for(model)
            .context("unregistered CPU embedding profile")?
            .clone();
        ensure!(dimensions == space.dimensions, "unexpected embedding width");
        load_opts.ctx_size = profile.key.load_options.ctx_size;
        let identity = Self {
            space,
            client,
            key: profile.key,
            load_opts,
        };
        identity.validate(&live)?;
        Ok(identity)
    }

    pub(super) fn model(&self) -> &str {
        &self.key.model_id
    }

    pub(super) fn reload_options(&self) -> &ModelLoadOptions {
        &self.load_opts
    }

    fn validate(&self, live: &LoadedModelEntry) -> Result<()> {
        ensure!(
            live.model_type == "embedding"
                && live.recipe == "llamacpp"
                && live.device == "cpu"
                && health_matches(std::slice::from_ref(live), &self.key),
            "the live embedding profile does not match its verified space"
        );
        Ok(())
    }

    pub(super) async fn resident(&self) -> Result<Option<Arc<LoadedModelEntry>>> {
        let Some(live) = resident(&self.client, self.model()).await? else {
            return Ok(None);
        };
        self.validate(&live)?;
        Ok(Some(Arc::new(live)))
    }

    pub(super) async fn confirm(&self, bound: &LoadedModelEntry) -> Result<()> {
        let live = self
            .resident()
            .await?
            .context("embedding model is no longer resident")?;
        ensure!(
            live.backend_url == bound.backend_url && live.recipe_options == bound.recipe_options,
            "embedding route changed during inference"
        );
        Ok(())
    }
}

async fn resident(client: &LemonadeHttpClient, model: &str) -> Result<Option<LoadedModelEntry>> {
    let health: Health = client.get_json("/health").await?;
    ensure!(health.status == "ok", "unexpected embedding health");
    let mut matches = health
        .all_models_loaded
        .into_iter()
        .filter(|row| row.model_name == model);
    let live = matches.next();
    ensure!(matches.next().is_none(), "embedding profile is ambiguous");
    Ok(live)
}

#[cfg(test)]
use super::load_model_for_recipe_with_connection;

#[cfg(test)]
#[path = "embedding_identity/live_transport_tests.rs"]
mod live_transport_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ChunkType, EmbeddingProvider, EmbeddingTarget, KnowledgeGraph, LemonadeProvider,
        ObjectBuilder,
        config::StorageConfig,
        lemonade::{LemonadeServerCatalog, unload_model_with_connection},
        test_helpers::require_integration_url,
    };

    fn fixture_connection(url: &str) -> Arc<LemonadeConnection> {
        let pid = std::env::var("UFORGE_TEST_OWNED_LEMOND_PID")
            .unwrap()
            .parse()
            .unwrap();
        Arc::new(
            LemonadeConnection::with_credentials(
                url,
                LemonadeOwnership::Embedded,
                std::env::var("LEMONADE_API_KEY").ok(),
                std::env::var("LEMONADE_ADMIN_API_KEY").ok(),
                Default::default(),
            )
            .unwrap()
            .with_owned_router_pid(Some(pid)),
        )
    }

    #[tokio::test]
    async fn owned_cpu_profile_survives_backend_restart_and_retrieves_the_same_fixture() {
        let url = require_integration_url!();
        if std::env::var("UFORGE_REQUIRE_EMBEDDED_LEMONADE").as_deref() != Ok("1") {
            eprintln!("SKIP: proof requires the owned Make fixture, not an external runtime");
            return;
        }
        let connection = fixture_connection(&url);
        let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone())
            .await
            .unwrap();
        let Some(model) = catalog.models.iter().find(|model| {
            model.downloaded
                && model.id == "ggml-org/embeddinggemma-300M-GGUF"
                && model.recipe == "llamacpp"
        }) else {
            eprintln!("SKIP: cached EmbeddingGemma GGUF fixture unavailable");
            return;
        };
        if !catalog.backends.iter().any(|backend| {
            backend.recipe == "llamacpp" && backend.backend == "cpu" && backend.state == "installed"
        }) {
            eprintln!("SKIP: CPU llama.cpp fixture unavailable");
            return;
        }
        let model = &model.id;
        let opts = ModelLoadOptions {
            ctx_size: Some(2048),
            llamacpp_backend: Some("cpu".into()),
            ..Default::default()
        };
        if catalog
            .loaded
            .iter()
            .any(|loaded| loaded.model_name == *model)
        {
            unload_model_with_connection(connection.clone(), model)
                .await
                .unwrap();
        }
        load_model_for_recipe_with_connection(connection.clone(), model, "llamacpp", &opts, &[])
            .await
            .unwrap();
        let provider = LemonadeProvider::from_connection_for_lane(connection.clone(), model, &opts)
            .await
            .unwrap();
        let space = match provider.embedding_space() {
            Some(space) => space,
            None => panic!(
                "owned CPU GGUF must report an evidenced space: {:?}",
                EmbeddingIdentity::attest(
                    connection.clone(),
                    model,
                    provider.dimensions().unwrap(),
                    opts.clone()
                )
                .await
                .err()
            ),
        };
        let dir = tempfile::tempdir().unwrap();
        let config = StorageConfig {
            db_path: dir.path().to_owned(),
            embedding_dimensions: space.dimensions,
            ..Default::default()
        };
        let graph = KnowledgeGraph::with_storage_config(&config).unwrap();
        let texts = [
            "  A lighthouse shines beside the harbor — at night!\n",
            "A dragon sleeps beneath the forest.\t",
        ];
        let vectors = provider
            .embed_batch(texts.iter().map(|text| text.to_string()).collect())
            .await
            .unwrap();
        assert_eq!(vectors.len(), texts.len());
        let mut chunks = Vec::new();
        for (text, vector) in texts.iter().zip(&vectors) {
            let node = ObjectBuilder::location(text.to_string())
                .add_to_graph(&graph)
                .unwrap();
            let chunk = graph
                .add_text_chunk(node, text.to_string(), ChunkType::Description)
                .unwrap()[0];
            graph.upsert_chunk_embedding(&space, chunk, vector).unwrap();
            chunks.push(chunk);
        }
        drop(graph);
        unload_model_with_connection(connection.clone(), model)
            .await
            .unwrap();
        // Same function across backend processes and single/batch request shapes.
        let query = provider.embed(texts[0]).await.unwrap();
        let graph = KnowledgeGraph::with_storage_config(&config).unwrap();
        graph
            .check_embedding_space(EmbeddingTarget::Standard, &space)
            .unwrap();
        let results = graph.search_chunks_semantic(&space, &query, 2).unwrap();
        assert_eq!(results[0].0, chunks[0]);
        assert!(
            results[0].3.abs() <= 1e-5,
            "same-profile cosine tolerance: {}",
            results[0].3
        );
        assert!(results[1].3 > results[0].3 + 0.01);

        // The same alias, artifact and width with a different effective
        // profile does not inherit permission to query or write.
        unload_model_with_connection(connection.clone(), model)
            .await
            .unwrap();
        let changed = ModelLoadOptions {
            llamacpp_args: Some("--threads 1".into()),
            ..opts
        };
        load_model_for_recipe_with_connection(connection, model, "llamacpp", &changed, &[])
            .await
            .unwrap();
        let error = provider.embed(texts[0]).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not match its verified space"),
            "{error:#}"
        );
    }
}
