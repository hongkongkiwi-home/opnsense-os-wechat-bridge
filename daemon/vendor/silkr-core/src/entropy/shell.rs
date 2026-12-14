//! Binary shell coding for blocks of 16 nonnegative pulse amplitudes.

// Derived from SKP_Silk_shell_coder.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::SHELL_CODEC_FRAME_LENGTH as BLOCK_LEN;
use crate::tables::pulses::{
    MAX_PULSES_TABLE, SHELL_CODE_TABLE_0, SHELL_CODE_TABLE_1, SHELL_CODE_TABLE_2,
    SHELL_CODE_TABLE_3, SHELL_CODE_TABLE_OFFSETS,
};

use super::range::{RangeDecoder, RangeEncoder, RangeError};

const TABLES: [&[u16]; 4] = [
    &SHELL_CODE_TABLE_0,
    &SHELL_CODE_TABLE_1,
    &SHELL_CODE_TABLE_2,
    &SHELL_CODE_TABLE_3,
];

pub(crate) type Amplitudes = [u8; BLOCK_LEN];

#[derive(Clone, Copy, Default)]
pub(crate) struct Shell([u16; 2 * BLOCK_LEN]);

impl Shell {
    pub(crate) fn new(amplitudes: &Amplitudes) -> Self {
        let mut tree = [0; 2 * BLOCK_LEN];
        for (node, &amplitude) in tree[BLOCK_LEN..].iter_mut().zip(amplitudes) {
            *node = u16::from(amplitude);
        }
        for node in (1..BLOCK_LEN).rev() {
            tree[node] = tree[2 * node] + tree[2 * node + 1];
        }
        Self(tree)
    }

    pub(crate) fn total(&self) -> usize {
        usize::from(self.0[1])
    }

    pub(crate) fn fits(&self) -> bool {
        MAX_PULSES_TABLE.iter().enumerate().all(|(level, &max)| {
            let start = BLOCK_LEN >> (level + 1);
            self.0[start..2 * start]
                .iter()
                .all(|&total| i32::from(total) <= max)
        })
    }

    pub(crate) fn encode(&self, coder: &mut RangeEncoder<'_>) -> Result<(), RangeError> {
        self.encode_node(coder, 1, TABLES.len() - 1)
    }

    fn encode_node(
        &self,
        coder: &mut RangeEncoder<'_>,
        node: usize,
        level: usize,
    ) -> Result<(), RangeError> {
        let total = usize::from(self.0[node]);
        if total == 0 {
            return Ok(());
        }
        coder.encode(usize::from(self.0[2 * node]), split_cdf(total, level)?)?;
        if level != 0 {
            self.encode_node(coder, 2 * node, level - 1)?;
            self.encode_node(coder, 2 * node + 1, level - 1)?;
        }
        Ok(())
    }
}

fn split_cdf(total: usize, level: usize) -> Result<&'static [u16], RangeError> {
    if total > MAX_PULSES_TABLE[level] as usize {
        return Err(RangeError::CdfOutOfRange);
    }
    let offset = usize::from(SHELL_CODE_TABLE_OFFSETS[total]);
    Ok(&TABLES[level][offset..offset + total + 2])
}

pub(crate) fn decode(
    coder: &mut RangeDecoder<'_>,
    total: usize,
    pulses: &mut [i32; BLOCK_LEN],
) -> Result<(), RangeError> {
    decode_node(coder, total, pulses, TABLES.len() - 1)
}

fn decode_node(
    coder: &mut RangeDecoder<'_>,
    total: usize,
    pulses: &mut [i32],
    level: usize,
) -> Result<(), RangeError> {
    if total == 0 {
        pulses.fill(0);
        return Ok(());
    }
    let cdf = match split_cdf(total, level) {
        Ok(cdf) => cdf,
        Err(error) => return coder.fail(error),
    };
    let left = coder.decode(cdf, total / 2)?;
    let right = total - left;
    if level == 0 {
        pulses[0] = left as i32;
        pulses[1] = right as i32;
    } else {
        let (first, second) = pulses.split_at_mut(pulses.len() / 2);
        decode_node(coder, left, first, level - 1)?;
        decode_node(coder, right, second, level - 1)?;
    }
    Ok(())
}
