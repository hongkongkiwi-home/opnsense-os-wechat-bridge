//! Three-stage pitch search with independent scaling at each sample rate
//! (`SKP_Silk_pitch_analysis_core`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

mod stage1;
mod stage2;
mod stage3;

use super::encode::History;
use crate::codec::define::{MAX_PITCH_LAG_MS, MIN_PITCH_LAG_MS, NB_SUBFR, frame_length};
use crate::codec::params::SignalType;
use crate::dsp::{math::sqrt_approx, vector::array_maxabs};
use crate::fixed::{clz16, clz32, smulbb};
use crate::resampler::down::{down2, down2_3, down3};
use crate::tables::pitch_est::{LAGS_STAGE2, LAGS_STAGE3};
use crate::{Complexity, InternalSampleRate};

const RATE_8_KHZ: usize = InternalSampleRate::Hz8000.hz() as usize / 1000;
const RATE_4_KHZ: usize = RATE_8_KHZ / 2;
const HALF_8_KHZ: usize = frame_length(InternalSampleRate::Hz8000);
const LENGTH_8_KHZ: usize = 2 * HALF_8_KHZ;
const SUBFRAME_8_KHZ: usize = HALF_8_KHZ / NB_SUBFR;
const MIN_LAG_8_KHZ: usize = MIN_PITCH_LAG_MS * RATE_8_KHZ;
const MAX_LAG_8_KHZ: usize = MAX_PITCH_LAG_MS * RATE_8_KHZ;

#[derive(Clone, Copy)]
pub(crate) struct Search {
    pub(crate) rate: InternalSampleRate,
    pub(crate) complexity: Complexity,
    pub(crate) threshold_q16: i32,
    pub(crate) threshold_q15: i16,
    pub(crate) for_ljc: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Estimate {
    pub(crate) signal: SignalType,
    pub(crate) pitch_out: [i32; NB_SUBFR],
    pub(crate) lag_index: usize,
    pub(crate) contour_index: usize,
    pub(crate) correlation_q15: i32,
}

impl Estimate {
    const UNVOICED: Self = Self {
        signal: SignalType::Unvoiced,
        pitch_out: [0; NB_SUBFR],
        lag_index: 0,
        contour_index: 0,
        correlation_q15: 0,
    };
}

pub(crate) fn estimate(input: &[i16], history: History, settings: Search) -> Estimate {
    assert_eq!(input.len(), 2 * frame_length(settings.rate));
    let mut signal_8_khz = [0; LENGTH_8_KHZ];
    match settings.rate {
        InternalSampleRate::Hz8000 => signal_8_khz.copy_from_slice(input),
        InternalSampleRate::Hz12000 => down2_3(&mut [0; 6], &mut signal_8_khz, input),
        InternalSampleRate::Hz16000 => down2(&mut [0; 2], &mut signal_8_khz, input),
        InternalSampleRate::Hz24000 => down3(&mut [0; 8], &mut signal_8_khz, input),
    }

    let Some(candidates) = stage1::search(&signal_8_khz, settings) else {
        return Estimate::UNVOICED;
    };
    let Some(refined) = stage2::search(&mut signal_8_khz, &candidates, history, settings) else {
        return Estimate::UNVOICED;
    };
    let correlation_q15 = sqrt_approx(refined.correlation_q15.max(0) << 13);
    let (lag, contour_index, pitch_out) = if settings.rate == InternalSampleRate::Hz8000 {
        (
            refined.lag,
            refined.contour,
            LAGS_STAGE2.map(|row| refined.lag as i32 + i32::from(row[refined.contour])),
        )
    } else {
        let (lag, contour) = stage3::search(input, refined.lag, settings);
        (
            lag,
            contour,
            LAGS_STAGE3.map(|row| lag as i32 + i32::from(row[contour])),
        )
    };
    Estimate {
        signal: SignalType::Voiced,
        pitch_out,
        lag_index: lag - MIN_PITCH_LAG_MS * (settings.rate.hz() as usize / 1000),
        contour_index,
        correlation_q15,
    }
}

pub(crate) fn scaling_shift(input: &[i16], sum_length: usize) -> u32 {
    let peak = array_maxabs(input);
    let square_bits = if peak == i16::MAX {
        30
    } else {
        32 - clz32(smulbb(i32::from(peak), i32::from(peak)))
    };
    let bits = square_bits + 17 - clz16(sum_length as i16);
    (bits - 30).max(0) as u32
}

fn scaled_ratio(numerator: i32, denominator: i32, q: i32) -> i32 {
    let shift = (clz32(numerator) - 1).clamp(0, q);
    (numerator << shift) / ((denominator >> (q - shift)) + 1)
}

fn square(sample: i16) -> i32 {
    let sample = i32::from(sample);
    smulbb(sample, sample)
}
