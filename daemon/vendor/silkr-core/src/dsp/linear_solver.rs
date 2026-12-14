//! Fixed-point LDL factorization of symmetric correlation matrices.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::math::inverse_q;
use crate::codec::define::MAX_LPC_ORDER;
use crate::fixed::{add_sat32, add32, fix_const, lshift32, smlaww, smmul, smulbb, smulww, sub32};

const MIN_DIAGONAL: i32 = 1 << 9;
const LTP_CONDITION_Q31: i32 = fix_const(1e-5_f32 as f64, 31);

/// Solves `matrix * solution = target`, loading the diagonal in place if needed.
/// Returns `None` if loading exhausts the SDK's factorization attempts.
pub(crate) fn solve_ldl(
    matrix: &mut [i32],
    target: &[i32],
    solution_q16: &mut [i32],
) -> Option<()> {
    let size = target.len();
    assert!((1..=MAX_LPC_ORDER).contains(&size));
    assert_eq!(matrix.len(), size * size);
    assert_eq!(solution_q16.len(), size);

    let mut lower = [[0; MAX_LPC_ORDER]; MAX_LPC_ORDER];
    let inverse = factorize(matrix, size, &mut lower)?;
    let mut intermediate = [0; MAX_LPC_ORDER];

    for (row, &target) in target.iter().enumerate() {
        let sum = lower[row][..row]
            .iter()
            .zip(&intermediate)
            .fold(0, |sum, (&coefficient, &value)| {
                smlaww(sum, coefficient, value)
            });
        intermediate[row] = sub32(target, sum);
    }
    for (value, reciprocal) in intermediate[..size].iter_mut().zip(inverse) {
        *value = reciprocal.divide_q16(*value);
    }
    for row in (0..size).rev() {
        let sum = (row + 1..size).rev().fold(0, |sum, col| {
            smlaww(sum, lower[col][row], solution_q16[col])
        });
        solution_q16[row] = sub32(intermediate[row], sum);
    }
    Some(())
}

#[derive(Clone, Copy, Default)]
struct InverseDiagonal {
    coarse_q36: i32,
    correction_q48: i32,
}

impl InverseDiagonal {
    fn new(value: i32) -> Self {
        let coarse_q36 = inverse_q(value, 36);
        let coarse_q40 = lshift32(coarse_q36, 4);
        let error_q24 = sub32(1 << 24, smulww(value, coarse_q40));
        Self {
            coarse_q36,
            correction_q48: smulww(error_q24, coarse_q40),
        }
    }

    fn divide_q16(self, value: i32) -> i32 {
        add32(
            smmul(value, self.correction_q48),
            smulww(value, self.coarse_q36) >> 4,
        )
    }
}

fn factorize(
    matrix: &mut [i32],
    size: usize,
    lower: &mut [[i32; MAX_LPC_ORDER]; MAX_LPC_ORDER],
) -> Option<[InverseDiagonal; MAX_LPC_ORDER]> {
    let mut diagonal = [0; MAX_LPC_ORDER];
    let mut inverse = [InverseDiagonal::default(); MAX_LPC_ORDER];
    let corners = add_sat32(matrix[0], matrix[matrix.len() - 1]);
    let minimum = smmul(corners, LTP_CONDITION_Q31).max(MIN_DIAGONAL);

    'retry: for attempt in 1..=size {
        for col in 0..size {
            let mut weighted = [0; MAX_LPC_ORDER];
            let mut sum = 0;
            for i in 0..col {
                weighted[i] = smulww(diagonal[i], lower[col][i]);
                sum = smlaww(sum, weighted[i], lower[col][i]);
            }
            let pivot = sub32(matrix[col * size + col], sum);
            if pivot < minimum {
                // The SDK loads every diagonal entry and retries from column zero.
                let increment = sub32(smulbb(attempt as i32, minimum), pivot);
                for entry in matrix.iter_mut().step_by(size + 1) {
                    *entry = add32(*entry, increment);
                }
                continue 'retry;
            }
            diagonal[col] = pivot;
            inverse[col] = InverseDiagonal::new(pivot);
            // The unit diagonal is implicit in both triangular solves.
            for row in col + 1..size {
                let sum = (0..col).fold(0, |sum, k| smlaww(sum, weighted[k], lower[row][k]));
                let entry = sub32(matrix[col * size + row], sum);
                lower[row][col] = inverse[col].divide_q16(entry);
            }
        }
        return Some(inverse);
    }
    None
}
