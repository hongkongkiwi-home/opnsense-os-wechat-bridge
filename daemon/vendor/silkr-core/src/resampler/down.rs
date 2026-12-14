// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{filters, rom, state::MAX_BATCH};
use crate::fixed::{add32, rshift_round32, sat16};

pub(super) const DOWN_FIR_ORDER: usize = 12;

fn down_pair(state: &mut [i32; 2], even: i32, odd: i32) -> i16 {
    let even = filters::allpass(&mut state[0], even, rom::DOWN2_EVEN);
    let odd = filters::allpass(&mut state[1], odd, rom::DOWN2_ODD);
    sat16(rshift_round32(add32(even, odd), 11))
}

pub(crate) fn down2(state: &mut [i32; 2], output: &mut [i16], input: &[i16]) {
    let (groups, _) = input.as_chunks::<2>();
    assert!(output.len() >= groups.len());
    for (&[even, odd], result) in groups.iter().zip(output) {
        *result = down_pair(state, i32::from(even) << 10, i32::from(odd) << 10);
    }
}

pub(super) fn down4(state: &mut [i32; 2], output: &mut [i16], input: &[i16]) {
    let (groups, _) = input.as_chunks::<4>();
    for (&[first, second, third, fourth], result) in groups.iter().zip(output) {
        let even = (i32::from(first) + i32::from(second)) << 9;
        let odd = (i32::from(third) + i32::from(fourth)) << 9;
        *result = down_pair(state, even, odd);
    }
}

pub(crate) fn down2_3(state: &mut [i32; 6], output: &mut [i16], input: &[i16]) {
    const ORDER: usize = 4;
    let [h0, h1, h2, h3, a0, a1] = *state;
    let mut ar_state = [a0, a1];
    let coefficients = &rom::DOWN_2_3_LQ;
    let [_, _, a, b, c, d] = *coefficients;
    let mut filtered = [0; MAX_BATCH + ORDER];
    filtered[..ORDER].copy_from_slice(&[h0, h1, h2, h3]);
    assert!(output.len() >= input.len() / 3 * 2);
    let mut output = output.as_chunks_mut::<2>().0.iter_mut();
    for chunk in input.chunks(MAX_BATCH) {
        filter_chunk(&mut ar_state, &mut filtered, ORDER, chunk, coefficients);
        for (index, pair) in (0..chunk.len() / 3).map(|group| group * 3).zip(&mut output) {
            let left = filters::fir_dot(
                filtered[index..index + ORDER].iter().copied(),
                &[a, b, d, c],
            );
            let right = filters::fir_dot(
                filtered[index + 1..index + 1 + ORDER].iter().copied(),
                &[c, d, b, a],
            );
            *pair = [
                sat16(rshift_round32(left, 6)),
                sat16(rshift_round32(right, 6)),
            ];
        }
        filtered.copy_within(chunk.len()..chunk.len() + ORDER, 0);
    }
    state[..ORDER].copy_from_slice(&filtered[..ORDER]);
    state[ORDER..].copy_from_slice(&ar_state);
}

pub(crate) fn down3(state: &mut [i32; 8], output: &mut [i16], input: &[i16]) {
    const ORDER: usize = 6;
    let mut ar_state = [state[ORDER], state[ORDER + 1]];
    let coefficients = &rom::DOWN_1_3_LQ;
    let mut filtered = [0; MAX_BATCH + ORDER];
    filtered[..ORDER].copy_from_slice(&state[..ORDER]);
    assert!(output.len() >= input.len() / 3);
    let mut output = output.iter_mut();
    for chunk in input.chunks(MAX_BATCH) {
        filter_chunk(&mut ar_state, &mut filtered, ORDER, chunk, coefficients);
        for (index, slot) in (0..chunk.len() / 3).map(|group| group * 3).zip(&mut output) {
            *slot = filters::symmetric_fir(&filtered[index..index + ORDER], &coefficients[2..]);
        }
        filtered.copy_within(chunk.len()..chunk.len() + ORDER, 0);
    }
    state[..ORDER].copy_from_slice(&filtered[..ORDER]);
    state[ORDER..].copy_from_slice(&ar_state);
}

fn filter_chunk(
    state: &mut [i32; 2],
    filtered: &mut [i32],
    order: usize,
    input: &[i16],
    coefficients: &[i16],
) {
    let Some(ar_coefficients) = coefficients.first_chunk() else {
        return;
    };
    filters::ar2(
        state,
        &mut filtered[order..order + input.len()],
        input,
        ar_coefficients,
    );
}

#[derive(Clone, Copy)]
pub(super) struct Fir {
    pub(super) coefficients: &'static [i16],
    pub(super) prehalve: bool,
}

#[derive(Clone, Default)]
pub(super) struct FirDelays {
    ar: [i32; 2],
    history: [i32; DOWN_FIR_ORDER],
    halve: [i32; 2],
}

impl Fir {
    pub(super) fn filter(
        self,
        state: &mut FirDelays,
        output: &mut [i16],
        input: &[i16],
        batch_size: usize,
        step_q16: usize,
    ) {
        let mut filtered = [0; MAX_BATCH + DOWN_FIR_ORDER];
        filtered[..DOWN_FIR_ORDER].copy_from_slice(&state.history);
        let mut halved = [0; MAX_BATCH / 2];
        let mut output = output.iter_mut();
        for chunk in input.chunks(batch_size) {
            let chunk = if self.prehalve {
                let half = &mut halved[..chunk.len() / 2];
                down2(&mut state.halve, half, chunk);
                half
            } else {
                chunk
            };
            filter_chunk(
                &mut state.ar,
                &mut filtered,
                DOWN_FIR_ORDER,
                chunk,
                self.coefficients,
            );
            for (index_q16, slot) in (0..(chunk.len() << 16)).step_by(step_q16).zip(&mut output) {
                let start = index_q16 >> 16;
                *slot = self.interpolate(&filtered[start..start + DOWN_FIR_ORDER], index_q16);
            }
            filtered.copy_within(chunk.len()..chunk.len() + DOWN_FIR_ORDER, 0);
        }
        state.history.copy_from_slice(&filtered[..DOWN_FIR_ORDER]);
    }

    fn interpolate(self, samples: &[i32], index_q16: usize) -> i16 {
        const HALF: usize = DOWN_FIR_ORDER / 2;
        let coefficients = &self.coefficients[2..];
        let phases = coefficients.len() / HALF;
        if phases == 1 {
            return filters::symmetric_fir(samples, coefficients);
        }
        let phase = ((index_q16 & 0xffff) * phases) >> 16;
        let left = phase * HALF;
        let right = (phases - 1 - phase) * HALF;
        let left_sum = filters::fir_dot(
            samples[..HALF].iter().copied(),
            &coefficients[left..left + HALF],
        );
        let right_sum = filters::fir_dot(
            samples[HALF..].iter().rev().copied(),
            &coefficients[right..right + HALF],
        );
        sat16(rshift_round32(add32(left_sum, right_sum), 6))
    }
}
