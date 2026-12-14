//! Inverse LPC prediction gain and reflection-coefficient stability checks.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::MAX_LPC_ORDER;
use crate::dsp::math::inverse_q;
use crate::fixed::{fix_const, lshift32, rshift_round32, smmul, sub32};

const COEFFICIENT_LIMIT_Q16: i32 = fix_const(0.99975, 16);

/// Returns the Q30 inverse gain, or the partial gain on an unstable filter.
pub(crate) fn inverse_pred_gain_q12(coefficients: &[i16]) -> Result<i32, i32> {
    inverse_pred_gain(coefficients, |coefficient| i32::from(coefficient) << 4)
}

pub(crate) fn inverse_pred_gain_q24(coefficients: &[i32]) -> Result<i32, i32> {
    inverse_pred_gain(coefficients, |coefficient| rshift_round32(coefficient, 8))
}

fn inverse_pred_gain<T: Copy>(coefficients: &[T], to_q16: impl Fn(T) -> i32) -> Result<i32, i32> {
    let order = coefficients.len();
    assert!((1..=MAX_LPC_ORDER).contains(&order));
    let mut first = [0; MAX_LPC_ORDER];
    let mut second = [0; MAX_LPC_ORDER];
    let (mut current, mut next) = (&mut first, &mut second);
    for (coefficient, &input) in current.iter_mut().zip(coefficients) {
        *coefficient = to_q16(input);
    }

    let mut inverse_gain_q30 = 1 << 30;
    for k in (0..order).rev() {
        let coefficient = current[k];
        if !(-COEFFICIENT_LIMIT_Q16..=COEFFICIENT_LIMIT_Q16).contains(&coefficient) {
            return Err(inverse_gain_q30);
        }
        let reflection_q31 = -(coefficient << 15);
        let multiplier_q30 = (i32::MAX >> 1) - smmul(reflection_q31, reflection_q31);
        inverse_gain_q30 = smmul(inverse_gain_q30, multiplier_q30) << 2;

        if k != 0 {
            let reciprocal_q16 = inverse_q(multiplier_q30, 46);
            let headroom = reciprocal_q16.leading_zeros() - 1;
            let normalized = lshift32(reciprocal_q16, headroom);
            for (i, output) in next[..k].iter_mut().enumerate() {
                let previous = smmul(current[k - i - 1], reflection_q31) << 1;
                let difference = sub32(current[i], previous);
                *output = lshift32(smmul(difference, normalized), 16 - headroom);
            }
            core::mem::swap(&mut current, &mut next);
        }
    }
    Ok(inverse_gain_q30)
}
