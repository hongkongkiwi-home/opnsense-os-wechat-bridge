//! Windowed LPC analysis and limiting for the shaping filters.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{LOOKAHEAD_MS, Parameters, SUBFRAME_MS, Settings, scale_gain};
use crate::InternalSampleRate;
use crate::codec::define::{MAX_LPC_ORDER, NB_SUBFR, PITCH_WHITE_NOISE_FRACTION, UNITY_Q16};
use crate::dsp::{
    correlation::{autocorr, warped_autocorr},
    math::{divide_q, inverse_q, sqrt_approx},
    sine_window::{Slope, apply},
};
use crate::fixed::{
    abs32, add32, fix_const, lshift_sat32, lshift32, mul32, rshift_round32, sat16, smlabb, smlawb,
    smlaww, smulbb, smulwb, smulww, sub32,
};
use crate::lpc::{
    bandwidth::expand_i32,
    pred_gain::inverse_pred_gain_q24,
    reflection::{k2a_q16, schur64},
};

const MAX_WINDOW: usize =
    (SUBFRAME_MS + 2 * LOOKAHEAD_MS) * (InternalSampleRate::Hz24000.hz() as usize / 1000);
const UNITY_Q24: i32 = 1 << 24;
const COEFFICIENT_LIMIT_Q24: i32 = fix_const(3.999, 24);

pub(super) fn analyze(
    pcm: &[i16],
    settings: Settings,
    prediction_gain_q16: i32,
    parameters: &mut Parameters,
) {
    let quality_q14 = parameters.coding_quality_q14;
    let strength_q16 = smulwb(
        prediction_gain_q16,
        fix_const(PITCH_WHITE_NOISE_FRACTION, 16),
    );
    let expansion_q16 = divide_q(
        fix_const(0.95, 16),
        smlaww(UNITY_Q16, strength_q16, strength_q16),
        16,
    );
    let delta_q16 = smulwb(UNITY_Q16 - smulbb(3, quality_q14), fix_const(0.01, 16));
    let synthesis_expansion_q16 = add32(expansion_q16, delta_q16);
    // Analysis expansion is relative to the already expanded synthesis filter.
    let analysis_expansion_q16 =
        lshift32(sub32(expansion_q16, delta_q16), 14) / (synthesis_expansion_q16 >> 2);
    let warping_q16 = if settings.warping_q16 > 0 {
        smlawb(settings.warping_q16, quality_q14, fix_const(0.01, 18))
    } else {
        0
    };

    let flat_end = settings.lookahead + settings.subframe;
    let mut window = [0; MAX_WINDOW];
    let window = &mut window[..flat_end + settings.lookahead];
    for k in 0..NB_SUBFR {
        let start = k * settings.subframe;
        let source = &pcm[start..start + window.len()];
        let (rising, rest) = window.split_at_mut(settings.lookahead);
        let (flat, falling) = rest.split_at_mut(settings.subframe);
        apply(rising, &source[..settings.lookahead], Slope::Rising);
        flat.copy_from_slice(&source[settings.lookahead..flat_end]);
        apply(falling, &source[flat_end..], Slope::Falling);

        let mut correlations = [0; MAX_LPC_ORDER + 1];
        let correlations = &mut correlations[..=settings.order];
        let scale = if warping_q16 > 0 {
            warped_autocorr(window, warping_q16 as i16, correlations)
        } else {
            autocorr(window, correlations)
        };
        let floor = smulwb(correlations[0] >> 4, fix_const(0.00001, 20)).max(1);
        correlations[0] = add32(correlations[0], floor);

        let mut reflections = [0; MAX_LPC_ORDER];
        let reflections = &mut reflections[..settings.order];
        let energy = schur64(correlations, reflections).expect("conditioned shaping correlations");
        let mut synthesis = [0; MAX_LPC_ORDER];
        let synthesis = &mut synthesis[..settings.order];
        k2a_q16(reflections, synthesis);

        // Make the energy's Q even before taking the square root.
        let energy_q = -scale;
        let root = sqrt_approx(energy >> (energy_q & 1));
        let mut gain_q16 = lshift_sat32(root, (16 - (energy_q >> 1)) as u32);
        if warping_q16 > 0 {
            gain_q16 = scale_gain(gain_q16, warped_gain(synthesis, warping_q16));
        }
        parameters.gains_q16[k] = gain_q16;

        expand_i32(synthesis, synthesis_expansion_q16);
        let mut analysis = [0; MAX_LPC_ORDER];
        let analysis = &mut analysis[..settings.order];
        analysis.copy_from_slice(synthesis);
        expand_i32(analysis, analysis_expansion_q16);
        let synthesis_inverse_q30 = inverse_pred_gain_q24(synthesis).unwrap_or_else(|gain| gain);
        let analysis_inverse_q30 = inverse_pred_gain_q24(analysis).unwrap_or_else(|gain| gain);
        let numerator_q30 = lshift32(smulwb(synthesis_inverse_q30, fix_const(0.7, 15)), 1);
        parameters.pre_gains_q14[k] =
            fix_const(0.3, 14) + divide_q(numerator_q30, analysis_inverse_q30, 14);

        limit_warped(synthesis, analysis, warping_q16);
        for (i, (&analysis_q24, &synthesis_q24)) in
            analysis.iter().zip(synthesis.iter()).enumerate()
        {
            parameters.analysis_ar_q13[k][i] = sat16(rshift_round32(analysis_q24, 11));
            parameters.synthesis_ar_q13[k][i] = sat16(rshift_round32(synthesis_q24, 11));
        }
    }
}

