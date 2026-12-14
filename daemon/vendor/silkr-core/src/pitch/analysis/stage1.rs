//! Coarse lag search on low-pass filtered 4 kHz PCM
//! (stage 1 of `SKP_Silk_pitch_analysis_core`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{
    HALF_8_KHZ, LENGTH_8_KHZ, MAX_LAG_8_KHZ, MIN_LAG_8_KHZ, RATE_4_KHZ, SUBFRAME_8_KHZ, Search,
    scaling_shift, square,
};
use crate::codec::define::{MAX_PITCH_LAG_MS, MIN_PITCH_LAG_MS};
use crate::dsp::{
    math::sqrt_approx, sort::insertion_sort_decreasing_int16, vector::inner_prod_aligned,
};
use crate::fixed::{add_pos_sat32, sat16, smlawb, smulwb};

const MIN_LAG: usize = MIN_PITCH_LAG_MS * RATE_4_KHZ;
const MAX_LAG: usize = MAX_PITCH_LAG_MS * RATE_4_KHZ;
const HALF_LENGTH: usize = LENGTH_8_KHZ / 4;
// Each of the eight best 4 kHz lags can produce three 8 kHz candidates.
const MAX_CANDIDATES: usize = 24;
pub(super) const LAG_SLOTS: usize = MAX_LAG_8_KHZ + 4;

pub(super) struct Candidates {
    pub(super) centers: [usize; MAX_CANDIDATES],
    pub(super) count: usize,
    pub(super) compute: [i16; LAG_SLOTS],
}

pub(super) fn search(signal_8_khz: &[i16; LENGTH_8_KHZ], settings: Search) -> Option<Candidates> {
    let mut signal = [0; HALF_8_KHZ];
    crate::resampler::down::down2(&mut [0; 2], &mut signal, signal_8_khz);
    for i in (1..signal.len()).rev() {
        signal[i] = signal[i].saturating_add(signal[i - 1]);
    }
    let shift = scaling_shift(&signal, HALF_LENGTH);
    for sample in &mut signal {
        *sample >>= shift;
    }

    let [first, second] =
        [HALF_LENGTH, HALF_LENGTH + SUBFRAME_8_KHZ].map(|start| correlations(&signal, start));
    let mut scores = core::array::from_fn::<_, { MAX_LAG - MIN_LAG + 1 }, _>(|i| {
        let mean = (i32::from(first[i]) + i32::from(second[i])) >> 1;
        smlawb(mean, mean, -((i + MIN_LAG) as i32) << 4) as i16
    });
    let mut indices = [0; 8];
    let indices = &mut indices[..4 + 2 * settings.complexity as usize];
    insertion_sort_decreasing_int16(&mut scores, indices);
    let sample_tail = &signal[HALF_LENGTH..];
    let energy = add_pos_sat32(inner_prod_aligned(sample_tail, sample_tail), 1000);
    if energy >> 6 > square(scores[0]) {
        return None;
    }
    let threshold = smulwb(settings.threshold_q16, i32::from(scores[0]));
    let peaks = indices
        .iter()
        .zip(scores)
        .take_while(|&(_, score)| i32::from(score) > threshold)
        .map(|(&index, _)| (index + MIN_LAG) * 2);
    Some(expand_candidates(peaks))
}

fn correlations(signal: &[i16; HALF_8_KHZ], start: usize) -> [i16; MAX_LAG - MIN_LAG + 1] {
    // The SDK uses 40 samples here, i.e. a 10 ms window at 4 kHz.
    let target = &signal[start..start + SUBFRAME_8_KHZ];
    let mut previous_energy: i32 = 0;
    core::array::from_fn(|i| {
        let begin = start - (i + MIN_LAG);
        let end = begin + target.len();
        let basis = &signal[begin..end];
        let cross = inner_prod_aligned(target, basis);
        let energy = if i == 0 {
            inner_prod_aligned(basis, basis).saturating_add(target.len() as i32 * 4000)
        } else {
            previous_energy.wrapping_add(square(signal[begin]) - square(signal[end]))
        };
        previous_energy = energy;
        sat16(cross / (sqrt_approx(energy) + 1))
    })
}

fn expand_candidates(peaks: impl Iterator<Item = usize>) -> Candidates {
    let mut compute = [0; LAG_SLOTS];
    for peak in peaks {
        compute[peak] = 1;
    }
    for i in (MIN_LAG_8_KHZ..LAG_SLOTS).rev() {
        compute[i] += compute[i - 1] + compute[i - 2];
    }
    let mut centers = [0; MAX_CANDIDATES];
    let mut count = 0;
    for center in MIN_LAG_8_KHZ..=MAX_LAG_8_KHZ {
        if compute[center + 1] > 0 {
            centers[count] = center;
            count += 1;
        }
    }
    for i in (MIN_LAG_8_KHZ..LAG_SLOTS).rev() {
        compute[i] += compute[i - 1] + compute[i - 2] + compute[i - 3];
    }
    // A mark at i requests a correlation at lag i - 2 in stage two.
    Candidates {
        centers,
        count,
        compute,
    }
}
