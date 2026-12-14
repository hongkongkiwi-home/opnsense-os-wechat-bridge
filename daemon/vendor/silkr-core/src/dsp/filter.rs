//! Stateful fixed-point filters.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::fixed::{
    add_lshift32, add32, lshift32, rshift_round32, sat16, smlabb, smlawb, smulbb, smulwb, smulww,
    sub_sat32, sub32,
};

/// Applies a Q13 biquad with Q13 state.
pub(crate) fn biquad(
    input: &[i16],
    b_q13: &[i16; 3],
    a_q13: &[i16; 2],
    state: &mut [i32; 2],
    output: &mut [i16],
) {
    assert_eq!(output.len(), input.len());
    let [a0, a1] = a_q13.map(|a| -i32::from(a));
    let [b0, b1, b2] = b_q13.map(i32::from);
    let [mut s0, mut s1] = *state;

    for (&sample, output) in input.iter().zip(output) {
        let sample = i32::from(sample);
        let value = smlabb(s0, sample, b0);
        s0 = add_lshift32(smlabb(s1, sample, b1), smulwb(value, a0), 3);
        s1 = smlabb(lshift32(smulwb(value, a1), 3), sample, b2);
        *output = sat16(rshift_round32(value, 13) + 1);
    }
    *state = [s0, s1];
}

/// Applies a Q28 biquad with Q12 state.
pub(crate) fn biquad_alt(
    input: &[i16],
    b_q28: &[i32; 3],
    a_q28: &[i32; 2],
    state: &mut [i32; 2],
    output: &mut [i16],
) {
    assert_eq!(output.len(), input.len());
    let [a0, a1] = a_q28.map(i32::wrapping_neg);
    let [b0, b1, b2] = *b_q28;
    const LOW_MASK: i32 = (1 << 14) - 1;

    for (&sample, output) in input.iter().zip(output) {
        let sample = i32::from(sample);
        let value_q14 = lshift32(smlawb(state[0], b0, sample), 2);

        let feedback0 = rshift_round32(smulwb(value_q14, a0 & LOW_MASK), 14);
        let feedback1 = rshift_round32(smulwb(value_q14, a1 & LOW_MASK), 14);
        let s0 = smlawb(add32(state[1], feedback0), value_q14, a0 >> 14);
        let s1 = smlawb(feedback1, value_q14, a1 >> 14);
        state[0] = smlawb(s0, b1, sample);
        state[1] = smlawb(s1, b2, sample);
        *output = sat16(add32(value_q14, LOW_MASK) >> 14);
    }
}

/// Applies an MA prediction error filter with Q12 coefficients and state.
pub(crate) fn ma_prediction(
    input: &[i16],
    coefficients: &[i16],
    state: &mut [i32],
    output: &mut [i16],
) {
    assert_eq!(output.len(), input.len());
    assert_eq!(state.len(), coefficients.len());
    let (&last_coefficient, coefficients) = coefficients.split_last().expect("positive MA order");

    for (&sample, output) in input.iter().zip(output) {
        let sample = i32::from(sample);
        let residual_q12 = sub32(sample << 12, state[0]);
        for (index, &coefficient) in coefficients.iter().enumerate() {
            state[index] = smlabb(state[index + 1], sample, i32::from(coefficient));
        }
        state[coefficients.len()] = smulbb(sample, i32::from(last_coefficient));
        *output = sat16(rshift_round32(residual_q12, 12));
    }
}

/// Applies an LPC analysis filter with Q12 coefficients and Q0 sample history.
pub(crate) fn lpc_analysis_filter(
    input: &[i16],
    coefficients: &[i16],
    state: &mut [i16],
    output: &mut [i16],
) {
    assert_eq!(output.len(), input.len());
    assert_eq!(state.len(), coefficients.len());
    assert!(!state.is_empty() && state.len().is_multiple_of(2));

    for (&sample, output) in input.iter().zip(output) {
        let mut prediction_q12 = 0;
        let mut previous = sample;
        for (history, &coefficient) in state.iter_mut().zip(coefficients) {
            previous = core::mem::replace(history, previous);
            prediction_q12 = smlabb(prediction_q12, i32::from(previous), i32::from(coefficient));
        }
        let residual_q12 = sub_sat32(i32::from(sample) << 12, prediction_q12);
        *output = sat16(rshift_round32(residual_q12, 12));
    }
}

/// Splits complete input pairs into decimated bands, keeping Q10 state.
pub(crate) fn ana_filt_bank_1(
    input: &[i16],
    state: &mut [i32; 2],
    low: &mut [i16],
    high: &mut [i16],
) {
    assert_eq!(low.len(), input.len() / 2);
    assert_eq!(high.len(), input.len() / 2);
    const EVEN_COEFFICIENT: i32 = -24290;
    const ODD_COEFFICIENT: i32 = 10788;

    let (pairs, _) = input.as_chunks::<2>();
    for ((&[even, odd], low), high) in pairs.iter().zip(low).zip(high) {
        let even = i32::from(even) << 10;
        let difference = sub32(even, state[0]);
        let correction = smlawb(difference, difference, EVEN_COEFFICIENT);
        let even_band = add32(state[0], correction);
        state[0] = add32(even, correction);

        let odd = i32::from(odd) << 10;
        let difference = sub32(odd, state[1]);
        let correction = smulwb(difference, ODD_COEFFICIENT);
        let odd_band = add32(state[1], correction);
        state[1] = add32(odd, correction);

        *low = sat16(rshift_round32(add32(odd_band, even_band), 11));
        *high = sat16(rshift_round32(sub32(odd_band, even_band), 11));
    }
}

/// Multiplies the newest history sample by the first coefficient.
pub(crate) fn prediction_tap_sum(history: &[i32], coefficients: &[i16]) -> i32 {
    debug_assert_eq!(history.len(), coefficients.len());
    history
        .iter()
        .rev()
        .zip(coefficients)
        .fold(0, |prediction, (&sample, &coefficient)| {
            smlawb(prediction, sample, i32::from(coefficient))
        })
}

pub(crate) fn scale_to_pcm(sample_q10: i32, gain_q16: i32) -> i16 {
    sat16(rshift_round32(smulww(sample_q10, gain_q16), 10))
}
