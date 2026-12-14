use alloc::vec::Vec;
use core::iter::FusedIterator;

use crate::encoder::EncodedPacket;
use crate::{Error, FRAME_DURATION_MS, MAX_FRAMES_PER_PACKET, MAX_PACKET_BYTES};

pub const STANDARD_HEADER: &[u8] = b"#!SILK_V3";
pub const TENCENT_HEADER: &[u8] = b"\x02#!SILK_V3";

const END_MARKER: u16 = u16::MAX;

/// One of the two SILK v3 file headers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Header {
    Standard,
    Tencent,
}

impl Header {
    pub(crate) const fn bytes(self) -> &'static [u8] {
        match self {
            Self::Standard => STANDARD_HEADER,
            Self::Tencent => TENCENT_HEADER,
        }
    }
}

/// A borrowed SILK payload and the position of its length prefix.
/// An empty payload denotes one missing 20 ms frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Packet<'a> {
    pub offset: usize,
    pub payload: &'a [u8],
}

/// A fallible iterator over the length-prefixed packets in a SILK v3 file.
pub struct Container<'a> {
    header: Header,
    remaining: &'a [u8],
    offset: usize,
    finished: bool,
}

impl<'a> Container<'a> {
    pub fn parse(input: &'a [u8]) -> Result<Self, Error> {
        for header in [Header::Tencent, Header::Standard] {
            if let Some(remaining) = input.strip_prefix(header.bytes()) {
                return Ok(Self {
                    header,
                    remaining,
                    offset: header.bytes().len(),
                    finished: false,
                });
            }
        }
        Err(Error::InvalidHeader)
    }

    pub const fn header(&self) -> Header {
        self.header
    }

    fn read_packet(&mut self) -> Result<Option<Packet<'a>>, Error> {
        let offset = self.offset;
        let Some((length, remaining)) = self.remaining.split_first_chunk::<2>() else {
            return match (self.remaining.is_empty(), self.header) {
                (true, Header::Tencent) => Ok(None),
                (true, Header::Standard) => Err(Error::MissingTrailer),
                (false, _) => Err(Error::TruncatedLength { offset }),
            };
        };
        let length = u16::from_le_bytes(*length);
        if length == END_MARKER {
            return if remaining.is_empty() {
                Ok(None)
            } else {
                Err(Error::TrailingData { offset })
            };
        }
        let length = usize::from(length);
        if length > MAX_PACKET_BYTES {
            return Err(Error::PacketTooLarge { offset, length });
        }
        let (payload, remaining) = remaining
            .split_at_checked(length)
            .ok_or(Error::TruncatedPacket { offset, length })?;
        self.offset += 2 + length;
        self.remaining = remaining;
        Ok(Some(Packet { offset, payload }))
    }
}

impl<'a> Iterator for Container<'a> {
    type Item = Result<Packet<'a>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        match self.read_packet() {
            Ok(Some(packet)) => Some(Ok(packet)),
            Ok(None) => {
                self.finished = true;
                None
            }
            Err(error) => {
                self.finished = true;
                Some(Err(error))
            }
        }
    }
}

impl FusedIterator for Container<'_> {}

/// Builds a SILK v3 file from encoded packets.
pub struct Writer {
    header: Header,
    bytes: Vec<u8>,
}

impl Writer {
    pub fn new(header: Header) -> Self {
        Self {
            header,
            bytes: header.bytes().into(),
        }
    }

    /// Writes a complete encoded packet, preserving its duration. DTX suppression
    /// produces one zero-length entry per 20 ms frame. Other packets stay intact.
    pub fn write_encoded_packet(&mut self, packet: &EncodedPacket) -> Result<(), Error> {
        if packet.payload().is_empty() {
            // Reserve the entire gap before writing any of its one to five entries.
            self.bytes
                .try_reserve(2 * packet.frame_count())
                .map_err(|_| Error::AllocationFailed)?;
            for _ in 0..packet.frame_count() {
                self.push(&[])?;
            }
            Ok(())
        } else {
            self.push(packet.payload())
        }
    }

    /// Writes one raw container entry. An empty payload always represents a
    /// single missing 20 ms frame, regardless of the preceding packet size.
    /// For multi-frame DTX, use [`Self::write_encoded_packet`].
    pub fn push(&mut self, payload: &[u8]) -> Result<(), Error> {
        if payload.len() > MAX_PACKET_BYTES {
            return Err(Error::PacketTooLarge {
                offset: self.bytes.len(),
                length: payload.len(),
            });
        }
        self.bytes
            .try_reserve(2 + payload.len())
            .map_err(|_| Error::AllocationFailed)?;
        self.bytes
            .extend_from_slice(&(payload.len() as u16).to_le_bytes());
        self.bytes.extend_from_slice(payload);
        Ok(())
    }

    pub(crate) fn try_finish(mut self) -> Result<Vec<u8>, Error> {
        if self.header == Header::Standard {
            self.bytes
                .try_reserve(2)
                .map_err(|_| Error::AllocationFailed)?;
        }
        Ok(self.finish())
    }

    pub fn finish(mut self) -> Vec<u8> {
        if self.header == Header::Standard {
            self.bytes.extend_from_slice(&END_MARKER.to_le_bytes());
        }
        self.bytes
    }
}

/// Counts frames using the built-in packet inspector, without synthesizing PCM.
pub fn duration_ms(input: &[u8]) -> Result<u64, Error> {
    get_duration(input, |packet| {
        Ok(crate::decoder::inspect_packet(packet)?.frames().len())
    })
}

/// Returns the stream's duration in milliseconds.
///
/// A nonempty packet can contain up to five frames. Pass a codec's packet
/// inspector to count them without decoding PCM. Missing packets count as one
/// frame and are handled without calling the inspector.
pub fn get_duration(
    input: &[u8],
    mut count_frames: impl FnMut(Packet<'_>) -> Result<usize, Error>,
) -> Result<u64, Error> {
    let mut duration = 0u64;
    for packet in Container::parse(input)? {
        let packet = packet?;
        let frames = if packet.payload.is_empty() {
            1
        } else {
            count_frames(packet)?
        };
        if !(1..=MAX_FRAMES_PER_PACKET).contains(&frames) {
            return Err(Error::CorruptPacket {
                offset: packet.offset,
            });
        }
        duration = duration
            .checked_add(frames as u64 * FRAME_DURATION_MS)
            .ok_or(Error::DurationOverflow)?;
    }
    if duration == 0 {
        return Err(Error::EmptyStream);
    }
    Ok(duration)
}
