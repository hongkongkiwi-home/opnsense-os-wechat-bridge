//! Conversion from Q15 NLSFs to Q12 LPC prediction coefficients
//! (`SKP_Silk_NLSF2A` and `SKP_Silk_NLSF2A_stable`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::{MAX_LPC_ORDER, UNITY_Q16};
use crate::fixed::{abs32, add32, rshift_round32, rshift_round64, sat16, smull, sub32};
use crate::lpc::bandwidth::{expand_i32, expand_q12};
use crate::lpc::pred_gain::inverse_pred_gain_q12;
use crate::tables::lsf_cos::LSF_COS_Q12;

const MAX_COEFFICIENT_PASSES: usize = 10;
const MAX_LPC_STABILIZE_ITERATIONS: i32 = 20;
const COEFFICIENT_MAX: i32 = i16::MAX as i32;
const MAX_CHIRP_Q16: i32 = 65470;
const MAX_CHIRP_INPUT: i32 = 98369;

/// Converts Q15 frequencies in `0..32768` for an even LPC order.
pub(crate) fn nlsf_to_lpc<const ORDER: usize>(frequencies: &[i32; ORDER]) -> [i16; ORDER] {
    assert!(ORDER > 0 && ORDER <= MAX_LPC_ORDER && ORDER.is_multiple_of(2));
    let cosines_q20 = frequencies.map(|frequency| {
        let index = (frequency >> 8) as usize;
        let fraction = frequency & 0xff;
        let start = LSF_COS_Q12[index];
        let delta = LSF_COS_Q12[index + 1] - start;
        (start << 8) + delta * fraction
    });
    let even = find_poly(&cosines_q20, 0);
    let odd = find_poly(&cosines_q20, 1);
    let mut coefficients = [0; ORDER];
    for i in 0..ORDER / 2 {
        let sum = add32(even[i + 1], even[i]);
        let difference = sub32(odd[i + 1], odd[i]);
        coefficients[i] = -rshift_round32(add32(sum, difference), 9);
        coefficients[ORDER - i - 1] = rshift_round32(sub32(difference, sum), 9);
    }

    for _ in 0..MAX_COEFFICIENT_PASSES {
        let mut max_abs = 0;
        let mut peak = 0;
        for (i, &coefficient) in coefficients.iter().enumerate() {
            let magnitude = abs32(coefficient);
            if magnitude > max_abs {
                max_abs = magnitude;
                peak = i;
            }
        }
        if max_abs <= COEFFICIENT_MAX {
            return coefficients.map(|coefficient| coefficient as i16);
        }
        max_abs = max_abs.min(MAX_CHIRP_INPUT);
        let chirp_q16 = MAX_CHIRP_Q16
            - ((MAX_CHIRP_Q16 >> 2) * (max_abs - COEFFICIENT_MAX))
                / ((max_abs * (peak as i32 + 1)) >> 2);
        expand_i32(&mut coefficients, chirp_q16);
    }
    coefficients.map(sat16)
}

pub(crate) fn nlsf_to_stable_lpc<const ORDER: usize>(frequencies: &[i32; ORDER]) -> [i16; ORDER] {
    let mut coefficients = nlsf_to_lpc(frequencies);
    for iteration in 0..MAX_LPC_STABILIZE_ITERATIONS {
        if inverse_pred_gain_q12(&coefficients).is_ok() {
            return coefficients;
        }
        let chirp_q16 = UNITY_Q16 - (10 + iteration) * iteration;
        expand_q12(&mut coefficients, chirp_q16);
    }
    [0; ORDER]
}

fn find_poly(cosines_q20: &[i32], parity: usize) -> [i32; MAX_LPC_ORDER / 2 + 1] {
    let mut poly = [0; MAX_LPC_ORDER / 2 + 1];
    poly[0] = 1 << 20;
    poly[1] = -cosines_q20[parity];
    for (k, &cosine) in cosines_q20
        .iter()
        .skip(parity)
        .step_by(2)
        .enumerate()
        .skip(1)
    {
        let product = |value| rshift_round64(smull(cosine, value), 20) as i32;
        poly[k + 1] = sub32(poly[k - 1] << 1, product(poly[k]));
        for n in (2..=k).rev() {
            poly[n] = add32(poly[n], sub32(poly[n - 2], product(poly[n - 1])));
        }
        poly[1] = sub32(poly[1], cosine);
    }
    poly
}
