//! Fine lag and contour search at the input sample rate
//! (stage 3 of `SKP_Silk_pitch_analysis_core`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{RATE_8_KHZ, Search, scaled_ratio, scaling_shift, square};
use crate::codec::define::{MAX_FRAME_LENGTH, MAX_PITCH_LAG_MS, MIN_PITCH_LAG_MS, NB_SUBFR};
use crate::dsp::vector::inner_prod_aligned;
use crate::fixed::{sat16, sat32, smulwb};
use crate::tables::pitch_est::{
    LAGS_STAGE3, STAGE3_LAGS, STAGE3_OFFSETS, STAGE3_RANGES, STAGE3_SIZES,
};

const FLAT_CONTOUR_BIAS_Q20: i32 = 52429;
const LAG_RADIUS: usize = STAGE3_LAGS / 2;
const WINDOW_SLOTS: usize = 22;

#[derive(Clone, Copy, Default)]
struct Window {
    cross: i32,
    energy: i32,
}

pub(super) fn search(input: &[i16], lag_8_khz: usize, settings: Search) -> (usize, usize) {
    let rate_khz = settings.rate.hz() as usize / 1000;
    let min_lag = MIN_PITCH_LAG_MS * rate_khz;
    let max_lag = MAX_PITCH_LAG_MS * rate_khz;
    let lag = (lag_8_khz * rate_khz / RATE_8_KHZ).clamp(min_lag, max_lag);
    let start_lag = (lag - LAG_RADIUS).max(min_lag);
    let end_lag = (lag + LAG_RADIUS).min(max_lag);
    let subframe = input.len() / (2 * NB_SUBFR);

    let shift = scaling_shift(input, subframe);
    let mut scaled = [0; 2 * MAX_FRAME_LENGTH];
    let signal = if shift > 0 {
        let scaled = &mut scaled[..input.len()];
        for (sample, &source) in scaled.iter_mut().zip(input) {
            *sample = source >> shift;
        }
        scaled
    } else {
        input
    };

    let complexity = settings.complexity as usize;
    let ranges = STAGE3_RANGES[complexity];
    let mut windows = [[Window::default(); WINDOW_SLOTS]; NB_SUBFR];
    for (k, (range, row)) in ranges.into_iter().zip(&mut windows).enumerate() {
        let start = input.len() / 2 + k * subframe;
        let target = &signal[start..start + subframe];
        let first_basis = (start - start_lag).wrapping_add_signed(-isize::from(range[0]));
        collect_windows(
            row,
            signal,
            target,
            first_basis,
            (range[1] - range[0] + 1) as usize,
        );
    }

    let contour_bias = FLAT_CONTOUR_BIAS_Q20 / lag as i32;
    let offset = STAGE3_OFFSETS[complexity];
    let first_offsets = &LAGS_STAGE3[0][offset..offset + STAGE3_SIZES[complexity]];
    let mut best = (lag, 0);
    let mut best_score = i32::MIN;
    for (shift, center) in (start_lag..=end_lag).enumerate() {
        for (index, &first_offset) in first_offsets.iter().enumerate() {
            let contour = offset + index;
            let mut cross = 0;
            let mut energy = 0;
            for (k, row) in windows.iter().enumerate() {
                let index = (LAGS_STAGE3[k][contour] - ranges[k][0]) as usize + shift;
                cross += row[index].cross >> 2;
                energy += row[index].energy >> 2;
            }
            let score = contour_score(cross, energy, contour, contour_bias);
            if score > best_score && center as i32 + i32::from(first_offset) <= max_lag as i32 {
                best_score = score;
                best = (center, contour);
            }
        }
    }
    best
}

fn collect_windows(
    row: &mut [Window; WINDOW_SLOTS],
    signal: &[i16],
    target: &[i16],
    first_basis: usize,
    count: usize,
) {
    let first = &signal[first_basis..first_basis + target.len()];
    let mut energy = inner_prod_aligned(first, first);
    for (i, window) in row[..count].iter_mut().enumerate() {
        let begin = first_basis - i;
        let end = begin + target.len();
        if i != 0 {
            energy -= square(signal[end]);
            energy = energy.saturating_add(square(signal[begin]));
        }
        *window = Window {
            cross: inner_prod_aligned(target, &signal[begin..end]),
            energy,
        };
    }
}

fn contour_score(cross: i32, energy: i32, contour: usize, bias: i32) -> i32 {
    if cross <= 0 {
        return 0;
    }
    let ratio = i32::from(sat16(scaled_ratio(cross, energy, 13)));
    let score = sat32(i64::from(smulwb(cross, ratio)) << 3);
    let distance = contour as i32 - (LAGS_STAGE3[0].len() / 2) as i32;
    let weight = i32::from(i16::MAX) - ((bias * distance * distance) >> 5);
    smulwb(score, weight) << 1
}
