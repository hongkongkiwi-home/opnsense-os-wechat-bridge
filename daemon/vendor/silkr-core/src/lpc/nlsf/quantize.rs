//! NLSF weighting and multistage vector quantization
//! (`SKP_Silk_NLSF_MSVQ_encode_FIX` and `SKP_Silk_NLSF_VQ_weights_laroia`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{NLSF_RANGE_Q15, NO_INTERPOLATION_Q2, decode, interpolate, to_lpc::nlsf_to_stable_lpc};
use crate::Complexity;
use crate::codec::{
    define::{LPC_COEFFICIENT_SETS, NLSF_MSVQ_MAX_CB_STAGES},
    params::SignalType,
};
use crate::dsp::sort::insertion_sort_increasing;
use crate::fixed::{add_pos_sat32, fix_const, smlabb, smlawb, smulbb, smulwb, sub32};
use crate::tables::nlsf::{Codebook, Stage};

const MAX_SURVIVORS: usize = 16;
// The first stage has at most 128 vectors and only one input.
const MAX_LATER_STAGE_VECTORS: usize = 16;
const MAX_STAGE_CANDIDATES: usize = MAX_SURVIVORS * MAX_LATER_STAGE_VECTORS;
const SURVIVOR_RELATIVE_COST_Q16: i32 = fix_const(0.1_f32 as f64, 16);
const MIN_WEIGHT_GAP_Q15: i32 = 3;
const WEIGHT_NUMERATOR: i32 = NLSF_RANGE_Q15 << 6;

type Path = [usize; NLSF_MSVQ_MAX_CB_STAGES];

#[derive(Clone, Copy)]
pub(crate) struct Settings {
    pub(crate) signal: SignalType,
    pub(crate) complexity: Complexity,
    pub(crate) speech_activity_q8: i32,
    pub(crate) sparseness_q8: i32,
    pub(crate) use_interpolation: bool,
    pub(crate) interpolation_q2: usize,
    pub(crate) first_frame_after_reset: bool,
}

pub(crate) struct QuantizedNlsf<const ORDER: usize> {
    pub(crate) indices: Path,
    pub(crate) frequencies_q15: [i32; ORDER],
}

/// Quantizes the frame's frequencies with the codebook for its order and signal.
pub(crate) fn process<const ORDER: usize>(
    frequencies_q15: &[i32; ORDER],
    previous_q15: &[i32; ORDER],
    book: &Codebook<ORDER>,
    settings: Settings,
) -> (QuantizedNlsf<ORDER>, [[i16; ORDER]; LPC_COEFFICIENT_SETS]) {
    let activity = settings.speech_activity_q8;
    let sparseness = settings.sparseness_q8;
    debug_assert!((0..=256).contains(&activity) && (0..=256).contains(&sparseness));
    let (rate_weight, fluctuation_weight) = match settings.signal {
        SignalType::Voiced => (smlawb(66, -8388, activity), smlawb(6554, -838848, activity)),
        SignalType::Unvoiced => (
            smlawb(164, -33554, activity),
            smlawb(13107, -1677696, activity + sparseness),
        ),
    };
    let blend = settings.interpolation_q2;
    debug_assert!(blend <= NO_INTERPOLATION_Q2);
    let interpolate_first_half = settings.use_interpolation && blend < NO_INTERPOLATION_Q2;
    let mut weights = laroia_weights(frequencies_q15);
    if interpolate_first_half {
        let first_half = interpolate(previous_q15, frequencies_q15, blend);
        let first_half_weights = laroia_weights(&first_half);
        let blend_squared_q15 = ((blend * blend) as i32) << 11;
        for (weight, first_half_weight) in weights.iter_mut().zip(first_half_weights) {
            *weight = smlawb(*weight >> 1, first_half_weight, blend_squared_q15);
        }
    }

    let quantized = encode(
        frequencies_q15,
        book,
        &weights,
        rate_weight.max(1),
        (!settings.first_frame_after_reset).then_some((previous_q15, fluctuation_weight)),
        settings.complexity,
    );
    let second_half = nlsf_to_stable_lpc(&quantized.frequencies_q15);
    let first_half = if interpolate_first_half {
        let interpolated = interpolate(previous_q15, &quantized.frequencies_q15, blend);
        nlsf_to_stable_lpc(&interpolated)
    } else {
        second_half
    };
    (quantized, [first_half, second_half])
}

pub(crate) fn laroia_weights<const ORDER: usize>(frequencies_q15: &[i32; ORDER]) -> [i32; ORDER] {
    debug_assert!(ORDER > 0 && ORDER.is_multiple_of(2));
    let inverse_gap = |gap: i32| WEIGHT_NUMERATOR / gap.max(MIN_WEIGHT_GAP_Q15);
    let mut previous_gap = inverse_gap(frequencies_q15[0]);
    core::array::from_fn(|index| {
        let next = frequencies_q15
            .get(index + 1)
            .copied()
            .unwrap_or(NLSF_RANGE_Q15);
        let next_gap = inverse_gap(sub32(next, frequencies_q15[index]));
        let weight = (previous_gap + next_gap).min(i32::from(i16::MAX));
        previous_gap = next_gap;
        weight
    })
}

