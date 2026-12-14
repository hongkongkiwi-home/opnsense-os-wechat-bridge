//! History, subframe controls, and feedback arithmetic shared by NSQ variants.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{
    define::{
        LPC_COEFFICIENT_SETS, LTP_HISTORY_LENGTH, LTP_ORDER, MAX_FRAME_LENGTH, MAX_LPC_ORDER,
        MAX_SUBFRAME_LENGTH, NB_SUBFR, UNITY_Q16,
    },
    params::SignalType,
};
use crate::dsp::{
    filter::ma_prediction,
    math::{divide_q, inverse_q},
};
use crate::fixed::{add32, lshift32, smlawb, smlawt, smulbb, smulwb, smulww, sub32};
use crate::tables::rate_control::QUANTIZATION_OFFSETS_Q10;

pub(super) const DECISION_DELAY: usize = 32;
pub(super) const LPC_HISTORY_LENGTH: usize = if MAX_LPC_ORDER > DECISION_DELAY {
    MAX_LPC_ORDER
} else {
    DECISION_DELAY
};
pub(super) const LPC_BUFFER_LENGTH: usize = LPC_HISTORY_LENGTH + MAX_SUBFRAME_LENGTH;
const HARMONIC_FIR_TAPS: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NsqState {
    pub(crate) reconstructed: [i16; LTP_HISTORY_LENGTH],
    pub(crate) ltp_shaping_q10: [i32; LTP_HISTORY_LENGTH],
    pub(crate) lpc_q14: [i32; LPC_BUFFER_LENGTH],
    pub(crate) ar_q14: [i32; MAX_LPC_ORDER],
    pub(crate) lf_ar_q12: i32,
    pub(crate) previous_lag: usize,
    pub(crate) ltp_index: usize,
    pub(crate) shaping_index: usize,
    pub(crate) seed: i32,
    pub(crate) previous_inverse_gain_q16: i32,
    pub(crate) rewhitened: bool,
}

impl Default for NsqState {
    fn default() -> Self {
        Self {
            reconstructed: [0; LTP_HISTORY_LENGTH],
            ltp_shaping_q10: [0; LTP_HISTORY_LENGTH],
            lpc_q14: [0; LPC_BUFFER_LENGTH],
            ar_q14: [0; MAX_LPC_ORDER],
            lf_ar_q12: 0,
            previous_lag: 0,
            ltp_index: 0,
            shaping_index: 0,
            seed: 0,
            previous_inverse_gain_q16: UNITY_Q16,
            rewhitened: false,
        }
    }
}

pub(crate) struct FrameControl<'a> {
    pub(crate) signal: SignalType,
    pub(crate) seed: i32,
    pub(crate) quant_offset: bool,
    pub(crate) nlsf_interp_q2: usize,
    pub(crate) pitch_lags: [usize; NB_SUBFR],
    pub(crate) prediction_order: usize,
    pub(crate) shaping_order: usize,
    pub(crate) prediction_q12: &'a [[i16; MAX_LPC_ORDER]; LPC_COEFFICIENT_SETS],
    pub(crate) ltp_q14: &'a [[i16; LTP_ORDER]; NB_SUBFR],
    pub(crate) ar_q13: &'a [[i16; MAX_LPC_ORDER]; NB_SUBFR],
    pub(crate) harmonic_gain_q14: &'a [i32; NB_SUBFR],
    pub(crate) tilt_q14: &'a [i32; NB_SUBFR],
    pub(crate) lf_shaping_q14: &'a [i32; NB_SUBFR],
    pub(crate) gains_q16: &'a [i32; NB_SUBFR],
    pub(crate) lambda_q10: i32,
    pub(crate) ltp_scale_q14: i32,
}

impl FrameControl<'_> {
    pub(super) fn subframe(&self, index: usize, previous_lag: usize) -> Subframe<'_> {
        let voiced = self.signal == SignalType::Voiced;
        let interpolates = self.nlsf_interp_q2 != 4;
        let half = NB_SUBFR / LPC_COEFFICIENT_SETS;
        let prediction_set = if interpolates { index / half } else { 1 };
        let harmonic_gain = self.harmonic_gain_q14[index];
        Subframe {
            voiced,
            rewhiten: voiced && (index == 0 || (index == half && interpolates)),
            prediction_q12: &self.prediction_q12[prediction_set][..self.prediction_order],
            ltp_q14: &self.ltp_q14[index],
            ar_q13: &self.ar_q13[index][..self.shaping_order],
            pitch_lag: self.pitch_lags[index],
            shaping_lag: if voiced {
                self.pitch_lags[index]
            } else {
                previous_lag
            },
            harmonic_packed_q14: (harmonic_gain >> 2) | lshift32(harmonic_gain >> 1, 16),
            tilt_q14: self.tilt_q14[index],
            lf_shaping_q14: self.lf_shaping_q14[index],
            gain_q16: self.gains_q16[index],
            offset_q10: i32::from(
                QUANTIZATION_OFFSETS_Q10[self.signal as usize][usize::from(self.quant_offset)],
            ),
            lambda_q10: self.lambda_q10,
        }
    }
}

pub(super) struct Subframe<'a> {
    pub(super) voiced: bool,
    pub(super) rewhiten: bool,
    pub(super) prediction_q12: &'a [i16],
    pub(super) ltp_q14: &'a [i16; LTP_ORDER],
    pub(super) ar_q13: &'a [i16],
    pub(super) pitch_lag: usize,
    pub(super) shaping_lag: usize,
    harmonic_packed_q14: i32,
    tilt_q14: i32,
    lf_shaping_q14: i32,
    pub(super) gain_q16: i32,
    pub(super) offset_q10: i32,
    pub(super) lambda_q10: i32,
}

