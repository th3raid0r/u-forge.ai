//! Read-only consumers. Only the example holding EmbeddedLemonade can provision.
use super::speech::Speech;
use crate::lemonade::{LemonadeServerCatalog, ModelSelector, SelectedModel};
use anyhow::{Result, ensure};

impl Speech {
    pub async fn live(self, url: &str) -> Option<(LemonadeServerCatalog, SelectedModel)> {
        let policy = std::env::var(self.policy_key()).ok();
        if policy.as_deref() == Some("unsupported") {
            eprintln!(
                "SKIP {}: no compatible backend in owned preflight",
                self.id()
            );
            return None;
        }
        let catalog = LemonadeServerCatalog::discover(url)
            .await
            .unwrap_or_else(|_| panic!("{}: speech discovery failed", self.id()));
        let selected = self
            .select(&catalog, policy.as_deref())
            .expect("speech fixture selection")?;
        Some((catalog, selected))
    }

    fn select(
        self,
        catalog: &LemonadeServerCatalog,
        policy: Option<&str>,
    ) -> Result<Option<SelectedModel>> {
        let id = self.id();
        ensure!(
            matches!(policy, None | Some("require")),
            "{id}: owned preparation missed a selected test"
        );
        match self.inventory(catalog) {
            Ok(Some(true)) => (),
            other if policy.is_none() && catalog.diagnostics.system_info.is_none() => {
                eprintln!("SKIP {id}: external server lacks a ready cached fixture ({other:?})");
                return Ok(None);
            }
            other => anyhow::bail!("{id}: required speech inventory unavailable ({other:?})"),
        }
        let mut cfg = crate::config::AppConfig::default();
        cfg.models.stt_model_preferences = vec![id.into()];
        cfg.models.tts_model_preferences = vec![id.into()];
        let selector = ModelSelector::new(catalog, &cfg.models, &cfg.embedding);
        let selected = match self {
            Self::Kokoro => selector.select_tts(),
            _ => selector
                .select_stt_models()
                .into_iter()
                .find(|m| m.recipe == self.recipe()),
        };
        Ok(Some(
            selected
                .filter(|m| m.model_id == id && m.recipe == self.recipe())
                .ok_or_else(|| anyhow::anyhow!("selector did not return {id}"))?,
        ))
    }
}

// Kokoro's buffered default can be MP3, not just WAV. Use a decoder rather
// than checking container magic. Only allow local bytes, never URLs/playlists.
pub fn has_speech_samples(bytes: &[u8]) -> bool {
    use std::io::{Seek, Write};
    let mut input = tempfile::tempfile().unwrap();
    input.write_all(bytes).unwrap();
    input.rewind().unwrap();
    let decoded = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "pipe",
            "-format_whitelist",
            "mp3,wav",
            "-i",
            "pipe:0",
            "-map",
            "0:a:0",
            "-t",
            "10",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdin(input)
        .output()
        .expect("ffmpeg required for buffered Kokoro audio validation");
    decoded.status.success()
        && decoded
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .any(|s| *s != [0, 0])
}

#[test]
fn exact_fixture_or_no_dispatch() {
    use crate::lemonade::{CatalogModel, InstalledBackend};
    for f in [Speech::Flm, Speech::Tiny, Speech::Kokoro] {
        let label = if f == Speech::Kokoro {
            "tts"
        } else {
            "transcription"
        };
        let mut c = LemonadeServerCatalog {
            backends: vec![InstalledBackend {
                recipe: f.recipe().into(),
                backend: if f == Speech::Flm { "npu" } else { "cpu" }.into(),
                state: "installed".into(),
                ..Default::default()
            }],
            models: vec![CatalogModel {
                id: "other".into(),
                recipe: f.recipe().into(),
                labels: [label.into()].into(),
                downloaded: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(f.select(&c, None).unwrap().is_none());
        assert!(f.select(&c, Some("require")).is_err());
        let mut model = c.models[0].clone();
        model.id = f.id().into();
        model.downloaded = false;
        c.models.push(model);
        assert!(f.select(&c, None).unwrap().is_none());
        assert!(f.select(&c, Some("require")).is_err());
        c.models[1].downloaded = true;
        assert!(f.select(&c, Some("filtered")).is_err());
        assert_eq!(
            f.select(&c, Some("require")).unwrap().unwrap().model_id,
            f.id()
        );
    }
}
