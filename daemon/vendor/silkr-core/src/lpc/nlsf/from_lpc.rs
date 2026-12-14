//! LPC-to-NLSF conversion by interleaved polynomial root search
//! (`SKP_Silk_A2NLSF`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use core::num::NonZeroI32;

use super::NLSF_RANGE_Q15;
use crate::codec::define::{MAX_LPC_ORDER, UNITY_Q16};
use crate::fixed::{abs32, add32, div32, lshift32, rshift_round32, smlaww, sub32};
use crate::lpc::bandwidth::expand_i32;
use crate::tables::lsf_cos::LSF_COS_Q12;

const BISECTIONS: u32 = 3;
const INTERVAL_BITS: u32 = 8;
const MAX_EXPANSIONS: i32 = 30;
type Polynomial = [i32; MAX_LPC_ORDER / 2 + 1];

/// Writes Q15 frequencies and expands the Q16 input coefficients if needed.
pub(crate) fn lpc_to_nlsf(coefficients_q16: &mut [i32], frequencies_q15: &mut [i32]) {
    let order = coefficients_q16.len();
    assert!((2..=MAX_LPC_ORDER).contains(&order) && order.is_multiple_of(2));
    assert_eq!(frequencies_q15.len(), order);

    for attempt in 0..=MAX_EXPANSIONS {
        if attempt != 0 {
            expand_i32(coefficients_q16, UNITY_Q16 - (10 + attempt) * attempt);
        }
        if find_roots(&polynomials(coefficients_q16), frequencies_q15) {
            return;
        }
    }

    let spacing = NLSF_RANGE_Q15 / (order as i32 + 1);
    for (index, frequency) in frequencies_q15.iter_mut().enumerate() {
        *frequency = spacing * (index as i32 + 1);
    }
}

fn polynomials(coefficients: &[i32]) -> [Polynomial; 2] {
    let degree = coefficients.len() / 2;
    let mut even = [0; MAX_LPC_ORDER / 2 + 1];
    let mut odd = even;
    even[degree] = UNITY_Q16;
    odd[degree] = UNITY_Q16;
    for (index, (&first, &second)) in coefficients[..degree]
        .iter()
        .rev()
        .zip(&coefficients[degree..])
        .enumerate()
    {
        even[index] = sub32(first.wrapping_neg(), second);
        odd[index] = sub32(second, first);
    }
    // Remove the known roots at z = -1 and z = 1.
    for index in (1..=degree).rev() {
        even[index - 1] = sub32(even[index - 1], even[index]);
        odd[index - 1] = add32(odd[index - 1], odd[index]);
    }
    for polynomial in [&mut even, &mut odd] {
        // Change the basis from cos(n*f) to cos(f)^n.
        for k in 2..=degree {
            for n in (k + 1..=degree).rev() {
                polynomial[n - 2] = sub32(polynomial[n - 2], polynomial[n]);
            }
            polynomial[k - 2] = sub32(polynomial[k - 2], lshift32(polynomial[k], 1));
        }
    }
    [even, odd]
}

fn evaluate(polynomial: &[i32], x_q12: i32) -> i32 {
    let (&last, rest) = polynomial.split_last().expect("nonempty polynomial");
    rest.iter().rev().fold(last, |value, &coefficient| {
        smlaww(coefficient, value, x_q12 << 4)
    })
}

fn find_roots(polynomials: &[Polynomial; 2], frequencies: &mut [i32]) -> bool {
    let degree = frequencies.len() / 2;
    let mut root = 0;
    let mut xlo = LSF_COS_Q12[0];
    let mut ylo = evaluate(&polynomials[0][..=degree], xlo);
    if ylo < 0 {
        frequencies[0] = 0;
        root = 1;
        ylo = evaluate(&polynomials[1][..=degree], xlo);
    }

    let mut index = 1;
    while index < LSF_COS_Q12.len() {
        let polynomial = &polynomials[root & 1][..=degree];
        let xhi = LSF_COS_Q12[index];
        let yhi = evaluate(polynomial, xhi);
        if crosses_zero(ylo, yhi) {
            let fraction = interpolate_root(polynomial, (xlo, ylo), (xhi, yhi));
            frequencies[root] = ((index as i32) << INTERVAL_BITS)
                .wrapping_add(fraction)
                .min(NLSF_RANGE_Q15 - 1);
            root += 1;
            if root == frequencies.len() {
                return true;
            }
            // Search the other polynomial from the same table interval.
            xlo = LSF_COS_Q12[index - 1];
            ylo = (1 - (root as i32 & 2)) << 12;
        } else {
            index += 1;
            (xlo, ylo) = (xhi, yhi);
        }
    }
    false
}

fn crosses_zero(first: i32, second: i32) -> bool {
    (first <= 0 && second >= 0) || (first >= 0 && second <= 0)
}

fn interpolate_root(polynomial: &[i32], lower: (i32, i32), upper: (i32, i32)) -> i32 {
    let (mut xlo, mut ylo) = lower;
    let (mut xhi, mut yhi) = upper;
    let mut fraction = -(1 << INTERVAL_BITS);
    for step in 0..BISECTIONS {
        let midpoint = rshift_round32(xlo + xhi, 1);
        let value = evaluate(polynomial, midpoint);
        if crosses_zero(ylo, value) {
            (xhi, yhi) = (midpoint, value);
        } else {
            (xlo, ylo) = (midpoint, value);
            fraction += (1 << (INTERVAL_BITS - 1)) >> step;
        }
    }

    let difference = sub32(ylo, yhi);
    let precision = INTERVAL_BITS - BISECTIONS;
    let (numerator, denominator) = if abs32(ylo) < UNITY_Q16 {
        (add32(lshift32(ylo, precision), difference >> 1), difference)
    } else {
        (ylo, difference >> precision)
    };
    add32(
        fraction,
        NonZeroI32::new(denominator).map_or(0, |denominator| div32(numerator, denominator)),
    )
}
