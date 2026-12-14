//! Stateful warped LPC, harmonic and low-frequency prefiltering.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{HIGH_RATE_INPUT_TILT_Q12, INPUT_TILT_Q26, Parameters, Pitch, Settings, UNITY_Q14};
use crate::codec::{
    define::{MAX_LPC_ORDER, NB_SUBFR},
    params::SignalType,
};
use crate::fixed::{
    lshift32, rshift_round32, sat16, smlabb, smlabt, smlawb, smulbb, smulwb, smulwt, sub32,
};

const LTP_BUFFER_LENGTH: usize = 512;
const LTP_MASK: i32 = LTP_BUFFER_LENGTH as i32 - 1;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Prefilter {
    pub(crate) ltp: [i16; LTP_BUFFER_LENGTH],
    pub(crate) ar_q14: [i32; MAX_LPC_ORDER + 1],
    pub(crate) ltp_index: i32,
    pub(crate) lf_ar_q12: i32,
    pub(crate) lf_ma_q12: i32,
    pub(crate) harmonic_hp: i16,
    pub(crate) previous_lag: i32,
}

impl Default for Prefilter {
    fn default() -> Self {
        Self {
            ltp: [0; LTP_BUFFER_LENGTH],
            ar_q14: [0; MAX_LPC_ORDER + 1],
            ltp_index: 0,
            lf_ar_q12: 0,
            lf_ma_q12: 0,
            harmonic_hp: 0,
            previous_lag: 100,
        }
    }
}

impl Prefilter {
    /// Writes one frame of weighted PCM, retaining the filter delays.
    pub(crate) fn filter(
        &mut self,
        input: &[i16],
        weighted: &mut [i16],
        settings: Settings,
        pitch: Pitch,
        parameters: &Parameters,
    ) {
        assert_eq!(input.len(), settings.subframe * NB_SUBFR);
        assert_eq!(weighted.len(), input.len());
        let mut lag = self.previous_lag;
        for (k, (input, output)) in input
            .chunks_exact(settings.subframe)
            .zip(weighted.chunks_exact_mut(settings.subframe))
            .enumerate()
        {
            if pitch.signal == SignalType::Voiced {
                lag = pitch.lags[k];
            }
            let harmonic_q12 = smulwb(
                parameters.harmonic_shape_gain_q14[k],
                UNITY_Q14 - parameters.harmonic_boost_q14[k],
            );
            let harmonic_packed_q12 = (harmonic_q12 >> 2) | lshift32(harmonic_q12 >> 1, 16);
            let pre_gain_q14 = parameters.pre_gains_q14[k];
            let b0_q12 = rshift_round32(pre_gain_q14, 2);
            let tilt_q26 = smlabb(
                INPUT_TILT_Q26,
                parameters.harmonic_boost_q14[k],
                harmonic_q12,
            );
            let tilt_q26 = smlabb(
                tilt_q26,
                parameters.coding_quality_q14,
                HIGH_RATE_INPUT_TILT_Q12,
            );
            let b1_q12 = i32::from(sat16(rshift_round32(smulwb(tilt_q26, -pre_gain_q14), 12)));
            let coefficients = &parameters.analysis_ar_q13[k][..settings.order];
            for (&sample, weighted) in input.iter().zip(output) {
                let residual = warped_residual(
                    &mut self.ar_q14[..=settings.order],
                    coefficients,
                    sample,
                    settings.warping_q16,
                );
                let filtered_q12 = smlabb(
                    smulbb(i32::from(residual), b0_q12),
                    i32::from(self.harmonic_hp),
                    b1_q12,
                );
                self.harmonic_hp = residual;
                *weighted = self.shape_sample(
                    filtered_q12,
                    harmonic_packed_q12,
                    parameters.tilt_q14[k],
                    parameters.lf_shaping_q14[k],
                    lag,
                );
            }
        }
        self.previous_lag = pitch.lags[NB_SUBFR - 1];
    }

    fn shape_sample(
        &mut self,
        residual_q12: i32,
        harmonic_packed_q12: i32,
        tilt_q14: i32,
        lf_packed_q14: i32,
        lag: i32,
    ) -> i16 {
        let harmonic_q12 = if lag > 0 {
            let index = lag + self.ltp_index;
            let left = i32::from(self.ltp[((index - 2) & LTP_MASK) as usize]);
            let center = i32::from(self.ltp[((index - 1) & LTP_MASK) as usize]);
            let right = i32::from(self.ltp[(index & LTP_MASK) as usize]);
            let sum = smulbb(left, harmonic_packed_q12);
            smlabb(
                smlabt(sum, center, harmonic_packed_q12),
                right,
                harmonic_packed_q12,
            )
        } else {
            0
        };
        let tilt_q10 = smulwb(self.lf_ar_q12, tilt_q14);
        let lf_q10 = smlawb(
            smulwt(self.lf_ar_q12, lf_packed_q14),
            self.lf_ma_q12,
            lf_packed_q14,
        );
        self.lf_ar_q12 = sub32(residual_q12, lshift32(tilt_q10, 2));
        self.lf_ma_q12 = sub32(self.lf_ar_q12, lshift32(lf_q10, 2));
        self.ltp_index = (self.ltp_index - 1) & LTP_MASK;
        self.ltp[self.ltp_index as usize] = sat16(rshift_round32(self.lf_ma_q12, 12));
        sat16(rshift_round32(sub32(self.lf_ma_q12, harmonic_q12), 12))
    }
}

fn warped_residual(
    state_q14: &mut [i32],
    coefficients_q13: &[i16],
    input: i16,
    lambda_q16: i32,
) -> i16 {
    let mut delayed_q14 = smlawb(state_q14[0], state_q14[1], lambda_q16);
    state_q14[0] = i32::from(input) << 14;
    let (&last, coefficients_q13) = coefficients_q13
        .split_last()
        .expect("nonzero shaping order");
    let mut prediction_q11 = 0;
    for (i, &coefficient) in coefficients_q13.iter().enumerate() {
        prediction_q11 = smlawb(prediction_q11, delayed_q14, i32::from(coefficient));
        let next_q14 = smlawb(
            state_q14[i + 1],
            sub32(state_q14[i + 2], delayed_q14),
            lambda_q16,
        );
        state_q14[i + 1] = delayed_q14;
        delayed_q14 = next_q14;
    }
    state_q14[coefficients_q13.len() + 1] = delayed_q14;
    prediction_q11 = smlawb(prediction_q11, delayed_q14, i32::from(last));
    sat16(i32::from(input) - rshift_round32(prediction_q11, 11))
}
