//! SILK v3 decoding via the vendored pure-Rust `silkr-core` codec
//! (github.com/Oppenheymu/Silkr, MIT): Tencent `\x02#!SILK_V3` and standard
//! `#!SILK_V3` framing are auto-detected, output is s16le mono PCM. WeChat
//! voice is 24 kHz, so decode at `SampleRate::Hz24000`.
//!
//! Decoding failures are non-fatal everywhere: `.silk` bytes are still
//! served verbatim and `voice_item.text` (Tencent STT) remains the
//! transcript of record.

use silkr_core::{DecodeOptions, SampleRate};

/// Decoded audio: s16le mono PCM plus its metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedSilk {
    pub pcm: Vec<u8>,
    pub sample_rate: u32,
    pub duration_ms: u64,
}

/// WeChat voice sample rate (Tencent SILK v3 default).
pub const WECHAT_SAMPLE_RATE: u32 = 24_000;

/// Decode a WeChat `.silk` payload (header auto-detected: `\x02#!SILK_V3`
/// or `#!SILK_V3` + trailer).
pub fn decode(bytes: &[u8]) -> Result<DecodedSilk, String> {
    if bytes.is_empty() {
        return Err("silk decode: empty input".into());
    }
    let options = DecodeOptions {
        sample_rate: SampleRate::Hz24000,
        loss_concealment: true,
    };
    let pcm = silkr_core::decode_silk(bytes, options).map_err(|e| format!("silk decode: {e}"))?;
    let duration_ms =
        silkr_core::duration_ms(bytes).map_err(|e| format!("silk duration: {e}"))?;
    Ok(DecodedSilk {
        pcm,
        sample_rate: WECHAT_SAMPLE_RATE,
        duration_ms,
    })
}

/// Wrap s16le mono PCM in a minimal RIFF/WAVE container (16-bit PCM, one
/// channel). Pure header writing — no external crate.
pub fn wav(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let byte_rate = sample_rate * 2; // mono, 16-bit
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 20 ms of silence at 24 kHz, s16le mono.
    fn silence_20ms() -> Vec<u8> {
        vec![0u8; 960]
    }

    #[test]
    fn encode_then_decode_roundtrip() {
        use silkr_core::{BitRate, EncodeOptions};
        let pcm = silence_20ms();
        let silk = silkr_core::encode_silk(
            &pcm,
            EncodeOptions {
                sample_rate: SampleRate::Hz24000,
                bit_rate: BitRate::try_from(48_000).unwrap(),
                ..EncodeOptions::default()
            },
        )
        .expect("encode");
        // Tencent framing by default; decode auto-detects it.
        assert!(silk.starts_with(b"\x02#!SILK_V3"), "tencent header");
        let decoded = decode(&silk).expect("decode");
        assert_eq!(decoded.duration_ms, 20);
        assert_eq!(decoded.sample_rate, 24_000);
        assert_eq!(decoded.pcm.len(), 960, "one 20 ms frame of s16le mono");
    }

    #[test]
    fn standard_framing_also_decodes() {
        use silkr_core::{BitRate, EncodeOptions};
        let silk = silkr_core::encode_silk(
            &silence_20ms(),
            EncodeOptions {
                sample_rate: SampleRate::Hz24000,
                bit_rate: BitRate::try_from(48_000).unwrap(),
                tencent_header: false,
                ..EncodeOptions::default()
            },
        )
        .expect("encode");
        assert!(silk.starts_with(b"#!SILK_V3"));
        assert!(decode(&silk).is_ok());
    }

    #[test]
    fn garbage_and_empty_inputs_error() {
        assert!(decode(&[]).is_err());
        assert!(decode(b"not silk at all").is_err());
        assert!(decode(b"\x02#!SILK_V3").is_err(), "header without packets");
    }

    #[test]
    fn wav_header_is_well_formed() {
        let pcm = silence_20ms();
        let w = wav(&pcm, 24_000);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..12], b"WAVE");
        assert_eq!(&w[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize,
            w.len() - 8
        );
        assert_eq!(
            u32::from_le_bytes(w[40..44].try_into().unwrap()) as usize,
            pcm.len()
        );
        // fmt: PCM, mono, 24000 Hz, 48000 B/s, 2 B/block, 16 bit.
        assert_eq!(u16::from_le_bytes(w[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(w[22..24].try_into().unwrap()), 1);
        assert_eq!(
            u32::from_le_bytes(w[24..28].try_into().unwrap()),
            24_000
        );
        assert_eq!(u16::from_le_bytes(w[34..36].try_into().unwrap()), 16);
    }
}
