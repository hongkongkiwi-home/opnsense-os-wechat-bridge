// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{down, rom, up};
use crate::fixed::smulww;

pub(super) const MAX_BATCH: usize = 480;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum RateShift {
    None,
    Twice,
    FourTimes,
}

impl RateShift {
    pub(super) fn from_rate(rate: i32) -> Self {
        match rate {
            0..=48_000 => Self::None,
            48_001..=96_000 => Self::Twice,
            _ => Self::FourTimes,
        }
    }

    pub(super) const fn bits(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Twice => 1,
            Self::FourTimes => 2,
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Delays {
    pub(super) core: CoreDelays,
    pub(super) pre: [i32; 2],
    pub(super) post: [i32; 2],
}

#[derive(Clone, Default)]
pub(super) struct CoreDelays {
    iir: [i32; 6],
    fractional: [i16; up::FRACTIONAL_ORDER],
    fir: down::FirDelays,
}

#[derive(Clone, Copy)]
enum Kernel {
    Copy,
    Up2Hq,
    DownFir(down::Fir),
    IirFir(up::Iir),
}

impl Kernel {
    fn select(input: i32, output: i32) -> Self {
        let default = Self::IirFir(if input > 24_000 {
            up::Iir::Up2
        } else {
            up::Iir::Up2Hq
        });
        if output >= input {
            return if output == input {
                Self::Copy
            } else if output == input * 2 {
                Self::Up2Hq
            } else {
                default
            };
        }

        fn fir(coefficients: &'static [i16], prehalve: bool) -> Kernel {
            Kernel::DownFir(down::Fir {
                coefficients,
                prehalve,
            })
        }

        let divisor = gcd(input, output);
        match (output / divisor, input / divisor) {
            (3, 4) => fir(&rom::DOWN_3_4, false),
            (2, 3) => fir(&rom::DOWN_2_3, false),
            (1, 2) => fir(&rom::DOWN_1_2, false),
            (3, 8) => fir(&rom::DOWN_3_8, false),
            (1, 3) => fir(&rom::DOWN_1_3, false),
            (1, 4) => fir(&rom::DOWN_1_2, true),
            (1, 6) => fir(&rom::DOWN_1_3, true),
            // These SDK ratios are reduced to a common divisor of one.
            (80, 441) => Self::IirFir(up::Iir::Arma4(&rom::ARMA_80_441)),
            (40, 147) => Self::IirFir(up::Iir::Arma4(&rom::ARMA_120_441)),
            (160, 441) => Self::IirFir(up::Iir::Arma4(&rom::ARMA_160_441)),
            (80, 147) => Self::IirFir(up::Iir::Arma4(&rom::ARMA_240_441)),
            (320, 441) => Self::IirFir(up::Iir::Arma4(&rom::ARMA_320_441)),
            _ => default,
        }
    }
}

#[derive(Clone)]
pub(super) struct Core {
    kernel: Kernel,
    batch_size: usize,
    step_q16: usize,
}

impl Core {
    pub(super) fn new(input: i32, output: i32) -> Self {
        let kernel = Kernel::select(input, output);
        let (up_shift, down_shift) = match kernel {
            Kernel::IirFir(iir) => (iir.input_shift(), 0),
            Kernel::DownFir(filter) => (0, u32::from(filter.prehalve)),
            _ => (0, 0),
        };
        let mut batch_size = if input % 100 == 0 {
            (input / 100) as usize
        } else {
            let cycle = (input / gcd(input, output)) as usize;
            if cycle > MAX_BATCH {
                MAX_BATCH
            } else {
                MAX_BATCH / cycle * cycle
            }
        };
        // The SDK's inner down2 stage consumes only complete pairs.
        batch_size = (batch_size >> down_shift) << down_shift;
        let mut step_q16 = ((input << (14 + up_shift - down_shift)) / output) << 2;
        while smulww(step_q16, output << down_shift) < input << up_shift {
            step_q16 += 1;
        }
        Self {
            kernel,
            batch_size,
            step_q16: step_q16 as usize,
        }
    }

    pub(super) fn output_len(&self, input_len: usize) -> Option<usize> {
        let full = self.batch_output(self.batch_size);
        let tail = self.batch_output(input_len % self.batch_size);
        (input_len / self.batch_size)
            .checked_mul(full)?
            .checked_add(tail)
    }

    fn batch_output(&self, input_len: usize) -> usize {
        match self.kernel {
            Kernel::Copy => input_len,
            Kernel::Up2Hq => input_len * 2,
            Kernel::DownFir(filter) => {
                ((input_len >> u32::from(filter.prehalve)) << 16).div_ceil(self.step_q16)
            }
            Kernel::IirFir(iir) => (input_len << (16 + iir.input_shift())).div_ceil(self.step_q16),
        }
    }

    pub(super) fn process(&self, state: &mut CoreDelays, output: &mut [i16], input: &[i16]) {
        match self.kernel {
            Kernel::Copy => output.copy_from_slice(input),
            Kernel::Up2Hq => up::up2_hq(&mut state.iir, output, input),
            Kernel::DownFir(filter) => {
                filter.filter(
                    &mut state.fir,
                    output,
                    input,
                    self.batch_size,
                    self.step_q16,
                );
            }
            Kernel::IirFir(iir) => iir.interpolate(
                &mut state.iir,
                &mut state.fractional,
                output,
                input,
                self.batch_size,
                self.step_q16,
            ),
        }
    }
}

fn gcd(mut a: i32, mut b: i32) -> i32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}
