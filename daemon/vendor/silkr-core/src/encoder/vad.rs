//! Speech activity and subband noise estimation.

// Derived from SKP_Silk_VAD.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::MAX_FRAME_LENGTH;
use crate::dsp::{
    filter::ana_filt_bank_1,
    math::{lin2log, sigm_q15, sqrt_approx},
};
use crate::fixed::{add_pos_sat32, smlabb, smlawb, smulwb, smulww};

const BANDS: usize = 4;
const ENERGY_SUBFRAMES: usize = 4;
const NOISE_SMOOTH_Q16: i32 = 1024;
const SNR_SMOOTH_Q18: i32 = 4096;
const TILT_WEIGHTS: [i32; BANDS] = [30000, 6000, -12000, -12000];
const UNITY_Q8: i32 = 1 << 8;
const LOG_UNITY_Q8_IN_Q7: i32 = 8 << 7;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct VadState {
    pub(crate) analysis: [[i32; 2]; 3],
    pub(crate) previous_subframe_energy: [i32; BANDS],
    pub(crate) smoothed_ratio_q8: [i32; BANDS],
    pub(crate) differentiator: i16,
    pub(crate) noise_level: [i32; BANDS],
    pub(crate) inverse_noise_level: [i32; BANDS],
    pub(crate) noise_bias: [i32; BANDS],
    pub(crate) frame_count: i32,
}

