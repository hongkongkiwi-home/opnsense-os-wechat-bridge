//! Stateful packet encoding and SILK v3 container encoding.

// Derived from SKP_Silk_enc_API.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use alloc::vec::Vec;

use crate::Limits;
use crate::options::MAX_API_FRAME_LENGTH;
use crate::{EncodeOptions, Error, Header, MAX_FRAMES_PER_PACKET, MAX_PACKET_BYTES, Writer};

use super::{control::EncoderControl, state::EncoderState};

/// An SDK-compatible payload and the number of 20 ms frames it represents.
///
/// The frame count is retained even when DTX suppresses the entire payload.
/// Use [`Writer::write_encoded_packet`] to preserve that timing in a file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedPacket {
    payload: Vec<u8>,
    frame_count: usize,
}

impl EncodedPacket {
    /// Returns the raw SILK bytes, empty for a DTX-suppressed packet.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// Returns the packet size in 20 ms frames at the time of encoding.
    pub const fn frame_count(&self) -> usize {
        self.frame_count
    }

    /// Takes the raw SILK bytes, discarding timing information.
    pub fn into_payload(self) -> Vec<u8> {
        self.payload
    }
}

/// An independent fixed-point SILK v3 encoder implemented in Rust.
pub struct Encoder {
    options: EncodeOptions,
    frames_per_packet: usize,
    state: EncoderState,
}

impl Encoder {
    /// Creates an encoder for one 20 ms frame per packet.
    pub fn new(options: EncodeOptions) -> Self {
        Self {
            options,
            frames_per_packet: 1,
            state: EncoderState::default(),
        }
    }

    /// Creates an encoder for packets containing one to five 20 ms frames.
    pub fn with_packet_frames(
        options: EncodeOptions,
        frames_per_packet: usize,
    ) -> Result<Self, Error> {
        let mut encoder = Self::new(options);
        encoder.reconfigure(options, frames_per_packet)?;
        Ok(encoder)
    }

    /// Applies new options and a packet size of one to five frames to the next packet.
    ///
    /// Audio history is retained. The codec resets rate-dependent state when the
    /// internal bandwidth changes and clears packet redundancy on size changes.
    pub fn reconfigure(
        &mut self,
        options: EncodeOptions,
        frames_per_packet: usize,
    ) -> Result<(), Error> {
        if !(1..=MAX_FRAMES_PER_PACKET).contains(&frames_per_packet) {
            return Err(Error::InvalidOption("framesPerPacket"));
        }
        self.options = options;
        self.frames_per_packet = frames_per_packet;
        Ok(())
    }

    /// Returns the options used by this encoder.
    pub const fn options(&self) -> EncodeOptions {
        self.options
    }

    /// Clears the codec history and starts a new stream with the same options.
    pub fn reset(&mut self) {
        self.state = EncoderState::default();
    }

    /// Encodes exactly one packet of signed 16-bit mono PCM into a SILK payload.
    /// If LBRR would exceed packet capacity, the encoder omits it and writes a
    /// matching final symbol.
    ///
    /// The input length must equal the sample rate's 20 ms frame size times the
    /// configured packet frame count. An empty result denotes DTX suppression.
    /// A codec failure clears the history so another stream can start.
    ///
    /// The raw bytes cannot convey the duration of a suppressed packet.
    /// [`Writer::push`] treats an empty slice as one frame. For multi-frame
    /// DTX, use [`Self::encode_packet_with_info`] and [`Writer::write_encoded_packet`].
    pub fn encode_packet(&mut self, pcm: &[i16]) -> Result<Vec<u8>, Error> {
        self.encode_packet_with_info(pcm)
            .map(EncodedPacket::into_payload)
    }

    /// Encodes one complete packet as in [`Self::encode_packet`], retaining
    /// its original frame count across DTX suppression and later reconfiguration.
    /// Zero-pad a partial final packet to the configured sample count before calling.
    pub fn encode_packet_with_info(&mut self, pcm: &[i16]) -> Result<EncodedPacket, Error> {
        let mut payload = [0; MAX_PACKET_BYTES];
        let written = self.encode_into(pcm, &mut payload)?;
        Ok(EncodedPacket {
            payload: payload[..written].to_vec(),
            frame_count: self.frames_per_packet,
        })
    }

    fn encode_into(
        &mut self,
        pcm: &[i16],
        payload: &mut [u8; MAX_PACKET_BYTES],
    ) -> Result<usize, Error> {
        if pcm.len() != self.options.sample_rate.samples_per_frame() * self.frames_per_packet {
            return Err(Error::InvalidOption("packetSampleCount"));
        }
        let result = EncoderControl::prepare(&mut self.state, self.options, self.frames_per_packet)
            .and_then(|control| self.state.encode_packet(pcm, &control, payload));
        if result.is_err() {
            self.reset();
        }
        result
    }
}

/// Encodes signed 16-bit little-endian mono PCM into a SILK v3 file.
///
/// Uses one 20 ms frame per packet and zero-pads the last partial frame.
/// A DTX-suppressed frame is written as a zero-length packet to preserve timing.
pub fn encode_silk(pcm: &[u8], options: EncodeOptions) -> Result<Vec<u8>, Error> {
    encode_silk_with_limits(pcm, options, Limits::default())
}

/// Like [`encode_silk`], with inclusive input, output and duration limits.
pub fn encode_silk_with_limits(
    pcm: &[u8],
    options: EncodeOptions,
    limits: Limits,
) -> Result<Vec<u8>, Error> {
    encode_silk_controlled(pcm, options, limits, || false)
}

/// Checks for cancellation before each frame. Errors discard all output.
pub fn encode_silk_controlled(
    pcm: &[u8],
    options: EncodeOptions,
    limits: Limits,
    mut cancelled: impl FnMut() -> bool,
) -> Result<Vec<u8>, Error> {
    limits.check_input(pcm.len())?;
    if pcm.is_empty() {
        return Err(Error::EmptyPcm);
    }
    if !pcm.len().is_multiple_of(2) {
        return Err(Error::IncompleteSample);
    }

    let header = if options.tencent_header {
        Header::Tencent
    } else {
        Header::Standard
    };
    let frame_samples = options.sample_rate.samples_per_frame();
    let frames = pcm.len().div_ceil(2 * frame_samples);
    limits.check_frames(frames)?;
    // Account for every length field and the trailer before doing codec work.
    let framing = header.bytes().len() + if header == Header::Standard { 2 } else { 0 };
    let mut total = frames
        .checked_mul(2)
        .and_then(|n| n.checked_add(framing))
        .ok_or(Error::AllocationFailed)?;
    limits.check_output(total)?;
    let mut writer = Writer::new(header);
    let mut encoder = Encoder::new(options);
    let mut payload = [0; MAX_PACKET_BYTES];
    let mut samples = [0; MAX_API_FRAME_LENGTH];
    let samples = &mut samples[..frame_samples];
    for frame in pcm.chunks(2 * frame_samples) {
        if cancelled() {
            return Err(Error::Aborted);
        }
        let bytes = frame.as_chunks::<2>().0;
        for (sample, bytes) in samples.iter_mut().zip(bytes) {
            *sample = i16::from_le_bytes(*bytes);
        }
        samples[bytes.len()..].fill(0);
        let written = encoder.encode_into(samples, &mut payload)?;
        total = total.checked_add(written).ok_or(Error::AllocationFailed)?;
        limits.check_output(total)?;
        writer.push(&payload[..written])?;
    }
    writer.try_finish()
}
