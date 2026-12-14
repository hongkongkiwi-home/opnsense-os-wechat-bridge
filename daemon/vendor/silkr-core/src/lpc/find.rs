//! Burg LPC analysis and residual-energy search for NLSF interpolation.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{
    bandwidth::expand_i32,
    burg::modified_burg,
    nlsf::{NO_INTERPOLATION_Q2, from_lpc::lpc_to_nlsf, interpolate, to_lpc::nlsf_to_stable_lpc},
};
use crate::codec::define::{MAX_LPC_ORDER, MAX_SUBFRAME_LENGTH, NB_SUBFR};
use crate::dsp::{filter::lpc_analysis_filter, vector::sum_sqr_shift};
use crate::fixed::{add32, fix_const, rshift32, sub32};

const CONDITIONING_Q32: i32 = fix_const(2.5e-5_f32 as f64, 32);
const CHIRP_Q16: i32 = fix_const(0.99995_f32 as f64, 16);
const HALF_SUBFRAMES: usize = NB_SUBFR / 2;

// Energy accumulation must pair samples as it does in the SDK's stack buffer.
#[repr(align(4))]
struct Residual([i16; HALF_SUBFRAMES * (MAX_SUBFRAME_LENGTH + MAX_LPC_ORDER)]);

/// Returns frame NLSFs and the Q2 interpolation coefficient.
/// Each of the four input subframes starts with ORDER history samples.
pub(crate) fn find_lpc<const ORDER: usize>(
    input: &[i16],
    subframe_length: usize,
    previous_q15: &[i32; ORDER],
    use_interpolation: bool,
) -> ([i32; ORDER], usize) {
    assert!((ORDER + 1..=ORDER + MAX_SUBFRAME_LENGTH).contains(&subframe_length));
    assert_eq!(input.len(), NB_SUBFR * subframe_length);
    let mut full_q16 = [0; ORDER];
    let (energy, energy_q) = modified_burg(input, subframe_length, CONDITIONING_Q32, &mut full_q16);
    expand_i32(&mut full_q16, CHIRP_Q16);
    let mut frequencies_q15 = [0; ORDER];

    if use_interpolation {
        let (first_half, second_half) = input.split_at(HALF_SUBFRAMES * subframe_length);
        let mut second_q16 = [0; ORDER];
        let (second_energy, second_q) = modified_burg(
            second_half,
            subframe_length,
            CONDITIONING_Q32,
            &mut second_q16,
        );
        expand_i32(&mut second_q16, CHIRP_Q16);
        lpc_to_nlsf(&mut second_q16, &mut frequencies_q15);

        // Subtract the second-half energy so the search can compare first halves.
        let common_q = energy_q.min(second_q);
        let mut best = (
            sub32(
                rshift32(energy, (energy_q - common_q) as u32),
                second_energy
                    .checked_shr((second_q - common_q) as u32)
                    .unwrap_or(0),
            ),
            common_q,
        );
        let mut best_blend = NO_INTERPOLATION_Q2;
        let mut scratch = Residual([0; HALF_SUBFRAMES * (MAX_SUBFRAME_LENGTH + MAX_LPC_ORDER)]);
        let residual = &mut scratch.0[..first_half.len()];
        for blend in (0..NO_INTERPOLATION_Q2).rev() {
            let first_q15 = interpolate(previous_q15, &frequencies_q15, blend);
            let coefficients = nlsf_to_stable_lpc(&first_q15);
            lpc_analysis_filter(first_half, &coefficients, &mut [0; ORDER], residual);

            let (a, shift_a) = sum_sqr_shift(&residual[ORDER..subframe_length]);
            let (b, shift_b) = sum_sqr_shift(&residual[subframe_length + ORDER..]);
            let shift = shift_a.max(shift_b);
            let candidate = (
                add32(a >> (shift - shift_a), b >> (shift - shift_b)),
                -(shift as i32),
            );
            let q_difference = candidate.1 - best.1;
            let improves = if q_difference >= 0 {
                rshift32(candidate.0, q_difference as u32) < best.0
            } else {
                best.0
                    .checked_shr((-q_difference) as u32)
                    .is_some_and(|energy| candidate.0 < energy)
            };
            if improves {
                best = candidate;
                best_blend = blend;
            }
        }
        if best_blend != NO_INTERPOLATION_Q2 {
            return (frequencies_q15, best_blend);
        }
    }

    lpc_to_nlsf(&mut full_q16, &mut frequencies_q15);
    (frequencies_q15, NO_INTERPOLATION_Q2)
}