impl Default for VadState {
    fn default() -> Self {
        let noise_bias = core::array::from_fn(|band| (50 / (band as i32 + 1)).max(1));
        let noise_level = noise_bias.map(|bias| 100 * bias);
        Self {
            analysis: [[0; 2]; 3],
            previous_subframe_energy: [0; BANDS],
            smoothed_ratio_q8: [100 * UNITY_Q8; BANDS],
            differentiator: 0,
            noise_level,
            inverse_noise_level: noise_level.map(|level| i32::MAX / level),
            noise_bias,
            frame_count: 15,
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct VadOutput {
    pub(crate) speech_activity_q8: i32,
    pub(crate) snr_db_q7: i32,
    pub(crate) quality_q15: [i32; BANDS],
    pub(crate) tilt_q15: i32,
}

impl VadState {
    pub(crate) fn analyze(&mut self, input: &[i16]) -> VadOutput {
        let energy = self.band_energies(input);
        self.update_noise(energy);

        let mut snr_squares_q14 = 0;
        let mut tilt_q5 = 0;
        let mut speech_energy = 0;
        let mut ratios_q8 = [UNITY_Q8; BANDS];
        for (band, ratio_q8) in ratios_q8.iter_mut().enumerate() {
            let noise = self.noise_level[band];
            let speech = energy[band] - noise;
            speech_energy += (band as i32 + 1) * (speech >> 4);
            if speech > 0 {
                *ratio_q8 = if energy[band] < 1 << 23 {
                    (energy[band] << 8) / (noise + 1)
                } else {
                    energy[band] / ((noise >> 8) + 1)
                };
                let mut snr_q7 = lin2log(*ratio_q8) - LOG_UNITY_Q8_IN_Q7;
                snr_squares_q14 = smlabb(snr_squares_q14, snr_q7, snr_q7);
                if speech < 1 << 20 {
                    snr_q7 = smulwb(sqrt_approx(speech) << 6, snr_q7);
                }
                tilt_q5 = smlawb(tilt_q5, TILT_WEIGHTS[band], snr_q7);
            }
        }

        let snr_db_q7 = i32::from((3 * sqrt_approx(snr_squares_q14 / BANDS as i32)) as i16);
        let mut activity_q15 = sigm_q15(smulwb(45000, snr_db_q7) - 128);
        if speech_energy <= 0 {
            activity_q15 >>= 1;
        } else if speech_energy < 32768 {
            activity_q15 = smulwb(32768 + sqrt_approx(speech_energy << 15), activity_q15);
        }

        let smooth_q16 = smulwb(SNR_SMOOTH_Q18, smulwb(activity_q15, activity_q15));
        let quality_q15 = core::array::from_fn(|band| {
            let ratio = &mut self.smoothed_ratio_q8[band];
            *ratio = smlawb(*ratio, ratios_q8[band] - *ratio, smooth_q16);
            let snr_q7 = 3 * (lin2log(*ratio) - LOG_UNITY_Q8_IN_Q7);
            sigm_q15((snr_q7 - (16 << 7)) >> 4)
        });

        VadOutput {
            speech_activity_q8: (activity_q15 >> 7).min(i32::from(u8::MAX)),
            snr_db_q7,
            quality_q15,
            tilt_q15: (sigm_q15(tilt_q5) - 16384) << 1,
        }
    }

    fn band_energies(&mut self, input: &[i16]) -> [i32; BANDS] {
        assert!((8..=MAX_FRAME_LENGTH).contains(&input.len()));
        let mut lower_half = [0; MAX_FRAME_LENGTH / 2];
        let mut highest = [0; MAX_FRAME_LENGTH / 2];
        let mut lower_quarter = [0; MAX_FRAME_LENGTH / 4];
        let mut high = [0; MAX_FRAME_LENGTH / 4];
        let mut low = [0; MAX_FRAME_LENGTH / 8];
        let mut mid = [0; MAX_FRAME_LENGTH / 8];
        let len = input.len();
        let lower_half = &mut lower_half[..len / 2];
        let highest = &mut highest[..len / 2];
        let lower_quarter = &mut lower_quarter[..len / 4];
        let high = &mut high[..len / 4];
        let low = &mut low[..len / 8];
        let mid = &mut mid[..len / 8];
        ana_filt_bank_1(input, &mut self.analysis[0], lower_half, highest);
        ana_filt_bank_1(lower_half, &mut self.analysis[1], lower_quarter, high);
        ana_filt_bank_1(lower_quarter, &mut self.analysis[2], low, mid);

        // Halve before differencing so every difference fits in a halfword.
        for sample in low.iter_mut() {
            let current = *sample >> 1;
            *sample = current - core::mem::replace(&mut self.differentiator, current);
        }

        let bands: [&[i16]; BANDS] = [low, mid, high, highest];
        core::array::from_fn(|band| {
            let samples = bands[band];
            let len = samples.len() / ENERGY_SUBFRAMES;
            let mut energy = self.previous_subframe_energy[band];
            for subframe in 0..ENERGY_SUBFRAMES {
                let sum =
                    samples[subframe * len..(subframe + 1) * len]
                        .iter()
                        .fold(0, |sum, &sample| {
                            let scaled = i32::from(sample) >> 3;
                            smlabb(sum, scaled, scaled)
                        });
                if subframe == ENERGY_SUBFRAMES - 1 {
                    self.previous_subframe_energy[band] = sum;
                    energy = add_pos_sat32(energy, sum >> 1);
                } else {
                    energy = add_pos_sat32(energy, sum);
                }
            }
            energy
        })
    }

    fn update_noise(&mut self, energy: [i32; BANDS]) {
        let initial_smoothing = if self.frame_count < 1000 {
            i32::from(i16::MAX) / ((self.frame_count >> 4) + 1)
        } else {
            0
        };
        for (band, energy) in energy.into_iter().enumerate() {
            let noise = self.noise_level[band];
            let biased = add_pos_sat32(energy, self.noise_bias[band]);
            let inverse = i32::MAX / biased;
            let smooth_q16 = if biased > noise << 3 {
                NOISE_SMOOTH_Q16 >> 3
            } else if biased < noise {
                NOISE_SMOOTH_Q16
            } else {
                smulwb(smulww(inverse, noise), NOISE_SMOOTH_Q16 << 1)
            };
            let old_inverse = self.inverse_noise_level[band];
            let inverse = smlawb(
                old_inverse,
                inverse - old_inverse,
                smooth_q16.max(initial_smoothing),
            );
            self.inverse_noise_level[band] = inverse;
            self.noise_level[band] = (i32::MAX / inverse).min(0x00ff_ffff);
        }
        self.frame_count = self.frame_count.wrapping_add(1);
    }
}
