//! Modified Burg analysis of a stack of history-prefixed PCM subframes.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::{MAX_LPC_ORDER, MAX_SUBFRAME_LENGTH, NB_SUBFR, UNITY_Q16};
use crate::dsp::{
    math::divide_q,
    vector::{inner_prod_aligned, inner_prod16_aligned_64, sum_sqr_shift},
};
use crate::fixed::{
    abs32, add_lshift32, add32, clz32, lshift32, mla32, rshift_round32, smlawb, smlaww, smmul,
};

const COEFFICIENT_Q: i32 = 25;
const HEADROOM: i32 = 2;
const MIN_SHIFT: i32 = -16;
const MAX_SHIFT: i32 = 32 - COEFFICIENT_Q;

/// Returns the residual energy and its Q value, and writes Q16 coefficients.
pub(crate) fn modified_burg(
    input: &[i16],
    subframe_length: usize,
    white_noise_q32: i32,
    prediction_q16: &mut [i32],
) -> (i32, i32) {
    let order = prediction_q16.len();
    assert!((1..=MAX_LPC_ORDER).contains(&order));
    assert!(subframe_length > order && input.len().is_multiple_of(subframe_length));
    let subframes = input.chunks_exact(subframe_length);
    assert!((1..=NB_SUBFR).contains(&subframes.len()));
    assert!(input.len() <= NB_SUBFR * (MAX_SUBFRAME_LENGTH + MAX_LPC_ORDER));

    let (energy, shift) = normalized_energy(input);
    let mut row = [0; MAX_LPC_ORDER];
    for frame in subframes.clone() {
        for (lag, value) in row[..order].iter_mut().enumerate() {
            let lag = lag + 1;
            let left = &frame[..subframe_length - lag];
            let right = &frame[lag..];
            let correlation = if shift > 0 {
                (inner_prod16_aligned_64(left, right) >> shift) as i32
            } else {
                lshift32(inner_prod_aligned(left, right), (-shift) as u32)
            };
            *value = add32(*value, correlation);
        }
    }

    let noise = smmul(white_noise_q32, energy);
    let mut forward = BurgSide::new(row, add32(add32(energy, noise), 1));
    let mut backward = forward;
    let mut coefficients = [0; MAX_LPC_ORDER];
    for stage in 0..order {
        for frame in subframes.clone() {
            let previous = &coefficients[..stage];
            forward.remove_boundary(|i| i32::from(frame[i]), previous, shift);
            backward.remove_boundary(
                |i| i32::from(frame[subframe_length - 1 - i]),
                previous,
                shift,
            );
        }

        let mut next_forward = forward.row[stage];
        let mut next_backward = backward.row[stage];
        let mut numerator = 0;
        let mut denominator = add32(forward.filtered[0], backward.filtered[0]);
        for (k, &coefficient) in coefficients[..stage].iter().enumerate() {
            let headroom = (clz32(abs32(coefficient)) - 1).min(MAX_SHIFT);
            let normalized = lshift32(coefficient, headroom as u32);
            let shift = (MAX_SHIFT - headroom) as u32;
            let accumulate = |sum, value| add_lshift32(sum, smmul(value, normalized), shift);
            next_forward = accumulate(next_forward, backward.row[stage - 1 - k]);
            next_backward = accumulate(next_backward, forward.row[stage - 1 - k]);
            numerator = accumulate(numerator, backward.filtered[stage - k]);
            denominator = accumulate(
                denominator,
                add32(forward.filtered[k + 1], backward.filtered[k + 1]),
            );
        }
        forward.filtered[stage + 1] = next_forward;
        backward.filtered[stage + 1] = next_backward;
        numerator = lshift32(add32(numerator, next_backward).wrapping_neg(), 1);
        if denominator <= 0 || numerator.unsigned_abs() >= denominator as u32 {
            break;
        }
        let reflection_q31 = divide_q(numerator, denominator, 31);
        for k in 0..stage.div_ceil(2) {
            let opposite = stage - 1 - k;
            (coefficients[k], coefficients[opposite]) =
                reflect(coefficients[k], coefficients[opposite], reflection_q31);
        }
        coefficients[stage] = reflection_q31 >> (31 - COEFFICIENT_Q);
        for (forward_value, backward_value) in forward.filtered[..=stage + 1]
            .iter_mut()
            .zip(backward.filtered[..=stage + 1].iter_mut().rev())
        {
            (*forward_value, *backward_value) =
                reflect(*forward_value, *backward_value, reflection_q31);
        }
    }

    let mut residual = forward.filtered[0];
    let mut norm_q16 = UNITY_Q16;
    for (k, output) in prediction_q16.iter_mut().enumerate() {
        let coefficient = rshift_round32(coefficients[k], (COEFFICIENT_Q - 16) as u32);
        residual = smlaww(residual, forward.filtered[k + 1], coefficient);
        norm_q16 = smlaww(norm_q16, coefficient, coefficient);
        *output = coefficient.wrapping_neg();
    }
    (smlaww(residual, noise, norm_q16.wrapping_neg()), -shift)
}

