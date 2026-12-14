//! Long-term prediction analysis, quantization, and scaling.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::{FRAME_DURATION_MS, LTP_ORDER, NB_SUBFR};
use crate::dsp::{
    correlation::{corr_matrix, corr_vector, regularize},
    linear_solver::solve_ldl,
    math::{divide_q, lin2log, sigm_q15},
    vector::{scale_vector32_q26_lshift_18, sum_sqr_shift},
};
use crate::fixed::{
    add_pos_sat32, add32, clz32, fix_const, lshift_sat32, lshift32, rshift_round32, rshift32,
    sat16, smlabb, smlawb, smulbb, smulwb, smulww, sub_sat32, sub32,
};
use crate::tables::ltp::{
    GAIN_RATES_Q6, GAIN_VECTORS_Q14, LTP_GAIN_MIDDLE_AVG_RD_Q14, LTP_SCALES_Q14,
};

use super::residual::covariance_energy;

const HEADROOM: u32 = 2;
const DAMPING_Q16: i32 = fix_const((0.01_f32 / 3.0) as f64, 16);
const SMOOTHING_Q26: i32 = fix_const(0.1_f32 as f64, 26);
const CENTER: usize = LTP_ORDER / 2;
const MATRIX_LEN: usize = LTP_ORDER * LTP_ORDER;
const SCALE_THRESHOLDS_Q15: [i32; 11] = [
    31129, 26214, 16384, 13107, 9830, 6554, 4915, 3276, 2621, 2458, 0,
];

pub(crate) type Taps = [[i16; LTP_ORDER]; NB_SUBFR];
pub(crate) type Weights = [[i32; MATRIX_LEN]; NB_SUBFR];

pub(crate) struct Analysis {
    pub(crate) taps_q14: Taps,
    pub(crate) weights: Weights,
    pub(crate) coding_gain_q7: i32,
}

/// Analyzes the current LPC residual, preceded by a frame of history.
pub(crate) fn analyze(
    residual: &[i16],
    lags: &[usize; NB_SUBFR],
    weights_q15: &[i32; NB_SUBFR],
    subframe_length: usize,
) -> (Analysis, [u32; NB_SUBFR]) {
    let mut taps_q14 = [[0; LTP_ORDER]; NB_SUBFR];
    let mut weights = [[0; MATRIX_LEN]; NB_SUBFR];
    let mut correlation_shifts = [0; NB_SUBFR];
    let mut unpredicted = [0; NB_SUBFR];
    let mut predicted = [0; NB_SUBFR];
    let mut center_weights = [0; NB_SUBFR];

    for (index, matrix) in weights.iter_mut().enumerate() {
        let start = (NB_SUBFR + index) * subframe_length;
        let lagged = start - (lags[index] + CENTER);
        let window = &residual[lagged..lagged + subframe_length + LTP_ORDER - 1];
        let target = &residual[start..start + subframe_length];

        let (mut energy, mut shift) = sum_sqr_shift(target);
        let extra = HEADROOM.saturating_sub(clz32(energy) as u32);
        energy = rshift_round32(energy, extra);
        shift += extra;
        let common_shift = corr_matrix(window, subframe_length, LTP_ORDER, HEADROOM, shift, matrix);
        let mut correlations = [0; LTP_ORDER];
        corr_vector(window, target, common_shift, &mut correlations);
        energy >>= common_shift - shift;
        let damping = smlawb(1, energy, DAMPING_Q16);
        let damping = smlawb(damping, matrix[0], DAMPING_Q16);
        let damping = smlawb(damping, matrix[MATRIX_LEN - 1], DAMPING_Q16);
        regularize(matrix, &mut energy, damping, LTP_ORDER);

        let mut solution_q16 = [0; LTP_ORDER];
        solve_ldl(matrix, &correlations, &mut solution_q16)
            .expect("regularized LTP autocorrelation must factorize");
        let taps = solution_q16.map(|tap| sat16(rshift_round32(tap, 2)));
        let remaining = covariance_energy(&taps, matrix, &correlations, energy, 14);
        taps_q14[index] = taps;
        correlation_shifts[index] = common_shift;
        unpredicted[index] = energy;
        predicted[index] = remaining;

        let extra = common_shift.min(HEADROOM);
        let weight = weights_q15[index];
        let denominator = add32(
            lshift_sat32(smulwb(remaining, weight), 1 + extra),
            smulwb(subframe_length as i32, 655) >> (common_shift - extra),
        )
        .max(1);
        let mut scale_q26 = ((weight << 16) / denominator) >> (5 + common_shift - extra);
        let matrix_max = matrix.iter().copied().fold(0, i32::max);
        let scale_bits = 4 + clz32(matrix_max);
        if scale_bits < 31 {
            scale_q26 = scale_q26.min(1 << scale_bits);
        }
        scale_vector32_q26_lshift_18(matrix, scale_q26);
        center_weights[index] = matrix[CENTER * (LTP_ORDER + 1)];
    }

    let max_shift = correlation_shifts.iter().copied().max().unwrap_or(0);
    let weighted_energy = |energies: [i32; NB_SUBFR]| {
        (0..NB_SUBFR).fold(0, |sum, i| {
            let shift = 1 + max_shift - correlation_shifts[i];
            add32(sum, add32(smulwb(energies[i], weights_q15[i]), 1) >> shift)
        })
    };
    let ratio_q16 = divide_q(
        weighted_energy(unpredicted),
        weighted_energy(predicted).max(1),
        16,
    );
    let coding_gain_q7 = smulbb(3, lin2log(ratio_q16) - (16 << 7));
    smooth(&mut taps_q14, center_weights, correlation_shifts, max_shift);

    (
        Analysis {
            taps_q14,
            weights,
            coding_gain_q7,
        },
        correlation_shifts,
    )
}

