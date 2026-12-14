//! Noise shaping gain limiting and quantization.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{define::NB_SUBFR, params::SignalType};
use crate::dsp::math::{log2lin, sigm_q15, sqrt_approx};
use crate::fixed::{
    add_sat32, add32, fix_const, lshift_sat32, lshift32, rshift_round32, rshift32, smlawb, smlaww,
    smmul, smulbb, smulwb, smulww, sub32,
};
use crate::lpc::gain::quantize;
use crate::tables::rate_control::QUANTIZATION_OFFSETS_Q10;

use super::residual::Energies;

#[derive(Clone, Copy)]
pub(crate) struct Settings {
    pub(crate) signal: SignalType,
    pub(crate) coding_gain_q7: i32,
    pub(crate) current_snr_q7: i32,
    pub(crate) input_tilt_q15: i32,
    pub(crate) speech_activity_q8: i32,
    pub(crate) input_quality_q14: i32,
    pub(crate) coding_quality_q14: i32,
    pub(crate) delayed_decision_states: i32,
    pub(crate) conditional: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gains {
    pub(crate) values_q16: [i32; NB_SUBFR],
    pub(crate) indices: [usize; NB_SUBFR],
    pub(crate) quant_offset: bool,
    pub(crate) lambda_q10: i32,
}

pub(crate) fn process(
    mut gains_q16: [i32; NB_SUBFR],
    energies: Energies,
    subframe_length: usize,
    previous_index: &mut i32,
    mut quant_offset: bool,
    settings: Settings,
) -> Gains {
    if settings.signal == SignalType::Voiced {
        let reduction_q16 = -sigm_q15(rshift_round32(sub32(settings.coding_gain_q7, 12 << 7), 4));
        for gain in &mut gains_q16 {
            *gain = smlawb(*gain, *gain, reduction_q16);
        }
    }

    let limit_q16 = log2lin(smulwb(
        sub32(70 << 7, settings.current_snr_q7),
        fix_const(0.33, 16),
    )) / subframe_length as i32;
    for ((gain, energy), q) in gains_q16.iter_mut().zip(energies.values).zip(energies.q) {
        let part = smulww(energy, limit_q16);
        let part = match q {
            32.. => 0,
            1..=31 => rshift_round32(part, q as u32),
            0 => part,
            _ => {
                let shift = q.unsigned_abs();
                if part > rshift32(i32::MAX, shift) {
                    i32::MAX
                } else {
                    lshift32(part, shift)
                }
            }
        };
        let squared = add_sat32(part, smmul(*gain, *gain));
        *gain = if squared < i32::from(i16::MAX) {
            lshift_sat32(sqrt_approx(smlaww(lshift32(part, 16), *gain, *gain)), 8)
        } else {
            lshift_sat32(sqrt_approx(squared), 16)
        };
    }

    let indices = quantize(&mut gains_q16, previous_index, settings.conditional);
    if settings.signal == SignalType::Voiced {
        quant_offset = add32(settings.coding_gain_q7, settings.input_tilt_q15 >> 8) <= (1 << 7);
    }
    let offset_q10 =
        i32::from(QUANTIZATION_OFFSETS_Q10[settings.signal as usize][usize::from(quant_offset)]);
    let lambda_q10 = fix_const(1.2_f32 as f64, 10)
        + smulbb(
            fix_const(-0.05_f32 as f64, 10),
            settings.delayed_decision_states,
        )
        + smulwb(fix_const(-0.3_f32 as f64, 18), settings.speech_activity_q8)
        + smulwb(fix_const(-0.2_f32 as f64, 12), settings.input_quality_q14)
        + smulwb(fix_const(-0.1_f32 as f64, 12), settings.coding_quality_q14)
        + smulwb(fix_const(1.5_f32 as f64, 16), offset_q10);
    Gains {
        values_q16: gains_q16,
        indices,
        quant_offset,
        lambda_q10,
    }
}
