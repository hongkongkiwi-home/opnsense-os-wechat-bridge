// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::fixed::{add_lshift32, add32, rshift_round32, sat16, smlabb, smlawb, smulwb, sub32};

pub(super) fn allpass(state: &mut i32, input: i32, coefficient: i16) -> i32 {
    let delta = sub32(input, *state);
    let correction = if coefficient < 0 {
        smlawb(delta, delta, i32::from(coefficient))
    } else {
        smulwb(delta, i32::from(coefficient))
    };
    let output = add32(*state, correction);
    *state = add32(input, correction);
    output
}

pub(super) fn ar2(
    state: &mut [i32; 2],
    output: &mut [i32],
    input: &[i16],
    coefficients: &[i16; 2],
) {
    for (&sample, result) in input.iter().zip(output) {
        let sample_q8 = add_lshift32(state[0], i32::from(sample), 8);
        *result = sample_q8;
        let feedback_q10 = sample_q8 << 2;
        state[0] = smlawb(state[1], feedback_q10, i32::from(coefficients[0]));
        state[1] = smulwb(feedback_q10, i32::from(coefficients[1]));
    }
}

pub(super) fn arma4(
    state: &mut [i32; 4],
    output: &mut [i16],
    input: &[i16],
    coefficients: &[i16; 7],
) {
    let [c0, c1, c2, c3, c4, c5, gain] = coefficients.map(i32::from);
    for (&sample, result) in input.iter().zip(output) {
        let sample_q8 = i32::from(sample) << 8;
        let first_q8 = add_lshift32(sample_q8, state[0], 2);
        let second_q8 = add_lshift32(first_q8, state[2], 2);

        state[0] = smlawb(smlawb(state[1], sample_q8, c0), first_q8, c2);
        state[2] = smlawb(smlawb(state[3], first_q8, c1), second_q8, c4);
        state[1] = smlawb(sample_q8 >> 2, first_q8, c3);
        state[3] = smlawb(first_q8 >> 2, second_q8, c5);

        *result = sat16(smlawb(128, second_q8, gain) >> 8);
    }
}

pub(super) fn fractional_fir(samples: &[i16], left: &[i16; 3], right: &[i16; 3]) -> i16 {
    let mut sum_q15 = 0;
    for tap in 0..3 {
        sum_q15 = smlabb(sum_q15, i32::from(samples[tap]), i32::from(left[tap]));
        sum_q15 = smlabb(sum_q15, i32::from(samples[5 - tap]), i32::from(right[tap]));
    }
    sat16(rshift_round32(sum_q15, 15))
}

pub(super) fn symmetric_fir(samples: &[i32], coefficients: &[i16]) -> i16 {
    let mut sum_q6 = 0;
    for (tap, &coefficient) in coefficients.iter().enumerate() {
        let pair = add32(samples[tap], samples[samples.len() - 1 - tap]);
        sum_q6 = smlawb(sum_q6, pair, i32::from(coefficient));
    }
    sat16(rshift_round32(sum_q6, 6))
}

pub(super) fn fir_dot(samples: impl Iterator<Item = i32>, coefficients: &[i16]) -> i32 {
    samples
        .zip(coefficients)
        .fold(0, |sum, (sample, &coefficient)| {
            smlawb(sum, sample, i32::from(coefficient))
        })
}
