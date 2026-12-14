//! Packet assembly and channel buffering feedback.

// Derived from SKP_Silk_encode_frame_FIX.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::Error;
use crate::codec::{
    define::{FRAME_DURATION_MS, MAX_FRAME_LENGTH, MAX_PACKET_BYTES, frame_length},
    params::FrameTermination,
};
use crate::entropy::parameters::ParameterEncoder;

use super::{
    control::{EncoderControl, resample_error},
    state::EncoderState,
};

impl EncoderState {
    pub(super) fn encode_packet(
        &mut self,
        pcm: &[i16],
        control: &EncoderControl,
        payload: &mut [u8; MAX_PACKET_BYTES],
    ) -> Result<usize, Error> {
        control.detect_input_bandwidth(self, pcm);
        let api_frame = control.options.sample_rate.samples_per_frame();
        let internal_frame = frame_length(control.rate);
        let frames = pcm.len() / api_frame;
        let mut redundant_payload = [0; MAX_PACKET_BYTES];
        let mut main = ParameterEncoder::new(control.rate, payload);
        let mut redundant = control
            .lbrr_gain_increase
            .map(|_| ParameterEncoder::new(control.rate, &mut redundant_payload));
        let mut final_terminator = self.redundancy.terminator();
        let mut activity_q8 = 0;
        let mut previous_bytes = 0;

        for (index, input) in pcm.chunks_exact(api_frame).enumerate() {
            let mut resampled = [0; MAX_FRAME_LENGTH];
            let input = if let Some(resampler) = &mut self.resampler {
                let written = resampler
                    .process(input, &mut resampled)
                    .map_err(|_| resample_error())?;
                if written != internal_frame {
                    return Err(resample_error());
                }
                &resampled[..written]
            } else {
                input
            };
            let analysis = self.analyze_frame(input, control, index != 0);
            activity_q8 = analysis.activity_q8;
            let mut pulses = [0; MAX_FRAME_LENGTH];
            let pulses = &mut pulses[..internal_frame];
            let seed = self.frame_counter & 3;
            self.frame_counter = self.frame_counter.wrapping_add(1);
            let mut params = analysis.parameters(seed, self.voice_active);
            let last = index + 1 == frames;
            if let Some(coder) = &mut redundant {
                let fec_params = self.redundancy.encode_frame(
                    (&self.nsq, self.gain_index),
                    &analysis,
                    control,
                    params,
                    index != 0,
                    pulses,
                );
                params.seed = fec_params.seed;
                let terminator = if last {
                    FrameTermination::Last
                } else {
                    FrameTermination::More
                };
                if coder.encode_frame(&fec_params, pulses, terminator).is_err() {
                    redundant = None;
                }
            }

            params.seed = analysis.quantize(
                &mut self.nsq,
                control,
                analysis.quantizer(control, params.seed),
                pulses,
            );
            self.update_dtx(activity_q8);
            params.vad = self.voice_active;
            let terminator = if last {
                final_terminator
            } else {
                FrameTermination::More
            };
            let suffix_len = self.redundancy.suffix(terminator).len();
            let omitted = main
                .encode_frame_with_suffix(&params, pulses, terminator, suffix_len)
                .map_err(|_| range_error())?;
            let mut bytes = main.byte_length().map_err(|_| range_error())?;
            if last {
                if bytes > MAX_PACKET_BYTES {
                    return Err(Error::Codec {
                        operation: "encode packet",
                        status: -4,
                    });
                }
                if let Some(original_length) = omitted {
                    final_terminator = FrameTermination::Last;
                    bytes = original_length;
                } else {
                    bytes += suffix_len;
                }
            }
            let channel_ms = 8000 * (bytes as i32 - previous_bytes) / control.target_bps;
            self.buffered_ms =
                (self.buffered_ms + channel_ms - FRAME_DURATION_MS as i32).clamp(0, 100);
            previous_bytes = bytes as i32;
        }

        let written = main.finish().map_err(|_| range_error())?;
        let suffix = self.redundancy.suffix(final_terminator);
        let length = written + suffix.len();
        payload[written..length].copy_from_slice(suffix);
        let redundant_bytes = redundant.and_then(|coder| coder.finish().ok()).unwrap_or(0);
        self.redundancy
            .store(&redundant_payload[..redundant_bytes], activity_q8);
        Ok(if control.options.use_dtx && self.in_dtx {
            0
        } else {
            length
        })
    }
}

const fn range_error() -> Error {
    Error::Codec {
        operation: "encode packet",
        status: -9,
    }
}