fn normalized_energy(input: &[i16]) -> (i32, i32) {
    let (energy, shift) = sum_sqr_shift(input);
    let shift = shift as i32;
    if shift > MAX_SHIFT {
        return (lshift32(energy, (shift - MAX_SHIFT) as u32), MAX_SHIFT);
    }
    let extra_shift = (HEADROOM + 1 - clz32(energy)).clamp(MIN_SHIFT - shift, MAX_SHIFT - shift);
    let energy = if extra_shift > 0 {
        energy >> extra_shift
    } else {
        lshift32(energy, (-extra_shift) as u32)
    };
    (energy, shift + extra_shift)
}

fn reflect(first: i32, second: i32, reflection_q31: i32) -> (i32, i32) {
    (
        add_lshift32(first, smmul(second, reflection_q31), 1),
        add_lshift32(second, smmul(first, reflection_q31), 1),
    )
}

#[derive(Clone, Copy)]
struct BurgSide {
    row: [i32; MAX_LPC_ORDER],
    filtered: [i32; MAX_LPC_ORDER + 1],
}

impl BurgSide {
    fn new(row: [i32; MAX_LPC_ORDER], energy: i32) -> Self {
        let mut filtered = [0; MAX_LPC_ORDER + 1];
        filtered[0] = energy;
        Self { row, filtered }
    }

    fn remove_boundary(&mut self, edge: impl Fn(usize) -> i32, coefficients: &[i32], shift: i32) {
        let stage = coefficients.len();
        if shift > -2 {
            let sample = lshift32(edge(stage), (16 - shift) as u32).wrapping_neg();
            let mut error = lshift32(edge(stage), (COEFFICIENT_Q - 16) as u32);
            for (k, &coefficient) in coefficients.iter().enumerate() {
                let previous = edge(stage - 1 - k);
                self.row[k] = smlawb(self.row[k], sample, previous);
                error = smlawb(error, coefficient, previous);
            }
            let scaled_error = lshift32(error.wrapping_neg(), (MAX_SHIFT - shift) as u32);
            for (k, value) in self.filtered[..=stage].iter_mut().enumerate() {
                *value = smlawb(*value, scaled_error, edge(stage - k));
            }
        } else {
            let sample = lshift32(edge(stage), (-shift) as u32).wrapping_neg();
            let mut error_q17 = lshift32(edge(stage), 17);
            for (k, &coefficient) in coefficients.iter().enumerate() {
                let previous = edge(stage - 1 - k);
                self.row[k] = mla32(self.row[k], sample, previous);
                error_q17 = mla32(
                    error_q17,
                    previous,
                    rshift_round32(coefficient, (COEFFICIENT_Q - 17) as u32),
                );
            }
            for (k, value) in self.filtered[..=stage].iter_mut().enumerate() {
                let scaled_sample = lshift32(edge(stage - k), (-shift - 1) as u32);
                *value = smlaww(*value, error_q17.wrapping_neg(), scaled_sample);
            }
        }
    }
}
