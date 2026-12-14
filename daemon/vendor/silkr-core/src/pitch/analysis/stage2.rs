//! Normalized contour search on the 8 kHz subframes
//! (stage 2 of `SKP_Silk_pitch_analysis_core`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::stage1::{Candidates, LAG_SLOTS};
use super::{
    HALF_8_KHZ, History, LENGTH_8_KHZ, MIN_LAG_8_KHZ, SUBFRAME_8_KHZ, Search, scaled_ratio,
    scaling_shift,
};
use crate::codec::define::NB_SUBFR;
use crate::dsp::{math::lin2log, vector::inner_prod_aligned};
use crate::fixed::{smulbb, smulwb};
use crate::tables::pitch_est::{LAGS_STAGE2, STAGE2_CONTOURS};
use crate::{Complexity, InternalSampleRate};

const SHORT_LAG_BIAS_Q15: i32 = 6554;
const PREVIOUS_LAG_BIAS_Q15: i32 = 6554;

pub(super) struct Match {
    pub(super) lag: usize,
    pub(super) contour: usize,
    pub(super) correlation_q15: i32,
}

pub(super) fn search(
    signal: &mut [i16; LENGTH_8_KHZ],
    candidates: &Candidates,
    history: History,
    settings: Search,
) -> Option<Match> {
    let shift = scaling_shift(signal, SUBFRAME_8_KHZ);
    for sample in signal.iter_mut() {
        *sample >>= shift;
    }
    let correlations = correlations(signal, candidates);
    let previous_lag = match settings.rate {
        InternalSampleRate::Hz8000 => history.previous_lag,
        InternalSampleRate::Hz12000 => history.previous_lag.wrapping_shl(1) / 3,
        InternalSampleRate::Hz16000 => history.previous_lag >> 1,
        InternalSampleRate::Hz24000 => history.previous_lag / 3,
    };
    let prev_log_q7 = (previous_lag > 0).then(|| lin2log(previous_lag));
    let threshold_q15 = i32::from(settings.threshold_q15);
    let threshold_q15 = smulbb(threshold_q15, threshold_q15) >> 13;
    let contours =
        if settings.rate == InternalSampleRate::Hz8000 && settings.complexity != Complexity::Low {
            LAGS_STAGE2[0].len()
        } else {
            STAGE2_CONTOURS
        };

    let mut best = None;
    let mut best_score = i32::MIN;
    for &lag in &candidates.centers[..candidates.count] {
        let (contour, correlation_q15) = best_contour(&correlations, lag, contours);
        let log_q7 = lin2log(lag as i32);
        let mut score = correlation_q15;
        if !settings.for_ljc {
            score -= smulbb(NB_SUBFR as i32 * SHORT_LAG_BIAS_Q15, log_q7) >> 7;
        }
        if let Some(prev_log_q7) = prev_log_q7 {
            let delta = log_q7 - prev_log_q7;
            let delta_squared = smulbb(delta, delta) >> 7;
            let bias = smulbb(
                NB_SUBFR as i32 * PREVIOUS_LAG_BIAS_Q15,
                history.correlation_q15,
            ) >> 15;
            score -= bias.wrapping_mul(delta_squared) / (delta_squared + (1 << 6));
        }
        if score > best_score
            && correlation_q15 > threshold_q15
            && i32::from(LAGS_STAGE2[0][contour]) <= MIN_LAG_8_KHZ as i32
        {
            best_score = score;
            best = Some(Match {
                lag,
                contour,
                correlation_q15,
            });
        }
    }
    best
}

fn correlations(
    signal: &[i16; LENGTH_8_KHZ],
    candidates: &Candidates,
) -> [[i16; LAG_SLOTS]; NB_SUBFR] {
    core::array::from_fn(|subframe| {
        let start = HALF_8_KHZ + SUBFRAME_8_KHZ * subframe;
        let target = &signal[start..start + SUBFRAME_8_KHZ];
        let target_energy = inner_prod_aligned(target, target);
        let mut row = [0; LAG_SLOTS];
        for (i, &mark) in candidates.compute.iter().enumerate().skip(MIN_LAG_8_KHZ) {
            if mark == 0 {
                continue;
            }
            let begin = start - (i - 2);
            let basis = &signal[begin..begin + SUBFRAME_8_KHZ];
            let cross = inner_prod_aligned(target, basis);
            if cross > 0 {
                let basis_energy = inner_prod_aligned(basis, basis);
                let ratio = scaled_ratio(cross, target_energy.max(basis_energy), 15);
                let product = smulwb(cross, ratio);
                let product = product.saturating_add(product);
                row[i - 2] = scaled_ratio(product, target_energy.min(basis_energy), 15) as i16;
            }
        }
        row
    })
}

fn best_contour(
    correlations: &[[i16; LAG_SLOTS]; NB_SUBFR],
    lag: usize,
    contours: usize,
) -> (usize, i32) {
    let mut best = (0, i32::MIN);
    for contour in 0..contours {
        let score = correlations
            .iter()
            .zip(&LAGS_STAGE2)
            .map(|(row, offsets)| {
                i32::from(row[lag.wrapping_add_signed(isize::from(offsets[contour]))])
            })
            .sum();
        if score > best.1 {
            best = (contour, score);
        }
    }
    best
}