#[derive(Clone, Copy)]
struct Survivor<const ORDER: usize> {
    residual_q15: [i32; ORDER],
    rate_q5: i32,
    path: Path,
}

pub(crate) fn encode<const ORDER: usize>(
    frequencies_q15: &[i32; ORDER],
    book: &Codebook<ORDER>,
    weights_q6: &[i32; ORDER],
    rate_weight_q15: i32,
    fluctuation: Option<(&[i32; ORDER], i32)>,
    complexity: Complexity,
) -> QuantizedNlsf<ORDER> {
    let max_survivors = match complexity {
        Complexity::Low => 2,
        Complexity::Medium => 4,
        Complexity::High => MAX_SURVIVORS,
    };
    let min_survivors = max_survivors / 2;
    let initial = Survivor {
        residual_q15: *frequencies_q15,
        rate_q5: 0,
        path: [0; NLSF_MSVQ_MAX_CB_STAGES],
    };
    let mut front = [initial; MAX_SURVIVORS];
    let mut back = front;
    let (mut survivors, mut next) = (&mut front, &mut back);
    let mut count = 1;
    let mut costs_q20 = [0; MAX_STAGE_CANDIDATES];
    let mut sorted_indices = [0; MAX_SURVIVORS];

    for stage_index in 0..book.stage_count() {
        let stage = book.stage(stage_index).expect("valid codebook stage");
        let vector_count = stage.vectors_q15.len();
        let costs = &mut costs_q20[..count * vector_count];
        for (survivor, row) in survivors[..count]
            .iter()
            .zip(costs.chunks_exact_mut(vector_count))
        {
            rate_distortion(row, survivor, &stage, weights_q6, rate_weight_q15);
        }
        count = max_survivors.min(costs.len());
        insertion_sort_increasing(costs, &mut sorted_indices[..count]);

        let best_cost = costs[0];
        if best_cost < i32::MAX / MAX_SURVIVORS as i32 {
            let threshold = smlawb(
                best_cost,
                best_cost.wrapping_mul(max_survivors as i32),
                SURVIVOR_RELATIVE_COST_Q16,
            );
            while count > min_survivors && costs[count - 1] > threshold {
                count -= 1;
            }
        }

        for (output, &index) in next.iter_mut().zip(&sorted_indices[..count]) {
            let input = &survivors[index / vector_count];
            let vector_index = index % vector_count;
            let vector = &stage.vectors_q15[vector_index];
            *output = *input;
            for (residual, &value) in output.residual_q15.iter_mut().zip(vector) {
                *residual = sub32(*residual, i32::from(value));
            }
            output.rate_q5 += i32::from(stage.rates_q5[vector_index]);
            output.path[stage_index] = vector_index;
        }
        core::mem::swap(&mut survivors, &mut next);
    }

    let reconstruct = |survivor: &Survivor<ORDER>| QuantizedNlsf {
        indices: survivor.path,
        frequencies_q15: decode(book, &survivor.path).expect("valid survivor path"),
    };
    let mut best = reconstruct(&survivors[0]);
    if let Some((previous_q15, weight_q16)) = fluctuation {
        let cost = |candidate: &QuantizedNlsf<ORDER>, rate_distortion_q20| {
            let error = weighted_error(&candidate.frequencies_q15, previous_q15, weights_q6);
            add_pos_sat32(rate_distortion_q20, smulwb(error, weight_q16))
        };
        let mut best_cost = cost(&best, costs_q20[0]);
        for (survivor, &stage_cost) in survivors[1..count].iter().zip(&costs_q20[1..count]) {
            let candidate = reconstruct(survivor);
            let candidate_cost = cost(&candidate, stage_cost);
            if candidate_cost < best_cost {
                best = candidate;
                best_cost = candidate_cost;
            }
        }
    }
    best
}

fn rate_distortion<const ORDER: usize>(
    costs: &mut [i32],
    survivor: &Survivor<ORDER>,
    stage: &Stage<ORDER>,
    weights_q6: &[i32; ORDER],
    rate_weight_q15: i32,
) {
    for ((cost, vector), &rate) in costs.iter_mut().zip(stage.vectors_q15).zip(stage.rates_q5) {
        let error = weighted_error(&survivor.residual_q15, vector, weights_q6);
        *cost = smlabb(error, survivor.rate_q5 + i32::from(rate), rate_weight_q15);
    }
}

fn weighted_error<const ORDER: usize, T: Copy + Into<i32>>(
    input_q15: &[i32; ORDER],
    reference_q15: &[T; ORDER],
    weights_q6: &[i32; ORDER],
) -> i32 {
    let mut error = 0;
    for ((&input, &reference), &weight) in input_q15.iter().zip(reference_q15).zip(weights_q6) {
        let difference = sub32(input, reference.into());
        error = smlawb(error, smulbb(difference, difference), weight);
    }
    error
}
