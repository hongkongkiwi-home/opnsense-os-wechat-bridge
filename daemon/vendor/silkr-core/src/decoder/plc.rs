//! Packet loss concealment and recovery fades.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{define::*, params::SignalType};
use crate::dsp::{filter::scale_to_pcm, math::sqrt_approx, vector::sum_sqr_shift};
use crate::fixed::{add32, lshift32, rand32, rshift_round32, smulbb, smulwb, smulww};
use crate::lpc::{bandwidth::expand_q12, pred_gain::inverse_pred_gain_q12};

use super::{
    prediction::{long_term_q10, short_term_q10},
    state::{DecoderControl, DecoderState, PlcState},
};

const HARMONIC_Q15: [i32; PLC_ATTENUATION_STEPS] = [32440, 31130];
const RANDOM_VOICED_Q15: [i32; PLC_ATTENUATION_STEPS] = [31130, 26214];
const RANDOM_UNVOICED_Q15: [i32; PLC_ATTENUATION_STEPS] = [32440, 29491];
const MIN_PITCH_GAIN_Q14: i32 = 11469;
const MAX_PITCH_GAIN_Q14: i32 = 15565;
const BANDWIDTH_EXPANSION_Q16: i32 = 64880;
const PITCH_DRIFT_Q16: i32 = 655;
const HIGH_INV_LPC_GAIN_LOG2: u32 = 3;
const LOW_INV_LPC_GAIN_LOG2: u32 = 8;

impl PlcState {
    pub(crate) fn reset(&mut self, frame_length: usize) {
        self.pitch_lag_q8 = (frame_length / 2) as i32;
    }
}

fn sync_rate(state: &mut DecoderState) {
    if state.plc.rate != Some(state.rate()) {
        state.plc.reset(state.frame_length());
        state.plc.rate = Some(state.rate());
    }
}

pub(crate) fn update(state: &mut DecoderState, control: &DecoderControl) {
    sync_rate(state);
    let subframe = state.subframe_length();
    let order = state.lpc_order();
    let maximum_lag = (MAX_PITCH_LAG_MS * state.rate_khz()) as i32;
    state.previous_signal_type = control.signal_type;
    let plc = &mut state.plc;

    if control.signal_type == SignalType::Voiced {
        let mut pitch_gain_q14 = 0;
        let final_lag = control.pitch_lags[NB_SUBFR - 1];
        for k in (0..NB_SUBFR).rev() {
            if ((NB_SUBFR - 1 - k) * subframe) as i32 >= final_lag {
                break;
            }
            let gain: i32 = control.ltp_q14[k].iter().map(|&tap| i32::from(tap)).sum();
            if gain > pitch_gain_q14 {
                pitch_gain_q14 = gain;
                plc.pitch_lag_q8 = lshift32(control.pitch_lags[k], 8);
            }
        }

        // The SDK is built with USE_SINGLE_TAP enabled.
        plc.ltp_q14.fill(0);
        let tap = i32::from(pitch_gain_q14 as i16);
        plc.ltp_q14[LTP_ORDER / 2] = match pitch_gain_q14 {
            ..MIN_PITCH_GAIN_Q14 => {
                smulbb(tap, (MIN_PITCH_GAIN_Q14 << 10) / pitch_gain_q14.max(1)) >> 10
            }
            gain if gain > MAX_PITCH_GAIN_Q14 => {
                smulbb(tap, (MAX_PITCH_GAIN_Q14 << 14) / gain) >> 14
            }
            _ => tap,
        } as i16;
    } else {
        plc.pitch_lag_q8 = lshift32(maximum_lag, 8);
        plc.ltp_q14.fill(0);
    }
    plc.previous_lpc_q12[..order]
        .copy_from_slice(&control.prediction_q12[LPC_COEFFICIENT_SETS - 1][..order]);
    plc.previous_ltp_scale_q14 = control.ltp_scale_q14 as i16;
    plc.previous_gains_q16 = control.gains_q16;
}

pub(crate) fn conceal(
    state: &mut DecoderState,
    control: &mut DecoderControl,
    pcm: &mut [i16],
) -> bool {
    let frame = state.frame_length();
    if pcm.len() != frame {
        return false;
    }
    sync_rate(state);
    let subframe = state.subframe_length();
    let order = state.lpc_order();
    let maximum_lag_q8 = ((MAX_PITCH_LAG_MS * state.rate_khz()) as i32) << 8;
    debug_assert!(2 * frame <= state.ltp_q16.len());
    state.ltp_q16.copy_within(frame..2 * frame, 0);

    let plc = &mut state.plc;
    let coefficients = &mut plc.previous_lpc_q12[..order];
    expand_q12(coefficients, BANDWIDTH_EXPANSION_Q16);
    let noise = noise_buffer(
        &state.excitation_q10[..frame],
        &plc.previous_gains_q16,
        subframe,
    );
    let step = state.loss_count.min(PLC_ATTENUATION_STEPS - 1);
    let voiced = state.previous_signal_type == SignalType::Voiced;
    let (mut noise_scale, noise_attenuation) =
        noise_gains(plc, order, state.loss_count == 0, voiced, step);
    let mut seed = plc.rand_seed;
    let mut lag = rshift_round32(plc.pitch_lag_q8, 8) as usize;
    let mut residual = [0; MAX_FRAME_LENGTH];
    for (k, samples) in residual[..frame].chunks_exact_mut(subframe).enumerate() {
        let start = frame + k * subframe;
        debug_assert!(lag + LTP_ORDER / 2 <= start && start + subframe <= state.ltp_q16.len());
        for (write, sample) in (start..start + subframe).zip(samples) {
            seed = rand32(seed);
            let index = (seed >> 25) as usize & (PLC_NOISE_LENGTH - 1);
            let random_q10 = lshift32(smulwb(noise[index], i32::from(noise_scale)), 2);
            let harmonic_q10 = long_term_q10(&state.ltp_q16, write, lag, &plc.ltp_q14);
            *sample = add32(random_q10, harmonic_q10);
            state.ltp_q16[write] = lshift32(*sample, 6);
        }
        for tap in &mut plc.ltp_q14 {
            *tap = (smulbb(HARMONIC_Q15[step], i32::from(*tap)) >> 15) as i16;
        }
        noise_scale = (smulbb(i32::from(noise_scale), noise_attenuation) >> 15) as i16;
        plc.pitch_lag_q8 =
            add32(plc.pitch_lag_q8, smulwb(plc.pitch_lag_q8, PITCH_DRIFT_Q16)).min(maximum_lag_q8);
        lag = rshift_round32(plc.pitch_lag_q8, 8) as usize;
    }

    for samples in residual[..frame].chunks_exact_mut(subframe) {
        short_term_q10(&mut state.lpc_q14, &plc.previous_lpc_q12[..order], samples);
    }
    for (sample, &value) in pcm.iter_mut().zip(&residual[..frame]) {
        *sample = scale_to_pcm(value, plc.previous_gains_q16[NB_SUBFR - 1]);
    }
    plc.rand_seed = seed;
    plc.rand_scale_q14 = noise_scale;
    control.pitch_lags.fill(lag as i32);
    if state.loss_count < PLC_ATTENUATION_STEPS {
        state.loss_count += 1;
    }
    true
}

