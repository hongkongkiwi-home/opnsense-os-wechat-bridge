//! Frame prediction from PCM, pitch analysis, and unquantized shaping gains
//! (`SKP_Silk_find_pred_coefs_FIX`).

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{
    define::{
        LPC_COEFFICIENT_SETS, MAX_FRAME_LENGTH, MAX_LPC_ORDER, NB_SUBFR, NLSF_MSVQ_MAX_CB_STAGES,
        frame_length, lpc_order,
    },
    params::SignalType,
};
use crate::dsp::{math::divide_q, vector::scale_copy_vector16};
use crate::fixed::{fix_const, smulwb};
use crate::lpc::{
    find::find_lpc,
    nlsf::{NlsfCodebooks, quantize as nlsf_quantize},
};
use crate::tables::nlsf::Codebook;
use crate::{Complexity, InternalSampleRate};

use super::{
    ltp::{self, ScaleHistory, Taps},
    residual::{Energies, lpc_energy},
};

#[derive(Clone, Copy)]
pub(crate) struct Settings {
    pub(crate) rate: InternalSampleRate,
    pub(crate) complexity: Complexity,
    pub(crate) first_frame_after_reset: bool,
    pub(crate) conditional: bool,
    pub(crate) packet_loss: usize,
    pub(crate) packet_size_ms: usize,
    pub(crate) speech_activity_q8: i32,
    pub(crate) sparseness_q8: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct History {
    pub(crate) previous_nlsf_q15: [i32; MAX_LPC_ORDER],
    pub(crate) ltp_scale: ScaleHistory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VoicedPrediction {
    pub(crate) periodicity_index: usize,
    pub(crate) ltp_indices: [usize; NB_SUBFR],
    pub(crate) scale_index: usize,
    pub(crate) scale_q14: i16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Prediction {
    pub(crate) ltp_q14: Taps,
    pub(crate) coding_gain_q7: i32,
    pub(crate) voiced: Option<VoicedPrediction>,
    pub(crate) lpc_q12: [[i16; MAX_LPC_ORDER]; LPC_COEFFICIENT_SETS],
    pub(crate) nlsf_indices: [usize; NLSF_MSVQ_MAX_CB_STAGES],
    pub(crate) interpolation_q2: usize,
    pub(crate) energies: Energies,
}

/// Both signals contain one frame of history followed by the current frame.
/// The pitch residual is used only when the pitch search reports voiced lags.
pub(crate) fn find_pred_coefs(
    pcm: &[i16],
    pitch_residual: &[i16],
    pitch_lags: Option<[usize; NB_SUBFR]>,
    gains_q16: [i32; NB_SUBFR],
    settings: Settings,
    history: &mut History,
) -> Prediction {
    let order = lpc_order(settings.rate);
    let frame = frame_length(settings.rate);
    let subframe = frame / NB_SUBFR;
    let window = subframe + order;
    let mut scratch = [0; MAX_FRAME_LENGTH + NB_SUBFR * MAX_LPC_ORDER];
    let lpc_input = &mut scratch[..NB_SUBFR * window];
    let minimum_gain_q16 = gains_q16.iter().copied().fold(i32::MAX >> 6, i32::min);
    let inverse_gains_q16 = gains_q16.map(|gain| divide_q(minimum_gain_q16, gain, 14).max(363));
    let local_gains = inverse_gains_q16.map(|gain| (1 << 16) / gain);
    let mut ltp_q14 = Taps::default();
    let mut coding_gain_q7 = 0;
    let voiced = if let Some(lags) = pitch_lags {
        let weights_q15 = inverse_gains_q16.map(|gain| smulwb(gain, gain) >> 1);
        let (analysis, _) = ltp::analyze(pitch_residual, &lags, &weights_q15, subframe);
        ltp_q14 = analysis.taps_q14;
        coding_gain_q7 = analysis.coding_gain_q7;
        let rate_weight_q8 = match settings.rate {
            InternalSampleRate::Hz8000 => fix_const(0.03_f32 as f64, 8),
            InternalSampleRate::Hz12000 => fix_const(0.025_f32 as f64, 8),
            InternalSampleRate::Hz16000 => fix_const(0.02_f32 as f64, 8),
            InternalSampleRate::Hz24000 => fix_const(0.016_f32 as f64, 8),
        };
        let (periodicity_index, ltp_indices) = ltp::quantize(
            &mut ltp_q14,
            &analysis.weights,
            rate_weight_q8,
            settings.complexity == Complexity::Low,
        );
        let (scale_index, scale_q14) = history.ltp_scale.update(
            coding_gain_q7,
            settings.packet_loss,
            settings.packet_size_ms,
            settings.conditional,
        );
        ltp::filter(
            lpc_input,
            pcm,
            &ltp_q14,
            &lags,
            &inverse_gains_q16,
            subframe,
            order,
        );
        Some(VoicedPrediction {
            periodicity_index,
            ltp_indices,
            scale_index,
            scale_q14,
        })
    } else {
        for (i, (output, gain)) in lpc_input
            .chunks_exact_mut(window)
            .zip(inverse_gains_q16)
            .enumerate()
        {
            let start = frame - order + i * subframe;
            scale_copy_vector16(output, &pcm[start..start + window], gain);
        }
        None
    };

    let mut prediction = Prediction {
        ltp_q14,
        coding_gain_q7,
        voiced,
        lpc_q12: [[0; MAX_LPC_ORDER]; LPC_COEFFICIENT_SETS],
        nlsf_indices: [0; NLSF_MSVQ_MAX_CB_STAGES],
        interpolation_q2: 0,
        energies: Energies::default(),
    };
    let signal = if voiced.is_some() {
        SignalType::Voiced
    } else {
        SignalType::Unvoiced
    };
    match NlsfCodebooks::for_rate(settings.rate) {
        NlsfCodebooks::Narrow(books) => finish(
            &mut prediction,
            lpc_input,
            &local_gains,
            books[signal as usize],
            signal,
            settings,
            history,
        ),
        NlsfCodebooks::Wide(books) => finish(
            &mut prediction,
            lpc_input,
            &local_gains,
            books[signal as usize],
            signal,
            settings,
            history,
        ),
    }
    prediction
}

fn finish<const ORDER: usize>(
    prediction: &mut Prediction,
    lpc_input: &[i16],
    local_gains: &[i32; NB_SUBFR],
    book: &Codebook<ORDER>,
    signal: SignalType,
    settings: Settings,
    history: &mut History,
) {
    let previous = history
        .previous_nlsf_q15
        .first_chunk_mut::<ORDER>()
        .expect("supported LPC order");
    let subframe = lpc_input.len() / NB_SUBFR - ORDER;
    let use_interpolation = settings.complexity == Complexity::High;
    let (frequencies, interpolation_q2) = find_lpc(
        lpc_input,
        subframe + ORDER,
        previous,
        use_interpolation && !settings.first_frame_after_reset,
    );
    let (quantized, coefficients) = nlsf_quantize::process(
        &frequencies,
        previous,
        book,
        nlsf_quantize::Settings {
            signal,
            complexity: settings.complexity,
            speech_activity_q8: settings.speech_activity_q8,
            sparseness_q8: settings.sparseness_q8,
            use_interpolation,
            interpolation_q2,
            first_frame_after_reset: settings.first_frame_after_reset,
        },
    );
    for (destination, source) in prediction.lpc_q12.iter_mut().zip(coefficients) {
        destination[..ORDER].copy_from_slice(&source);
    }
    prediction.nlsf_indices = quantized.indices;
    prediction.interpolation_q2 = interpolation_q2;
    prediction.energies = lpc_energy(lpc_input, &coefficients, local_gains, subframe);
    *previous = quantized.frequencies_q15;
}
