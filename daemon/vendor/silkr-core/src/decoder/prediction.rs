//! Shared decoder LTP and LPC synthesis operations.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::{DEC_LPC_HISTORY_LENGTH, LTP_ORDER, MAX_LPC_ORDER, MAX_SUBFRAME_LENGTH};
use crate::dsp::filter::prediction_tap_sum;
use crate::fixed::{add32, lshift32, rshift_round32};

/// Reads the five LTP taps ending at the lagged sample plus two.
pub(super) fn long_term_q10(
    history: &[i32],
    write: usize,
    lag: usize,
    taps_q14: &[i16; LTP_ORDER],
) -> i32 {
    let end = write + LTP_ORDER / 2 + 1 - lag;
    debug_assert!(end >= LTP_ORDER && end - LTP_ORDER < history.len());
    // The SDK's reset lag can round to 0 or 1. Any taps beyond the
    // allocation then have zero coefficients in the single-tap PLC mode.
    let available = end.min(history.len());
    let prediction_q14 = prediction_tap_sum(
        &history[end - LTP_ORDER..available],
        &taps_q14[end - available..],
    );
    rshift_round32(prediction_q14, 4)
}

pub(super) fn short_term_q10(
    history_q14: &mut [i32; DEC_LPC_HISTORY_LENGTH],
    coefficients_q12: &[i16],
    samples_q10: &mut [i32],
) {
    debug_assert!(
        coefficients_q12.len() <= MAX_LPC_ORDER && samples_q10.len() <= MAX_SUBFRAME_LENGTH
    );
    // Expose the LPC order to the optimizer once per subframe, keeping the
    // same fixed-point accumulation and history updates for every order.
    match coefficients_q12.len() {
        16 => synthesize(history_q14, &coefficients_q12[..16], samples_q10),
        10 => synthesize(history_q14, &coefficients_q12[..10], samples_q10),
        _ => synthesize(history_q14, coefficients_q12, samples_q10),
    }
}

#[inline(always)]
fn synthesize(
    history_q14: &mut [i32; DEC_LPC_HISTORY_LENGTH],
    coefficients_q12: &[i16],
    samples_q10: &mut [i32],
) {
    for (index, sample) in samples_q10.iter_mut().enumerate() {
        let write = MAX_LPC_ORDER + index;
        let history = &history_q14[write - coefficients_q12.len()..write];
        *sample = add32(*sample, prediction_tap_sum(history, coefficients_q12));
        history_q14[write] = lshift32(*sample, 4);
    }
    history_q14.copy_within(samples_q10.len()..samples_q10.len() + MAX_LPC_ORDER, 0);
}
