//! Logarithm, exponent, and sigmoid approximations.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::fixed::{
    abs32, add_rshift32, clz32, lshift_sat32, lshift32, mla32, ror32, smlawb, smlaww, smmul,
    smulbb, smulwb, sub32,
};

fn fraction_q7(input: i32, zeros: i32) -> i32 {
    ror32(input, 24 - zeros) & 0x7f
}

/// Approximates 128 * log2 for positive linear inputs.
pub(crate) fn lin2log(input: i32) -> i32 {
    let zeros = clz32(input);
    let fraction = fraction_q7(input, zeros);
    ((31 - zeros) << 7) + smlawb(fraction, fraction * (128 - fraction), 179)
}

pub(crate) fn sqrt_approx(input: i32) -> i32 {
    if input <= 0 {
        return 0;
    }
    let zeros = clz32(input);
    let base = if zeros & 1 == 0 { 46214 } else { 32768 } >> (zeros >> 1);
    smlawb(base, base, smulbb(213, fraction_q7(input, zeros)))
}

/// SDK reciprocal approximation for positive fixed-point denominators.
pub(crate) fn inverse_q(denominator: i32, output_q: i32) -> i32 {
    debug_assert!(denominator > 0);
    let (normalized, headroom, estimate) = normalize_divisor(denominator);
    let error_q32 = lshift32(-smulwb(normalized, estimate), 3);
    let refined = smlaww(estimate << 16, error_q32, estimate);
    rescale(refined, 61 - headroom - output_q)
}

/// SDK division approximation for signed fixed-point operands.
pub(crate) fn divide_q(numerator: i32, denominator: i32, output_q: i32) -> i32 {
    let num_headroom = clz32(abs32(numerator)) - 1;
    let numerator = lshift32(numerator, num_headroom as u32);
    let (denominator, den_headroom, inverse) = normalize_divisor(denominator);
    let estimate = smulwb(numerator, inverse);
    let residual = sub32(numerator, lshift32(smmul(denominator, estimate), 3));
    let refined = smlawb(estimate, residual, inverse);
    rescale(refined, 29 + num_headroom - den_headroom - output_q)
}

fn normalize_divisor(denominator: i32) -> (i32, i32, i32) {
    debug_assert!(denominator != 0 && denominator != i32::MIN);
    let headroom = clz32(abs32(denominator)) - 1;
    let normalized = lshift32(denominator, headroom as u32);
    let inverse = (i32::MAX >> 2) / (normalized >> 16);
    (normalized, headroom, inverse)
}

fn rescale(value: i32, right_shift: i32) -> i32 {
    match right_shift {
        ..=0 => lshift_sat32(value, (-right_shift) as u32),
        1..32 => value >> right_shift,
        _ => 0,
    }
}

/// Converts a Q7 logarithm to the linear scale with saturation.
pub(crate) fn log2lin(log_q7: i32) -> i32 {
    if log_q7 < 0 {
        return 0;
    }
    if log_q7 >= 31 << 7 {
        return i32::MAX;
    }

    let base = 1 << (log_q7 >> 7);
    let fraction = log_q7 & 0x7f;
    let correction = smlawb(fraction, fraction * (128 - fraction), -174);
    if log_q7 < 2048 {
        add_rshift32(base, base * correction, 7)
    } else {
        mla32(base, base >> 7, correction)
    }
}

const SIGMOID_SLOPE_Q10: [i32; 6] = [237, 153, 73, 30, 12, 7];
const SIGMOID_POS_Q15: [i32; 6] = [16384, 23955, 28861, 31213, 32178, 32548];
const SIGMOID_NEG_Q15: [i32; 6] = [16384, 8812, 3906, 1554, 589, 219];

pub(crate) fn sigm_q15(input_q5: i32) -> i32 {
    // Clip before taking the magnitude so the full signed range is defined.
    if input_q5 <= -6 * 32 {
        return 0;
    }
    if input_q5 >= 6 * 32 {
        return i32::from(i16::MAX);
    }

    let magnitude = input_q5.unsigned_abs();
    let index = (magnitude >> 5) as usize;
    let correction = smulbb(SIGMOID_SLOPE_Q10[index], (magnitude & 31) as i32);
    if input_q5 < 0 {
        SIGMOID_NEG_Q15[index] - correction
    } else {
        SIGMOID_POS_Q15[index] + correction
    }
}
