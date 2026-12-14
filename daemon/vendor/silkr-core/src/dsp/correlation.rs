//! Fixed-point autocorrelations and lagged Gram matrices.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::vector::{inner_prod_aligned, inner_prod16_aligned_64, sum_sqr_shift};
use crate::codec::define::MAX_LPC_ORDER;
use crate::fixed::{add32, clz32, clz64, lshift32, rshift32, smlawb, smulbb, sub32};

/// Writes up to `input.len()` taps, returning their right shift from Q0.
pub(crate) fn autocorr(input: &[i16], output: &mut [i32]) -> i32 {
    assert!(!input.is_empty() && !output.is_empty());
    let energy = inner_prod16_aligned_64(input, input) + 1;
    let shift = 35 - clz64(energy);
    let count = output.len().min(input.len());
    output[0] = if shift <= 0 {
        lshift32(energy as i32, (-shift) as u32)
    } else {
        (energy >> shift) as i32
    };
    for (lag, correlation) in output[..count].iter_mut().enumerate().skip(1) {
        let left = &input[..input.len() - lag];
        let right = &input[lag..];
        *correlation = if shift <= 0 {
            lshift32(inner_prod_aligned(left, right), (-shift) as u32)
        } else {
            (inner_prod16_aligned_64(left, right) >> shift) as i32
        };
    }
    shift
}

pub(crate) fn warped_autocorr(input: &[i16], warping_q16: i16, output: &mut [i32]) -> i32 {
    const STATE_Q: u32 = 14;
    const CORRELATION_Q: u32 = 10;
    const PRODUCT_SHIFT: u32 = 2 * STATE_Q - CORRELATION_Q;

    let order = output.len().checked_sub(1).expect("at least one tap");
    assert!(order <= MAX_LPC_ORDER && order.is_multiple_of(2));
    let mut state = [0; MAX_LPC_ORDER + 1];
    let mut correlations = [0_i64; MAX_LPC_ORDER + 1];
    for &sample in input {
        let base = i32::from(sample) << STATE_Q;
        let mut current = base;
        for tap in 0..order {
            let next = smlawb(
                state[tap],
                sub32(state[tap + 1], current),
                i32::from(warping_q16),
            );
            state[tap] = current;
            correlations[tap] += (i64::from(current) * i64::from(base)) >> PRODUCT_SHIFT;
            current = next;
        }
        state[order] = current;
        correlations[order] += (i64::from(current) * i64::from(base)) >> PRODUCT_SHIFT;
    }

    let shift =
        (clz64(correlations[0]) - 35).clamp(-12 - CORRELATION_Q as i32, 30 - CORRELATION_Q as i32);
    for (output, sum) in output.iter_mut().zip(correlations) {
        *output = if shift >= 0 {
            sum << shift
        } else {
            sum >> -shift
        } as i32;
    }
    -(CORRELATION_Q as i32 + shift)
}

/// Writes the row-major Gram matrix and returns its common right shift.
pub(crate) fn corr_matrix(
    input: &[i16],
    length: usize,
    order: usize,
    headroom: u32,
    min_shift: u32,
    matrix: &mut [i32],
) -> u32 {
    assert!((1..=MAX_LPC_ORDER).contains(&order) && length > 0);
    assert_eq!(input.len(), length + order - 1);
    assert_eq!(matrix.len(), order * order);
    assert!(headroom < 32 && min_shift < 32);
    let (mut energy, mut shift) = sum_sqr_shift(input);
    let extra_shift = headroom.saturating_sub(clz32(energy) as u32);
    energy = rshift32(energy, extra_shift);
    shift += extra_shift;

    // Remove the history samples at the original scale before applying the floor.
    let first = order - 1;
    for &sample in &input[..first] {
        energy = sub32(energy, shifted_product(sample, sample, shift));
    }
    energy = rshift32(energy, min_shift.saturating_sub(shift));
    shift = shift.max(min_shift);

    for lag in 0..order {
        let other = first - lag;
        if lag != 0 {
            energy = shifted_dot(&input[first..], &input[other..other + length], shift);
        }
        matrix[lag] = energy;
        matrix[lag * order] = energy;
        for col in 1..order - lag {
            let (left, right) = (first - col, other - col);
            let outgoing = shifted_product(input[left + length], input[right + length], shift);
            let incoming = shifted_product(input[left], input[right], shift);
            energy = add32(sub32(energy, outgoing), incoming);
            matrix[col * order + col + lag] = energy;
            matrix[(col + lag) * order + col] = energy;
        }
    }
    shift
}

pub(crate) fn corr_vector(input: &[i16], target: &[i16], shift: u32, output: &mut [i32]) {
    let order = output.len();
    assert!((1..=MAX_LPC_ORDER).contains(&order) && !target.is_empty() && shift < 32);
    assert_eq!(input.len(), target.len() + order - 1);
    for (lag, product) in output.iter_mut().enumerate() {
        let start = order - 1 - lag;
        *product = shifted_dot(&input[start..start + target.len()], target, shift);
    }
}

pub(crate) fn regularize(matrix: &mut [i32], energy: &mut i32, noise: i32, order: usize) {
    assert!(order > 0 && matrix.len() == order * order);
    for diagonal in matrix.iter_mut().step_by(order + 1) {
        *diagonal = add32(*diagonal, noise);
    }
    *energy = add32(*energy, noise);
}

fn shifted_dot(left: &[i16], right: &[i16], shift: u32) -> i32 {
    if shift == 0 {
        return inner_prod_aligned(left, right);
    }
    left.iter().zip(right).fold(0, |sum, (&left, &right)| {
        add32(sum, shifted_product(left, right, shift))
    })
}

fn shifted_product(left: i16, right: i16, shift: u32) -> i32 {
    rshift32(smulbb(i32::from(left), i32::from(right)), shift)
}
