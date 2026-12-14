//! Signed fixed-point products and multiply-accumulates.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

#[inline(always)]
pub(crate) fn mul32(a: i32, b: i32) -> i32 {
    a.wrapping_mul(b)
}

#[inline(always)]
pub(crate) fn mla32(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(mul32(b, c))
}

/// Multiplies a word by the signed low halfword of `b`, then shifts by 16.
#[inline(always)]
pub(crate) fn smulwb(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b as i16)) >> 16) as i32
}

#[inline(always)]
pub(crate) fn smlawb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulwb(b, c))
}

/// Multiplies a word by the signed high halfword of `b`, then shifts by 16.
#[inline(always)]
pub(crate) fn smulwt(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b >> 16)) >> 16) as i32
}

#[inline(always)]
pub(crate) fn smlawt(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulwt(b, c))
}

#[inline(always)]
pub(crate) fn smulbb(a: i32, b: i32) -> i32 {
    i32::from(a as i16) * i32::from(b as i16)
}

#[inline(always)]
pub(crate) fn smlabb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulbb(b, c))
}

#[inline(always)]
pub(crate) fn smulbt(a: i32, b: i32) -> i32 {
    i32::from(a as i16) * (b >> 16)
}

#[inline(always)]
pub(crate) fn smlabt(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulbt(b, c))
}

#[inline(always)]
pub(crate) fn smull(a: i32, b: i32) -> i64 {
    i64::from(a) * i64::from(b)
}

#[inline(always)]
pub(crate) fn smlalbb(a: i64, b: i16, c: i16) -> i64 {
    a.wrapping_add(i64::from(b) * i64::from(c))
}

/// Returns the product shifted right by 16 and narrowed with wraparound.
#[inline(always)]
pub(crate) fn smulww(a: i32, b: i32) -> i32 {
    (smull(a, b) >> 16) as i32
}

#[inline(always)]
pub(crate) fn smlaww(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulww(b, c))
}

/// Returns the signed top word of the full product.
#[inline(always)]
pub(crate) fn smmul(a: i32, b: i32) -> i32 {
    (smull(a, b) >> 32) as i32
}
