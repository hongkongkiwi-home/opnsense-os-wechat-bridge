//! Multistage NLSF reconstruction and stabilization in Q15.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

pub(crate) mod from_lpc;
pub(crate) mod quantize;
pub(crate) mod to_lpc;

use crate::InternalSampleRate;
use crate::codec::define::{MAX_LPC_ORDER, MIN_LPC_ORDER, SIGNAL_TYPE_COUNT};
use crate::dsp::sort::insertion_sort_increasing_all_values;
use crate::fixed::{add32, limit32, mul32, rshift_round32, sub32};
use crate::tables::nlsf::{CB0_10, CB0_16, CB1_10, CB1_16, Codebook};

const MAX_STABILIZE_PASSES: usize = 20;
pub(super) const NLSF_RANGE_Q15: i32 = 1 << 15;
pub(super) const NO_INTERPOLATION_Q2: usize = 4;

pub(crate) enum NlsfCodebooks {
    Narrow([&'static Codebook<MIN_LPC_ORDER>; SIGNAL_TYPE_COUNT]),
    Wide([&'static Codebook<MAX_LPC_ORDER>; SIGNAL_TYPE_COUNT]),
}

impl NlsfCodebooks {
    pub(crate) fn for_rate(rate: InternalSampleRate) -> Self {
        match rate {
            InternalSampleRate::Hz8000 => Self::Narrow([&CB0_10, &CB1_10]),
            _ => Self::Wide([&CB0_16, &CB1_16]),
        }
    }
}

pub(crate) fn decode<const ORDER: usize>(
    codebook: &Codebook<ORDER>,
    indices: &[usize],
) -> Option<[i32; ORDER]> {
    let mut frequencies = [0; ORDER];
    for (stage_index, &vector_index) in indices.get(..codebook.stage_count())?.iter().enumerate() {
        let stage = codebook.stage(stage_index)?;
        let vector = stage.vectors_q15.get(vector_index)?;
        for (frequency, &residual) in frequencies.iter_mut().zip(vector) {
            *frequency += i32::from(residual);
        }
    }
    stabilize(&mut frequencies, codebook.min_delta_q15());
    Some(frequencies)
}

/// Enforces the codebook spacing, including the lower and upper boundary gaps.
pub(crate) fn stabilize(frequencies: &mut [i32], min_delta_q15: &[i32]) {
    let order = frequencies.len();
    assert!(order > 0 && min_delta_q15.len() == order + 1);
    for _ in 0..MAX_STABILIZE_PASSES {
        let mut min_gap = sub32(frequencies[0], min_delta_q15[0]);
        let mut index = 0;
        for (i, pair) in frequencies.windows(2).enumerate() {
            let gap = sub32(pair[1], add32(pair[0], min_delta_q15[i + 1]));
            if gap < min_gap {
                min_gap = gap;
                index = i + 1;
            }
        }
        let upper_limit = sub32(NLSF_RANGE_Q15, min_delta_q15[order]);
        let last_gap = sub32(upper_limit, frequencies[order - 1]);
        if last_gap < min_gap {
            min_gap = last_gap;
            index = order;
        }
        if min_gap >= 0 {
            return;
        }

        if index == 0 {
            frequencies[0] = min_delta_q15[0];
        } else if index == order {
            frequencies[order - 1] = upper_limit;
        } else {
            let spacing = min_delta_q15[index];
            let half_spacing = spacing >> 1;
            let min_center = min_delta_q15[..index].iter().copied().sum::<i32>() + half_spacing;
            let max_center =
                NLSF_RANGE_Q15 - min_delta_q15[index..].iter().copied().sum::<i32>() + half_spacing;
            let center = rshift_round32(add32(frequencies[index - 1], frequencies[index]), 1);
            frequencies[index - 1] = limit32(center, min_center, max_center) - half_spacing;
            frequencies[index] = frequencies[index - 1] + spacing;
        }
    }

    insertion_sort_increasing_all_values(frequencies);
    frequencies[0] = frequencies[0].max(min_delta_q15[0]);
    for i in 1..order {
        frequencies[i] = frequencies[i].max(add32(frequencies[i - 1], min_delta_q15[i]));
    }
    frequencies[order - 1] = frequencies[order - 1].min(NLSF_RANGE_Q15 - min_delta_q15[order]);
    for i in (1..order).rev() {
        frequencies[i - 1] = frequencies[i - 1].min(sub32(frequencies[i], min_delta_q15[i]));
    }
}

pub(crate) fn interpolate<const ORDER: usize>(
    first: &[i32; ORDER],
    second: &[i32; ORDER],
    weight_q2: usize,
) -> [i32; ORDER] {
    debug_assert!(weight_q2 <= NO_INTERPOLATION_Q2);
    core::array::from_fn(|i| {
        add32(
            first[i],
            mul32(sub32(second[i], first[i]), weight_q2 as i32) >> 2,
        )
    })
}
