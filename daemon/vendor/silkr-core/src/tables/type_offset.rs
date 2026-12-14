//! Signal type and quantizer offset probability tables.

// Derived from SKP_Silk_tables_type_offset.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

pub(crate) static TYPE_OFFSET_CDF: [u16; 5] = [0, 37522, 41030, 44212, 65535];

pub(crate) const TYPE_OFFSET_CDF_OFFSET: i32 = 2;

pub(crate) static TYPE_OFFSET_JOINT_CDF: [[u16; 5]; 4] = [
    [0, 57686, 61230, 62358, 65535],
    [0, 18346, 40067, 43659, 65535],
    [0, 22694, 24279, 35507, 65535],
    [0, 6067, 7215, 13010, 65535],
];