fn smooth(taps: &mut Taps, weights: [i32; NB_SUBFR], shifts: [u32; NB_SUBFR], max_shift: u32) {
    let sums = taps.map(|row| row.into_iter().map(i32::from).sum::<i32>());
    let max_sum = sums.iter().map(|sum| sum.abs()).max().unwrap_or(0);
    let max_weight_bits = weights
        .iter()
        .zip(shifts)
        .fold(0, |bits, (&weight, shift)| {
            bits.max(32 - clz32(weight) + shift as i32 - max_shift as i32)
        });
    let extra = (max_weight_bits + 32 - clz32(max_sum) - 14 - (29 + max_shift as i32)).max(0);
    let common_shift = max_shift + extra as u32;
    let mut weight_sum = rshift32(262, common_shift) + 1;
    let mut weighted_taps = 0;
    for i in 0..NB_SUBFR {
        let weight = rshift32(weights[i], common_shift - shifts[i]);
        weight_sum = add32(weight_sum, weight);
        weighted_taps = add32(weighted_taps, lshift32(smulww(weight, sums[i]), 2));
    }
    let mean_q12 = divide_q(weighted_taps, weight_sum, 12);
    for i in 0..NB_SUBFR {
        let weight_q16 = if shifts[i] < 2 {
            weights[i] >> (2 - shifts[i])
        } else {
            lshift_sat32(weights[i], shifts[i] - 2)
        };
        let gain_q10 = SMOOTHING_Q26 / add32(SMOOTHING_Q26 >> 10, weight_q16);
        let difference_q16 = lshift_sat32(sub_sat32(mean_q12, sums[i] >> 2), 4);
        let delta = taps[i].map(|tap| i32::from(tap.max(1638)));
        let adjustment_q12 = gain_q10.wrapping_mul(difference_q16) / delta.iter().sum::<i32>();
        for (tap, delta) in taps[i].iter_mut().zip(delta) {
            *tap = add32(
                i32::from(*tap),
                smulwb(lshift_sat32(adjustment_q12, 4), delta),
            )
            .clamp(-16000, 28000) as i16;
        }
    }
}

pub(crate) fn quantize(
    taps_q14: &mut Taps,
    weights: &Weights,
    rate_weight_q8: i32,
    low_complexity: bool,
) -> (usize, [usize; NB_SUBFR]) {
    let mut best_cost = i32::MAX;
    let mut best_book = 0;
    let mut best_indices = [0; NB_SUBFR];
    for (book, (&vectors, &lengths)) in GAIN_VECTORS_Q14.iter().zip(&GAIN_RATES_Q6).enumerate() {
        let mut cost = 0;
        let indices = core::array::from_fn(|i| {
            let rows = weights[i].as_chunks::<LTP_ORDER>().0;
            let (index, subframe_cost) = nearest_weighted(
                &taps_q14[i],
                rows.try_into().expect("square LTP matrix"),
                vectors,
                lengths,
                rate_weight_q8,
            );
            cost = add_pos_sat32(cost, subframe_cost);
            index
        });
        cost = cost.min(i32::MAX - 1);
        if cost < best_cost {
            best_cost = cost;
            best_book = book;
            best_indices = indices;
        }
        if low_complexity && cost < LTP_GAIN_MIDDLE_AVG_RD_Q14 {
            break;
        }
    }
    *taps_q14 = best_indices.map(|index| GAIN_VECTORS_Q14[best_book][index]);
    (best_book, best_indices)
}

