//! Packet inspection and trailing in-band redundancy.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{
    define::{MAX_FRAME_LENGTH, frame_length},
    params::{DecodeParameters, FrameTermination, SignalType},
};
use crate::entropy::parameters::ParameterDecoder;
use crate::{Error, InternalSampleRate, MAX_FRAMES_PER_PACKET, MAX_PACKET_BYTES, Packet};

/// Signal flags for one 20 ms frame in a SILK packet.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameInfo {
    pub voice_activity: bool,
    pub voiced: bool,
}

/// The internal rate, frame flags, and optional LBRR data in a nonempty packet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PacketInfo<'a> {
    pub sample_rate: InternalSampleRate,
    frames: [FrameInfo; MAX_FRAMES_PER_PACKET],
    frame_count: usize,
    redundancy: Option<(usize, &'a [u8])>,
}

impl<'a> PacketInfo<'a> {
    pub fn frames(&self) -> &[FrameInfo] {
        &self.frames[..self.frame_count]
    }

    /// Returns the raw LBRR payload if it protects the requested previous packet.
    pub fn redundancy(&self, delay: usize) -> Option<&'a [u8]> {
        self.redundancy
            .filter(|&(fec_delay, _)| fec_delay == delay)
            .map(|(_, payload)| payload)
    }
}

/// Reads a nonempty packet's arithmetic stream without synthesizing audio.
pub fn inspect_packet(packet: Packet<'_>) -> Result<PacketInfo<'_>, Error> {
    if packet.payload.is_empty() {
        return Err(Error::MissingPacket {
            offset: packet.offset,
        });
    }
    let mut frames = [FrameInfo::default(); MAX_FRAMES_PER_PACKET];
    let (frame_count, last) = read_frames(packet, |index, frame, _| {
        frames[index] = FrameInfo {
            voice_activity: frame.indices.vad,
            voiced: frame.indices.signal_type() == SignalType::Voiced,
        };
        Ok(())
    })?;
    let redundancy = last.termination.fec_delay().map(|delay| {
        let start = packet.payload.len() - last.bytes_left;
        (delay, &packet.payload[start..])
    });
    Ok(PacketInfo {
        sample_rate: last.rate,
        frames,
        frame_count,
        redundancy,
    })
}

pub(super) fn read_frames(
    packet: Packet<'_>,
    mut read: impl FnMut(usize, DecodeParameters, &[i32]) -> Result<(), Error>,
) -> Result<(usize, DecodeParameters), Error> {
    let length = packet.payload.len();
    if length > MAX_PACKET_BYTES {
        return Err(Error::PacketTooLarge {
            offset: packet.offset,
            length,
        });
    }
    let error = Error::CorruptPacket {
        offset: packet.offset,
    };
    let mut decoder = ParameterDecoder::new(packet.payload).map_err(|_| error)?;
    let mut pulses = [0; MAX_FRAME_LENGTH];
    for index in 0..MAX_FRAMES_PER_PACKET {
        let frame = decoder.decode_frame(&mut pulses).map_err(|_| error)?;
        read(index, frame, &pulses[..frame_length(frame.rate)])?;
        if frame.termination != FrameTermination::More {
            return Ok((index + 1, frame));
        }
    }
    Err(error)
}
