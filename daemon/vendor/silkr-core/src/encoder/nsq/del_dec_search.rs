//! Per-sample candidate generation, pruning, and delayed commitment
//! (`SKP_Silk_nsq_del_dec_scale_states` and core loop of `SKP_Silk_NSQ_del_dec`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::del_dec::{
    DECISION_MASK, DelayedDecision, EXPIRED_PATH_PENALTY_Q10, Path, PendingSample,
};
use super::{
    NsqState, long_term_prediction, short_term_prediction,
    state::{LPC_HISTORY_LENGTH, LtpScratch, Subframe},
};
use crate::codec::define::MAX_DEL_DEC_STATES;
use crate::fixed::{
    add_lshift32, add_rshift32, add32, lshift32, mul32, rand32, rshift_round32, smlabb, smlawb,
    smulbb, sub_lshift32, sub_rshift32, sub32,
};

#[derive(Clone, Copy, Default)]
struct Candidate {
    pulse_q10: i32,
    cost_q10: i32,
    reconstructed_q14: i32,
    lf_ar_q12: i32,
    shaping_q10: i32,
    prediction_q16: i32,
}

impl DelayedDecision<'_> {
    pub(super) fn quantize_subframe(
        &mut self,
        state: &mut NsqState,
        scratch: &mut LtpScratch,
        input_q10: &[i32],
        pulses: &mut [i8],
        start: usize,
        control: &Subframe<'_>,
    ) {
        let mut candidates = [[Candidate::default(); 2]; MAX_DEL_DEC_STATES];
        let candidates = &mut candidates[..self.paths.len()];
        for (index, &input) in input_q10.iter().enumerate() {
            let ltp_q14 = if control.voiced {
                long_term_prediction(
                    &scratch.prediction_q16,
                    state.ltp_index,
                    control.pitch_lag,
                    control.ltp_q14,
                )
            } else {
                0
            };
            let harmonic_q14 =
                control.harmonic_feedback(&state.ltp_shaping_q10, state.shaping_index);
            let lpc_index = LPC_HISTORY_LENGTH + index;
            for (path, pair) in self.paths.iter_mut().zip(&mut *candidates) {
                *pair = path.candidates(
                    lpc_index,
                    self.newest,
                    self.warping_q16,
                    input,
                    (ltp_q14, harmonic_q14),
                    control,
                );
            }

            self.newest = self.newest.wrapping_sub(1) & DECISION_MASK;
            let oldest = (self.newest + self.delay) & DECISION_MASK;
            let winner = self.prune_paths(candidates, oldest, index);

            let position = start + index;
            if position >= self.segment_start + self.delay {
                let sample = self.paths[winner].pending[oldest];
                sample.write(state, pulses, position - self.delay, self.gains_q16[oldest]);
                scratch.prediction_q16[state.ltp_index - self.delay] = sample.prediction_q16;
            }
            state.shaping_index += 1;
            state.ltp_index += 1;

            for (path, pair) in self.paths.iter_mut().zip(&*candidates) {
                path.advance(pair[0], self.newest, lpc_index);
            }
            self.gains_q16[self.newest] = control.gain_q16;
        }
        let length = input_q10.len();
        for path in &mut *self.paths {
            path.lpc_q14
                .copy_within(length..length + LPC_HISTORY_LENGTH, 0);
        }
    }

    fn prune_paths(
        &mut self,
        candidates: &mut [[Candidate; 2]],
        oldest: usize,
        lpc_start: usize,
    ) -> usize {
        let mut winner = 0;
        for index in 1..candidates.len() {
            if candidates[index][0].cost_q10 < candidates[winner][0].cost_q10 {
                winner = index;
            }
        }

        let winning_seed = self.paths[winner].pending[oldest].seed;
        let mut worst_primary = 0;
        let mut best_alternative = 0;
        for (index, path) in self.paths.iter().enumerate() {
            if path.pending[oldest].seed != winning_seed {
                for candidate in &mut candidates[index] {
                    candidate.cost_q10 = add32(candidate.cost_q10, EXPIRED_PATH_PENALTY_Q10);
                }
            }
            if candidates[index][0].cost_q10 > candidates[worst_primary][0].cost_q10 {
                worst_primary = index;
            }
            if candidates[index][1].cost_q10 < candidates[best_alternative][1].cost_q10 {
                best_alternative = index;
            }
        }
        if candidates[best_alternative][1].cost_q10 < candidates[worst_primary][0].cost_q10 {
            if worst_primary != best_alternative {
                let [destination, source] = self
                    .paths
                    .get_disjoint_mut([worst_primary, best_alternative])
                    .expect("distinct active paths");
                destination.copy_survivor(source, lpc_start);
            }
            candidates[worst_primary][0] = candidates[best_alternative][1];
        }
        winner
    }
}

