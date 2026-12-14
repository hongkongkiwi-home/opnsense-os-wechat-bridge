//! Encoder pitch estimation on one frame with history and lookahead.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

pub(crate) use super::analysis::Estimate;
use super::analysis::{Search, estimate};
use crate::codec::define::{
    MAX_FRAME_LENGTH, MAX_LPC_ORDER, MIN_LPC_ORDER, PITCH_WHITE_NOISE_FRACTION, frame_length,
};
use crate::codec::params::SignalType;
use crate::dsp::sine_window::{Slope, apply};
use crate::dsp::{correlation::autocorr, filter::ma_prediction, math::divide_q};
use crate::fixed::{fix_const, sat16, smlabb, smlawb};
use crate::lpc::{
    bandwidth::expand_q12,
    reflection::{k2a, schur},
};
use crate::{Complexity, InternalSampleRate};

pub(crate) const LOOKAHEAD_MS: usize = 2;
pub(crate) const MAX_LOOKAHEAD: usize =
    LOOKAHEAD_MS * InternalSampleRate::Hz24000.hz() as usize / 1000;

#[derive(Clone, Copy)]
pub(crate) struct Settings {
    pub(crate) rate: InternalSampleRate,
    pub(crate) complexity: Complexity,
    pub(crate) speech_activity_q8: i32,
    pub(crate) previous_signal: SignalType,
    pub(crate) input_tilt_q15: i16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct History {
    pub(crate) previous_lag: i32,
    pub(crate) correlation_q15: i32,
}

/// Filters the two frames and lookahead into `residual`, then searches the
/// first two frames. The encoder commits the last lag after frame processing.
pub(crate) fn find_pitch_lags(
    input: &[i16],
    residual: &mut [i16],
    settings: Settings,
    history: &mut History,
) -> (Estimate, i32) {
    let frame = frame_length(settings.rate);
    let lookahead = LOOKAHEAD_MS * (settings.rate.hz() as usize / 1000);
    assert_eq!(input.len(), 2 * frame + lookahead);
    assert_eq!(residual.len(), input.len());
    let (mut order, threshold_q16) = match settings.complexity {
        Complexity::Low => (6, fix_const(0.8, 16)),
        Complexity::Medium => (12, fix_const(0.75, 16)),
        Complexity::High => (MAX_LPC_ORDER, fix_const(0.7, 16)),
    };
    if settings.rate == InternalSampleRate::Hz8000 {
        order = order.min(MIN_LPC_ORDER);
    }

    let window_length = frame + 2 * lookahead;
    let mut window = [0; MAX_FRAME_LENGTH + 2 * MAX_LOOKAHEAD];
    let window = &mut window[..window_length];
    let source = &input[input.len() - window_length..];
    apply(
        &mut window[..lookahead],
        &source[..lookahead],
        Slope::Rising,
    );
    window[lookahead..lookahead + frame].copy_from_slice(&source[lookahead..lookahead + frame]);
    apply(
        &mut window[lookahead + frame..],
        &source[lookahead + frame..],
        Slope::Falling,
    );

    let mut correlations = [0; MAX_LPC_ORDER + 1];
    let correlations = &mut correlations[..=order];
    autocorr(window, correlations);
    correlations[0] = smlawb(
        correlations[0],
        correlations[0],
        fix_const(PITCH_WHITE_NOISE_FRACTION, 16),
    );
    let mut reflections = [0; MAX_LPC_ORDER];
    let reflections = &mut reflections[..order];
    let energy = schur(correlations, reflections);
    let prediction_gain_q16 = divide_q(correlations[0], energy.max(1), 16);
    let mut prediction_q24 = [0; MAX_LPC_ORDER];
    k2a(reflections, &mut prediction_q24[..order]);
    let mut prediction = prediction_q24.map(|coefficient| sat16(coefficient >> 12));
    let prediction = &mut prediction[..order];
    expand_q12(prediction, fix_const(0.99, 16));
    ma_prediction(
        input,
        prediction,
        &mut [0; MAX_LPC_ORDER][..order],
        residual,
    );
    residual[..order].fill(0);

    let threshold = smlabb(fix_const(0.45, 15), fix_const(-0.004, 15), order as i32);
    let threshold = smlabb(threshold, fix_const(-0.1, 7), settings.speech_activity_q8);
    let threshold = smlabb(
        threshold,
        fix_const(0.15, 15),
        settings.previous_signal as i32,
    );
    let threshold_q15 = sat16(smlawb(
        threshold,
        fix_const(-0.1, 16),
        i32::from(settings.input_tilt_q15),
    ));
    let result = estimate(
        &residual[..2 * frame],
        *history,
        Search {
            rate: settings.rate,
            complexity: settings.complexity,
            threshold_q16,
            threshold_q15,
            for_ljc: false,
        },
    );
    history.correlation_q15 = result.correlation_q15;
    (result, prediction_gain_q16)
}
