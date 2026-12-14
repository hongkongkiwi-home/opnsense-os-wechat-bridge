//! Comfort noise estimation and synthesis.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::{
    CNG_BUF_MASK_MAX, MAX_FRAME_LENGTH, MAX_LPC_ORDER, MIN_LPC_ORDER, NB_SUBFR,
};
use crate::dsp::filter::scale_to_pcm;
use crate::fixed::{rand32, smlawb, sub32};
use crate::lpc::{
    nlsf::to_lpc::nlsf_to_stable_lpc,
    synthesis::{synthesis_filter, synthesis_order16},
};

use super::state::{CngState, DecoderControl, DecoderState};

const NLSF_SMOOTH_Q16: i32 = 16348;
const GAIN_SMOOTH_Q16: i32 = 4634;

impl CngState {
    pub(crate) fn reset(&mut self, order: usize) {
        let step_q15 = i32::from(i16::MAX) / (order as i32 + 1);
        for (index, nlsf) in self.smoothed_nlsf_q15[..order].iter_mut().enumerate() {
            *nlsf = (index as i32 + 1) * step_q15;
        }
        self.smoothed_gain_q16 = 0;
        self.rand_seed = 3176576;
    }
}

pub(crate) fn process(state: &mut DecoderState, control: &DecoderControl, pcm: &mut [i16]) -> bool {
    if pcm.len() != state.frame_length() {
        return false;
    }
    let rate = state.rate();
    let subframe = state.subframe_length();
    let order = state.lpc_order();
    let cng = &mut state.cng;
    if cng.rate != Some(rate) {
        cng.reset(order);
        cng.rate = Some(rate);
    }

    if state.loss_count == 0 && !state.vad {
        for (estimate, &nlsf) in cng.smoothed_nlsf_q15[..order]
            .iter_mut()
            .zip(&state.previous_nlsf_q15)
        {
            *estimate = smlawb(*estimate, sub32(nlsf, *estimate), NLSF_SMOOTH_Q16);
        }
        let mut max_gain = 0;
        let mut selected = 0;
        for (k, &gain) in control.gains_q16.iter().enumerate() {
            if gain > max_gain {
                max_gain = gain;
                selected = k;
            }
        }
        cng.excitation_q10
            .copy_within(..(NB_SUBFR - 1) * subframe, subframe);
        cng.excitation_q10[..subframe]
            .copy_from_slice(&state.excitation_q10[selected * subframe..(selected + 1) * subframe]);
        for gain in control.gains_q16 {
            let estimate = cng.smoothed_gain_q16;
            cng.smoothed_gain_q16 = smlawb(estimate, sub32(gain, estimate), GAIN_SMOOTH_Q16);
        }
    }

    if state.loss_count == 0 {
        cng.synthesis_q14[..order].fill(0);
    } else {
        mix_noise(cng, order, pcm);
    }
    true
}

fn mix_noise(cng: &mut CngState, order: usize, pcm: &mut [i16]) {
    let mut mask = CNG_BUF_MASK_MAX;
    while mask > pcm.len() {
        mask >>= 1;
    }
    let mut residual = [0; MAX_FRAME_LENGTH];
    let residual = &mut residual[..pcm.len()];
    for sample in residual.iter_mut() {
        cng.rand_seed = rand32(cng.rand_seed);
        let index = (cng.rand_seed >> 24) as usize & mask;
        *sample = scale_to_pcm(cng.excitation_q10[index], cng.smoothed_gain_q16);
    }

    let mut noise = [0; MAX_FRAME_LENGTH];
    let noise = &mut noise[..pcm.len()];
    let unity_gain_q26 = 1 << 26;
    if order == MAX_LPC_ORDER {
        let coefficients = nlsf_to_stable_lpc(&cng.smoothed_nlsf_q15);
        synthesis_order16(
            residual,
            &coefficients,
            unity_gain_q26,
            &mut cng.synthesis_q14,
            noise,
        );
    } else if let (Some((lsf, _)), Some((history, _))) = (
        cng.smoothed_nlsf_q15.split_first_chunk::<MIN_LPC_ORDER>(),
        cng.synthesis_q14.split_first_chunk_mut::<MIN_LPC_ORDER>(),
    ) {
        let coefficients = nlsf_to_stable_lpc(lsf);
        synthesis_filter(residual, &coefficients, unity_gain_q26, history, noise);
    }
    for (sample, &noise) in pcm.iter_mut().zip(noise.iter()) {
        *sample = sample.saturating_add(noise);
    }
}