/// Filters four overlapping PCM windows, each starting with LPC history.
pub(crate) fn filter(
    output: &mut [i16],
    pcm: &[i16],
    taps_q14: &Taps,
    lags: &[usize; NB_SUBFR],
    inverse_gains_q16: &[i32; NB_SUBFR],
    subframe_length: usize,
    history_length: usize,
) {
    let window_length = subframe_length + history_length;
    let frame_length = NB_SUBFR * subframe_length;
    debug_assert_eq!(output.len(), NB_SUBFR * window_length);
    for (i, residual) in output.chunks_exact_mut(window_length).enumerate() {
        let start = frame_length + i * subframe_length - history_length;
        let lagged = start - (lags[i] + CENTER);
        let history = &pcm[lagged..lagged + window_length + LTP_ORDER - 1];
        for ((result, &sample), past) in residual
            .iter_mut()
            .zip(&pcm[start..])
            .zip(history.windows(LTP_ORDER))
        {
            let prediction_q14 = past
                .iter()
                .rev()
                .zip(&taps_q14[i])
                .fold(0, |sum, (&sample, &tap)| {
                    smlabb(sum, i32::from(sample), i32::from(tap))
                });
            let difference = sat16(i32::from(sample) - rshift_round32(prediction_q14, 14));
            *result = smulwb(inverse_gains_q16[i], i32::from(difference)) as i16;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScaleHistory {
    pub(crate) previous_coding_gain_q7: i32,
    pub(crate) high_pass_gain_q7: i32,
}

impl ScaleHistory {
    pub(crate) fn update(
        &mut self,
        coding_gain_q7: i32,
        packet_loss: usize,
        packet_size_ms: usize,
        conditional: bool,
    ) -> (usize, i16) {
        self.high_pass_gain_q7 = add32(
            sub32(coding_gain_q7, self.previous_coding_gain_q7).max(0),
            rshift_round32(self.high_pass_gain_q7, 1),
        );
        self.previous_coding_gain_q7 = coding_gain_q7;
        let combined_q5 =
            rshift_round32(add32(coding_gain_q7 >> 1, self.high_pass_gain_q7 >> 1), 3);
        let limit_q15 = sigm_q15(combined_q5 - (3 << 5));

        let mut index = 0;
        if !conditional {
            let loss = packet_loss + packet_size_ms / FRAME_DURATION_MS as usize - 1;
            let threshold =
                |loss: usize| SCALE_THRESHOLDS_Q15[loss.min(SCALE_THRESHOLDS_Q15.len() - 1)];
            if limit_q15 > threshold(loss) {
                index = 2;
            } else if limit_q15 > threshold(loss + 1) {
                index = 1;
            }
        }
        (index, LTP_SCALES_Q14[index])
    }
}

/// Matrix-weighted vector quantization for the five LTP taps
/// (`SKP_Silk_VQ_nearest_neighbor_FIX`). Returns the first minimum's index and
/// Q14 rate-distortion cost.
pub(crate) fn nearest_weighted(
    input_q14: &[i16; LTP_ORDER],
    weights_q18: &[[i32; LTP_ORDER]; LTP_ORDER],
    vectors_q14: &[[i16; LTP_ORDER]],
    lengths_q6: &[i16],
    rate_weight_q8: i32,
) -> (usize, i32) {
    assert!(!vectors_q14.is_empty() && vectors_q14.len() == lengths_q6.len());
    let mut best = (0, i32::MAX);
    for (index, (vector, &length)) in vectors_q14.iter().zip(lengths_q6).enumerate() {
        let difference: [i32; LTP_ORDER] =
            core::array::from_fn(|i| i32::from(input_q14[i].wrapping_sub(vector[i])));
        let mut cost = smulbb(rate_weight_q8, i32::from(length));
        for (i, row) in weights_q18.iter().enumerate() {
            // The symmetric cross terms are counted twice after each product
            // has been shifted. Only the upper triangle contributes.
            let mut cross_q16 = 0;
            for (&weight, &delta) in row[i + 1..].iter().zip(&difference[i + 1..]) {
                cross_q16 = smlawb(cross_q16, weight, delta);
            }
            let row_q16 = smlawb(lshift32(cross_q16, 1), row[i], difference[i]);
            cost = smlawb(cost, row_q16, difference[i]);
        }
        if cost < best.1 {
            best = (index, cost);
        }
    }
    best
}
