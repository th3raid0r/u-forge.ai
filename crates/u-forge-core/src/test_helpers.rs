//! Test helpers shared across all integration-test modules.
//!
//! This module is compiled **only** when running tests (`#[cfg(test)]`).
//!
//! # Integration test toggle
//!
//! All integration tests that need a live Lemonade Server use
//! [`integration_test_url`] (or the [`require_integration_url`] macro) to
//! obtain the server URL.  Behaviour is controlled by the
//! **`UFORGE_INTEGRATION_TESTS`** environment variable:
//!
//! | Value       | Behaviour                                              |
//! |-------------|--------------------------------------------------------|
//! | *unset*     | Probe localhost; skip silently if unreachable (default) |
//! | `"require"` | Probe localhost; **panic** if unreachable               |
//! | `"skip"`    | Always skip, even if a server is reachable              |
//! | any URL     | Use that URL directly; **panic** if unreachable         |
//!
//! Canonical `make test` starts one checksum-pinned embedded server for the
//! entire suite and supplies its URL in `require` mode. The table describes
//! direct Cargo invocations and the environment contract used by that runner.
//!
//! ## Usage
//!
//! ```ignore
//! use crate::test_helpers::require_integration_url;
//!
//! #[tokio::test]
//! async fn test_something() {
//!     let url = require_integration_url!();
//!     // ... test body ...
//! }
//! ```

// Keep the pure comparison in test-ci, separate from the opt-in owned probe.
pub(crate) mod live_speech;
pub(crate) mod route_contract;
pub(crate) mod speech;
use crate::lemonade::{
    Capability, LemonadeConnection, LemonadeServerCatalog, ModelSelector, ProviderFactory,
    SelectedModel,
};

pub(crate) fn queue_embedding_model(catalog: &LemonadeServerCatalog) -> Option<SelectedModel> {
    let cfg = crate::config::AppConfig::default();
    let selector = ModelSelector::new(catalog, &cfg.models, &cfg.embedding);
    let candidates = selector.select_embedding_models();
    // Check inventory independently of the selector: both default lanes enable
    // llama.cpp and disable FLM. Other recipes pass through without a lane gate.
    let eligible = catalog.models.iter().any(|model| {
        model.downloaded && model.labels.contains("embeddings") && model.recipe != "flm"
    });
    assert_eq!(
        !candidates.is_empty(),
        eligible,
        "embedding selection disagrees with downloaded inventory"
    );
    // This smoke test exercises ordinary standard service. An HQ-only
    // inventory cannot supply that route, even with cached standard weights.
    candidates
        .into_iter()
        .find(|candidate| candidate.quality_tier == crate::lemonade::QualityTier::Standard)
}

#[test]
fn queue_embedding_requires_a_downloaded_model_on_an_enabled_lane() {
    use crate::lemonade::CatalogModel;

    let mut catalog = LemonadeServerCatalog::default();
    assert!(queue_embedding_model(&catalog).is_none());
    catalog.models.push(CatalogModel {
        id: "standard".into(),
        recipe: "llamacpp".into(),
        labels: ["embeddings".into()].into(),
        downloaded: false,
        ..Default::default()
    });
    catalog.models.push(CatalogModel {
        id: "npu".into(),
        recipe: "flm".into(),
        downloaded: true,
        ..catalog.models[0].clone()
    });
    assert!(queue_embedding_model(&catalog).is_none());
    catalog.models.push(CatalogModel {
        id: "Qwen3-Embedding-8B-GGUF".into(),
        downloaded: true,
        ..catalog.models[0].clone()
    });
    assert_eq!(catalog.capacity_for("embedding"), 1);
    assert!(queue_embedding_model(&catalog).is_none());
    catalog.models[0].downloaded = true;
    assert_eq!(
        queue_embedding_model(&catalog).unwrap().model_id,
        "standard"
    );
}

pub(crate) async fn exercise_embedding_queue(
    connection: std::sync::Arc<LemonadeConnection>,
    selected: &SelectedModel,
) -> Vec<f32> {
    let built = ProviderFactory::build_with_connection(
        selected,
        Capability::Embedding,
        connection,
        100,
        &[],
    )
    .await
    .expect("Failed to build embedding provider");
    let queue = crate::queue::InferenceQueueBuilder::new()
        .with_provider(built)
        .build();
    let vector = queue
        .embed("The foundation stood for a thousand years")
        .await
        .expect("queue embed failed");
    assert!(!vector.is_empty(), "Expected non-empty embedding");
    assert!(
        vector.iter().all(|x| x.is_finite()),
        "Embedding contains non-finite values"
    );
    vector
}

/// Small GGUF model used by live GPU/CPU LLM tests.
///
/// Keeping live tests pinned prevents the application preference order from
/// selecting a much larger downloaded model and exhausting shared memory.
pub(crate) const GPU_CPU_TEST_LLM_MODEL: &str = "Gemma-4-E4B-it-GGUF";

/// Returns the resolved Lemonade URL if integration tests should run.
///
/// See the [module docs](self) for the `UFORGE_INTEGRATION_TESTS` contract.
pub(crate) async fn integration_test_url() -> Option<String> {
    match std::env::var("UFORGE_INTEGRATION_TESTS").as_deref() {
        Ok("skip") => {
            assert!(
                std::env::var_os("UFORGE_TEST_OFFLINE_LANE").is_none(),
                "live test in offline lane; update scripts/test-lanes.sh and CI skips"
            );
            eprintln!("SKIP: UFORGE_INTEGRATION_TESTS=skip");
            None
        }
        Ok("require") => {
            let url = crate::lemonade::resolve_lemonade_url().await.expect(
                "UFORGE_INTEGRATION_TESTS=require but no Lemonade Server reachable \
                     (tried localhost:13305, 127.0.0.1:13305, and LEMONADE_URL)",
            );
            Some(url)
        }
        Ok(url) if !url.is_empty() => {
            // Treat as an explicit URL — verify reachability.
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(2))
                .build()
                .unwrap_or_default();

            let health = format!("{}/health", url.trim_end_matches('/'));

            let reachable = client
                .get(&health)
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false);

            assert!(
                reachable,
                "UFORGE_INTEGRATION_TESTS={url} but health check ({health}) failed",
            );
            Some(url.to_string())
        }
        _ => {
            // Unset or empty: legacy behaviour — probe and skip silently.
            crate::lemonade::resolve_lemonade_url().await
        }
    }
}

/// Convenience macro that replaces the skip-guard boilerplate.
///
/// Expands to an early `return` when no server is available (in default/skip
/// mode) or panics when the env var demands a server that isn't there.
macro_rules! require_integration_url {
    () => {
        match $crate::test_helpers::integration_test_url().await {
            Some(url) => url,
            None => {
                eprintln!("SKIP: no Lemonade Server reachable");
                return;
            }
        }
    };
}
pub(crate) use require_integration_url;
