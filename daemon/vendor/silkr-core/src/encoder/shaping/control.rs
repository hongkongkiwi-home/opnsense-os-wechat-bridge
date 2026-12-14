//! SNR, gain, and perceptual shaping controls.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{
    AnalysisInput, AnalysisState, HIGH_RATE_INPUT_TILT_Q12, INPUT_TILT_Q26, Parameters, Settings,
    UNITY_Q14, scale_gain,
};
use crate::codec::{
    define::{NB_SUBFR, UNITY_Q16},
    params::SignalType,
};
use crate::dsp::{
    math::{lin2log, log2lin, sigm_q15, sqrt_approx},
    vector::sum_sqr_shift,
};
use crate::fixed::{
    add_pos_sat32, add_sat32, fix_const, lshift32, mla32, rshift_round32, smlawb, smulbb, smulwb,
    smulww,
};

const UNITY_Q8: i32 = 1 << 8;
const UNITY_Q15: i32 = 1 << 15;

pub(super) fn adjust_snr(
    residual: &[i16],
    settings: Settings,
    input: &AnalysisInput,
    parameters: &mut Parameters,
) -> i32 {
    let mut current_snr_db_q7 =
        input.snr_db_q7 - smulwb(input.buffered_ms << 7, fix_const(0.05, 16));
    if input.speech_activity_q8 > fix_const(0.5, 8) {
        current_snr_db_q7 -= input.fec_snr_comp_q8 >> 1;
    }
    parameters.current_snr_db_q7 = current_snr_db_q7;

    let input_quality_q14 = (input.quality_q15[0] + input.quality_q15[1]) >> 2;
    let coding_quality_q14 =
        sigm_q15(rshift_round32(current_snr_db_q7 - fix_const(18.0, 7), 4)) >> 1;
    parameters.input_quality_q14 = input_quality_q14;
    parameters.coding_quality_q14 = coding_quality_q14;

    let inactivity_q8 = UNITY_Q8 - input.speech_activity_q8;
    let inactivity_squared_q8 = smulwb(inactivity_q8 << 8, inactivity_q8);
    let adjusted_snr_db_q7 = smlawb(
        current_snr_db_q7,
        smulbb(fix_const(-4.0, 7) >> 5, inactivity_squared_q8),
        smulwb(UNITY_Q14 + input_quality_q14, coding_quality_q14),
    );
    if input.pitch.signal == SignalType::Voiced {
        return smlawb(
            adjusted_snr_db_q7,
            fix_const(2.0, 8),
            input.ltp_correlation_q15,
        );
    }
    let adjusted_snr_db_q7 = smlawb(
        adjusted_snr_db_q7,
        smlawb(fix_const(6.0, 9), -fix_const(0.4, 18), current_snr_db_q7),
        UNITY_Q14 - input_quality_q14,
    );

    let samples = 2 * settings.rate_khz;
    let mut previous_log_q7 = None;
    let mut variation_q7 = 0;
    for block in residual.chunks_exact(samples) {
        let (energy, scale) = sum_sqr_shift(block);
        let log_q7 = lin2log(energy + ((samples as i32) >> scale));
        if let Some(previous) = previous_log_q7 {
            variation_q7 += i32::abs(log_q7 - previous);
        }
        previous_log_q7 = Some(log_q7);
    }
    let sparseness_q8 = sigm_q15(smulwb(variation_q7 - fix_const(5.0, 7), fix_const(0.1, 16))) >> 7;
    parameters.sparseness_q8 = sparseness_q8;
    parameters.quant_offset = sparseness_q8 <= fix_const(0.75, 8);
    smlawb(
        adjusted_snr_db_q7,
        fix_const(2.0, 15),
        sparseness_q8 - fix_const(0.5, 8),
    )
}

