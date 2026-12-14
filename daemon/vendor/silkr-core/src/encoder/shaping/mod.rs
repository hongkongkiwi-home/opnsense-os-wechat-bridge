//! Encoder noise shaping analysis and prefiltering.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

mod coefficients;
mod control;
pub(crate) mod prefilter;

use crate::codec::{
    define::{FRAME_DURATION_MS, MAX_LPC_ORDER, NB_SUBFR, frame_length},
    params::SignalType,
};
use crate::fixed::{fix_const, smulww};
use crate::{Complexity, InternalSampleRate};

const SUBFRAME_MS: usize = FRAME_DURATION_MS as usize / NB_SUBFR;
pub(crate) const LOOKAHEAD_MS: usize = 5;
const INPUT_TILT_Q26: i32 = fix_const(0.05_f32 as f64, 26);
const HIGH_RATE_INPUT_TILT_Q12: i32 = fix_const(0.1, 12);
const UNITY_Q14: i32 = 1 << 14;
const WARPING_PER_KHZ_Q16: i32 = fix_const(0.015, 16);

#[derive(Clone, Copy)]
pub(crate) struct Settings {
    rate_khz: usize,
    pub(super) order: usize,
    lookahead: usize,
    subframe: usize,
    pub(super) warping_q16: i32,
}

impl Settings {
    pub(crate) fn new(rate: InternalSampleRate, complexity: Complexity) -> Self {
        let rate_khz = rate.hz() as usize / 1000;
        let (order, lookahead_ms, warping_q16) = match complexity {
            Complexity::Low => (8, 3, 0),
            Complexity::Medium => (12, LOOKAHEAD_MS, WARPING_PER_KHZ_Q16),
            Complexity::High => (MAX_LPC_ORDER, LOOKAHEAD_MS, WARPING_PER_KHZ_Q16),
        };
        Self {
            rate_khz,
            order,
            lookahead: lookahead_ms * rate_khz,
            subframe: frame_length(rate) / NB_SUBFR,
            warping_q16: warping_q16 * rate_khz as i32,
        }
    }

    pub(crate) fn lookahead(self) -> usize {
        self.lookahead
    }
}

pub(crate) struct AnalysisInput {
    pub(crate) snr_db_q7: i32,
    pub(crate) buffered_ms: i32,
    pub(crate) fec_snr_comp_q8: i32,
    pub(crate) speech_activity_q8: i32,
    pub(crate) ltp_correlation_q15: i32,
    pub(crate) prediction_gain_q16: i32,
    /// The two lowest VAD bands.
    pub(crate) quality_q15: [i32; 2],
    pub(crate) tilt_q15: i32,
    pub(crate) pitch: Pitch,
}

#[derive(Clone, Copy)]
pub(crate) struct Pitch {
    pub(crate) signal: SignalType,
    pub(crate) lags: [i32; NB_SUBFR],
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AnalysisState {
    pub(crate) average_gain_q16: i32,
    pub(crate) harmonic_boost_q16: i32,
    pub(crate) harmonic_shape_gain_q16: i32,
    pub(crate) tilt_q16: i32,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Parameters {
    pub(crate) gains_q16: [i32; NB_SUBFR],
    pub(crate) pre_gains_q14: [i32; NB_SUBFR],
    pub(crate) analysis_ar_q13: [[i16; MAX_LPC_ORDER]; NB_SUBFR],
    pub(crate) synthesis_ar_q13: [[i16; MAX_LPC_ORDER]; NB_SUBFR],
    pub(crate) lf_shaping_q14: [i32; NB_SUBFR],
    pub(crate) harmonic_boost_q14: [i32; NB_SUBFR],
    pub(crate) harmonic_shape_gain_q14: [i32; NB_SUBFR],
    pub(crate) tilt_q14: [i32; NB_SUBFR],
    pub(crate) current_snr_db_q7: i32,
    pub(crate) input_quality_q14: i32,
    pub(crate) coding_quality_q14: i32,
    pub(crate) sparseness_q8: i32,
    pub(crate) quant_offset: bool,
}

impl AnalysisState {
    /// Analyzes one frame with one shaping lookahead on each side. The pitch
    /// residual covers the current frame only.
    pub(crate) fn analyze(
        &mut self,
        pcm: &[i16],
        pitch_residual: &[i16],
        settings: Settings,
        input: &AnalysisInput,
    ) -> Parameters {
        let frame = NB_SUBFR * settings.subframe;
        assert_eq!(pcm.len(), frame + 2 * settings.lookahead());
        assert_eq!(pitch_residual.len(), frame);

        let mut parameters = Parameters::default();
        let adjusted_snr_db_q7 =
            control::adjust_snr(pitch_residual, settings, input, &mut parameters);
        coefficients::analyze(pcm, settings, input.prediction_gain_q16, &mut parameters);
        control::adjust_gains(settings, input, adjusted_snr_db_q7, self, &mut parameters);
        control::shape(settings, input, self, &mut parameters);
        parameters
    }
}

fn scale_gain(gain_q16: i32, factor_q16: i32) -> i32 {
    let gain_q16 = smulww(gain_q16, factor_q16);
    if gain_q16 < 0 { i32::MAX } else { gain_q16 }
}
