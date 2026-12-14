use core::fmt;

/// An invalid argument, malformed stream, or codec failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidOption(&'static str),
    EmptyPcm,
    IncompleteSample,
    PcmTooShort,
    InvalidHeader,
    EmptyStream,
    MissingTrailer,
    TrailingData {
        offset: usize,
    },
    TruncatedLength {
        offset: usize,
    },
    PacketTooLarge {
        offset: usize,
        length: usize,
    },
    TruncatedPacket {
        offset: usize,
        length: usize,
    },
    CorruptPacket {
        offset: usize,
    },
    MissingPacket {
        offset: usize,
    },
    DurationOverflow,
    LimitExceeded(&'static str),
    AllocationFailed,
    Aborted,
    Codec {
        operation: &'static str,
        status: i32,
    },
}

impl Error {
    /// A stable machine-readable error identifier.
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidOption(_) => "INVALID_OPTION",
            Self::EmptyPcm => "EMPTY_PCM",
            Self::IncompleteSample => "INCOMPLETE_SAMPLE",
            Self::PcmTooShort => "PCM_TOO_SHORT",
            Self::InvalidHeader => "INVALID_HEADER",
            Self::EmptyStream => "EMPTY_STREAM",
            Self::MissingTrailer => "MISSING_TRAILER",
            Self::TrailingData { .. } => "TRAILING_DATA",
            Self::TruncatedLength { .. } => "TRUNCATED_LENGTH",
            Self::PacketTooLarge { .. } => "PACKET_TOO_LARGE",
            Self::TruncatedPacket { .. } => "TRUNCATED_PACKET",
            Self::CorruptPacket { .. } => "CORRUPT_PACKET",
            Self::MissingPacket { .. } => "MISSING_PACKET",
            Self::DurationOverflow => "DURATION_OVERFLOW",
            Self::LimitExceeded(_) => "LIMIT_EXCEEDED",
            Self::AllocationFailed => "ALLOCATION_FAILED",
            Self::Aborted => "ABORTED",
            Self::Codec { .. } => "CODEC_ERROR",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOption(name) => write!(f, "Invalid {name}"),
            Self::EmptyPcm => f.write_str("The PCM input is empty"),
            Self::IncompleteSample => f.write_str("Expected complete 16-bit PCM samples"),
            Self::PcmTooShort => f.write_str("Expected at least 20 ms of PCM"),
            Self::InvalidHeader => f.write_str("Invalid SILK v3 header"),
            Self::EmptyStream => f.write_str("The SILK stream contains no packets"),
            Self::MissingTrailer => f.write_str("Missing standard SILK v3 end marker"),
            Self::TrailingData { offset } => {
                write!(f, "Unexpected data after end marker at byte {offset}")
            }
            Self::TruncatedLength { offset } => {
                write!(f, "Truncated packet length at byte {offset}")
            }
            Self::PacketTooLarge { offset, length } => write!(
                f,
                "Packet at byte {offset} exceeds the SILK limit ({length} bytes)"
            ),
            Self::TruncatedPacket { offset, length } => write!(
                f,
                "Truncated packet at byte {offset} (expected {length} bytes)"
            ),
            Self::CorruptPacket { offset } => write!(f, "Corrupt SILK packet at byte {offset}"),
            Self::MissingPacket { offset } => write!(f, "Missing SILK packet at byte {offset}"),
            Self::DurationOverflow => f.write_str("The SILK duration is too large"),
            Self::LimitExceeded(name) => write!(f, "Exceeded {name}"),
            Self::AllocationFailed => f.write_str("Could not allocate codec buffer"),
            Self::Aborted => f.write_str("The operation was aborted"),
            Self::Codec { operation, status } => {
                write!(f, "SILK codec {operation} failed with status {status}")
            }
        }
    }
}

impl core::error::Error for Error {}
