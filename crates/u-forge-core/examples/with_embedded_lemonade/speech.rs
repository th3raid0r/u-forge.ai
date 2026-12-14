//! Owned suite prerequisite only. Never run this from discovery or desktop startup.
use std::{env, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;
use u_forge_core::lemonade::{
    EmbeddedLemonade, LemonadeManagement, LemonadeServerCatalog, ManagementEventKind,
};

#[path = "../../src/test_helpers/speech.rs"]
mod fixture;
use fixture::Speech;

pub const FIXTURES: [Speech; 3] = [Speech::Flm, Speech::Kokoro, Speech::Tiny];

impl Speech {
    // Libtest uses a substring filter. Only the owned suite opts in to prefetch.
    pub fn selected(self, filter: &str) -> bool {
        let names: &[&str] = match self {
            Self::Flm => &[
                "ai::transcription::tests::test_lemonade_transcribe_silence_wav_flm",
                "ai::transcription::tests::test_lemonade_transcribe_error_on_empty_body",
                "queue::dispatch::tests::test_queue_transcribe_via_provider_factory_flm",
                "queue::dispatch::tests::test_queue_two_transcription_workers_compete",
            ],
            Self::Tiny => &[
                "ai::transcription::tests::test_lemonade_transcribe_silence_wav_whispercpp",
                "queue::dispatch::tests::test_queue_transcribe_via_provider_factory_whispercpp",
            ],
            Self::Kokoro => &[
                "lemonade::tts::tests::test_tts_returns_audio_bytes",
                "queue::dispatch::tests::test_queue_synthesize_via_provider_factory",
            ],
        };
        names.iter().any(|name| name.contains(filter))
    }
}

pub async fn prepare(embedded: &EmbeddedLemonade, fixture: Speech) -> Result<&'static str> {
    let id = fixture.id();
    let discover = async || {
        LemonadeServerCatalog::discover_with_connection(embedded.connection())
            .await
            .map_err(|_| anyhow!("cannot discover owned Lemonade inventory"))
    };
    let download = async || {
        for key in [
            "HF_HUB_OFFLINE",
            "TRANSFORMERS_OFFLINE",
            "CARGO_NET_OFFLINE",
            "UFORGE_SKIP_EMBEDDED_LEMONADE",
        ] {
            if let Some(value) = env::var_os(key) {
                ensure!(
                    matches!(value.to_str(), Some("0" | "false" | "")),
                    "{id} missing; {key} prevents downloading. Use make test-ci for offline tests"
                );
            }
        }
        pull(id, &LemonadeManagement::new(embedded.connection())).await
    };
    tokio::time::timeout(
        Duration::from_secs(900),
        ensure_weights(fixture, discover, download),
    )
    .await
    .with_context(|| {
        format!("{id} preparation timed out after 15 minutes; check Lemonade Downloads")
    })?
}

async fn ensure_weights(
    fixture: Speech,
    discover: impl AsyncFn() -> Result<LemonadeServerCatalog>,
    pull: impl AsyncFnOnce() -> Result<()>,
) -> Result<&'static str> {
    let id = fixture.id();
    match fixture.inventory(&discover().await?)? {
        None => return Ok("unsupported"),
        Some(true) => (),
        Some(false) => {
            pull().await?;
            ensure!(
                fixture.inventory(&discover().await?)? == Some(true),
                "{id} pull completed but fresh inventory did not confirm usable downloaded weights; check Lemonade Downloads"
            );
        }
    }
    Ok("require")
}

fn check_jobs(id: &str, jobs: &Value) -> Result<()> {
    let entries = jobs
        .as_array()
        .or_else(|| jobs["downloads"].as_array())
        .or_else(|| jobs["jobs"].as_array())
        .context("unrecognized Lemonade downloads inventory")?;
    for job in entries {
        let mut known = false;
        for key in ["id", "job_id", "download_id", "model_name", "model", "name"] {
            known |= job[key].is_string();
            ensure!(
                job[key] != id,
                "{id} job already exists; check Lemonade Downloads before retrying"
            );
        }
        ensure!(known, "unrecognized Lemonade download job; check Downloads");
    }
    Ok(())
}

