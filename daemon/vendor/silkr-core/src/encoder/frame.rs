//! Analysis, quantizer controls, and history updates for one 20 ms frame.

// Derived from SKP_Silk_encode_frame_FIX.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{
    define::{MAX_FRAME_LENGTH, NB_SUBFR, frame_length, lpc_order},
    params::{EncodeParameters, SignalType, VoicedParameters},
};
use crate::fixed::fix_const;
use crate::pitch::encode::{self, Estimate};

use super::{
    control::EncoderControl,
    nsq::{FrameControl, NsqState},
    prediction::{coefs, gains},
    shaping::{self, AnalysisInput, Pitch},
    state::EncoderState,
    vad::VadOutput,
};

const DTX_ACTIVITY_Q8: i32 = fix_const(0.1_f32 as f64, 8);
const SILENT_FRAMES_BEFORE_DTX: usize = 5;
const MAX_CONSECUTIVE_DTX: usize = 20;

pub(super) struct Analysis {
    pitch: Estimate,
    pub(super) activity_q8: i32,
    weighted: [i16; MAX_FRAME_LENGTH],
    shape: shaping::Parameters,
    prediction: coefs::Prediction,
    gains: gains::Gains,
    lags: [usize; NB_SUBFR],
}

impl EncoderState {
    pub(super) fn analyze_frame(
        &mut self,
        input: &[i16],
        control: &EncoderControl,
        conditional: bool,
    ) -> Analysis {
        let frame = frame_length(control.rate);
        let khz = control.rate.hz() as usize / 1000;
        let lookahead = shaping::LOOKAHEAD_MS * khz;
        let VadOutput {
            speech_activity_q8,
            quality_q15,
            tilt_q15,
            ..
        } = self.vad.analyze(input);
        let mut filtered = [0; MAX_FRAME_LENGTH];
        let voiced_lag =
            (self.previous_signal == SignalType::Voiced).then_some(self.pitch.previous_lag as i16);
        self.hp.filter(
            input,
            &mut filtered[..frame],
            control.rate,
            voiced_lag,
            speech_activity_q8,
            quality_q15[0],
        );
        self.bandwidth.lp.filter(
            &filtered[..frame],
            &mut self.signal.0[frame + lookahead..2 * frame + lookahead],
        );

        let mut residual = [0; 2 * MAX_FRAME_LENGTH + encode::MAX_LOOKAHEAD];
        let pitch_end = 2 * frame + encode::LOOKAHEAD_MS * khz;
        let (pitch, prediction_gain_q16) = encode::find_pitch_lags(
            &self.signal.0[..pitch_end],
            &mut residual[..pitch_end],
            encode::Settings {
                rate: control.rate,
                complexity: control.options.complexity,
                speech_activity_q8,
                previous_signal: self.previous_signal,
                input_tilt_q15: tilt_q15 as i16,
            },
            &mut self.pitch,
        );
        let pitch_control = Pitch {
            signal: pitch.signal,
            lags: pitch.pitch_out,
        };
        let shape_lookahead = control.shaping.lookahead();
        let shape = self.shaping.analyze(
            &self.signal.0[frame - shape_lookahead..2 * frame + shape_lookahead],
            &residual[frame..2 * frame],
            control.shaping,
            &AnalysisInput {
                snr_db_q7: control.snr_db_q7,
                buffered_ms: self.buffered_ms,
                fec_snr_comp_q8: control.fec_snr_comp_q8,
                speech_activity_q8,
                ltp_correlation_q15: pitch.correlation_q15,
                prediction_gain_q16,
                quality_q15: [quality_q15[0], quality_q15[1]],
                tilt_q15,
                pitch: pitch_control,
            },
        );
        let mut weighted = [0; MAX_FRAME_LENGTH];
        self.prefilter.filter(
            &self.signal.0[frame..2 * frame],
            &mut weighted[..frame],
            control.shaping,
            pitch_control,
            &shape,
        );
        let lags = pitch.pitch_out.map(|lag| lag as usize);
        let prediction = coefs::find_pred_coefs(
            &self.signal.0[..2 * frame],
            &residual[..2 * frame],
            (pitch.signal == SignalType::Voiced).then_some(lags),
            shape.gains_q16,
            coefs::Settings {
                rate: control.rate,
                complexity: control.options.complexity,
                first_frame_after_reset: self.first_frame,
                conditional,
                packet_loss: usize::from(control.options.packet_loss_percentage.percent()),
                packet_size_ms: control.packet_ms,
                speech_activity_q8,
                sparseness_q8: shape.sparseness_q8,
            },
            &mut self.prediction,
        );
        let gains = gains::process(
            shape.gains_q16,
            prediction.energies,
            frame / NB_SUBFR,
            &mut self.gain_index,
            shape.quant_offset,
            gains::Settings {
                signal: pitch.signal,
                coding_gain_q7: prediction.coding_gain_q7,
                current_snr_q7: shape.current_snr_db_q7,
                input_tilt_q15: tilt_q15,
                speech_activity_q8,
                input_quality_q14: shape.input_quality_q14,
                coding_quality_q14: shape.coding_quality_q14,
                delayed_decision_states: control.delayed_decision_states as i32,
                conditional,
            },
        );

        self.signal.0.copy_within(frame..2 * frame + lookahead, 0);
        self.previous_signal = pitch.signal;
        self.pitch.previous_lag = pitch.pitch_out[NB_SUBFR - 1];
        self.first_frame = false;
        self.detection.record_activity(speech_activity_q8);
        Analysis {
            pitch,
            activity_q8: speech_activity_q8,
            weighted,
            shape,
            prediction,
            gains,
            lags,
        }
    }

