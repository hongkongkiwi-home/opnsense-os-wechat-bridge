//! Arithmetic-coding CDF and offset tables for frame parameters
//! (from `SKP_Silk_tables_other.c`).

// Derived from SKP_Silk_tables_other.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

pub(crate) static LSB_CDF: [u16; 3] = [0, 40000, 65535];

pub(crate) static LTP_SCALE_CDF: [u16; 4] = [0, 32000, 48000, 65535];

pub(crate) const LTP_SCALE_OFFSET: i32 = 2;

pub(crate) static VAD_FLAG_CDF: [u16; 3] = [0, 22000, 65535];

pub(crate) const VAD_FLAG_OFFSET: i32 = 1;

pub(crate) static SAMPLING_RATES_KHZ: [i32; 4] = [8, 12, 16, 24];

pub(crate) static SAMPLING_RATES_CDF: [u16; 5] = [0, 16000, 32000, 48000, 65535];

pub(crate) const SAMPLING_RATES_OFFSET: i32 = 2;

pub(crate) static NLSF_INTERPOLATION_FACTOR_CDF: [u16; 6] = [0, 3706, 8703, 19226, 30926, 65535];

pub(crate) const NLSF_INTERPOLATION_FACTOR_OFFSET: i32 = 4;

pub(crate) static FRAME_TERMINATION_CDF: [u16; 5] = [0, 20000, 45000, 56000, 65535];

pub(crate) const FRAME_TERMINATION_OFFSET: i32 = 2;

pub(crate) static SEED_CDF: [u16; 5] = [0, 16384, 32768, 49152, 65535];

pub(crate) const SEED_OFFSET: i32 = 2;