pub(super) fn adjust_gains(
    settings: Settings,
    input: &AnalysisInput,
    adjusted_snr_db_q7: i32,
    state: &mut AnalysisState,
    parameters: &mut Parameters,
) {
    const LOG_GAIN_UNITY_Q7: i32 = 16 << 7;
    const DB_TO_LOG_Q16: i32 = fix_const(0.16, 16);

    let multiplier_q16 = log2lin(-smlawb(
        -LOG_GAIN_UNITY_Q7,
        adjusted_snr_db_q7,
        DB_TO_LOG_Q16,
    ));
    let floor_q16 = log2lin(smlawb(LOG_GAIN_UNITY_Q7, fix_const(4.0, 7), DB_TO_LOG_Q16));
    let relative_floor = log2lin(smlawb(
        LOG_GAIN_UNITY_Q7,
        fix_const(-50.0, 7),
        DB_TO_LOG_Q16,
    ));
    let floor_q16 = add_sat32(floor_q16, smulww(state.average_gain_q16, relative_floor));
    let smoothing_q16 = rshift_round32(smulbb(input.speech_activity_q8, fix_const(0.001, 10)), 2);
    for gain in &mut parameters.gains_q16 {
        *gain = add_pos_sat32(scale_gain(*gain, multiplier_q16), floor_q16);
        state.average_gain_q16 = add_sat32(
            state.average_gain_q16,
            smulwb(*gain - state.average_gain_q16, smoothing_q16),
        );
    }

    let mut pre_multiplier_q16 = UNITY_Q16
        + rshift_round32(
            mla32(
                INPUT_TILT_Q26,
                parameters.coding_quality_q14,
                HIGH_RATE_INPUT_TILT_Q12,
            ),
            10,
        );
    // Only WB and SWB decrease the prefilter gain during fricatives.
    let de_esser_db_q7 = match settings.rate_khz {
        16 => fix_const(1.0, 7),
        24 => fix_const(2.0, 7),
        _ => 0,
    };
    if de_esser_db_q7 != 0 && input.tilt_q15 <= 0 && input.pitch.signal == SignalType::Unvoiced {
        let strength_q15 = smulww(
            -input.tilt_q15,
            smulbb(
                input.speech_activity_q8,
                UNITY_Q8 - parameters.sparseness_q8,
            ),
        );
        let reduction_q7 = smulwb(strength_q15, smulwb(de_esser_db_q7, fix_const(0.16, 17)));
        pre_multiplier_q16 = smulww(
            pre_multiplier_q16,
            log2lin(LOG_GAIN_UNITY_Q7 - reduction_q7),
        );
    }
    for gain in &mut parameters.pre_gains_q14 {
        *gain = smulwb(pre_multiplier_q16, *gain);
    }
}

pub(super) fn shape(
    settings: Settings,
    input: &AnalysisInput,
    state: &mut AnalysisState,
    parameters: &mut Parameters,
) {
    const HP_NOISE_Q16: i32 = fix_const(0.3, 16);
    let voiced = input.pitch.signal == SignalType::Voiced;
    let rate_khz = settings.rate_khz as i32;
    let strength_q16 =
        3 * (UNITY_Q16 + smulbb(fix_const(0.5, 1), input.quality_q15[0] - UNITY_Q15));
    let tilt_q16 = if voiced {
        let inverse_rate_q14 = fix_const(0.2, 14) / rate_khz;
        for (coefficient, lag) in parameters.lf_shaping_q14.iter_mut().zip(input.pitch.lags) {
            let b_q14 = inverse_rate_q14 + fix_const(3.0, 14) / lag;
            *coefficient = pack_lf(b_q14, smulwb(strength_q16, b_q14));
        }
        -HP_NOISE_Q16
            - smulwb(
                UNITY_Q16 - HP_NOISE_Q16,
                smulwb(fix_const(0.35_f32 as f64, 24), input.speech_activity_q8),
            )
    } else {
        let b_q14 = fix_const(1.3, 14) / rate_khz;
        let reduction_q14 = smulwb(strength_q16, smulwb(fix_const(0.6, 16), b_q14));
        parameters
            .lf_shaping_q14
            .fill(pack_lf(b_q14, reduction_q14));
        -HP_NOISE_Q16
    };

    let coding_quality_q14 = parameters.coding_quality_q14;
    let input_quality_q14 = parameters.input_quality_q14;
    let harmonic_boost_q16 = smlawb(
        smulwb(
            smulwb(
                (1 << 17) - (coding_quality_q14 << 3),
                input.ltp_correlation_q15,
            ),
            fix_const(0.1, 16),
        ),
        UNITY_Q16 - (input_quality_q14 << 2),
        fix_const(0.1, 16),
    );
    let harmonic_shape_gain_q16 = if voiced {
        let gain_q16 = smlawb(
            fix_const(0.3, 16),
            UNITY_Q16 - smulwb((1 << 18) - (coding_quality_q14 << 4), input_quality_q14),
            fix_const(0.2, 16),
        );
        smulwb(gain_q16 << 1, sqrt_approx(input.ltp_correlation_q15 << 15))
    } else {
        0
    };

    for k in 0..NB_SUBFR {
        parameters.harmonic_boost_q14[k] =
            smooth(&mut state.harmonic_boost_q16, harmonic_boost_q16);
        parameters.harmonic_shape_gain_q14[k] =
            smooth(&mut state.harmonic_shape_gain_q16, harmonic_shape_gain_q16);
        parameters.tilt_q14[k] = smooth(&mut state.tilt_q16, tilt_q16);
    }
}

fn pack_lf(b_q14: i32, reduction_q14: i32) -> i32 {
    lshift32(UNITY_Q14 - b_q14 - reduction_q14, 16) | i32::from((b_q14 - UNITY_Q14) as u16)
}

fn smooth(state_q16: &mut i32, target_q16: i32) -> i32 {
    *state_q16 = smlawb(*state_q16, target_q16 - *state_q16, fix_const(0.4, 16));
    rshift_round32(*state_q16, 2)
}
