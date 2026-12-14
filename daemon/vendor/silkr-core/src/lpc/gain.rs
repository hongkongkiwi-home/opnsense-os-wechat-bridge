//! Scalar quantization of Q16 subframe gains.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::NB_SUBFR;
use crate::dsp::math::{lin2log, log2lin};
use crate::fixed::{add32, smulwb};
use crate::tables::gain::{DELTA_GAIN_CDF, GAIN_CDF};

const MIN_GAIN_DB: i32 = 6;
const MAX_GAIN_DB: i32 = 86;
pub(crate) const MAX_GAIN_INDEX: i32 = GAIN_CDF[0].len() as i32 - 2;
const MIN_DELTA_GAIN: i32 = -4;
const MAX_DELTA_GAIN: i32 = MIN_DELTA_GAIN + DELTA_GAIN_CDF.len() as i32 - 2;
const OFFSET_Q7: i32 = MIN_GAIN_DB * 128 / 6 + 16 * 128;
const RANGE_Q7: i32 = (MAX_GAIN_DB - MIN_GAIN_DB) * 128 / 6;
const SCALE_Q16: i32 = (1 << 16) * MAX_GAIN_INDEX / RANGE_Q7;
const INV_SCALE_Q16: i32 = (1 << 16) * RANGE_Q7 / MAX_GAIN_INDEX;
const MAX_LOG_GAIN_Q7: i32 = (31 << 7) - 1;

pub(crate) fn quantize(
    gains_q16: &mut [i32; NB_SUBFR],
    previous_index: &mut i32,
    conditional: bool,
) -> [usize; NB_SUBFR] {
    core::array::from_fn(|subframe| {
        let mut index = smulwb(SCALE_Q16, lin2log(gains_q16[subframe]) - OFFSET_Q7);
        index += i32::from(index < *previous_index);
        if subframe == 0 && !conditional {
            index = index
                .clamp(0, MAX_GAIN_INDEX)
                .max(add32(*previous_index, MIN_DELTA_GAIN));
            *previous_index = index;
        } else {
            let delta = index
                .wrapping_sub(*previous_index)
                .clamp(MIN_DELTA_GAIN, MAX_DELTA_GAIN);
            *previous_index = add32(*previous_index, delta);
            index = delta - MIN_DELTA_GAIN;
        }
        gains_q16[subframe] = index_to_gain(*previous_index);
        index as usize
    })
}

pub(crate) fn dequantize(
    indices: &[usize; NB_SUBFR],
    previous_index: &mut i32,
    conditional: bool,
) -> [i32; NB_SUBFR] {
    core::array::from_fn(|subframe| {
        let index = indices[subframe] as i32;
        if subframe == 0 && !conditional {
            *previous_index = index;
        } else {
            *previous_index = add32(*previous_index, add32(index, MIN_DELTA_GAIN));
        }
        index_to_gain(*previous_index)
    })
}

fn index_to_gain(index: i32) -> i32 {
    log2lin((smulwb(INV_SCALE_Q16, index) + OFFSET_Q7).min(MAX_LOG_GAIN_Q7))
}
