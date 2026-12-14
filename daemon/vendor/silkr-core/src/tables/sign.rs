//! Pulse sign probability table.

// Derived from SKP_Silk_tables_sign.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

pub(crate) static SIGN_CDF: [u16; 36] = [
    37840, 36944, 36251, 35304, 34715, 35503, 34529, 34296, 34016, 47659, 44945, 42503, 40235,
    38569, 40254, 37851, 37243, 36595, 43410, 44121, 43127, 40978, 38845, 40433, 38252, 37795,
    36637, 59159, 55630, 51806, 48073, 45036, 48416, 43857, 42678, 41146,
];
