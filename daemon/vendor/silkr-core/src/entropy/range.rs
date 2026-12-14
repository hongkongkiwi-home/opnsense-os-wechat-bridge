//! SILK's Q32 base and Q16 interval arithmetic.

// Derived from SKP_Silk_range_coder.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::MAX_PACKET_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub(crate) enum RangeError {
    WriteBeyondBuffer = -1,
    CdfOutOfRange = -2,
    NormalizationFailed = -3,
    ZeroIntervalWidth = -4,
    DecoderCheckFailed = -5,
    ReadBeyondBuffer = -6,
    IllegalSamplingRate = -7,
    PayloadTooLong = -8,
}

#[derive(Clone, Copy)]
struct Interval {
    base: u32,
    width: u32,
    bytes: usize,
}

impl Interval {
    const fn new(base: u32) -> Self {
        Self {
            base,
            width: u16::MAX as u32,
            bytes: 0,
        }
    }

    fn bits(self) -> usize {
        self.bytes * 8 + (self.width - 1).leading_zeros() as usize - 14
    }

    fn normalize(&mut self, width_q32: u32) -> usize {
        let bytes = (width_q32.leading_zeros() / 8).min(2);
        self.width = width_q32 >> (16 - bytes * 8);
        bytes as usize
    }
}

pub(crate) struct RangeEncoder<'a> {
    buffer: &'a mut [u8],
    interval: Interval,
    error: Option<RangeError>,
}

impl<'a> RangeEncoder<'a> {
    pub(crate) fn new(buffer: &'a mut [u8]) -> Self {
        let capacity = buffer.len().min(MAX_PACKET_BYTES);
        Self {
            buffer: &mut buffer[..capacity],
            interval: Interval::new(0),
            error: None,
        }
    }

    pub(crate) fn encode(&mut self, symbol: usize, cdf: &[u16]) -> Result<(), RangeError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let result = self.encode_symbol(symbol, cdf);
        self.error = result.err();
        result
    }

    /// Predict the finalized length without writing bytes or propagating a carry.
    pub(super) fn byte_length_after(
        &self,
        symbol: usize,
        cdf: &[u16],
    ) -> Result<usize, RangeError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let (next, _) = self.next_interval(symbol, cdf)?;
        Ok(next.bits().div_ceil(8))
    }

    fn next_interval(&self, symbol: usize, cdf: &[u16]) -> Result<(Interval, bool), RangeError> {
        let Some(&[low, high, ..]) = cdf.get(symbol..) else {
            return Err(RangeError::CdfOutOfRange);
        };
        let width = match high.checked_sub(low) {
            None => return Err(RangeError::CdfOutOfRange),
            Some(0) => return Err(RangeError::ZeroIntervalWidth),
            Some(width) => u32::from(width),
        };
        let mut next = self.interval;
        let (base, carry) = next.base.overflowing_add(next.width * u32::from(low));
        next.base = base;
        next.bytes += next.normalize(next.width * width);
        Ok((next, carry))
    }

    fn encode_symbol(&mut self, symbol: usize, cdf: &[u16]) -> Result<(), RangeError> {
        let (mut next, carry) = self.next_interval(symbol, cdf)?;
        if carry {
            self.propagate_carry()?;
        }
        for index in self.interval.bytes..next.bytes {
            let byte = self
                .buffer
                .get_mut(index)
                .ok_or(RangeError::WriteBeyondBuffer)?;
            *byte = (next.base >> 24) as u8;
            next.base <<= 8;
        }
        self.interval = next;
        Ok(())
    }

    fn propagate_carry(&mut self) -> Result<(), RangeError> {
        for byte in self.buffer[..self.interval.bytes].iter_mut().rev() {
            *byte = byte.wrapping_add(1);
            if *byte != 0 {
                return Ok(());
            }
        }
        Err(RangeError::WriteBeyondBuffer)
    }

    pub(crate) fn bit_length(&self) -> Result<usize, RangeError> {
        self.error.map_or_else(|| Ok(self.interval.bits()), Err)
    }

    /// Writes the final one or two bytes and returns the arithmetic payload size.
    pub(crate) fn finish(mut self) -> Result<usize, RangeError> {
        let bits = self.bit_length()?;
        let bytes = bits.div_ceil(8);
        if bytes > self.buffer.len() {
            return Err(RangeError::WriteBeyondBuffer);
        }
        let index = self.interval.bytes;
        let tail_bits = bits - index * 8;
        let mut base_q24 = (self.interval.base >> 8) + (0x80_0000 >> (tail_bits - 1));
        base_q24 &= u32::MAX << (24 - tail_bits);
        if base_q24 & 0x100_0000 != 0 {
            self.propagate_carry()?;
        }
        self.buffer[index] = (base_q24 >> 16) as u8;
        if tail_bits > 8 {
            self.buffer[index + 1] = (base_q24 >> 8) as u8;
        }
        if bits % 8 != 0 {
            self.buffer[bytes - 1] |= u8::MAX >> (bits % 8);
        }
        Ok(bytes)
    }
}