async fn pull(id: &str, manager: &LemonadeManagement) -> Result<()> {
    check_jobs(
        id,
        &manager
            .downloads()
            .await
            .map_err(|_| anyhow!("cannot check existing Lemonade downloads"))?,
    )?;
    eprintln!("speech: requesting managed {id} download");
    let mut events = manager
        .pull_stream(id, None, None, None, false)
        .await
        .map_err(|_| anyhow!("could not start {id} pull; check owned Lemonade Downloads"))?;
    let mut last = None;
    while let Some(event) = events.recv().await {
        let event = event
            .map_err(|_| anyhow!("{id} progress stream interrupted; check Lemonade Downloads"))?;
        match event.kind {
            ManagementEventKind::Complete => return Ok(()),
            ManagementEventKind::Failed => {
                // Never echo server text: it may contain credentials or local paths.
                let message = event.message.unwrap_or_default().to_lowercase();
                let reason = [
                    "offline",
                    "no space",
                    "permission denied",
                    "timed out",
                    "connection refused",
                    "certificate",
                    "could not resolve",
                    "not found",
                ]
                .into_iter()
                .find(|reason| message.contains(reason))
                .unwrap_or("backend reported failure");
                bail!("{id} pull failed ({reason}); inspect the job in Lemonade Downloads")
            }
            ManagementEventKind::Progress => {
                if let Some(percent) = event.progress_percent {
                    let percent = percent.clamp(0., 100.) as u8;
                    if last.is_none_or(|prev| percent >= prev + 5) {
                        eprintln!("speech: {id} {percent}%");
                        last = Some(percent);
                    }
                }
            }
        }
    }
    bail!("{id} download ended without completion; check Lemonade Downloads")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use u_forge_core::lemonade::{CatalogModel, InstalledBackend};

    fn catalog(fixture: Speech, downloaded: bool) -> LemonadeServerCatalog {
        let label = if fixture == Speech::Kokoro {
            "tts"
        } else {
            "transcription"
        };
        LemonadeServerCatalog {
            models: vec![CatalogModel {
                id: fixture.id().into(),
                recipe: fixture.recipe().into(),
                labels: [label.into()].into(),
                downloaded,
                ..Default::default()
            }],
            backends: vec![InstalledBackend {
                recipe: fixture.recipe().into(),
                backend: if fixture == Speech::Flm { "npu" } else { "cpu" }.into(),
                state: "installed".into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn only_selected_live_tests_request_weights() {
        let selected = |filter: &str| {
            FIXTURES
                .into_iter()
                .filter(|f| f.selected(filter))
                .collect::<Vec<_>>()
        };
        assert_eq!(selected(""), FIXTURES);
        assert!(selected("graph::").is_empty());
        assert!(selected("test_select_stt").is_empty());
        assert_eq!(selected("test_tts_returns_audio_bytes"), [Speech::Kokoro]);
        assert_eq!(selected("whispercpp"), [Speech::Tiny]);
        assert_eq!(selected("two_transcription_workers"), [Speech::Flm]);
    }

    #[tokio::test]
    async fn cold_then_warm_without_residency_pulls_once() {
        for fixture in FIXTURES {
            let pulled = Cell::new(false);
            for _ in 0..2 {
                assert_eq!(
                    ensure_weights(
                        fixture,
                        async || Ok(catalog(fixture, pulled.get())),
                        async || {
                            assert!(!pulled.replace(true));
                            Ok(())
                        }
                    )
                    .await
                    .unwrap(),
                    "require"
                );
            }
            assert!(pulled.get());
        }
    }

    #[tokio::test]
    async fn failed_or_unconfirmed_pull_is_fatal() {
        for f in FIXTURES {
            assert!(
                ensure_weights(f, async || Ok(catalog(f, false)), async || bail!("failed"))
                    .await
                    .is_err()
            );
            assert!(
                ensure_weights(f, async || Ok(catalog(f, false)), async || Ok(()))
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn only_unavailable_backend_is_optional() {
        for f in FIXTURES {
            let mut c = catalog(f, true);
            c.models[0].labels.insert("chat".into());
            assert!(f.inventory(&c).is_err());
            c.models.clear();
            assert!(
                ensure_weights(f, async || Ok(c.clone()), async || panic!())
                    .await
                    .is_err()
            );
            c.backends[0].state = "installable".into();
            assert_eq!(
                ensure_weights(f, async || Ok(c.clone()), async || panic!())
                    .await
                    .unwrap(),
                "unsupported"
            );
            c.diagnostics.system_info = Some("failed".into());
            assert!(f.inventory(&c).is_err());
        }
    }

    #[test]
    fn existing_jobs_are_not_restarted() {
        use serde_json::json;
        for f in FIXTURES {
            let id = f.id();
            assert!(check_jobs(id, &json!({"jobs":[{"id":"other"}]})).is_ok());
            assert!(
                check_jobs(id, &json!({"downloads":[{"model_name":id,"running":true}]})).is_err()
            );
            assert!(check_jobs(id, &json!([{"id":id,"status":"error"}])).is_err());
            assert!(check_jobs(id, &json!({})).is_err());
        }
    }
}
