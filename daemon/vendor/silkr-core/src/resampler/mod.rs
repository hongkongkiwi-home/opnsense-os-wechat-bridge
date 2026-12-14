//! Stateful fixed-point resampling for SILK PCM.

pub(crate) mod down;
mod filters;
mod rom;
mod state;
mod up;

use crate::fixed::{smulwb, smulww};
use state::{Core, Delays, MAX_BATCH, RateShift};

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ResampleError {
    InvalidRate,
    InvalidBatch,
    LengthOverflow,
    OutputTooSmall,
}

#[derive(Clone)]
pub(crate) struct Resampler {
    core: Core,
    outer: Option<Outer>,
    delays: Delays,
}

impl Resampler {
    pub(crate) fn new(input_rate: i32, output_rate: i32) -> Result<Self, ResampleError> {
        if !(8_000..=192_000).contains(&input_rate) || !(8_000..=192_000).contains(&output_rate) {
            return Err(ResampleError::InvalidRate);
        }
        let pre = RateShift::from_rate(input_rate);
        let post = RateShift::from_rate(output_rate);
        let outer = if pre == RateShift::None && post == RateShift::None {
            None
        } else {
            let mut ratio_q16 = ((output_rate << 13) / input_rate) << 3;
            while smulww(ratio_q16, input_rate) < output_rate {
                ratio_q16 += 1;
            }
            Some(Outer {
                pre,
                post,
                ratio_q16,
                batch_size: (input_rate / 100) as usize,
            })
        };
        Ok(Self {
            core: Core::new(input_rate >> pre.bits(), output_rate >> post.bits()),
            outer,
            delays: Delays::default(),
        })
    }

    /// Returns the output span required by one call with the given input length.
    pub(crate) fn output_len(&self, input_len: usize) -> Result<usize, ResampleError> {
        match &self.outer {
            Some(outer) => outer.output_len(&self.core, input_len),
            None => self
                .core
                .output_len(input_len)
                .ok_or(ResampleError::LengthOverflow),
        }
    }

    /// Resamples one chunk, preserving filter delays between calls.
    ///
    /// The SDK restarts the fractional phase at each batch boundary. The caller
    /// chooses chunk boundaries, normally full 10 or 20 ms PCM blocks.
    pub(crate) fn process(
        &mut self,
        input: &[i16],
        output: &mut [i16],
    ) -> Result<usize, ResampleError> {
        let len = self.output_len(input.len())?;
        let output = output.get_mut(..len).ok_or(ResampleError::OutputTooSmall)?;
        match &self.outer {
            Some(outer) => outer.process(&self.core, &mut self.delays, output, input),
            None => self.core.process(&mut self.delays.core, output, input),
        }
        Ok(len)
    }
}

#[derive(Clone)]
struct Outer {
    pre: RateShift,
    post: RateShift,
    ratio_q16: i32,
    batch_size: usize,
}

struct Batch {
    stride: usize,
    core_output: usize,
    output: usize,
}

impl Batch {
    fn span(&self) -> usize {
        self.stride.max(self.output)
    }
}

impl Outer {
    fn batch(&self, core: &Core, input_len: usize) -> Result<Batch, ResampleError> {
        let stride = smulwb(self.ratio_q16, input_len as i32) as usize;
        let core_input = input_len >> self.pre.bits();
        let core_output = core
            .output_len(core_input)
            .ok_or(ResampleError::LengthOverflow)?;
        let post_input = stride >> self.post.bits();
        let output = if self.post == RateShift::None {
            core_output
        } else {
            if !(post_input..=MAX_BATCH).contains(&core_output) {
                return Err(ResampleError::InvalidBatch);
            }
            post_input << self.post.bits()
        };
        Ok(Batch {
            stride,
            core_output,
            output,
        })
    }

    fn output_len(&self, core: &Core, input_len: usize) -> Result<usize, ResampleError> {
        let full_count = input_len / self.batch_size;
        let tail_len = input_len % self.batch_size;
        let tail = self.batch(core, tail_len)?.span();
        if full_count == 0 {
            return Ok(tail);
        }
        let full = self.batch(core, self.batch_size)?;
        (full_count - 1)
            .checked_mul(full.stride)
            .and_then(|offset| offset.checked_add(full.span().max(full.stride.checked_add(tail)?)))
            .ok_or(ResampleError::LengthOverflow)
    }

    fn process(&self, core: &Core, state: &mut Delays, output: &mut [i16], input: &[i16]) {
        let mut pre_buffer = [0; MAX_BATCH];
        let mut post_buffer = [0; MAX_BATCH];
        let mut offset = 0;
        for chunk in input.chunks(self.batch_size) {
            let Ok(batch) = self.batch(core, chunk.len()) else {
                return;
            };
            let pre_len = chunk.len() >> self.pre.bits();
            let pre = &mut pre_buffer[..pre_len];
            let input = match self.pre {
                RateShift::None => chunk,
                RateShift::Twice => {
                    down::down2(&mut state.pre, pre, chunk);
                    pre
                }
                RateShift::FourTimes => {
                    down::down4(&mut state.pre, pre, chunk);
                    pre
                }
            };
            let output = &mut output[offset..offset + batch.output];
            match self.post {
                RateShift::None => core.process(&mut state.core, output, input),
                post => {
                    let intermediate = &mut post_buffer[..batch.core_output];
                    core.process(&mut state.core, intermediate, input);
                    let input = &intermediate[..batch.stride >> post.bits()];
                    match post {
                        RateShift::Twice => up::up2(&mut state.post, output, input),
                        RateShift::FourTimes => up::up4(&mut state.post, output, input),
                        RateShift::None => unreachable!(),
                    }
                }
            }
            offset += batch.stride;
        }
    }
}