fn warped_gain(coefficients_q24: &[i32], lambda_q16: i32) -> i32 {
    let (&last, rest) = coefficients_q24
        .split_last()
        .expect("nonzero shaping order");
    let polynomial_q24 = rest
        .iter()
        .rev()
        .fold(last, |value, &tap| smlawb(tap, value, -lambda_q16));
    inverse_q(smlawb(UNITY_Q24, polynomial_q24, lambda_q16), 40)
}

fn to_monic(coefficients_q24: &mut [i32], lambda_q16: i32) -> i32 {
    for i in (1..coefficients_q24.len()).rev() {
        coefficients_q24[i - 1] = smlawb(coefficients_q24[i - 1], coefficients_q24[i], -lambda_q16);
    }
    let numerator_q16 = smlawb(UNITY_Q16, -lambda_q16, lambda_q16);
    let denominator_q24 = smlawb(UNITY_Q24, coefficients_q24[0], lambda_q16);
    let gain_q16 = divide_q(numerator_q16, denominator_q24, 24);
    for coefficient in coefficients_q24 {
        *coefficient = smulww(gain_q16, *coefficient);
    }
    gain_q16
}

fn from_monic(coefficients_q24: &mut [i32], lambda_q16: i32, gain_q16: i32) {
    for i in 1..coefficients_q24.len() {
        coefficients_q24[i - 1] = smlawb(coefficients_q24[i - 1], coefficients_q24[i], lambda_q16);
    }
    let inverse_q16 = inverse_q(gain_q16, 32);
    for coefficient in coefficients_q24 {
        *coefficient = smulww(inverse_q16, *coefficient);
    }
}

fn limit_warped(synthesis: &mut [i32], analysis: &mut [i32], lambda_q16: i32) {
    let mut synthesis_gain_q16 = to_monic(synthesis, lambda_q16);
    let mut analysis_gain_q16 = to_monic(analysis, lambda_q16);
    for iteration in 0..10 {
        let mut peak_q24 = -1;
        let mut peak_index = 0;
        for (i, (&synthesis_q24, &analysis_q24)) in
            synthesis.iter().zip(analysis.iter()).enumerate()
        {
            let magnitude_q24 = abs32(synthesis_q24).max(abs32(analysis_q24));
            if magnitude_q24 > peak_q24 {
                peak_q24 = magnitude_q24;
                peak_index = i;
            }
        }
        if peak_q24 <= COEFFICIENT_LIMIT_Q24 {
            return;
        }
        from_monic(synthesis, lambda_q16, synthesis_gain_q16);
        from_monic(analysis, lambda_q16, analysis_gain_q16);
        let excess_q24 = peak_q24 - COEFFICIENT_LIMIT_Q24;
        let chirp_q16 = fix_const(0.99, 16)
            - divide_q(
                smulwb(
                    excess_q24,
                    smlabb(fix_const(0.8, 10), fix_const(0.1, 10), iteration),
                ),
                mul32(peak_q24, peak_index as i32 + 1),
                22,
            );
        expand_i32(synthesis, chirp_q16);
        expand_i32(analysis, chirp_q16);
        synthesis_gain_q16 = to_monic(synthesis, lambda_q16);
        analysis_gain_q16 = to_monic(analysis, lambda_q16);
    }
    debug_assert!(false, "warped shaping coefficient limit did not converge");
}
