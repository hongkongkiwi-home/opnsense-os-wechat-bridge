//! Signal-type, quantizer, and rate-dependent excitation sign coding.

// Derived from SKP_Silk_code_signs.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{define::N_RATE_LEVELS, params::SignalType};
use crate::tables::sign::SIGN_CDF;

use super::range::{RangeDecoder, RangeEncoder, RangeError};

fn cdf(signal_type: SignalType, quant_offset: bool, rate_level: usize) -> Option<[u16; 3]> {
    let levels = N_RATE_LEVELS - 1;
    (rate_level < levels).then(|| {
        let index = levels * signal_type.type_offset(quant_offset) + rate_level;
        [0, SIGN_CDF[index], u16::MAX]
    })
}

pub(crate) fn encode(
    coder: &mut RangeEncoder<'_>,
    pulses: &[i8],
    signal_type: SignalType,
    quant_offset: bool,
    rate_level: usize,
) -> Result<(), RangeError> {
    let cdf = cdf(signal_type, quant_offset, rate_level).ok_or(RangeError::CdfOutOfRange)?;
    for &pulse in pulses.iter().filter(|&&pulse| pulse != 0) {
        coder.encode(usize::from(pulse > 0), &cdf)?;
    }
    Ok(())
}

pub(crate) fn decode(
    coder: &mut RangeDecoder<'_>,
    pulses: &mut [i32],
    signal_type: SignalType,
    quant_offset: bool,
    rate_level: usize,
) -> Result<(), RangeError> {
    let Some(cdf) = cdf(signal_type, quant_offset, rate_level) else {
        return coder.fail(RangeError::CdfOutOfRange);
    };
    for pulse in pulses.iter_mut().filter(|pulse| **pulse > 0) {
        if coder.decode(&cdf, 1)? == 0 {
            *pulse = -*pulse;
        }
    }
    Ok(())
}
