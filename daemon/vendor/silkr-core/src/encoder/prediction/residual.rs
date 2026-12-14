//! Covariance and LPC residual energies.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::{LPC_COEFFICIENT_SETS, MAX_LPC_ORDER, MAX_SUBFRAME_LENGTH, NB_SUBFR};
use crate::dsp::{filter::lpc_analysis_filter, vector::sum_sqr_shift};
use crate::fixed::{add_lshift32, clz32, lshift32, smlawb, smmul, smulwb, sub32};

const HALF_SUBFRAMES: usize = NB_SUBFR / LPC_COEFFICIENT_SETS;

// The SDK measures energy on a word-aligned stack buffer.
#[repr(align(4))]
struct Residual([i16; HALF_SUBFRAMES * (MAX_SUBFRAME_LENGTH + MAX_LPC_ORDER)]);

pub(crate) fn covariance_energy(
    coefficients: &[i16],
    matrix: &[i32],
    correlations: &[i32],
    energy: i32,
    coefficient_q: u32,
) -> i32 {
    let order = coefficients.len();
    let left_shift = 16 - coefficient_q;
    let peak = coefficients
        .iter()
        .map(|&tap| i32::from(tap).abs())
        .max()
        .unwrap_or(0);
    let matrix_peak = matrix[0].max(matrix[order * order - 1]);
    let product = (order as i32).wrapping_mul(smulwb(matrix_peak, peak) >> 4);
    let extra_q = (left_shift as i32)
        .min(clz32(peak) - 17)
        .min(clz32(product) - 5)
        .max(0) as u32;
    let shift = left_shift - extra_q;
    let mut scaled = [0; MAX_LPC_ORDER];
    for (scaled, &tap) in scaled.iter_mut().zip(coefficients) {
        *scaled = lshift32(i32::from(tap), extra_q);
    }
    let cross = correlations
        .iter()
        .zip(scaled)
        .fold(0, |sum, (&value, tap)| smlawb(sum, value, tap));
    let mut quadratic = 0;
    for (i, row) in matrix.chunks_exact(order).enumerate() {
        let upper = row[i + 1..]
            .iter()
            .zip(&scaled[i + 1..])
            .fold(0, |sum, (&value, &tap)| smlawb(sum, value, tap));
        let diagonal = smlawb(upper, row[i] >> 1, scaled[i]);
        quadratic = smlawb(quadratic, diagonal, scaled[i]);
    }
    let residual = add_lshift32(sub32(energy >> (1 + shift), cross), quadratic, shift);
    if residual < 1 {
        1
    } else if residual > i32::MAX >> (shift + 2) {
        i32::MAX >> 1
    } else {
        residual << (shift + 1)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Energies {
    pub(crate) values: [i32; NB_SUBFR],
    pub(crate) q: [i32; NB_SUBFR],
}

pub(crate) fn lpc_energy<const ORDER: usize>(
    input: &[i16],
    coefficients_q12: &[[i16; ORDER]; LPC_COEFFICIENT_SETS],
    local_gains: &[i32; NB_SUBFR],
    subframe_length: usize,
) -> Energies {
    let window = ORDER + subframe_length;
    let half_length = HALF_SUBFRAMES * window;
    let mut scratch = Residual([0; HALF_SUBFRAMES * (MAX_SUBFRAME_LENGTH + MAX_LPC_ORDER)]);
    let output = &mut scratch.0[..half_length];
    let mut energies = Energies::default();
    for (half, coefficients) in coefficients_q12.iter().enumerate() {
        let start = half * half_length;
        lpc_analysis_filter(
            &input[start..start + half_length],
            coefficients,
            &mut [0; ORDER],
            output,
        );
        for (subframe, residual) in output.chunks_exact(window).enumerate() {
            let index = half * HALF_SUBFRAMES + subframe;
            let (energy, shift) = sum_sqr_shift(&residual[ORDER..]);
            let energy_headroom = clz32(energy) - 1;
            let gain_headroom = clz32(local_gains[index]) - 1;
            let gain = lshift32(local_gains[index], gain_headroom as u32);
            energies.values[index] =
                smmul(smmul(gain, gain), lshift32(energy, energy_headroom as u32));
            energies.q[index] = -(shift as i32) + energy_headroom + 2 * gain_headroom - 64;
        }
    }
    energies
}
