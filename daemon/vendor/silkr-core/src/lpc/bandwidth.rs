//! Bandwidth expansion of LPC coefficients.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::UNITY_Q16;
use crate::fixed::{add32, mul32, rshift_round32, smulww, sub32};

pub(crate) fn expand_q12(coefficients: &mut [i16], chirp_q16: i32) {
    let difference_q16 = sub32(chirp_q16, UNITY_Q16);
    let mut factor_q16 = chirp_q16;
    for coefficient in coefficients {
        // Rounded products avoid the downward bias of a truncated multiply.
        *coefficient = rshift_round32(mul32(factor_q16, i32::from(*coefficient)), 16) as i16;
        factor_q16 = add32(
            factor_q16,
            rshift_round32(mul32(factor_q16, difference_q16), 16),
        );
    }
}

pub(crate) fn expand_i32(coefficients: &mut [i32], chirp_q16: i32) {
    let mut factor_q16 = chirp_q16;
    for coefficient in coefficients {
        *coefficient = smulww(*coefficient, factor_q16);
        factor_q16 = smulww(chirp_q16, factor_q16);
    }
}
