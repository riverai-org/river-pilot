//! Frames on a QUIC stream: each one a length, as a QUIC variable-length
//! integer (RFC 9000, section 16), then that many bytes.
//!
//! The codec sets no size of its own. Each read takes the largest frame
//! its caller will hold at that point, so the caller's own limits apply:
//! the small allowance before a phone is welcomed, and what the machine can
//! hold after. A frame announcing more is refused before any of it is read,
//! and nothing is allocated for a frame ahead of the bytes that arrive.

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The largest value a QUIC variable-length integer holds: 2^62 - 1.
pub const MAX_VARINT: u64 = (1 << 62) - 1;

/// How much of a frame is read into memory at a time, so a frame that
/// announces a large size costs only what has arrived.
const CHUNK: usize = 64 * 1024;

/// Why a frame could not be read or written.
#[derive(Debug)]
pub enum FrameError {
    /// The frame announced `announced` bytes, more than the caller's `limit`.
    TooLarge { announced: u64, limit: usize },
    /// The stream ended inside a frame.
    Truncated,
    /// The stream failed.
    Io(io::Error),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { announced, limit } => {
                write!(
                    f,
                    "a frame of {announced} bytes is over the {limit}-byte limit"
                )
            }
            Self::Truncated => f.write_str("the stream ended inside a frame"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            Self::Truncated
        } else {
            Self::Io(error)
        }
    }
}

/// `value` as a QUIC variable-length integer, in its shortest form.
///
/// # Panics
///
/// When `value` is over [`MAX_VARINT`]; no frame on any stream is that long.
pub fn encode_varint(value: u64, out: &mut Vec<u8>) {
    if value < 1 << 6 {
        out.push(value as u8);
    } else if value < 1 << 14 {
        out.extend_from_slice(&((value as u16) | 0x4000).to_be_bytes());
    } else if value < 1 << 30 {
        out.extend_from_slice(&((value as u32) | 0x8000_0000).to_be_bytes());
    } else {
        assert!(value <= MAX_VARINT, "{value} does not fit a QUIC varint");
        out.extend_from_slice(&(value | 0xc000_0000_0000_0000).to_be_bytes());
    }
}

/// Reads one QUIC variable-length integer, or `None` when the stream ends
/// cleanly before its first byte.
pub async fn read_varint<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<u64>, FrameError> {
    let mut first = [0u8; 1];
    if reader.read(&mut first).await? == 0 {
        return Ok(None);
    }
    let extra = (1usize << (first[0] >> 6)) - 1;
    let mut bytes = [0u8; 8];
    bytes[7 - extra] = first[0] & 0x3f;
    reader.read_exact(&mut bytes[8 - extra..]).await?;
    Ok(Some(u64::from_be_bytes(bytes)))
}

/// Writes `payload` as one frame.
pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
) -> Result<(), FrameError> {
    let mut header = Vec::with_capacity(8);
    encode_varint(payload.len() as u64, &mut header);
    writer.write_all(&header).await?;
    writer.write_all(payload).await?;
    Ok(())
}

/// Reads one frame of at most `limit` bytes. `None` when the stream ends
/// cleanly between frames.
pub async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> Result<Option<Vec<u8>>, FrameError> {
    let Some(announced) = read_varint(reader).await? else {
        return Ok(None);
    };
    let length = usize::try_from(announced)
        .ok()
        .filter(|length| *length <= limit)
        .ok_or(FrameError::TooLarge { announced, limit })?;
    let mut payload = Vec::with_capacity(length.min(CHUNK));
    while payload.len() < length {
        let start = payload.len();
        let end = length.min(start + CHUNK);
        payload.resize(end, 0);
        reader.read_exact(&mut payload[start..end]).await?;
    }
    Ok(Some(payload))
}
