//! LPC synthesis with a Q14 delay line and Q26 excitation gain.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::MAX_LPC_ORDER;
use crate::fixed::{add_sat32, lshift_sat32, rshift_round32, sat16, smlawb, smulwb};

pub(crate) fn synthesis_filter<const ORDER: usize>(
    input: &[i16],
    coefficients_q12: &[i16; ORDER],
    gain_q26: i32,
    state_q14: &mut [i32; ORDER],
    output: &mut [i16],
) {
    assert!(ORDER > 0 && ORDER <= MAX_LPC_ORDER && ORDER.is_multiple_of(2));
    assert_eq!(input.len(), output.len());
    for (&excitation, sample) in input.iter().zip(output) {
        let prediction_q10 = state_q14
            .iter()
            .rev()
            .zip(coefficients_q12)
            .fold(0, |prediction, (&state, &coefficient)| {
                smlawb(prediction, state, i32::from(coefficient))
            });
        let sample_q10 = add_sat32(prediction_q10, smulwb(gain_q26, i32::from(excitation)));
        *sample = sat16(rshift_round32(sample_q10, 10));
        state_q14.copy_within(1.., 0);
        state_q14[ORDER - 1] = lshift_sat32(sample_q10, 4);
    }
}

pub(crate) fn synthesis_order16(
    input: &[i16],
    coefficients_q12: &[i16; MAX_LPC_ORDER],
    gain_q26: i32,
    state_q14: &mut [i32; MAX_LPC_ORDER],
    output: &mut [i16],
) {
    // The unrolled SDK entry point uses the same wrapping MACs and delay order.
    synthesis_filter(input, coefficients_q12, gain_q26, state_q14, output);
}
