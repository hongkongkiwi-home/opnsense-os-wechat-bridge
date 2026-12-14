mod api;
mod control;
mod frame;
mod packet;
mod state;

// Pipeline stages stay private in library builds and are exposed only under
// `cfg(test)` for `silkr-oracle` internal differential tests.
#[cfg(not(test))]
mod bandwidth;
#[cfg(test)]
pub(crate) mod bandwidth;
#[cfg(not(test))]
mod lbrr;
#[cfg(test)]
pub(crate) mod lbrr;
#[cfg(not(test))]
mod nsq;
#[cfg(test)]
pub(crate) mod nsq;
#[cfg(not(test))]
mod prediction;
#[cfg(test)]
pub(crate) mod prediction;
#[cfg(not(test))]
mod shaping;
#[cfg(test)]
pub(crate) mod shaping;
#[cfg(not(test))]
mod vad;
#[cfg(test)]
pub(crate) mod vad;

pub use api::{
    EncodedPacket, Encoder, encode_silk, encode_silk_controlled, encode_silk_with_limits,
};
