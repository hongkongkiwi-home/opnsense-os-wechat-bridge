//! High-pass and bandwidth-transition filter coefficient tables
//! (from `SKP_Silk_tables_other.c`).

// Derived from SKP_Silk_tables_other.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

pub(crate) static SWB_DETECT_B_HP_Q13: [[i16; 3]; 3] =
    [[575, -948, 575], [575, -221, 575], [575, 104, 575]];

pub(crate) static SWB_DETECT_A_HP_Q13: [[i16; 2]; 3] =
    [[14613, 6868], [12883, 7337], [11586, 7911]];

pub(crate) static DEC_A_HP_24: [i16; 2] = [-16220, 8030];

pub(crate) static DEC_B_HP_24: [i16; 3] = [8000, -16000, 8000];

pub(crate) static DEC_A_HP_16: [i16; 2] = [-16127, 7940];

pub(crate) static DEC_B_HP_16: [i16; 3] = [8000, -16000, 8000];

pub(crate) static DEC_A_HP_12: [i16; 2] = [-16043, 7859];

pub(crate) static DEC_B_HP_12: [i16; 3] = [8000, -16000, 8000];

pub(crate) static DEC_A_HP_8: [i16; 2] = [-15885, 7710];

pub(crate) static DEC_B_HP_8: [i16; 3] = [8000, -16000, 8000];

pub(crate) static TRANSITION_LP_B_Q28: [[i32; 3]; 5] = [
    [250767114, 501534038, 250767114],
    [209867381, 419732057, 209867381],
    [170987846, 341967853, 170987846],
    [131531482, 263046905, 131531482],
    [89306658, 178584282, 89306658],
];

pub(crate) static TRANSITION_LP_A_Q28: [[i32; 2]; 5] = [
    [506393414, 239854379],
    [411067935, 169683996],
    [306733530, 116694253],
    [185807084, 77959395],
    [35497197, 57401098],
];
