//! Rate selection, shell blocks, least significant bits, and pulse signs.

// Derived from SKP_Silk_encode_pulses.c and SKP_Silk_decode_pulses.c.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{
    define::{
        MAX_NB_SHELL_BLOCKS, MAX_PULSES, N_RATE_LEVELS, SHELL_CODEC_FRAME_LENGTH as BLOCK_LEN,
    },
    params::SignalType,
};
use crate::tables::{entropy::LSB_CDF, pulses::*};

use super::{
    range::{RangeDecoder, RangeEncoder, RangeError},
    shell::{self, Shell},
    signs,
};

const ESCAPE: usize = MAX_PULSES + 1;
const ESCAPE_CDF: &[u16] = &PULSES_PER_BLOCK_CDF[N_RATE_LEVELS - 1];
const MAX_SHIFTS: u32 = i8::BITS - 1;
const MAX_AMPLITUDE: i32 = i8::MIN.unsigned_abs() as i32;

#[derive(Clone, Copy, Default)]
struct BlockHeader {
    total: usize,
    shifts: u32,
}

impl BlockHeader {
    fn symbol(self) -> usize {
        if self.shifts == 0 { self.total } else { ESCAPE }
    }
}

fn fits_frame(blocks: usize, remainder: usize) -> bool {
    blocks <= MAX_NB_SHELL_BLOCKS && remainder == 0
}

pub(crate) fn encode(
    coder: &mut RangeEncoder<'_>,
    pulses: &[i8],
    signal_type: SignalType,
    quant_offset: bool,
) -> Result<usize, RangeError> {
    let (blocks, tail) = pulses.as_chunks::<BLOCK_LEN>();
    if !fits_frame(blocks.len(), tail.len()) {
        return Err(RangeError::CdfOutOfRange);
    }

    let mut headers = [BlockHeader::default(); MAX_NB_SHELL_BLOCKS];
    let mut trees = [Shell::default(); MAX_NB_SHELL_BLOCKS];
    let headers = &mut headers[..blocks.len()];
    let trees = &mut trees[..blocks.len()];
    for ((block, header), tree) in blocks.iter().zip(headers.iter_mut()).zip(trees.iter_mut()) {
        let mut amplitudes = block.map(i8::unsigned_abs);
        loop {
            let shell = Shell::new(&amplitudes);
            if shell.fits() {
                header.total = shell.total();
                *tree = shell;
                break;
            }
            header.shifts += 1;
            amplitudes.iter_mut().for_each(|value| *value >>= 1);
        }
    }

    let signal = signal_type as usize;
    let rate_level = (0..N_RATE_LEVELS - 1)
        .min_by_key(|&level| {
            i32::from(RATE_LEVELS_BITS_Q6[signal][level])
                + headers
                    .iter()
                    .map(|header| i32::from(PULSES_PER_BLOCK_BITS_Q6[level][header.symbol()]))
                    .sum::<i32>()
        })
        .unwrap_or(0);
    coder.encode(rate_level, &RATE_LEVELS_CDF[signal])?;
    for header in headers.iter() {
        coder.encode(header.symbol(), &PULSES_PER_BLOCK_CDF[rate_level])?;
        if header.shifts != 0 {
            for _ in 1..header.shifts {
                coder.encode(ESCAPE, ESCAPE_CDF)?;
            }
            coder.encode(header.total, ESCAPE_CDF)?;
        }
    }
    for tree in trees {
        tree.encode(coder)?;
    }
    for (block, header) in blocks.iter().zip(headers) {
        for &pulse in block {
            let magnitude = usize::from(pulse.unsigned_abs());
            for bit in (0..header.shifts).rev() {
                coder.encode((magnitude >> bit) & 1, &LSB_CDF)?;
            }
        }
    }
    signs::encode(coder, pulses, signal_type, quant_offset, rate_level)?;
    Ok(rate_level)
}

pub(crate) fn decode(
    coder: &mut RangeDecoder<'_>,
    pulses: &mut [i32],
    signal_type: SignalType,
    quant_offset: bool,
) -> Result<usize, RangeError> {
    let (blocks, tail) = pulses.as_chunks_mut::<BLOCK_LEN>();
    if !fits_frame(blocks.len(), tail.len()) {
        return coder.fail(RangeError::CdfOutOfRange);
    }
    let rate_level = coder.decode(
        &RATE_LEVELS_CDF[signal_type as usize],
        RATE_LEVELS_CDF_OFFSET as usize,
    )?;
    let mut headers = [BlockHeader::default(); MAX_NB_SHELL_BLOCKS];
    let headers = &mut headers[..blocks.len()];
    for header in headers.iter_mut() {
        let middle = PULSES_PER_BLOCK_CDF_OFFSET as usize;
        header.total = coder.decode(&PULSES_PER_BLOCK_CDF[rate_level], middle)?;
        while header.total == ESCAPE {
            header.shifts += 1;
            if header.shifts > MAX_SHIFTS {
                return coder.fail(RangeError::DecoderCheckFailed);
            }
            header.total = coder.decode(ESCAPE_CDF, middle)?;
        }
    }
    for (block, header) in blocks.iter_mut().zip(headers.iter()) {
        shell::decode(coder, header.total, block)?;
    }
    for (block, header) in blocks.iter_mut().zip(headers) {
        for pulse in block {
            for _ in 0..header.shifts {
                *pulse = (*pulse << 1) + coder.decode(&LSB_CDF, 1)? as i32;
            }
            if *pulse > MAX_AMPLITUDE {
                return coder.fail(RangeError::DecoderCheckFailed);
            }
        }
    }
    signs::decode(coder, pulses, signal_type, quant_offset, rate_level)?;
    Ok(rate_level)
}
