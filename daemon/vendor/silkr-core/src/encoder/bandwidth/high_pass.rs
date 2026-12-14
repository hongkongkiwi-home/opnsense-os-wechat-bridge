// Derived from SKP_Silk_HP_variable_cutoff_FIX.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::InternalSampleRate;
use crate::codec::define::frame_length;
use crate::dsp::{
    filter::biquad_alt,
    math::{lin2log, log2lin},
};
use crate::fixed::{smlawb, smulbb, smulwb, smulww};

const INITIAL_LOG_FREQ_Q15: i32 = 200844;
const MIN_FREQ_HZ: i32 = 80;
const MAX_FREQ_HZ: i32 = 150;
const LOG_MIN_FREQ_Q7: i32 = 809;
const MAX_DELTA_Q7: i32 = 51;
const SMOOTH_FIRST_Q16: i32 = 6554;
const SMOOTH_SECOND_Q16: i32 = 983;
const QUALITY_BIAS_Q15: i32 = 19661;
const RADIANS_Q19: i32 = 1482;
const POLE_DAMPING_Q9: i32 = 471;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct HpState {
    pub(crate) smooth_q15: [i32; 2],
    pub(crate) delay: [i32; 2],
}

impl Default for HpState {
    fn default() -> Self {
        Self {
            smooth_q15: [INITIAL_LOG_FREQ_Q15; 2],
            delay: [0; 2],
        }
    }
}

impl HpState {
    /// Returns the cutoff in Hz. A lag is supplied only after a voiced frame.
    pub(crate) fn filter(
        &mut self,
        input: &[i16],
        output: &mut [i16],
        rate: InternalSampleRate,
        voiced_lag: Option<i16>,
        speech_activity_q8: i32,
        low_band_quality_q15: i32,
    ) -> i32 {
        assert_eq!(input.len(), frame_length(rate));
        let [mut first, second] = self.smooth_q15;
        if let Some(lag) = voiced_lag {
            assert!(lag > 0);
            let pitch_hz_q16 = ((rate.hz() as i32) << 16) / i32::from(lag);
            let pitch_log_q7 = lin2log(pitch_hz_q16) - (16 << 7);
            let quality = low_band_quality_q15;
            let quality_squared = smulwb(quality << 2, quality);
            let pitch_log_q7 = pitch_log_q7
                - smulwb(quality_squared, pitch_log_q7 - LOG_MIN_FREQ_Q7)
                + ((QUALITY_BIAS_Q15 - quality) >> 9);
            let mut delta_q7 = pitch_log_q7 - (first >> 8);
            if delta_q7 < 0 {
                delta_q7 *= 3;
            }
            let delta_q7 = delta_q7.clamp(-MAX_DELTA_Q7, MAX_DELTA_Q7);
            first = smlawb(
                first,
                (speech_activity_q8 << 1) * delta_q7,
                SMOOTH_FIRST_Q16,
            );
        }
        let second = smlawb(second, first - second, SMOOTH_SECOND_Q16);
        self.smooth_q15 = [first, second];

        let cutoff_hz = log2lin(second >> 8).clamp(MIN_FREQ_HZ, MAX_FREQ_HZ);
        let cutoff_q19 = smulbb(RADIANS_Q19, cutoff_hz) / (rate.hz() as i32 / 1000);
        let radius_q28 = (1 << 28) - POLE_DAMPING_Q9 * cutoff_q19;
        let radius_q22 = radius_q28 >> 6;
        let b_q28 = [radius_q28, -radius_q28 << 1, radius_q28];
        let a_q28 = [
            smulww(radius_q22, smulww(cutoff_q19, cutoff_q19) - (2 << 22)),
            smulww(radius_q22, radius_q22),
        ];
        biquad_alt(input, &b_q28, &a_q28, &mut self.delay, output);
        cutoff_hz
    }
}
