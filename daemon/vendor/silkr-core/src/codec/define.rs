//! Shared limits from `SKP_Silk_define.h` used by the Rust codec.

// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

pub(crate) use crate::options::{FRAME_DURATION_MS, InternalSampleRate, samples_per_frame};

pub const MAX_FRAMES_PER_PACKET: usize = 5;
pub const MAX_PACKET_BYTES: usize = 1024;

pub(crate) const MAX_FRAME_LENGTH: usize = frame_length(InternalSampleRate::Hz24000);
pub(crate) const UNITY_Q16: i32 = 1 << 16;
pub(crate) const NB_SUBFR: usize = 4;
pub(crate) const LTP_ORDER: usize = 5;
pub(crate) const MIN_LPC_ORDER: usize = 10;
pub(crate) const MAX_LPC_ORDER: usize = 16;
pub(crate) const MAX_SUBFRAME_LENGTH: usize = MAX_FRAME_LENGTH / NB_SUBFR;
pub(crate) const LTP_HISTORY_LENGTH: usize = 2 * MAX_FRAME_LENGTH;
pub(crate) const DEC_LPC_HISTORY_LENGTH: usize = MAX_SUBFRAME_LENGTH + MAX_LPC_ORDER;
pub(crate) const DEC_HP_ORDER: usize = 2;
pub(crate) const LPC_COEFFICIENT_SETS: usize = 2;
pub(crate) const SIGNAL_TYPE_COUNT: usize = 2;
pub(crate) const MAX_LBRR_DELAY: usize = 2;
pub(crate) const MAX_DEL_DEC_STATES: usize = 4;
pub(crate) const NO_LBRR_THRESHOLD: usize = 10;
pub(crate) const BWE_AFTER_LOSS_Q16: i32 = 63570;
pub(crate) const PLC_NOISE_LENGTH: usize = 128;
pub(crate) const PLC_ATTENUATION_STEPS: usize = 2;
pub(crate) const CNG_BUF_MASK_MAX: usize = 255;
pub(crate) const MIN_PITCH_LAG_MS: usize = 2;
pub(crate) const MAX_PITCH_LAG_MS: usize = 18;
pub(crate) const PITCH_WHITE_NOISE_FRACTION: f64 = 0.001;
pub(crate) const NLSF_MSVQ_MAX_CB_STAGES: usize = 10;
pub(crate) const SHELL_CODEC_FRAME_LENGTH: usize = 16;
pub(crate) const MAX_NB_SHELL_BLOCKS: usize = MAX_FRAME_LENGTH / SHELL_CODEC_FRAME_LENGTH;
pub(crate) const N_RATE_LEVELS: usize = 10;
pub(crate) const MAX_PULSES: usize = 18;

pub(crate) const fn frame_length(rate: InternalSampleRate) -> usize {
    samples_per_frame(rate.hz())
}

pub(crate) const fn lpc_order(rate: InternalSampleRate) -> usize {
    match rate {
        InternalSampleRate::Hz8000 => MIN_LPC_ORDER,
        _ => MAX_LPC_ORDER,
    }
}
