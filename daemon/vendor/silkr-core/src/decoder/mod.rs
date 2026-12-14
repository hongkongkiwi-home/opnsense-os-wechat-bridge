//! Frame synthesis and decoder history for the fixed-point SILK codec.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

mod api;
mod frame;
mod packet;
mod prediction;

// Pipeline stages stay private in library builds and are exposed only under
// `cfg(test)` for `silkr-oracle` internal differential tests.
#[cfg(not(test))]
mod cng;
#[cfg(test)]
pub(crate) mod cng;
#[cfg(not(test))]
mod plc;
#[cfg(test)]
pub(crate) mod plc;
#[cfg(not(test))]
mod state;
#[cfg(test)]
pub(crate) mod state;
#[cfg(not(test))]
mod synthesis;
#[cfg(test)]
pub(crate) mod synthesis;

pub use api::{Decoder, decode_silk, decode_silk_controlled, decode_silk_with_limits};
pub use packet::{FrameInfo, PacketInfo, inspect_packet};
