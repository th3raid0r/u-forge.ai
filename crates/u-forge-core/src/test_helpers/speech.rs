//! Exact registrations shared by the owned runner and read-only live tests.
use super::LemonadeServerCatalog;
use anyhow::{Result, ensure};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speech {
    Flm,
    Tiny,
    Kokoro,
}

impl Speech {
    pub fn id(self) -> &'static str {
        match self {
            Self::Flm => "whisper-v3-turbo-FLM",
            Self::Tiny => "Whisper-Tiny",
            Self::Kokoro => "kokoro-v1",
        }
    }

    pub fn recipe(self) -> &'static str {
        match self {
            Self::Flm => "flm",
            Self::Tiny => "whispercpp",
            Self::Kokoro => "kokoro",
        }
    }

    pub fn policy_key(self) -> &'static str {
        match self {
            Self::Flm => "UFORGE_TEST_FLM_SPEECH",
            Self::Tiny => "UFORGE_TEST_WHISPERCPP_SPEECH",
            Self::Kokoro => "UFORGE_TEST_KOKORO_SPEECH",
        }
    }

    /// None means unsupported, not missing weights.
    pub fn inventory(self, catalog: &LemonadeServerCatalog) -> Result<Option<bool>> {
        let id = self.id();
        ensure!(
            catalog.diagnostics.system_info.is_none(),
            "{id}: system-info unavailable"
        );
        if !catalog.backends.iter().any(|b| {
            b.recipe == self.recipe()
                && b.lifecycle_state().is_ready()
                && match self {
                    Self::Flm => b.backend == "npu",
                    Self::Kokoro => b.backend == "cpu",
                    Self::Tiny => matches!(
                        b.backend.as_str(),
                        "cpu" | "vulkan" | "rocm" | "npu" | "metal"
                    ),
                }
        }) {
            eprintln!("SKIP {id}: no ready compatible {} backend", self.recipe());
            return Ok(None);
        }
        let model = catalog.models.iter().find(|m| m.id == id).ok_or_else(|| {
            anyhow::anyhow!(
                "ready {} backend missing required {id} registration",
                self.recipe()
            )
        })?;
        ensure!(
            model.recipe == self.recipe()
                && !model.labels.contains("chat")
                && match self {
                    Self::Kokoro => model.labels.contains("tts"),
                    _ =>
                        model.supports_transcription()
                            && !model.labels.contains("chat-transcription"),
                },
            "{id}: incompatible speech registration"
        );
        eprintln!(
            "{id}: downloaded={}, loaded={}",
            model.downloaded,
            catalog.is_model_loaded(id)
        );
        Ok(Some(model.downloaded))
    }
}
