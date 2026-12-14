//! Delayed decision NSQ frame processing and pending sample history
//! (`SKP_Silk_NSQ_del_dec`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{
    FrameControl, NsqState,
    state::{DECISION_DELAY, LPC_BUFFER_LENGTH, LPC_HISTORY_LENGTH, LtpScratch, scale_short_term},
};
use crate::codec::{
    define::{
        LTP_ORDER, MAX_DEL_DEC_STATES, MAX_FRAME_LENGTH, MAX_LPC_ORDER, MAX_SUBFRAME_LENGTH,
        NB_SUBFR,
    },
    params::SignalType,
};
use crate::dsp::filter::scale_to_pcm;
use crate::fixed::{add32, smulww};

pub(super) const DECISION_MASK: usize = DECISION_DELAY - 1;
pub(super) const EXPIRED_PATH_PENALTY_Q10: i32 = i32::MAX >> 4;

#[derive(Clone, Copy, Default)]
pub(super) struct PendingSample {
    pub(super) seed: i32,
    pub(super) pulse_q10: i32,
    pub(super) reconstructed_q10: i32,
    pub(super) prediction_q16: i32,
    pub(super) shaping_q10: i32,
}

impl PendingSample {
    pub(super) fn write(
        self,
        state: &mut NsqState,
        pulses: &mut [i8],
        index: usize,
        gain_q16: i32,
    ) {
        let history_index = pulses.len() + index;
        pulses[index] = (self.pulse_q10 >> 10) as i8;
        state.reconstructed[history_index] = scale_to_pcm(self.reconstructed_q10, gain_q16);
        state.ltp_shaping_q10[history_index] = self.shaping_q10;
    }
}

pub(super) struct Path {
    pub(super) pending: [PendingSample; DECISION_DELAY],
    pub(super) lpc_q14: [i32; LPC_BUFFER_LENGTH],
    pub(super) ar_q14: [i32; MAX_LPC_ORDER],
    pub(super) lf_ar_q12: i32,
    pub(super) seed: i32,
    pub(super) initial_seed: i32,
    pub(super) cost_q10: i32,
}

impl Path {
    fn new(state: &NsqState, frame: usize, seed: i32) -> Self {
        let mut pending = [PendingSample::default(); DECISION_DELAY];
        pending[0].shaping_q10 = state.ltp_shaping_q10[frame - 1];
        let mut lpc_q14 = [0; LPC_BUFFER_LENGTH];
        lpc_q14[..LPC_HISTORY_LENGTH].copy_from_slice(&state.lpc_q14[..LPC_HISTORY_LENGTH]);
        Self {
            pending,
            lpc_q14,
            ar_q14: state.ar_q14,
            lf_ar_q12: state.lf_ar_q12,
            seed,
            initial_seed: seed,
            cost_q10: 0,
        }
    }

    fn scale(&mut self, gain_q16: i32) {
        scale_short_term(
            &mut self.lpc_q14,
            &mut self.ar_q14,
            &mut self.lf_ar_q12,
            gain_q16,
        );
        for sample in &mut self.pending {
            sample.prediction_q16 = smulww(gain_q16, sample.prediction_q16);
            sample.shaping_q10 = smulww(gain_q16, sample.shaping_q10);
        }
    }
}

pub(super) struct DelayedDecision<'a> {
    pub(super) paths: &'a mut [Path],
    // All paths use the same gain for a given ring slot.
    pub(super) gains_q16: [i32; DECISION_DELAY],
    pub(super) newest: usize,
    pub(super) delay: usize,
    pub(super) segment_start: usize,
    pub(super) warping_q16: i32,
}