    pub(super) fn update_dtx(&mut self, activity_q8: i32) {
        self.voice_active = activity_q8 >= DTX_ACTIVITY_Q8;
        if self.voice_active {
            self.silent_frames = 0;
            self.in_dtx = false;
        } else {
            self.silent_frames += 1;
            if self.silent_frames > SILENT_FRAMES_BEFORE_DTX + MAX_CONSECUTIVE_DTX {
                self.silent_frames = SILENT_FRAMES_BEFORE_DTX;
                self.in_dtx = false;
            } else if self.silent_frames > SILENT_FRAMES_BEFORE_DTX {
                self.in_dtx = true;
            }
        }
    }
}

impl Analysis {
    pub(super) fn parameters(&self, seed: usize, vad: bool) -> EncodeParameters {
        EncodeParameters {
            seed,
            vad,
            quant_offset: self.gains.quant_offset,
            gain_indices: self.gains.indices,
            nlsf_indices: self.prediction.nlsf_indices,
            nlsf_interp_q2: self.prediction.interpolation_q2,
            voiced: self.prediction.voiced.map(|voiced| VoicedParameters {
                lag_index: self.pitch.lag_index,
                contour_index: self.pitch.contour_index,
                periodicity_index: voiced.periodicity_index,
                ltp_indices: voiced.ltp_indices,
                ltp_scale_index: voiced.scale_index,
            }),
        }
    }

    pub(super) fn quantizer(&self, control: &EncoderControl, seed: usize) -> FrameControl<'_> {
        FrameControl {
            signal: self.pitch.signal,
            seed: seed as i32,
            quant_offset: self.gains.quant_offset,
            nlsf_interp_q2: self.prediction.interpolation_q2,
            pitch_lags: self.lags,
            prediction_order: lpc_order(control.rate),
            shaping_order: control.shaping.order,
            prediction_q12: &self.prediction.lpc_q12,
            ltp_q14: &self.prediction.ltp_q14,
            ar_q13: &self.shape.synthesis_ar_q13,
            harmonic_gain_q14: &self.shape.harmonic_shape_gain_q14,
            tilt_q14: &self.shape.tilt_q14,
            lf_shaping_q14: &self.shape.lf_shaping_q14,
            gains_q16: &self.gains.values_q16,
            lambda_q10: self.gains.lambda_q10,
            ltp_scale_q14: self
                .prediction
                .voiced
                .map_or(0, |voiced| i32::from(voiced.scale_q14)),
        }
    }

    pub(super) fn quantize(
        &self,
        state: &mut NsqState,
        control: &EncoderControl,
        quantizer: FrameControl<'_>,
        pulses: &mut [i8],
    ) -> usize {
        let weighted = &self.weighted[..pulses.len()];
        if control.delayed_decision_states > 1 || control.shaping.warping_q16 > 0 {
            state.nsq_del_dec(
                weighted,
                pulses,
                &quantizer,
                control.delayed_decision_states,
                control.shaping.warping_q16,
            ) as usize
        } else {
            state.nsq(weighted, pulses, &quantizer);
            quantizer.seed as usize
        }
    }
}
