//! Word shifts and the SDK's rounding rules.
//!
//! Plain shifts mask the count to the word width. Rounded shifts accept zero
//! and the full word width, and yield zero for larger counts.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

#[inline(always)]
pub(crate) fn lshift32(a: i32, shift: u32) -> i32 {
    a.wrapping_shl(shift)
}

/// Clamps the input to the representable range before shifting.
#[inline(always)]
pub(crate) fn lshift_sat32(a: i32, shift: u32) -> i32 {
    let min = rshift32(i32::MIN, shift);
    let max = rshift32(i32::MAX, shift);
    lshift32(a.clamp(min, max), shift)
}

#[inline(always)]
pub(crate) fn rshift32(a: i32, shift: u32) -> i32 {
    a.wrapping_shr(shift)
}

#[inline(always)]
pub(crate) fn rshift_u32(a: u32, shift: u32) -> u32 {
    a.wrapping_shr(shift)
}

/// Shifts right with ties toward positive infinity. A zero shift is an identity.
#[inline(always)]
pub(crate) fn rshift_round32(a: i32, shift: u32) -> i32 {
    match shift {
        0 => a,
        1..=32 => {
            let shifted = a >> (shift - 1);
            (shifted >> 1) + (shifted & 1)
        }
        _ => 0,
    }
}

/// Shifts right with ties toward positive infinity. A zero shift is an identity.
#[inline(always)]
pub(crate) fn rshift_round64(a: i64, shift: u32) -> i64 {
    match shift {
        0 => a,
        1..=64 => {
            let shifted = a >> (shift - 1);
            (shifted >> 1) + (shifted & 1)
        }
        _ => 0,
    }
}

#[inline(always)]
pub(crate) fn add_lshift32(a: i32, b: i32, shift: u32) -> i32 {
    a.wrapping_add(lshift32(b, shift))
}

#[inline(always)]
pub(crate) fn add_rshift32(a: i32, b: i32, shift: u32) -> i32 {
    a.wrapping_add(rshift32(b, shift))
}

#[inline(always)]
pub(crate) fn add_rshift_u32(a: u32, b: u32, shift: u32) -> u32 {
    a.wrapping_add(rshift_u32(b, shift))
}

#[inline(always)]
pub(crate) fn sub_lshift32(a: i32, b: i32, shift: u32) -> i32 {
    a.wrapping_sub(lshift32(b, shift))
}

#[inline(always)]
pub(crate) fn sub_rshift32(a: i32, b: i32, shift: u32) -> i32 {
    a.wrapping_sub(rshift32(b, shift))
}

/// Rotates right for positive counts and left for negative counts.
#[inline(always)]
pub(crate) fn ror32(a: i32, rotation: i32) -> i32 {
    (a as u32).rotate_right(rotation as u32) as i32
}
