//! Inverse noise shaping quantization for one decoded frame.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{define::*, params::SignalType};
use crate::dsp::{
    filter::ma_prediction,
    filter::scale_to_pcm,
    math::{divide_q, inverse_q},
};
use crate::fixed::{add32, lshift32, rand32, smulwb, smulww, sub32};
use crate::tables::rate_control::QUANTIZATION_OFFSETS_Q10;

use super::{
    prediction::{long_term_q10, short_term_q10},
    state::{DecoderControl, DecoderState},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SynthesisError {
    FrameLength,
    PitchLag,
}

pub(crate) fn decode_core(
    state: &mut DecoderState,
    control: &mut DecoderControl,
    pulses: &[i32],
    pcm: &mut [i16],
) -> Result<(), SynthesisError> {
    let frame = state.frame_length();
    let subframe = state.subframe_length();
    let order = state.lpc_order();
    if pulses.len() != frame || pcm.len() != frame {
        return Err(SynthesisError::FrameLength);
    }
    let voiced = control.signal_type == SignalType::Voiced;
    let bridge_loss =
        !voiced && state.loss_count != 0 && state.previous_signal_type == SignalType::Voiced;
    let interpolates = control.nlsf_interp_q2 < 4;
    let rewhitens = |k| k == 0 || (k == NB_SUBFR / 2 && interpolates);
    for (k, &lag) in control.pitch_lags.iter().enumerate() {
        let (lag, minimum) = if voiced {
            (lag, (LTP_ORDER / 2 + 1) as i32)
        } else if bridge_loss && k < NB_SUBFR / 2 {
            (state.previous_lag, 0)
        } else {
            continue;
        };
        let filter_history = if rewhitens(k) { order } else { 0 };
        let maximum = (frame - LTP_ORDER / 2 - filter_history) as i32;
        if !(minimum..=maximum).contains(&lag) {
            return Err(SynthesisError::PitchLag);
        }
    }

    let offset = i32::from(
        QUANTIZATION_OFFSETS_Q10[control.signal_type as usize][usize::from(control.quant_offset)],
    );
    let mut seed = control.seed;
    for (excitation, &pulse) in state.excitation_q10.iter_mut().zip(pulses) {
        seed = rand32(seed);
        let dither = seed >> 31;
        *excitation = sub32(add32(lshift32(pulse, 10), offset) ^ dither, dither);
        seed = add32(seed, pulse);
    }

    let mut ltp_write = frame;
    let mut whitened = [0; MAX_FRAME_LENGTH];
    for k in 0..NB_SUBFR {
        let start = k * subframe;
        let end = start + subframe;
        let coefficients = &control.prediction_q12[k / (NB_SUBFR / LPC_COEFFICIENT_SETS)][..order];
        let gain_q16 = control.gains_q16[k];
        let inverse_gain_q16 = inverse_q(gain_q16.max(1), 32).min(i32::from(i16::MAX));
        let gain_adjust_q16 = if inverse_gain_q16 == state.prev_inv_gain_q16 {
            1 << 16
        } else {
            divide_q(inverse_gain_q16, state.prev_inv_gain_q16, 16)
        };

        let use_previous_pitch = bridge_loss && k < NB_SUBFR / 2;
        if use_previous_pitch {
            control.ltp_q14[k].fill(0);
            control.ltp_q14[k][LTP_ORDER / 2] = 1 << 12;
            control.pitch_lags[k] = state.previous_lag;
        }

        let residual = &mut state.residual_q10[start..end];
        let excitation = &state.excitation_q10[start..end];
        if voiced || use_previous_pitch {
            let lag = control.pitch_lags[k] as usize;
            let span = lag + LTP_ORDER / 2;
            debug_assert!(ltp_write >= span && ltp_write + subframe <= state.ltp_q16.len());
            let history = &mut state.ltp_q16[ltp_write - span..ltp_write];
            if rewhitens(k) {
                let whiten_start = frame - span - order;
                debug_assert!(start + frame <= state.output_history.len());
                let mut filter_state = [0; MAX_LPC_ORDER];
                ma_prediction(
                    &state.output_history[start + whiten_start..start + frame],
                    coefficients,
                    &mut filter_state[..order],
                    &mut whitened[whiten_start..frame],
                );
                let mut inverse_gain_q32 = lshift32(inverse_gain_q16, 16);
                if k == 0 {
                    inverse_gain_q32 = lshift32(smulwb(inverse_gain_q32, control.ltp_scale_q14), 2);
                }
                for (sample, &white) in history.iter_mut().zip(&whitened[frame - span..frame]) {
                    *sample = smulwb(inverse_gain_q32, i32::from(white));
                }
            } else if gain_adjust_q16 != 1 << 16 {
                for sample in history {
                    *sample = smulww(gain_adjust_q16, *sample);
                }
            }

            for (residual, &excitation) in residual.iter_mut().zip(excitation) {
                let prediction = long_term_q10(&state.ltp_q16, ltp_write, lag, &control.ltp_q14[k]);
                *residual = add32(excitation, prediction);
                state.ltp_q16[ltp_write] = lshift32(*residual, 6);
                ltp_write += 1;
            }
        } else {
            residual.copy_from_slice(excitation);
        }

        for sample in &mut state.lpc_q14[..MAX_LPC_ORDER] {
            *sample = smulww(gain_adjust_q16, *sample);
        }
        state.prev_inv_gain_q16 = inverse_gain_q16;
        let mut synthesized = [0; MAX_SUBFRAME_LENGTH];
        let synthesized = &mut synthesized[..subframe];
        synthesized.copy_from_slice(residual);
        short_term_q10(&mut state.lpc_q14, coefficients, synthesized);
        for (sample, &value) in state.output_history[frame + start..frame + end]
            .iter_mut()
            .zip(synthesized.iter())
        {
            *sample = scale_to_pcm(value, gain_q16);
        }
    }

    pcm.copy_from_slice(&state.output_history[frame..2 * frame]);
    Ok(())
}