impl NsqState {
    /// Quantizes a frame and returns the winning initial seed for entropy coding.
    pub(crate) fn nsq_del_dec(
        &mut self,
        input: &[i16],
        pulses: &mut [i8],
        control: &FrameControl<'_>,
        path_count: usize,
        warping_q16: i32,
    ) -> i32 {
        let frame = input.len();
        let subframe = frame / NB_SUBFR;
        debug_assert!(frame > 0 && frame <= MAX_FRAME_LENGTH && frame.is_multiple_of(NB_SUBFR));
        assert_eq!(pulses.len(), frame);
        assert!((1..=MAX_DEL_DEC_STATES).contains(&path_count));

        let mut delay = DECISION_DELAY.min(subframe);
        let prediction_span = LTP_ORDER / 2 + 1;
        if control.signal == SignalType::Voiced {
            for lag in control.pitch_lags {
                delay = delay.min(lag - prediction_span);
            }
        } else if self.previous_lag > 0 {
            delay = delay.min(self.previous_lag - prediction_span);
        }

        let mut paths: [Path; MAX_DEL_DEC_STATES] = core::array::from_fn(|index| {
            Path::new(self, frame, add32(control.seed, index as i32) & 3)
        });
        let mut decision = DelayedDecision {
            paths: &mut paths[..path_count],
            gains_q16: [0; DECISION_DELAY],
            newest: 0,
            delay,
            segment_start: 0,
            warping_q16,
        };
        let mut scratch = LtpScratch::default();
        let mut scaled = [0; MAX_SUBFRAME_LENGTH];
        let scaled = &mut scaled[..subframe];
        self.begin_frame(frame);
        for (index, input) in input.chunks_exact(subframe).enumerate() {
            let start = index * subframe;
            let controls = control.subframe(index, self.previous_lag);
            if index > 0 && controls.rewhiten {
                decision.flush_before_rewhitening(self, pulses, start);
            }
            self.rewhiten(&mut scratch, frame, start, &controls);
            let ltp_scale = (index == 0).then_some(control.ltp_scale_q14);
            if let Some(gain_q16) =
                self.scale_subframe(&mut scratch, &controls, ltp_scale, input, scaled)
            {
                for path in &mut *decision.paths {
                    path.scale(gain_q16);
                }
            }
            decision.quantize_subframe(self, &mut scratch, scaled, pulses, start, &controls);
        }
        let winner = decision.winner();
        decision.flush(self, pulses, frame, winner, Some(&mut scratch));
        let winner = &decision.paths[winner];
        self.lpc_q14[..LPC_HISTORY_LENGTH]
            .copy_from_slice(&winner.lpc_q14[subframe..subframe + LPC_HISTORY_LENGTH]);
        self.ar_q14 = winner.ar_q14;
        self.lf_ar_q12 = winner.lf_ar_q12;
        self.finish_frame(frame, control.pitch_lags[NB_SUBFR - 1]);
        winner.initial_seed
    }
}

impl DelayedDecision<'_> {
    fn winner(&self) -> usize {
        (0..self.paths.len())
            .min_by_key(|&index| self.paths[index].cost_q10)
            .expect("at least one delayed decision path")
    }

    fn flush_before_rewhitening(&mut self, state: &mut NsqState, pulses: &mut [i8], start: usize) {
        let winner = self.winner();
        for (index, path) in self.paths.iter_mut().enumerate() {
            if index != winner {
                path.cost_q10 = add32(path.cost_q10, EXPIRED_PATH_PENALTY_Q10);
            }
        }
        self.flush(state, pulses, start, winner, None);
        self.segment_start = start;
    }

    fn flush(
        &self,
        state: &mut NsqState,
        pulses: &mut [i8],
        end: usize,
        winner: usize,
        mut scratch: Option<&mut LtpScratch>,
    ) {
        let path = &self.paths[winner];
        for offset in 0..self.delay {
            let slot = (self.newest + self.delay - 1 - offset) & DECISION_MASK;
            let sample = path.pending[slot];
            sample.write(
                state,
                pulses,
                end - self.delay + offset,
                self.gains_q16[slot],
            );
            if let Some(scratch) = &mut scratch {
                scratch.prediction_q16[state.ltp_index - self.delay + offset] =
                    sample.prediction_q16;
            }
        }
    }
}
