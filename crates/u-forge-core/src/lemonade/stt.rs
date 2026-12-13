//! GPU-managed speech-to-text via Whisper on Lemonade Server.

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
use super::gpu_manager::GpuResourceManager;
use super::serving_admission::transport::{ServiceSession, WireOutcome};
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
/// Uses a shared [`GpuResourceManager`] to enforce the GPU sharing policy.
/// Calls to [`LemonadeSttProvider::transcribe`] will return an error immediately
/// if LLM inference is currently active — STT must never queue behind slow inference.
#[derive(Debug, Clone)]
pub struct LemonadeSttProvider {
    client: Client<OpenAIConfig>,
    connection: Arc<LemonadeConnection>,
    /// The model id sent to the API (e.g. `"Whisper-Large-v3-Turbo"`).
    pub model: String,
    /// Shared GPU resource manager — also held by [`LemonadeChatProvider`](super::LemonadeChatProvider).
    pub gpu: Arc<GpuResourceManager>,
}

impl LemonadeSttProvider {
    /// Construct with an explicit base URL, model id, and GPU manager.
    pub fn new(base_url: &str, model: &str, gpu: Arc<GpuResourceManager>) -> Self {
        Self::from_connection(
            super::client::LemonadeHttpClient::new(base_url)
                .connection()
                .clone(),
            model,
            gpu,
        )
    }

    pub fn from_connection(
        connection: Arc<LemonadeConnection>,
        model: &str,
        gpu: Arc<GpuResourceManager>,
    ) -> Self {
        Self {
            client: make_lemonade_openai_client_for(&connection),
            connection,
            model: model.to_string(),
            gpu,
        }
    }

    /// Transcribe `audio_data` to text.
    ///
    /// `audio_data` should be a valid audio file (WAV, MP3, OGG, FLAC, …).
    /// `filename` is the name hint sent to the server (e.g. `"recording.wav"`).
    ///
    /// # GPU Policy
    /// Returns `Err` immediately if LLM inference is currently occupying the GPU.
    /// The caller should surface this to the user as a "GPU busy" message and retry.
    pub async fn transcribe(
        &self,
        audio_data: Vec<u8>,
        filename: &str,
    ) -> Result<TranscriptionResult> {
        // Enforce GPU policy — STT is latency-sensitive, never queue.
        let _guard = self.gpu.begin_stt()?;

        let start = std::time::Instant::now();

        let req = build_transcription_request(&self.model, audio_data, filename)?;

        // Use create_raw() because Lemonade's transcription response omits the
        // `usage` field that async-openai's typed `CreateTranscriptionResponseJson`
        // requires.  We parse only the `text` field we actually need.
        let client = self.client.clone();
        let text = speech_request(&self.connection, true, async move {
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
        })
        .await?;

        tracing::debug!(
            model        = %self.model,
            text_len     = text.len(),
            duration_ms  = start.elapsed().as_millis(),
            "STT transcription complete"
        );

        Ok(TranscriptionResult { text })
        // _guard is dropped here → GPU released, queued LLM requests are woken.
    }
}

/// One complete speech response, never headers or a still-live body.
pub(super) async fn speech_request<T: Send + 'static>(
    connection: &LemonadeConnection,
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
    Ok(ServiceSession::new(attempt)
        .exchange(&token, |_| async move {
            match request.await {
                Ok(response) => WireOutcome::TrustedCompletion(Ok(response)),
                Err(error) => WireOutcome::Uncertain(InferenceError::provider(error)),
            }
        })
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
        let provider = LemonadeSttProvider::new(
            "http://127.0.0.1:17002",
            "whisper",
            GpuResourceManager::new(),
        );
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