pub(super) struct Feedback {
    pub(super) ar_q10: i32,
    pub(super) lf_q10: i32,
}

impl Feedback {
    pub(super) fn residual(
        &self,
        input_q10: i32,
        lpc_q10: i32,
        ltp_q14: i32,
        harmonic_q14: i32,
    ) -> i32 {
        let prediction_q10 = add32(sub32(ltp_q14, harmonic_q14) >> 4, lpc_q10);
        sub32(
            input_q10,
            sub32(sub32(prediction_q10, self.ar_q10), self.lf_q10),
        )
    }
}

impl Subframe<'_> {
    pub(super) fn harmonic_feedback(&self, history: &[i32], write: usize) -> i32 {
        if self.shaping_lag == 0 {
            return 0;
        }
        let center = write - self.shaping_lag;
        let half = HARMONIC_FIR_TAPS / 2;
        let sides = add32(history[center + half], history[center - half]);
        let fir = smulwb(sides, self.harmonic_packed_q14);
        lshift32(smlawt(fir, history[center], self.harmonic_packed_q14), 6)
    }

    pub(super) fn feedback(
        &self,
        ar_q11: i32,
        lf_ar_q12: i32,
        previous_shape_q10: i32,
    ) -> Feedback {
        let ar_q10 = smlawb(ar_q11 >> 1, lf_ar_q12, self.tilt_q14);
        let lf = lshift32(smulwb(previous_shape_q10, self.lf_shaping_q14), 2);
        Feedback {
            ar_q10,
            lf_q10: smlawt(lf, lf_ar_q12, self.lf_shaping_q14),
        }
    }
}

pub(super) struct LtpScratch {
    pub(super) prediction_q16: [i32; LTP_HISTORY_LENGTH],
    whitened: [i16; MAX_FRAME_LENGTH],
}

impl Default for LtpScratch {
    fn default() -> Self {
        Self {
            prediction_q16: [0; LTP_HISTORY_LENGTH],
            whitened: [0; MAX_FRAME_LENGTH],
        }
    }
}

impl NsqState {
    pub(super) fn begin_frame(&mut self, frame: usize) {
        self.ltp_index = frame;
        self.shaping_index = frame;
    }

    pub(super) fn finish_frame(&mut self, frame: usize, last_lag: usize) {
        self.previous_lag = last_lag;
        self.reconstructed.copy_within(frame..2 * frame, 0);
        self.ltp_shaping_q10.copy_within(frame..2 * frame, 0);
    }

    pub(super) fn rewhiten(
        &mut self,
        scratch: &mut LtpScratch,
        frame: usize,
        start: usize,
        control: &Subframe<'_>,
    ) {
        self.rewhitened = control.rewhiten;
        if self.rewhitened {
            let order = control.prediction_q12.len();
            let first = frame - control.pitch_lag - LTP_ORDER / 2 - order;
            let mut filter_state = [0; MAX_LPC_ORDER];
            ma_prediction(
                &self.reconstructed[start + first..start + frame],
                control.prediction_q12,
                &mut filter_state[..order],
                &mut scratch.whitened[first..frame],
            );
            self.ltp_index = frame;
        }
    }

    /// Scales the shared history and input. The caller applies the returned
    /// gain ratio to the standard predictor or to all delayed decision paths.
    pub(super) fn scale_subframe(
        &mut self,
        scratch: &mut LtpScratch,
        control: &Subframe<'_>,
        first_ltp_scale_q14: Option<i32>,
        input: &[i16],
        scaled_q10: &mut [i32],
    ) -> Option<i32> {
        let inverse_q16 = inverse_q(control.gain_q16.max(1), 32).min(i32::from(i16::MAX));
        debug_assert!(inverse_q16 > 0);
        let ltp_start = self.ltp_index - control.pitch_lag - LTP_ORDER / 2;
        let ltp = &mut scratch.prediction_q16[ltp_start..self.ltp_index];
        if self.rewhitened {
            let mut inverse_q32 = lshift32(inverse_q16, 16);
            if let Some(scale_q14) = first_ltp_scale_q14 {
                inverse_q32 = lshift32(smulwb(inverse_q32, scale_q14), 2);
            }
            for (sample, &white) in ltp
                .iter_mut()
                .zip(&scratch.whitened[ltp_start..self.ltp_index])
            {
                *sample = smulwb(inverse_q32, i32::from(white));
            }
        }

        let gain_adjustment = if inverse_q16 != self.previous_inverse_gain_q16 {
            let gain_q16 = divide_q(inverse_q16, self.previous_inverse_gain_q16, 16);
            let frame = input.len() * NB_SUBFR;
            scale_history(
                &mut self.ltp_shaping_q10[self.shaping_index - frame..self.shaping_index],
                gain_q16,
            );
            if !self.rewhitened {
                scale_history(ltp, gain_q16);
            }
            Some(gain_q16)
        } else {
            None
        };
        for (&sample, scaled) in input.iter().zip(scaled_q10) {
            *scaled = smulbb(i32::from(sample), inverse_q16) >> 6;
        }
        self.previous_inverse_gain_q16 = inverse_q16;
        gain_adjustment
    }
}

pub(super) fn scale_history(history: &mut [i32], gain_q16: i32) {
    for sample in history {
        *sample = smulww(gain_q16, *sample);
    }
}

pub(super) fn scale_short_term(
    lpc_q14: &mut [i32; LPC_BUFFER_LENGTH],
    ar_q14: &mut [i32; MAX_LPC_ORDER],
    lf_ar_q12: &mut i32,
    gain_q16: i32,
) {
    *lf_ar_q12 = smulww(gain_q16, *lf_ar_q12);
    scale_history(&mut lpc_q14[..LPC_HISTORY_LENGTH], gain_q16);
    scale_history(ar_q14, gain_q16);
}
