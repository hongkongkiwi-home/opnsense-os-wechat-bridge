//! Decoder configuration, synthesis history, and frame controls.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::InternalSampleRate;
use crate::codec::{define::*, params::SignalType};
pub(crate) use crate::lpc::nlsf::NlsfCodebooks;
use crate::tables::filters;

const RESET_PITCH_LAG: i32 = 100;

#[derive(Clone)]
pub(crate) struct DecoderState {
    pub(crate) prev_inv_gain_q16: i32,
    pub(crate) ltp_q16: [i32; LTP_HISTORY_LENGTH],
    pub(crate) lpc_q14: [i32; DEC_LPC_HISTORY_LENGTH],
    pub(crate) excitation_q10: [i32; MAX_FRAME_LENGTH],
    pub(crate) residual_q10: [i32; MAX_FRAME_LENGTH],
    pub(crate) output_history: [i16; LTP_HISTORY_LENGTH],
    pub(crate) previous_lag: i32,
    pub(crate) last_gain_index: i32,
    pub(crate) hp_state: [i32; DEC_HP_ORDER],
    rate: InternalSampleRate,
    pub(crate) previous_nlsf_q15: [i32; MAX_LPC_ORDER],
    pub(crate) first_frame_after_reset: bool,

    pub(crate) vad: bool,

    pub(crate) cng: CngState,
    pub(crate) loss_count: usize,
    pub(crate) previous_signal_type: SignalType,
    pub(crate) plc: PlcState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DecoderControl {
    pub(crate) pitch_lags: [i32; NB_SUBFR],
    pub(crate) gains_q16: [i32; NB_SUBFR],
    pub(crate) seed: i32,
    pub(crate) prediction_q12: [[i16; MAX_LPC_ORDER]; LPC_COEFFICIENT_SETS],
    pub(crate) ltp_q14: [[i16; LTP_ORDER]; NB_SUBFR],
    pub(crate) ltp_scale_q14: i32,
    pub(crate) periodicity_index: usize,
    pub(crate) rate_level_index: usize,
    pub(crate) quant_offset: bool,
    pub(crate) signal_type: SignalType,
    pub(crate) nlsf_interp_q2: usize,
}

#[derive(Clone, Default)]
pub(crate) struct PlcState {
    pub(crate) pitch_lag_q8: i32,
    pub(crate) ltp_q14: [i16; LTP_ORDER],
    pub(crate) previous_lpc_q12: [i16; MAX_LPC_ORDER],
    pub(crate) last_frame_lost: bool,
    pub(crate) rand_seed: i32,
    pub(crate) rand_scale_q14: i16,
    pub(crate) concealed_energy: i32,
    pub(crate) concealed_energy_shift: u32,
    pub(crate) previous_ltp_scale_q14: i16,
    pub(crate) previous_gains_q16: [i32; NB_SUBFR],
    pub(crate) rate: Option<InternalSampleRate>,
}

#[derive(Clone)]
pub(crate) struct CngState {
    pub(crate) excitation_q10: [i32; MAX_FRAME_LENGTH],
    pub(crate) smoothed_nlsf_q15: [i32; MAX_LPC_ORDER],
    pub(crate) synthesis_q14: [i32; MAX_LPC_ORDER],
    pub(crate) smoothed_gain_q16: i32,
    pub(crate) rand_seed: i32,
    pub(crate) rate: Option<InternalSampleRate>,
}

impl Default for DecoderState {
    fn default() -> Self {
        let mut state = Self {
            prev_inv_gain_q16: 1 << 16,
            ltp_q16: [0; LTP_HISTORY_LENGTH],
            lpc_q14: [0; DEC_LPC_HISTORY_LENGTH],
            excitation_q10: [0; MAX_FRAME_LENGTH],
            residual_q10: [0; MAX_FRAME_LENGTH],
            output_history: [0; LTP_HISTORY_LENGTH],
            previous_lag: RESET_PITCH_LAG,
            last_gain_index: 1,
            hp_state: [0; DEC_HP_ORDER],
            rate: InternalSampleRate::Hz24000,
            previous_nlsf_q15: [0; MAX_LPC_ORDER],
            first_frame_after_reset: true,
            vad: false,
            cng: CngState {
                excitation_q10: [0; MAX_FRAME_LENGTH],
                smoothed_nlsf_q15: [0; MAX_LPC_ORDER],
                synthesis_q14: [0; MAX_LPC_ORDER],
                smoothed_gain_q16: 0,
                rand_seed: 0,
                rate: None,
            },
            loss_count: 0,
            previous_signal_type: SignalType::Voiced,
            plc: PlcState::default(),
        };
        let order = state.lpc_order();
        state.cng.reset(order);
        let frame = state.frame_length();
        state.plc.reset(frame);
        state
    }
}

impl DecoderState {
    pub(crate) fn set_sample_rate(&mut self, rate: InternalSampleRate) {
        if self.rate != rate {
            self.rate = rate;
            self.lpc_q14[..MAX_LPC_ORDER].fill(0);
            self.output_history[..MAX_FRAME_LENGTH].fill(0);
            self.previous_nlsf_q15.fill(0);
            self.previous_lag = RESET_PITCH_LAG;
            self.last_gain_index = 1;
            self.previous_signal_type = SignalType::Voiced;
            self.first_frame_after_reset = true;
        }
    }

    pub(crate) fn rate(&self) -> InternalSampleRate {
        self.rate
    }

    pub(crate) fn rate_khz(&self) -> usize {
        self.rate.hz() as usize / 1000
    }

    pub(crate) fn frame_length(&self) -> usize {
        frame_length(self.rate)
    }

    pub(crate) fn subframe_length(&self) -> usize {
        self.frame_length() / NB_SUBFR
    }

    pub(crate) fn lpc_order(&self) -> usize {
        lpc_order(self.rate)
    }

    pub(crate) fn nlsf_codebooks(&self) -> NlsfCodebooks {
        NlsfCodebooks::for_rate(self.rate)
    }

    pub(crate) fn high_pass_coefficients(
        &self,
    ) -> (
        &'static [i16; DEC_HP_ORDER],
        &'static [i16; DEC_HP_ORDER + 1],
    ) {
        match self.rate {
            InternalSampleRate::Hz8000 => (&filters::DEC_A_HP_8, &filters::DEC_B_HP_8),
            InternalSampleRate::Hz12000 => (&filters::DEC_A_HP_12, &filters::DEC_B_HP_12),
            InternalSampleRate::Hz16000 => (&filters::DEC_A_HP_16, &filters::DEC_B_HP_16),
            InternalSampleRate::Hz24000 => (&filters::DEC_A_HP_24, &filters::DEC_B_HP_24),
        }
    }
}
