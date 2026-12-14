//! Target bit-rate, SNR, and quantization offset tables
//! (from `SKP_Silk_tables_other.c`).

// Derived from SKP_Silk_tables_other.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

pub(crate) static TARGET_RATE_TABLE_NB: [i32; 8] =
    [0, 8000, 9000, 11000, 13000, 16000, 22000, 100000];

pub(crate) static TARGET_RATE_TABLE_MB: [i32; 8] =
    [0, 10000, 12000, 14000, 17000, 21000, 28000, 100000];

pub(crate) static TARGET_RATE_TABLE_WB: [i32; 8] =
    [0, 11000, 14000, 17000, 21000, 26000, 36000, 100000];

pub(crate) static TARGET_RATE_TABLE_SWB: [i32; 8] =
    [0, 13000, 16000, 19000, 25000, 32000, 46000, 100000];

pub(crate) static SNR_TABLE_Q1: [i32; 8] = [19, 31, 35, 39, 43, 47, 54, 64];

pub(crate) static QUANTIZATION_OFFSETS_Q10: [[i16; 2]; 2] = [[32, 100], [100, 256]];
