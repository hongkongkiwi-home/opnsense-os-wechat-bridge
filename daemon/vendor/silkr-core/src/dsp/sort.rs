//! Stable insertion sorts and partial sorts with original indices.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

pub(crate) fn insertion_sort_increasing(values: &mut [i32], indices: &mut [usize]) {
    sort_prefix(values, indices, |left, right| left < right);
}

pub(crate) fn insertion_sort_decreasing_int16(values: &mut [i16], indices: &mut [usize]) {
    sort_prefix(values, indices, |left, right| left > right);
}

fn sort_prefix<T: Copy>(values: &mut [T], indices: &mut [usize], precedes: impl Fn(T, T) -> bool) {
    let count = indices.len();
    assert!(count <= values.len());
    if count == 0 {
        return;
    }

    for source in 0..values.len() {
        let value = values[source];
        let mut destination = source;
        if source >= count {
            destination = count - 1;
            if !precedes(value, values[destination]) {
                continue;
            }
        }
        while destination > 0 && precedes(value, values[destination - 1]) {
            values[destination] = values[destination - 1];
            indices[destination] = indices[destination - 1];
            destination -= 1;
        }
        values[destination] = value;
        indices[destination] = source;
    }
}

pub(crate) fn insertion_sort_increasing_all_values(values: &mut [i32]) {
    for source in 1..values.len() {
        let value = values[source];
        let mut destination = source;
        while destination > 0 && value < values[destination - 1] {
            values[destination] = values[destination - 1];
            destination -= 1;
        }
        values[destination] = value;
    }
}
