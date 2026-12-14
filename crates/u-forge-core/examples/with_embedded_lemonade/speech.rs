//! Owned suite prerequisite only. Never run this from discovery or desktop startup.
use std::{env, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;
use u_forge_core::lemonade::{
    EmbeddedLemonade, LemonadeManagement, LemonadeServerCatalog, ManagementEventKind,
};

const WHISPER: &str = "whisper-v3-turbo-FLM";

pub async fn prepare(embedded: &EmbeddedLemonade) -> Result<&'static str> {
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
                    "{WHISPER} missing; {key} prevents downloading. Use make test-ci for offline tests"
                );
            }
        }
        pull(&LemonadeManagement::new(embedded.connection())).await
    };
    tokio::time::timeout(Duration::from_secs(900), ensure_weights(discover, download))
        .await
        .context("FLM speech preparation timed out after 15 minutes; check Lemonade Downloads")?
}

fn inventory(catalog: &LemonadeServerCatalog) -> Result<Option<bool>> {
    ensure!(
        catalog.diagnostics.system_info.is_none(),
        "cannot verify FLM backend: system-info unavailable"
    );
    if !catalog
        .backends
        .iter()
        .any(|b| b.recipe == "flm" && b.lifecycle_state().is_ready())
    {
        eprintln!("SKIP FLM speech: no ready FLM backend");
        return Ok(None);
    }
    let Some(model) = catalog.models.iter().find(|m| m.id == WHISPER) else {
        eprintln!("SKIP FLM speech: ready backend does not advertise {WHISPER}");
        return Ok(None);
    };
    ensure!(
        model.recipe == "flm" && model.supports_transcription(),
        "{WHISPER} is not standalone FLM transcription"
    );
    eprintln!(
        "FLM speech: ready=true, {WHISPER} downloaded={}, loaded={}",
        model.downloaded,
        catalog.is_model_loaded(WHISPER)
    );
    Ok(Some(model.downloaded))
}

async fn ensure_weights(
    discover: impl AsyncFn() -> Result<LemonadeServerCatalog>,
    pull: impl AsyncFnOnce() -> Result<()>,
) -> Result<&'static str> {
    match inventory(&discover().await?)? {
        None => return Ok("unsupported"),
        Some(true) => (),
        Some(false) => {
            pull().await?;
            ensure!(
                inventory(&discover().await?)? == Some(true),
                "{WHISPER} pull completed but fresh inventory did not confirm usable downloaded weights; check Lemonade Downloads"
            );
        }
    }
    Ok("require")
}

fn check_jobs(jobs: &Value) -> Result<()> {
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
                job[key] != WHISPER,
                "{WHISPER} job already exists; check Lemonade Downloads before retrying"
            );
        }
        ensure!(known, "unrecognized Lemonade download job; check Downloads");
    }
    Ok(())
}

async fn pull(manager: &LemonadeManagement) -> Result<()> {
    check_jobs(
        &manager
            .downloads()
            .await
            .map_err(|_| anyhow!("cannot check existing Lemonade downloads"))?,
    )?;
    eprintln!("FLM speech: requesting managed {WHISPER} download");
    let mut events = manager
        .pull_stream(WHISPER, None, None, None, false)
        .await
        .map_err(|_| anyhow!("could not start {WHISPER} pull; check owned Lemonade Downloads"))?;
    let mut last = None;
    while let Some(event) = events.recv().await {
        let event = event.map_err(|_| {
            anyhow!("{WHISPER} progress stream interrupted; check Lemonade Downloads")
        })?;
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
                bail!("{WHISPER} pull failed ({reason}); inspect the job in Lemonade Downloads")
            }
            ManagementEventKind::Progress => {
                if let Some(percent) = event.progress_percent {
                    let percent = percent.clamp(0., 100.) as u8;
                    if last.is_none_or(|prev| percent >= prev + 5) {
                        eprintln!("FLM speech: {WHISPER} {percent}%");
                        last = Some(percent);
                    }
                }
            }
        }
    }
    bail!("{WHISPER} download ended without completion; check Lemonade Downloads")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use u_forge_core::lemonade::{CatalogModel, InstalledBackend};

    fn catalog(downloaded: bool) -> LemonadeServerCatalog {
        LemonadeServerCatalog {
            models: vec![CatalogModel {
                id: WHISPER.into(),
                recipe: "flm".into(),
                labels: ["transcription".into()].into(),
                downloaded,
                ..Default::default()
            }],
            backends: vec![InstalledBackend {
                recipe: "flm".into(),
                state: "installed".into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn cached_without_residency_never_pulls() {
        assert_eq!(
            ensure_weights(async || Ok(catalog(true)), async || panic!())
                .await
                .unwrap(),
            "require"
        );
    }

    #[tokio::test]
    async fn missing_pulls_once_then_requires_fresh_confirmation() {
        let pulled = Cell::new(false);
        assert_eq!(
            ensure_weights(
                async || Ok(catalog(pulled.get())),
                async || {
                    assert!(!pulled.replace(true));
                    Ok(())
                }
            )
            .await
            .unwrap(),
            "require"
        );
        assert!(
            ensure_weights(async || Ok(catalog(false)), async || Ok(()))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn failed_pull_is_fatal() {
        assert!(
            ensure_weights(async || Ok(catalog(false)), async || bail!("failed"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn unavailable_is_optional_but_failed_discovery_is_not() {
        let mut c = catalog(false);
        c.models.clear();
        assert_eq!(
            ensure_weights(async || Ok(c.clone()), async || panic!())
                .await
                .unwrap(),
            "unsupported"
        );
        c = catalog(true);
        c.backends.clear();
        assert_eq!(
            ensure_weights(async || Ok(c.clone()), async || panic!())
                .await
                .unwrap(),
            "unsupported"
        );
        c.diagnostics.system_info = Some("failed".into());
        assert!(inventory(&c).is_err());
    }

    #[test]
    fn existing_jobs_are_not_restarted() {
        use serde_json::json;
        assert!(check_jobs(&json!({"jobs":[{"id":"other"}]})).is_ok());
        assert!(check_jobs(&json!({"downloads":[{"model_name":WHISPER,"running":true}]})).is_err());
        assert!(check_jobs(&json!([{"id":WHISPER,"status":"error"}])).is_err());
        assert!(check_jobs(&json!({})).is_err());
    }
}
