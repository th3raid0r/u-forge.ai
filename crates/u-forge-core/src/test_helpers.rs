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
pub(crate) mod route_contract;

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

/// Both direct and queued fixtures must honor the owned runner's preflight.
/// A disappearing model or changed capability is a failure, not a new skip.
pub(crate) fn flm_speech_available(catalog: &crate::lemonade::LemonadeServerCatalog) -> bool {
    match std::env::var("UFORGE_TEST_FLM_SPEECH").as_deref() {
        Ok("unsupported") => {
            eprintln!("SKIP: owned preflight found no ready FLM backend with Whisper");
            false
        }
        Ok("require") => {
            assert!(
                catalog.models.iter().any(|model| {
                    model.id == FLM_WHISPER
                        && model.recipe == "flm"
                        && model.downloaded
                        && model.supports_transcription()
                }),
                "Required {FLM_WHISPER} unavailable after preparation"
            );
            true
        }
        _ => true,
    }
}

pub(crate) const FLM_WHISPER: &str = "whisper-v3-turbo-FLM";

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
