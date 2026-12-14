//! Portable fixed-point SILK v3 encoding, decoding, and container framing.
//!
//! ```rust
//! use silkr_core::{BitRate, DecodeOptions, EncodeOptions, SampleRate, decode_silk, duration_ms, encode_silk};
//!
//! fn main() -> Result<(), silkr_core::Error> {
//!     let options = EncodeOptions {
//!         sample_rate: SampleRate::Hz24000,
//!         bit_rate: BitRate::try_from(48000)?,
//!         ..EncodeOptions::default()
//!     };
//!     let pcm_s16le = [0_u8; 960];
//!     let silk = encode_silk(&pcm_s16le, options)?;
//!     assert_eq!(duration_ms(&silk)?, 20);
//!     let pcm = decode_silk(&silk, DecodeOptions::default())?;
//!     assert_eq!(pcm.len(), pcm_s16le.len());
//!     Ok(())
//! }
//! ```

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod codec;
mod decoder;
mod dsp;
mod encoder;
mod entropy;
mod error;
mod fixed;
mod framing;
mod limits;
mod lpc;
mod options;
mod pitch;
mod resampler;
mod tables;

pub use codec::define::{MAX_FRAMES_PER_PACKET, MAX_PACKET_BYTES};
pub use decoder::{
    Decoder, FrameInfo, PacketInfo, decode_silk, decode_silk_controlled, decode_silk_with_limits,
    inspect_packet,
};
pub use encoder::{
    EncodedPacket, Encoder, encode_silk, encode_silk_controlled, encode_silk_with_limits,
};
pub use error::Error;
pub use framing::{
    Container, Header, Packet, STANDARD_HEADER, TENCENT_HEADER, Writer, duration_ms, get_duration,
};
pub use limits::Limits;
pub use options::{
    BitRate, Complexity, DecodeOptions, EncodeOptions, FRAME_DURATION_MS, InternalSampleRate,
    PacketLossPercentage, SampleRate,
};
