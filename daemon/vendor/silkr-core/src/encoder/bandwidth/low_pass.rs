// Derived from SKP_Silk_LP_variable_cutoff.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::{FRAME_DURATION_MS, UNITY_Q16};
use crate::dsp::filter::biquad_alt;
use crate::fixed::{add32, smlawb, sub32};
use crate::tables::filters::{TRANSITION_LP_A_Q28, TRANSITION_LP_B_Q28};

const LAST_TAP: usize = TRANSITION_LP_B_Q28.len() - 1;

pub(super) const DOWN_FRAMES: i32 = (2560 / FRAME_DURATION_MS) as i32;
pub(super) const UP_FRAMES: i32 = (5120 / FRAME_DURATION_MS) as i32;
const DOWN_STEPS: i32 = DOWN_FRAMES / LAST_TAP as i32;
const UP_STEPS: i32 = UP_FRAMES / LAST_TAP as i32;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Transition {
    #[default]
    Down,
    Up,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct LpState {
    pub(crate) delay: [i32; 2],
    pub(crate) frame: i32,
    pub(crate) mode: Transition,
}

impl LpState {
    /// Applies codec setup's filter reset after an internal rate change.
    pub(crate) fn reset_for_rate_change(&mut self) {
        self.delay = [0; 2];
        self.frame = i32::from(self.mode == Transition::Up);
    }

    pub(crate) fn filter(&mut self, input: &[i16], output: &mut [i16]) {
        if self.frame == 0 {
            output.copy_from_slice(input);
            return;
        }

        let position_q16 = match self.mode {
            Transition::Down => {
                let position = (self.frame << 16) / DOWN_STEPS;
                self.frame = (self.frame + 1).min(DOWN_FRAMES);
                position
            }
            Transition::Up => {
                let position = ((UP_FRAMES - self.frame) << 16) / UP_STEPS;
                self.frame = (self.frame + 1).min(UP_FRAMES);
                position
            }
        };
        let index = (position_q16 >> 16) as usize;
        let fraction_q16 = position_q16 & (UNITY_Q16 - 1);
        let b_q28 = interpolate(&TRANSITION_LP_B_Q28, index, fraction_q16);
        let a_q28 = interpolate(&TRANSITION_LP_A_Q28, index, fraction_q16);
        biquad_alt(input, &b_q28, &a_q28, &mut self.delay, output);
    }
}

fn interpolate<const N: usize>(taps: &[[i32; N]], index: usize, fraction_q16: i32) -> [i32; N] {
    let first = taps[index];
    if fraction_q16 == 0 {
        return first;
    }
    let next = taps[index + 1];
    core::array::from_fn(|tap| {
        let a = first[tap];
        let b = next[tap];
        match fraction_q16.cmp(&(UNITY_Q16 / 2)) {
            core::cmp::Ordering::Less => smlawb(a, sub32(b, a), fraction_q16),
            core::cmp::Ordering::Equal => add32(a, b) >> 1,
            core::cmp::Ordering::Greater => smlawb(b, sub32(a, b), UNITY_Q16 - fraction_q16),
        }
    })
}