fn noise_buffer<'a>(
    excitation_q10: &'a [i32],
    gains_q16: &[i32; NB_SUBFR],
    subframe: usize,
) -> &'a [i32] {
    // The SDK energy accumulator uses word-aligned pairs on this scratch buffer.
    #[repr(align(4))]
    struct Excitation([i16; 2 * MAX_SUBFRAME_LENGTH]);
    let mut scaled = Excitation([0; 2 * MAX_SUBFRAME_LENGTH]);
    let frame = excitation_q10.len();
    let start = frame - 2 * subframe;
    for (samples, (&gain, excitation)) in scaled.0[..2 * subframe].chunks_exact_mut(subframe).zip(
        gains_q16[NB_SUBFR - 2..]
            .iter()
            .zip(excitation_q10[start..].chunks_exact(subframe)),
    ) {
        for (sample, &excitation) in samples.iter_mut().zip(excitation) {
            *sample = (smulww(excitation, gain) >> 10) as i16;
        }
    }
    let (first, first_shift) = sum_sqr_shift(&scaled.0[..subframe]);
    let (second, second_shift) = sum_sqr_shift(&scaled.0[subframe..2 * subframe]);
    let noise_end = if first >> second_shift < second >> first_shift {
        frame - subframe
    } else {
        frame
    };
    let noise_start = noise_end.saturating_sub(PLC_NOISE_LENGTH);
    &excitation_q10[noise_start..noise_start + PLC_NOISE_LENGTH]
}

fn noise_gains(
    plc: &PlcState,
    order: usize,
    first_loss: bool,
    voiced: bool,
    step: usize,
) -> (i16, i32) {
    let mut gain = if voiced {
        RANDOM_VOICED_Q15[step]
    } else {
        RANDOM_UNVOICED_Q15[step]
    };
    if !first_loss {
        return (plc.rand_scale_q14, gain);
    }

    let mut scale = 1_i16 << 14;
    if voiced {
        for &tap in &plc.ltp_q14 {
            scale = scale.wrapping_sub(tap);
        }
        scale = (smulbb(
            i32::from(scale.max(3277)),
            i32::from(plc.previous_ltp_scale_q14),
        ) >> 14) as i16;
    } else {
        let inverse_gain = match inverse_pred_gain_q12(&plc.previous_lpc_q12[..order]) {
            Ok(value) | Err(value) => value,
        };
        let down_scale_q30 = inverse_gain.clamp(
            (1 << 30) >> LOW_INV_LPC_GAIN_LOG2,
            (1 << 30) >> HIGH_INV_LPC_GAIN_LOG2,
        ) << HIGH_INV_LPC_GAIN_LOG2;
        gain = smulwb(down_scale_q30, gain) >> 14;
    }
    (scale, gain)
}

pub(crate) fn glue_frames(state: &mut DecoderState, pcm: &mut [i16]) {
    debug_assert_eq!(pcm.len(), state.frame_length());
    let plc = &mut state.plc;
    if state.loss_count != 0 {
        (plc.concealed_energy, plc.concealed_energy_shift) = sum_sqr_shift(pcm);
        plc.last_frame_lost = true;
    } else if plc.last_frame_lost && !pcm.is_empty() {
        let (mut energy, shift) = sum_sqr_shift(pcm);
        plc.concealed_energy >>= shift.saturating_sub(plc.concealed_energy_shift);
        energy >>= plc.concealed_energy_shift.saturating_sub(shift);
        if energy > plc.concealed_energy {
            let headroom = plc.concealed_energy.leading_zeros() - 1;
            plc.concealed_energy <<= headroom;
            energy >>= 24_u32.saturating_sub(headroom);
            let mut gain_q12 = sqrt_approx(plc.concealed_energy / energy.max(1));
            let slope_q12 = ((1 << 12) - gain_q12) / pcm.len() as i32;
            for sample in pcm {
                *sample = ((gain_q12 * i32::from(*sample)) >> 12) as i16;
                gain_q12 = (gain_q12 + slope_q12).min(1 << 12);
            }
        }
        plc.last_frame_lost = false;
    }
}