impl Path {
    fn candidates(
        &mut self,
        lpc_index: usize,
        newest: usize,
        warping_q16: i32,
        input_q10: i32,
        (ltp_q14, harmonic_q14): (i32, i32),
        control: &Subframe<'_>,
    ) -> [Candidate; 2] {
        self.seed = rand32(self.seed);
        let dither = self.seed >> 31;
        let lpc_q10 = short_term_prediction(&self.lpc_q14[..lpc_index], control.prediction_q12);
        let ar_q11 = warped_feedback(
            self.lpc_q14[lpc_index - 1],
            &mut self.ar_q14[..control.ar_q13.len()],
            control.ar_q13,
            warping_q16,
        );
        let feedback = control.feedback(ar_q11, self.lf_ar_q12, self.pending[newest].shaping_q10);
        let residual = feedback.residual(input_q10, lpc_q10, ltp_q14, harmonic_q14);
        let residual = sub32(sub32(residual ^ dither, dither), control.offset_q10);
        let levels = quantization_levels(
            residual.clamp(-64 << 10, 64 << 10),
            control.offset_q10,
            control.lambda_q10,
        );
        levels.map(|(pulse_q10, cost_q10)| {
            let excitation = add32(control.offset_q10, pulse_q10);
            let excitation = sub32(excitation ^ dither, dither);
            let lpc_excitation = add32(excitation, rshift_round32(ltp_q14, 4));
            let reconstructed = add32(lpc_excitation, lpc_q10);
            let lf_ar_q10 = sub32(reconstructed, feedback.ar_q10);
            Candidate {
                pulse_q10,
                cost_q10: add32(self.cost_q10, cost_q10),
                reconstructed_q14: lshift32(reconstructed, 4),
                lf_ar_q12: lshift32(lf_ar_q10, 2),
                shaping_q10: sub32(lf_ar_q10, feedback.lf_q10),
                prediction_q16: lshift32(lpc_excitation, 6),
            }
        })
    }

    fn copy_survivor(&mut self, source: &Self, lpc_start: usize) {
        self.pending = source.pending;
        self.ar_q14 = source.ar_q14;
        let history = lpc_start..lpc_start + LPC_HISTORY_LENGTH;
        self.lpc_q14[history.clone()].copy_from_slice(&source.lpc_q14[history]);
        self.lf_ar_q12 = source.lf_ar_q12;
        self.seed = source.seed;
        self.initial_seed = source.initial_seed;
        self.cost_q10 = source.cost_q10;
    }

    fn advance(&mut self, candidate: Candidate, newest: usize, lpc_index: usize) {
        self.seed = add_rshift32(self.seed, candidate.pulse_q10, 10);
        self.cost_q10 = candidate.cost_q10;
        self.lf_ar_q12 = candidate.lf_ar_q12;
        self.lpc_q14[lpc_index] = candidate.reconstructed_q14;
        self.pending[newest] = PendingSample {
            seed: self.seed,
            pulse_q10: candidate.pulse_q10,
            reconstructed_q10: candidate.reconstructed_q14 >> 4,
            prediction_q16: candidate.prediction_q16,
            shaping_q10: candidate.shaping_q10,
        };
    }
}

fn warped_feedback(input_q14: i32, state: &mut [i32], taps: &[i16], warping_q16: i32) -> i32 {
    let mut delayed = smlawb(input_q14, state[0], warping_q16);
    let mut ar_q11 = 0;
    let last = taps.len() - 1;
    for (index, &tap) in taps[..last].iter().enumerate() {
        ar_q11 = smlawb(ar_q11, delayed, i32::from(tap));
        let next = smlawb(state[index], sub32(state[index + 1], delayed), warping_q16);
        state[index] = delayed;
        delayed = next;
    }
    state[last] = delayed;
    smlawb(ar_q11, delayed, i32::from(taps[last]))
}

fn quantization_levels(residual: i32, offset_q10: i32, lambda_q10: i32) -> [(i32, i32); 2] {
    let (first, second) = if residual < -1536 {
        let level = lshift32(rshift_round32(residual, 10), 10);
        let error = sub32(residual, level);
        let rate = mul32(add32(level, offset_q10).wrapping_neg(), lambda_q10);
        let cost = smlabb(rate, error, error) >> 10;
        let alternate = sub32(add32(cost, 1024), add_lshift32(lambda_q10, error, 1));
        ((level, cost), (add32(level, 1024), alternate))
    } else if residual > 512 {
        let level = lshift32(rshift_round32(residual, 10), 10);
        let error = sub32(residual, level);
        let rate = mul32(add32(level, offset_q10), lambda_q10);
        let cost = smlabb(rate, error, error) >> 10;
        let alternate = sub32(add32(cost, 1024), sub_lshift32(lambda_q10, error, 1));
        ((level, cost), (sub32(level, 1024), alternate))
    } else {
        let rate = smulbb(offset_q10, lambda_q10);
        let zero = smlabb(rate, residual, residual) >> 10;
        let difference = sub_rshift32(add_lshift32(lambda_q10, residual, 1), rate, 9);
        ((-1024, add32(add32(zero, 1024), difference)), (0, zero))
    };
    if first.1 < second.1 {
        [first, second]
    } else {
        [second, first]
    }
}
