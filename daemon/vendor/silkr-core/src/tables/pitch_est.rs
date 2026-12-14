//! Pitch contour codebooks and search ranges.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::NB_SUBFR;

pub(crate) const STAGE2_CONTOURS: usize = 3;
pub(crate) const STAGE3_LAGS: usize = 5;
pub(crate) const STAGE3_SIZES: [usize; 3] = [16, 24, LAGS_STAGE3[0].len()];
pub(crate) const STAGE3_OFFSETS: [usize; 3] = [
    (STAGE3_SIZES[2] - STAGE3_SIZES[0]) / 2,
    (STAGE3_SIZES[2] - STAGE3_SIZES[1]) / 2,
    0,
];
pub(crate) const STAGE3_RANGES: [[[i16; 2]; NB_SUBFR]; 3] = [
    [[-2, 6], [-1, 5], [-1, 5], [-2, 7]],
    [[-4, 8], [-1, 6], [-1, 6], [-4, 9]],
    [[-9, 12], [-3, 7], [-2, 7], [-7, 13]],
];

pub(crate) static LAGS_STAGE2: [[i16; 11]; NB_SUBFR] = [
    [0, 2, -1, -1, -1, 0, 0, 1, 1, 0, 1],
    [0, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0],
    [0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0],
    [0, -1, 2, 1, 0, 1, 1, 0, 0, -1, -1],
];

pub(crate) const LAGS_STAGE3: [[i16; 34]; NB_SUBFR] = [
    [
        -9, -7, -6, -5, -5, -4, -4, -3, -3, -2, -2, -2, -1, -1, -1, 0, 0, 0, 1, 1, 0, 1, 2, 2, 2,
        3, 3, 4, 4, 5, 6, 5, 6, 8,
    ],
    [
        -3, -2, -2, -2, -1, -1, -1, -1, -1, 0, 0, -1, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 0, 1, 1,
        2, 1, 2, 2, 2, 2, 3,
    ],
    [
        3, 3, 2, 2, 2, 2, 1, 2, 1, 1, 0, 1, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, -1, 0, 0, -1, -1, -1,
        -1, -1, -2, -2, -2,
    ],
    [
        9, 8, 6, 5, 6, 5, 4, 4, 3, 3, 2, 2, 2, 1, 0, 1, 1, 0, 0, 0, -1, -1, -1, -2, -2, -2, -3, -3,
        -4, -4, -5, -5, -6, -7,
    ],
];
