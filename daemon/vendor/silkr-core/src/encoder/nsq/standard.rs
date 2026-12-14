//! Standard noise shaping quantization, with one decision per sample
//! (`SKP_Silk_NSQ`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{
    FrameControl, NsqState, long_term_prediction, short_term_prediction,
    state::{Feedback, LPC_HISTORY_LENGTH, LtpScratch, Subframe, scale_short_term},
};
use crate::codec::define::{MAX_FRAME_LENGTH, MAX_SUBFRAME_LENGTH, NB_SUBFR};
use crate::dsp::filter::scale_to_pcm;
use crate::fixed::{add32, lshift32, rand32, rshift_round32, smlawb, smulbb, sub32};

impl NsqState {
    /// Quantizes one frame of prefiltered PCM and retains reconstructed speech.
    pub(crate) fn nsq(&mut self, input: &[i16], pulses: &mut [i8], control: &FrameControl<'_>) {
        let frame = input.len();
        let subframe = frame / NB_SUBFR;
        debug_assert!(frame > 0 && frame <= MAX_FRAME_LENGTH && frame.is_multiple_of(NB_SUBFR));
        assert_eq!(pulses.len(), frame);

        let mut scratch = LtpScratch::default();
        let mut scaled = [0; MAX_SUBFRAME_LENGTH];
        let scaled = &mut scaled[..subframe];
        self.seed = control.seed;
        self.begin_frame(frame);
        for (index, (input, pulses)) in input
            .chunks_exact(subframe)
            .zip(pulses.chunks_exact_mut(subframe))
            .enumerate()
        {
            let start = index * subframe;
            let controls = control.subframe(index, self.previous_lag);
            self.rewhiten(&mut scratch, frame, start, &controls);
            let ltp_scale = (index == 0).then_some(control.ltp_scale_q14);
            if let Some(gain_q16) =
                self.scale_subframe(&mut scratch, &controls, ltp_scale, input, scaled)
            {
                scale_short_term(
                    &mut self.lpc_q14,
                    &mut self.ar_q14,
                    &mut self.lf_ar_q12,
                    gain_q16,
                );
            }
            self.noise_shape_quantizer(&mut scratch, scaled, pulses, frame + start, &controls);
        }
        self.finish_frame(frame, control.pitch_lags[NB_SUBFR - 1]);
    }

    fn noise_shape_quantizer(
        &mut self,
        scratch: &mut LtpScratch,
        input_q10: &[i32],
        pulses: &mut [i8],
        output_start: usize,
        control: &Subframe<'_>,
    ) {
        let half_lambda = control.lambda_q10 >> 1;
        let threshold1 = sub32(-1536, half_lambda);
        let threshold2 = add32(
            sub32(-512, half_lambda),
            smulbb(control.offset_q10, control.lambda_q10) >> 10,
        );
        let threshold3 = add32(512, half_lambda);
        for (index, (&input, pulse)) in input_q10.iter().zip(pulses).enumerate() {
            self.seed = rand32(self.seed);
            let dither = self.seed >> 31;
            let lpc_index = LPC_HISTORY_LENGTH + index;
            let lpc_q10 = short_term_prediction(&self.lpc_q14[..lpc_index], control.prediction_q12);
            let ltp_q14 = if control.voiced {
                long_term_prediction(
                    &scratch.prediction_q16,
                    self.ltp_index,
                    control.pitch_lag,
                    control.ltp_q14,
                )
            } else {
                0
            };
            let feedback = self.noise_shape_feedback_loop(lpc_index, control);
            let harmonic = control.harmonic_feedback(&self.ltp_shaping_q10, self.shaping_index);
            let residual = feedback.residual(input, lpc_q10, ltp_q14, harmonic);
            let residual = sub32(sub32(residual ^ dither, dither), control.offset_q10);
            let residual = residual.clamp(-64 << 10, 64 << 10);

            let quantized = if residual < threshold2 {
                if residual < threshold1 {
                    rshift_round32(add32(residual, half_lambda), 10)
                } else {
                    -1
                }
            } else if residual > threshold3 {
                rshift_round32(sub32(residual, half_lambda), 10)
            } else {
                0
            };
            *pulse = quantized as i8;

            let excitation = add32(lshift32(quantized, 10), control.offset_q10);
            let excitation = sub32(excitation ^ dither, dither);
            let lpc_excitation = add32(excitation, rshift_round32(ltp_q14, 4));
            let reconstructed = add32(lpc_excitation, lpc_q10);
            self.reconstructed[output_start + index] =
                scale_to_pcm(reconstructed, control.gain_q16);
            self.lpc_q14[lpc_index] = lshift32(reconstructed, 4);
            let lf_ar_q10 = sub32(reconstructed, feedback.ar_q10);
            self.lf_ar_q12 = lshift32(lf_ar_q10, 2);
            self.ltp_shaping_q10[self.shaping_index] = sub32(lf_ar_q10, feedback.lf_q10);
            scratch.prediction_q16[self.ltp_index] = lshift32(lpc_excitation, 6);
            self.shaping_index += 1;
            self.ltp_index += 1;
            self.seed = add32(self.seed, i32::from(*pulse));
        }
        let length = input_q10.len();
        self.lpc_q14
            .copy_within(length..length + LPC_HISTORY_LENGTH, 0);
    }

    fn noise_shape_feedback_loop(&mut self, lpc_index: usize, control: &Subframe<'_>) -> Feedback {
        let mut previous = self.lpc_q14[lpc_index - 1];
        let mut ar_q11 = 0;
        for (delay, &coefficient) in self.ar_q14.iter_mut().zip(control.ar_q13) {
            ar_q11 = smlawb(ar_q11, previous, i32::from(coefficient));
            previous = core::mem::replace(delay, previous);
        }
        control.feedback(
            ar_q11,
            self.lf_ar_q12,
            self.ltp_shaping_q10[self.shaping_index - 1],
        )
    }
}
