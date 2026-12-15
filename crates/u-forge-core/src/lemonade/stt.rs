//! Fail-fast speech-to-text via Whisper on Lemonade Server.

use std::sync::Arc;

use anyhow::{Context, Result};
use async_openai::types::InputSource;
use async_openai::types::audio::{
    AudioInput, AudioResponseFormat, CreateTranscriptionRequest, CreateTranscriptionRequestArgs,
};
use async_openai::{Client, config::OpenAIConfig};
use serde::{Deserialize, Serialize};

use async_trait::async_trait;

use crate::ai::transcription::TranscriptionProvider;

use super::client::{LemonadeConnection, make_lemonade_openai_client_for};
use super::serving_admission::transport::ServiceSession;
use crate::queue::{CancellationToken, InferenceError};
use futures::FutureExt;

/// Transcription result returned by the Whisper endpoint.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TranscriptionResult {
    /// The transcribed text.
    pub text: String,
}

/// Speech-to-text via `Whisper-Large-v3-Turbo` running on GPU.
///
/// Calls to [`LemonadeSttProvider::transcribe`] will return an error immediately
/// if LLM inference is currently active — STT must never queue behind slow inference.
#[derive(Debug, Clone)]
pub struct LemonadeSttProvider {
    client: Client<OpenAIConfig>,
    connection: Arc<LemonadeConnection>,
    pub(super) selection: Option<super::stt::SpeechSelection>,
    /// The model id sent to the API (e.g. `"Whisper-Large-v3-Turbo"`).
    pub model: String,
}

impl LemonadeSttProvider {
    /// Construct with an explicit base URL and model ID.
    pub fn new(base_url: &str, model: &str) -> Self {
        Self::from_connection(
            super::client::LemonadeHttpClient::new(base_url)
                .connection()
                .clone(),
            model,
        )
    }

    pub fn from_connection(connection: Arc<LemonadeConnection>, model: &str) -> Self {
        Self {
            client: make_lemonade_openai_client_for(&connection),
            connection,
            selection: None,
            model: model.to_string(),
        }
    }

    /// Transcribe `audio_data` to text.
    ///
    /// `audio_data` should be a valid audio file (WAV, MP3, OGG, FLAC, …).
    /// `filename` is the name hint sent to the server (e.g. `"recording.wav"`).
    ///
    /// Returns typed `FabricBusy` at provider entry if service admission would wait.
    pub async fn transcribe(
        &self,
        audio_data: Vec<u8>,
        filename: &str,
    ) -> Result<TranscriptionResult> {
        let start = std::time::Instant::now();

        let req = build_transcription_request(&self.model, audio_data, filename)?;

        // Use create_raw() because Lemonade's transcription response omits the
        // `usage` field that async-openai's typed `CreateTranscriptionResponseJson`
        // requires.  We parse only the `text` field we actually need.
        let client = self.client.clone();
        let text = speech_request(
            &self.connection,
            &self.model,
            self.selection.as_ref(),
            super::Capability::Transcription,
            true,
            async move {
                let raw = client
                    .audio()
                    .transcription()
                    .create_raw(req)
                    .await
                    .context("STT HTTP request failed")?;
                serde_json::from_slice::<serde_json::Value>(&raw)
                    .ok()
                    .and_then(|v| v["text"].as_str().map(str::to_string))
                    .ok_or_else(|| anyhow::anyhow!("STT response missing 'text' field"))
            },
        )
        .await?;

        tracing::debug!(
            model        = %self.model,
            text_len     = text.len(),
            duration_ms  = start.elapsed().as_millis(),
            "STT transcription complete"
        );

        Ok(TranscriptionResult { text })
    }
}

/// Preserve only the factory binding. Checkpoints can be absolute paths;
/// neither those nor selection diagnostics belong in provider debug output.
#[derive(Clone)]
pub(super) struct SpeechSelection {
    model_id: String,
    recipe: String,
    checkpoint: String,
}

impl From<&super::SelectedModel> for SpeechSelection {
    fn from(model: &super::SelectedModel) -> Self {
        Self {
            model_id: model.model_id.clone(),
            recipe: model.recipe.clone(),
            checkpoint: model.checkpoint.clone(),
        }
    }
}

impl std::fmt::Debug for SpeechSelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeechSelection").finish_non_exhaustive()
    }
}

/// One complete speech response, never headers or a still-live body.
pub(super) async fn speech_request<T: Send + 'static>(
    connection: &Arc<LemonadeConnection>,
    model: &str,
    selected: Option<&SpeechSelection>,
    operation: super::Capability,
    fail_fast: bool,
    request: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let serving = connection.serving_admission();
    let token = CancellationToken::new();
    let admission = serving.owner().admit_exclusive(serving.claim(), &token);
    let attempt = if fail_fast {
        admission
            .now_or_never()
            .ok_or(InferenceError::FabricBusy)??
    } else {
        admission.await?
    };
    let client = super::client::LemonadeHttpClient::from_connection(connection.clone());
    if selected.is_some_and(|s| s.model_id != model) {
        return Err(InferenceError::CapabilityUnavailable {
            capability: "selected speech model",
        }
        .into());
    }
    let recipe = selected.map_or("", |s| s.recipe.as_str());
    let checkpoint = selected
        .map(|s| s.checkpoint.as_str())
        .filter(|id| !id.is_empty());
    super::load::local_model(&client, model, operation, recipe, checkpoint).await?;
    Ok(ServiceSession::new(attempt)
        .request(&token, &client, |_| request)
        .await?)
}

fn build_transcription_request(
    model: &str,
    audio_data: Vec<u8>,
    filename: &str,
) -> Result<CreateTranscriptionRequest> {
    let audio_input = AudioInput {
        source: InputSource::VecU8 {
            filename: filename.to_string(),
            vec: audio_data,
        },
    };

    CreateTranscriptionRequestArgs::default()
        .model(model)
        .file(audio_input)
        .response_format(AudioResponseFormat::Json)
        .build()
        .context("Failed to build transcription request")
}

#[async_trait]
impl TranscriptionProvider for LemonadeSttProvider {
    /// Delegates to the inherent [`transcribe`](Self::transcribe) method and
    /// maps the result to a plain `String`.
    async fn transcribe(&self, audio_bytes: Vec<u8>, filename: &str) -> anyhow::Result<String> {
        // Inherent `transcribe` has priority over this trait method.
        self.transcribe(audio_bytes, filename).await.map(|r| r.text)
    }

    fn model_name(&self) -> &str {
        &self.model
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gpu_stt_rejects_another_connections_active_claim_without_waiting() {
        let _serial = super::super::serving_admission::SHARED_OWNER_TEST
            .lock()
            .await;
        let owner = LemonadeConnection::external("http://127.0.0.1:17001")
            .unwrap()
            .serving_admission();
        let _busy = owner
            .owner()
            .admit_exclusive(owner.claim(), &CancellationToken::new())
            .await
            .unwrap();
        let provider = LemonadeSttProvider::new("http://127.0.0.1:17002", "whisper");
        let error = provider
            .transcribe(vec![1], "test.wav")
            .now_or_never()
            .expect("STT must not queue behind other inference")
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<InferenceError>(),
            Some(InferenceError::FabricBusy)
        ));
        assert_eq!(owner.owner().pending_count(), 0);
    }

    #[test]
    fn transcription_request_explicitly_asks_for_json() {
        let request = build_transcription_request("whisper", vec![1, 2, 3], "clip.wav").unwrap();
        assert_eq!(request.response_format, Some(AudioResponseFormat::Json));
    }
}
