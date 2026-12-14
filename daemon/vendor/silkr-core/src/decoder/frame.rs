//! Reconstruction and output filtering for one 20 ms frame.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{define::*, params::DecodeParameters};
use crate::dsp::filter::biquad;
use crate::lpc::{bandwidth::expand_q12, gain::dequantize, nlsf};
use crate::pitch::decode_pitch;
use crate::tables::nlsf::Codebook;

use super::{
    cng, plc,
    state::{DecoderControl, DecoderState, NlsfCodebooks},
    synthesis::decode_core,
};

// The SDK pairs word-aligned samples when computing loss recovery energy.
#[repr(align(4))]
struct FramePcm([i16; MAX_FRAME_LENGTH]);

pub(super) fn decode(
    state: &mut DecoderState,
    input: Option<(DecodeParameters, &[i32])>,
    conditional: bool,
    filtered: &mut [i16; MAX_FRAME_LENGTH],
) -> Option<usize> {
    let mut pcm = FramePcm([0; MAX_FRAME_LENGTH]);
    let (control, length) = if let Some((parameters, pulses)) = input {
        state.set_sample_rate(parameters.rate);
        let length = state.frame_length();
        let mut control = reconstruct(state, parameters, conditional)?;
        decode_core(state, &mut control, pulses, &mut pcm.0[..length]).ok()?;
        plc::update(state, &control);
        state.loss_count = 0;
        state.first_frame_after_reset = false;
        (control, length)
    } else {
        let length = state.frame_length();
        let mut control = DecoderControl::default();
        plc::conceal(state, &mut control, &mut pcm.0[..length]).then_some(())?;
        (control, length)
    };

    let pcm = &mut pcm.0[..length];
    state.output_history[..length].copy_from_slice(pcm);
    plc::glue_frames(state, pcm);
    cng::process(state, &control, pcm).then_some(())?;
    let (a, b) = state.high_pass_coefficients();
    biquad(pcm, b, a, &mut state.hp_state, &mut filtered[..length]);
    state.previous_lag = control.pitch_lags[NB_SUBFR - 1];
    Some(length)
}

fn reconstruct(
    state: &mut DecoderState,
    parameters: DecodeParameters,
    conditional: bool,
) -> Option<DecoderControl> {
    let indices = parameters.indices;
    let signal_type = indices.signal_type();
    let interp = parameters.interpolation_q2(state.first_frame_after_reset);
    let mut prediction_q12 = [[0; MAX_LPC_ORDER]; LPC_COEFFICIENT_SETS];
    let codebooks = state.nlsf_codebooks();
    let previous = &mut state.previous_nlsf_q15;
    match codebooks {
        NlsfCodebooks::Narrow(books) => reconstruct_lpc(
            books[signal_type as usize],
            &indices.nlsf_indices,
            interp,
            previous,
            &mut prediction_q12,
        )?,
        NlsfCodebooks::Wide(books) => reconstruct_lpc(
            books[signal_type as usize],
            &indices.nlsf_indices,
            interp,
            previous,
            &mut prediction_q12,
        )?,
    }
    if state.loss_count != 0 {
        let order = state.lpc_order();
        for coefficients in &mut prediction_q12 {
            expand_q12(&mut coefficients[..order], BWE_AFTER_LOSS_Q16);
        }
    }

    let pitch_lags = match indices.voiced {
        Some(voiced) => decode_pitch(voiced.lag_index, voiced.contour_index, state.rate())?,
        None => [0; NB_SUBFR],
    };
    let (ltp_q14, ltp_scale) = parameters.ltp_q14();
    state.vad = indices.vad;
    Some(DecoderControl {
        pitch_lags,
        gains_q16: dequantize(
            &indices.gain_indices,
            &mut state.last_gain_index,
            conditional,
        ),
        seed: indices.seed as i32,
        prediction_q12,
        ltp_q14,
        ltp_scale_q14: i32::from(ltp_scale),
        periodicity_index: indices.voiced.map_or(0, |voiced| voiced.periodicity_index),
        rate_level_index: parameters.rate_level,
        quant_offset: indices.quant_offset,
        signal_type,
        nlsf_interp_q2: interp,
    })
}

fn reconstruct_lpc<const ORDER: usize>(
    codebook: &Codebook<ORDER>,
    indices: &[usize],
    interp: usize,
    previous: &mut [i32; MAX_LPC_ORDER],
    prediction: &mut [[i16; MAX_LPC_ORDER]; LPC_COEFFICIENT_SETS],
) -> Option<()> {
    let previous = previous.first_chunk_mut::<ORDER>()?;
    let frequencies = nlsf::decode(codebook, indices)?;
    let second = nlsf::to_lpc::nlsf_to_stable_lpc(&frequencies);
    let first = if interp < 4 {
        let interpolated = nlsf::interpolate(previous, &frequencies, interp);
        nlsf::to_lpc::nlsf_to_stable_lpc(&interpolated)
    } else {
        second
    };
    prediction[0][..ORDER].copy_from_slice(&first);
    prediction[1][..ORDER].copy_from_slice(&second);
    *previous = frequencies;
    Some(())
}
