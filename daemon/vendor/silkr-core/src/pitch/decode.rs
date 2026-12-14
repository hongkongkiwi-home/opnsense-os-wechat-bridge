//! Pitch lag reconstruction from the transmitted lag and contour indices.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::InternalSampleRate;
use crate::codec::define::{MAX_PITCH_LAG_MS, MIN_PITCH_LAG_MS, NB_SUBFR};
use crate::tables::pitch_est::{LAGS_STAGE2, LAGS_STAGE3};

pub(crate) fn decode_pitch(
    lag_index: usize,
    contour_index: usize,
    rate: InternalSampleRate,
) -> Option<[i32; NB_SUBFR]> {
    let rate_khz = rate.hz() as usize / 1000;
    if lag_index > (MAX_PITCH_LAG_MS - MIN_PITCH_LAG_MS) * rate_khz {
        return None;
    }
    let rows: [&[i16]; NB_SUBFR] = if rate == InternalSampleRate::Hz8000 {
        LAGS_STAGE2.each_ref().map(|row| row.as_slice())
    } else {
        LAGS_STAGE3.each_ref().map(|row| row.as_slice())
    };
    if contour_index >= rows[0].len() {
        return None;
    }
    let base = (MIN_PITCH_LAG_MS * rate_khz + lag_index) as i32;
    Some(rows.map(|row| base + i32::from(row[contour_index])))
}
