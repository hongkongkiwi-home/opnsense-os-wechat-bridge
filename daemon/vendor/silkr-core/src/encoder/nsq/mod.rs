//! Noise shaping quantization for the fixed-point encoder.

mod del_dec;
mod del_dec_search;
mod standard;
mod state;

pub(crate) use state::{FrameControl, NsqState};

use crate::{codec::define::LTP_ORDER, dsp::filter::prediction_tap_sum};

fn short_term_prediction(history_q14: &[i32], coefficients_q12: &[i16]) -> i32 {
    let start = history_q14.len() - coefficients_q12.len();
    prediction_tap_sum(&history_q14[start..], coefficients_q12)
}

fn long_term_prediction(
    history_q16: &[i32],
    write: usize,
    lag: usize,
    coefficients_q14: &[i16; LTP_ORDER],
) -> i32 {
    let end = write - lag + LTP_ORDER / 2 + 1;
    prediction_tap_sum(&history_q16[end - LTP_ORDER..end], coefficients_q14)
}
