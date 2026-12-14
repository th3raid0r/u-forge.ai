//! Text-to-speech via kokoro-v1 running on CPU.

use std::sync::Arc;

use anyhow::{Context, Result};
use async_openai::types::audio::{CreateSpeechRequestArgs, SpeechModel, Voice};
use async_openai::{Client, config::OpenAIConfig};
use serde::{Deserialize, Serialize};

use super::client::{LemonadeConnection, make_lemonade_openai_client_for};

/// Built-in voices supported by kokoro-v1.
///
/// Pass [`KokoroVoice::Custom`] to use any voice string the server accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum KokoroVoice {
    /// American English female (default, high quality).
    #[default]
    AfSky,
    /// American English female, warmer tone.
    AfHeart,
    /// American English male.
    AmAdam,
    /// British English male.
    BmGeorge,
    /// British English female.
    BfEmma,
    /// Arbitrary voice identifier forwarded verbatim to the API.
    Custom(String),
}

impl KokoroVoice {
    /// The voice identifier string expected by the Lemonade / kokoro API.
    pub fn as_str(&self) -> &str {
        match self {
            KokoroVoice::AfSky => "af_sky",
            KokoroVoice::AfHeart => "af_heart",
            KokoroVoice::AmAdam => "am_adam",
            KokoroVoice::BmGeorge => "bm_george",
            KokoroVoice::BfEmma => "bf_emma",
            KokoroVoice::Custom(v) => v.as_str(),
        }
    }

    fn to_oa_voice(&self) -> Voice {
        Voice::Other(self.as_str().to_string())
    }
}

impl std::fmt::Display for KokoroVoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Text-to-speech via kokoro-v1 running on CPU.
///
/// Calls `POST /api/v1/audio/speech` and returns the raw audio bytes.
/// The response content type is typically `audio/wav`, but inspect the
/// `Content-Type` header of the raw HTTP response if you need to be certain.
#[derive(Debug, Clone)]
pub struct LemonadeTtsProvider {
    client: Client<OpenAIConfig>,
    connection: Arc<LemonadeConnection>,
    pub(super) selection: Option<super::stt::SpeechSelection>,
    /// The model id sent to the API (e.g. `"kokoro-v1"`).
    pub model: String,
    /// Voice used when none is specified at call time.
    pub default_voice: KokoroVoice,
}

impl LemonadeTtsProvider {
    /// Construct with an explicit base URL and model id.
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
            default_voice: KokoroVoice::default(),
        }
    }

    /// Override the default voice.
    pub fn with_voice(mut self, voice: KokoroVoice) -> Self {
        self.default_voice = voice;
        self
    }

    /// Synthesize `text` into audio.
    ///
    /// `voice` overrides `self.default_voice` for this call only.
    /// Returns raw audio bytes (typically WAV).
    pub async fn synthesize(&self, text: &str, voice: Option<&KokoroVoice>) -> Result<Vec<u8>> {
        let effective_voice = voice.unwrap_or(&self.default_voice);
        let start = std::time::Instant::now();

        let req = CreateSpeechRequestArgs::default()
            .model(SpeechModel::Other(self.model.clone()))
            .input(text)
            .voice(effective_voice.to_oa_voice())
            .build()
            .context("Failed to build TTS request")?;

        let client = self.client.clone();
        let bytes = super::stt::speech_request(
            &self.connection,
            &self.model,
            self.selection.as_ref(),
            super::Capability::TextToSpeech,
            false,
            async move {
                let response = client
                    .audio()
                    .speech()
                    .create(req)
                    .await
                    .context("TTS HTTP request failed")?;
                anyhow::ensure!(!response.bytes.is_empty(), "TTS returned no audio");
                Ok(response.bytes.to_vec())
            },
        )
        .await?;

        tracing::debug!(
            model        = %self.model,
            voice        = %effective_voice,
            input_chars  = text.len(),
            output_bytes = bytes.len(),
            duration_ms  = start.elapsed().as_millis(),
            "TTS synthesis complete"
        );

        Ok(bytes)
    }

    /// Synthesize using `self.default_voice`.
    pub async fn synthesize_default(&self, text: &str) -> Result<Vec<u8>> {
        let voice = self.default_voice.clone();
        self.synthesize(text, Some(&voice)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::require_integration_url;

    #[test]
    fn test_kokoro_voice_as_str() {
        assert_eq!(KokoroVoice::AfSky.as_str(), "af_sky");
        assert_eq!(KokoroVoice::AfHeart.as_str(), "af_heart");
        assert_eq!(KokoroVoice::AmAdam.as_str(), "am_adam");
        assert_eq!(KokoroVoice::BmGeorge.as_str(), "bm_george");
        assert_eq!(KokoroVoice::BfEmma.as_str(), "bf_emma");
        assert_eq!(
            KokoroVoice::Custom("af_custom".into()).as_str(),
            "af_custom"
        );
    }

    #[test]
    fn test_kokoro_voice_default() {
        assert_eq!(KokoroVoice::default(), KokoroVoice::AfSky);
    }

    use crate::test_helpers::{live_speech::has_speech_samples, speech::Speech};

    #[test]
    fn buffered_audio_requires_decoded_samples() {
        let mut wav = crate::ai::transcription::tests::make_silence_wav(0.25);
        assert!(!has_speech_samples(br#"{"error":"not audio"}"#));
        assert!(!has_speech_samples(&wav));
        *wav.last_mut().unwrap() = 64;
        assert!(has_speech_samples(&wav));
    }

    // ── Integration: TTS (requires Lemonade Server) ────────────────────────────

    #[tokio::test]
    async fn test_tts_returns_audio_bytes() {
        let url = require_integration_url!();
        let Some((_, tts_sel)) = Speech::Kokoro.live(&url).await else {
            return;
        };
        let tts = LemonadeTtsProvider::new(&url, &tts_sel.model_id);

        let audio = tts.synthesize_default("Hello, adventurer!").await.unwrap();
        assert!(
            has_speech_samples(&audio),
            "Kokoro returned no decodable speech samples"
        );
        eprintln!("kokoro-v1: direct synthesis decoded");
    }
}