pub(crate) struct RangeDecoder<'a> {
    payload: &'a [u8],
    interval: Interval,
    error: Option<RangeError>,
}

impl<'a> RangeDecoder<'a> {
    pub(crate) fn new(payload: &'a [u8]) -> Result<Self, RangeError> {
        if payload.len() > MAX_PACKET_BYTES {
            return Err(RangeError::PayloadTooLong);
        }
        let base = u32::from_be_bytes(core::array::from_fn(|i| {
            payload.get(i).copied().unwrap_or(0)
        }));
        Ok(Self {
            payload,
            interval: Interval::new(base),
            error: None,
        })
    }

    pub(crate) fn decode(&mut self, cdf: &[u16], middle: usize) -> Result<usize, RangeError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let result = self.decode_symbol(cdf, middle);
        self.error = result.err();
        result
    }

    fn decode_symbol(&mut self, cdf: &[u16], middle: usize) -> Result<usize, RangeError> {
        let mut next = self.interval;
        let bound = |entry: u16| next.width * u32::from(entry);
        let initial = *cdf.get(middle).ok_or(RangeError::CdfOutOfRange)?;
        let symbol = if bound(initial) > next.base {
            cdf[..middle]
                .iter()
                .rposition(|&entry| bound(entry) <= next.base)
        } else {
            cdf[middle + 1..]
                .iter()
                .position(|&entry| bound(entry) > next.base)
                .map(|offset| middle + offset)
        }
        .ok_or(RangeError::CdfOutOfRange)?;

        let low = bound(cdf[symbol]);
        let width = bound(cdf[symbol + 1]) - low;
        next.base -= low;
        let bytes = next.normalize(width);
        if bytes != 0 && next.base >> (32 - bytes * 8) != 0 {
            return Err(RangeError::NormalizationFailed);
        }
        for _ in 0..bytes {
            next.base <<= 8;
            if next.bytes < self.payload.len() {
                // The SDK accounts for four bytes of zero-padded lookahead.
                next.base |= u32::from(self.payload.get(next.bytes + 4).copied().unwrap_or(0));
                next.bytes += 1;
            }
        }
        if next.width == 0 {
            return Err(RangeError::ZeroIntervalWidth);
        }
        self.interval = next;
        Ok(symbol)
    }

    pub(crate) fn fail<T>(&mut self, error: RangeError) -> Result<T, RangeError> {
        Err(*self.error.get_or_insert(error))
    }

    pub(crate) fn bit_length(&self) -> Result<usize, RangeError> {
        self.error.map_or_else(|| Ok(self.interval.bits()), Err)
    }

    pub(crate) fn bytes_left(&mut self) -> Result<usize, RangeError> {
        match self
            .payload
            .len()
            .checked_sub(self.bit_length()?.div_ceil(8))
        {
            Some(left) => Ok(left),
            None => self.fail(RangeError::ReadBeyondBuffer),
        }
    }

    pub(crate) fn check_padding(&mut self) -> Result<(), RangeError> {
        let bits = self.bit_length()?;
        let bytes = bits.div_ceil(8);
        let mask = if bits % 8 == 0 {
            0
        } else {
            u8::MAX >> (bits % 8)
        };
        match self.payload.get(bytes - 1) {
            Some(byte) if byte & mask == mask => Ok(()),
            _ => self.fail(RangeError::DecoderCheckFailed),
        }
    }
}
