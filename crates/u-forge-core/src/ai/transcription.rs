//! Audio-to-text transcription trait and MIME helper.
//!
//! The [`TranscriptionProvider`] trait and [`mime_for_filename`] utility live
//! here and are dependency-free.  The [`LemonadeTranscriptionProvider`]
//! implementation lives in [`crate::lemonade::transcription`] and is
//! re-exported below.

use anyhow::Result;
use async_trait::async_trait;

// ── Re-exports ────────────────────────────────────────────────────────────────
pub use crate::lemonade::transcription::LemonadeTranscriptionProvider;

// ── TranscriptionProvider trait ───────────────────────────────────────────────

/// Core trait for all audio-to-text transcription backends.
///
/// Implementations must be `Send + Sync` so they can be shared across async
/// tasks and placed behind an `Arc`.
///
/// # MIME inference
///
/// The `filename` parameter is used as a hint to determine the audio MIME type
/// for the multipart upload.  Recognised extensions:
///
/// | Extension | MIME type    |
/// |-----------|--------------|
/// | `.mp3`    | `audio/mpeg` |
/// | `.ogg`    | `audio/ogg`  |
/// | anything  | `audio/wav`  |
#[async_trait]
pub trait TranscriptionProvider: Send + Sync {
    /// Transcribe raw audio bytes to text.
    ///
    /// `audio_bytes` — contents of a valid audio file (WAV, MP3, OGG, …).
    /// `filename`    — sent as the multipart filename hint (e.g. `"session.wav"`).
    ///
    /// Returns the transcribed text trimmed of leading/trailing whitespace.
    async fn transcribe(&self, audio_bytes: Vec<u8>, filename: &str) -> Result<String>;

    /// The model name this provider is configured to use.
    fn model_name(&self) -> &str;
}

// ── MIME helper (public for reuse in lemonade modules) ───────────────────────

/// Infer the audio MIME type from a filename extension via [`mime_guess`].
///
/// Falls back to `"audio/wav"` when the extension is unrecognised.
pub fn mime_for_filename(filename: &str) -> String {
    mime_guess::from_path(filename)
        .first()
        .map(|m| m.to_string())
        .unwrap_or_else(|| "audio/wav".to_string())
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    // ── WAV helper ────────────────────────────────────────────────────────────

    /// Build a minimal valid PCM WAV file containing silence.
    ///
    /// Parameters: mono, 16-bit, 16 kHz.  `duration_secs` controls length.
    /// No external dependencies — pure byte construction following the RIFF spec.
    pub(crate) fn make_silence_wav(duration_secs: f32) -> Vec<u8> {
        let sample_rate: u32 = 16_000;
        let num_channels: u16 = 1;
        let bits_per_sample: u16 = 16;
        let num_samples = (sample_rate as f32 * duration_secs) as u32;
        let data_size = num_samples * (bits_per_sample as u32 / 8) * num_channels as u32;
        // RIFF chunk size = 4 (WAVE) + 8 (fmt hdr) + 16 (fmt body) + 8 (data hdr) + data
        let riff_size: u32 = 4 + 8 + 16 + 8 + data_size;

        let mut buf: Vec<u8> = Vec::with_capacity((8 + riff_size) as usize);

        // RIFF header
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");

        // fmt sub-chunk
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes()); // sub-chunk size (PCM)
        buf.extend_from_slice(&1u16.to_le_bytes()); // audio format = PCM
        buf.extend_from_slice(&num_channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        let byte_rate: u32 = sample_rate * num_channels as u32 * bits_per_sample as u32 / 8;
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        let block_align: u16 = num_channels * bits_per_sample / 8;
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits_per_sample.to_le_bytes());

        // data sub-chunk
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_size.to_le_bytes());
        buf.extend(std::iter::repeat_n(0u8, data_size as usize));

        buf
    }

    #[test]
    fn unknown_audio_extension_falls_back_to_wav() {
        assert_eq!(mime_for_filename("unknown.zzz"), "audio/wav");
    }
}
