// Derived from SKP_Silk_detect_SWB_input.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::{FRAME_DURATION_MS, MAX_FRAME_LENGTH};
use crate::dsp::{filter::biquad, vector::sum_sqr_shift};
use crate::fixed::{add_pos_sat32, smulbb};
use crate::tables::filters::{SWB_DETECT_A_HP_Q13, SWB_DETECT_B_HP_Q13};

const SECTIONS: usize = SWB_DETECT_B_HP_Q13.len();
const ENERGY_PER_SAMPLE_THRESHOLD: i32 = 10;
const SWB_SAMPLE_THRESHOLD: i32 = MAX_FRAME_LENGTH as i32 * 15;
const WB_ACTIVE_SPEECH_MS_THRESHOLD: i32 = 15000;
const WB_SPEECH_ACTIVITY_Q8: i32 = 179;

// Match the word-aligned energy pairs in the SDK's stack buffer.
#[repr(align(4))]
struct FilteredPcm([i16; MAX_FRAME_LENGTH]);

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct DetectSwbState {
    pub(crate) delay: [[i32; 2]; SECTIONS],
    pub(crate) consecutive_samples: i32,
    pub(crate) active_speech_ms: i32,
    pub(crate) superwideband: bool,
    pub(crate) wideband: bool,
}

impl DetectSwbState {
    pub(crate) fn detect(&mut self, input: &[i16]) {
        let input_len = i32::try_from(input.len()).expect("SDK sample count fits in i32");
        let analysis_len = input.len().min(MAX_FRAME_LENGTH);
        let mut filtered = FilteredPcm([0; MAX_FRAME_LENGTH]);
        let mut scratch = [0; MAX_FRAME_LENGTH];
        let filtered = &mut filtered.0[..analysis_len];
        let scratch = &mut scratch[..analysis_len];
        let mut filter = |section: usize, input: &[i16], output: &mut [i16]| {
            biquad(
                input,
                &SWB_DETECT_B_HP_Q13[section],
                &SWB_DETECT_A_HP_Q13[section],
                &mut self.delay[section],
                output,
            );
        };
        filter(0, &input[..analysis_len], filtered);
        filter(1, filtered, scratch);
        filter(2, scratch, filtered);

        let (energy, shift) = sum_sqr_shift(filtered);
        let threshold = smulbb(ENERGY_PER_SAMPLE_THRESHOLD, analysis_len as i32) >> shift;
        // The energy window is capped, but the counter uses the full input length.
        if energy > threshold {
            self.consecutive_samples = self.consecutive_samples.wrapping_add(input_len);
            self.superwideband |= self.consecutive_samples > SWB_SAMPLE_THRESHOLD;
        } else {
            self.consecutive_samples = self.consecutive_samples.wrapping_sub(input_len).max(0);
        }
        self.wideband |=
            self.active_speech_ms > WB_ACTIVE_SPEECH_MS_THRESHOLD && !self.superwideband;
    }

    /// Accounts for one completed encoder frame, as in the SDK frame driver.
    pub(crate) fn record_activity(&mut self, speech_activity_q8: i32) {
        if speech_activity_q8 > WB_SPEECH_ACTIVITY_Q8 {
            self.active_speech_ms = add_pos_sat32(self.active_speech_ms, FRAME_DURATION_MS as i32);
        }
    }
}
