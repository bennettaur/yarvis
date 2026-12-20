//! The frames the bridge's two ends exchange over the `container exec` pipe.
//!
//! Each frame is a 9-byte header (stream id, type, payload length, all
//! big-endian) and its payload. The host side reads frames the container
//! wrote, so every length and type is checked before anything is allocated.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Bumped when the frame format changes, so a host never talks to a
/// container side built from other sources.
pub const VERSION: u8 = 1;
/// The largest DATA payload either side sends or accepts.
pub const MAX_PAYLOAD: usize = 16 * 1024;
const HEADER_LEN: usize = 9;

/// What a stream carries, chosen by the container listener it arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    /// HTTP for the session listener: `/mcp`, the hooks and the gh shim.
    Session,
    /// HTTP for the Anthropic API, through `ANTHROPIC_BASE_URL`.
    Model,
    /// An `HTTPS_PROXY` connection, which starts with `CONNECT`.
    Egress,
}

impl Channel {
    fn to_byte(self) -> u8 {
        match self {
            Self::Session => 0,
            Self::Model => 1,
            Self::Egress => 2,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Session),
            1 => Some(Self::Model),
            2 => Some(Self::Egress),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Sent once by the container side when its listeners are up.
    Hello {
        version: u8,
    },
    /// The container side opens a stream. Only it opens streams.
    Open {
        stream: u32,
        channel: Channel,
    },
    Data {
        stream: u32,
        data: Vec<u8>,
    },
    /// The receiver consumed `credit` more bytes, so the sender may send
    /// that many more.
    Window {
        stream: u32,
        credit: u32,
    },
    /// The sender sends no more data on the stream. The other direction
    /// stays open.
    Fin {
        stream: u32,
    },
    /// The stream is abandoned in both directions.
    Reset {
        stream: u32,
    },
}

const HELLO: u8 = 0;
const OPEN: u8 = 1;
const DATA: u8 = 2;
const WINDOW: u8 = 3;
const FIN: u8 = 4;
const RESET: u8 = 5;

#[derive(Debug)]
pub enum FrameError {
    Io(std::io::Error),
    /// The pipe closed between frames.
    Closed,
    /// A frame no well-behaved peer sends.
    Invalid(String),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "pipe error: {e}"),
            Self::Closed => write!(f, "the pipe closed"),
            Self::Invalid(why) => write!(f, "protocol error: {why}"),
        }
    }
}

impl std::error::Error for FrameError {}

impl Frame {
    pub fn encode(&self, out: &mut Vec<u8>) {
        let (stream, kind, payload): (u32, u8, &[u8]) = match self {
            Self::Hello { version } => (0, HELLO, std::slice::from_ref(version)),
            Self::Open { stream, channel } => {
                out.extend_from_slice(&stream.to_be_bytes());
                out.push(OPEN);
                out.extend_from_slice(&1u32.to_be_bytes());
                out.push(channel.to_byte());
                return;
            }
            Self::Data { stream, data } => (*stream, DATA, data),
            Self::Window { stream, credit } => {
                out.extend_from_slice(&stream.to_be_bytes());
                out.push(WINDOW);
                out.extend_from_slice(&4u32.to_be_bytes());
                out.extend_from_slice(&credit.to_be_bytes());
                return;
            }
            Self::Fin { stream } => (*stream, FIN, &[]),
            Self::Reset { stream } => (*stream, RESET, &[]),
        };
        out.extend_from_slice(&stream.to_be_bytes());
        out.push(kind);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
    }

    pub async fn write<W: AsyncWrite + Unpin>(&self, writer: &mut W) -> std::io::Result<()> {
        let mut buf = Vec::with_capacity(HEADER_LEN + MAX_PAYLOAD);
        self.encode(&mut buf);
        writer.write_all(&buf).await
    }

    /// Reads one frame. A clean end of the pipe before a header is
    /// [`FrameError::Closed`]; one inside a frame is an I/O error.
    pub async fn read<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Self, FrameError> {
        let mut header = [0u8; HEADER_LEN];
        let first = reader.read(&mut header).await.map_err(FrameError::Io)?;
        if first == 0 {
            return Err(FrameError::Closed);
        }
        reader
            .read_exact(&mut header[first..])
            .await
            .map_err(FrameError::Io)?;
        let stream = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = header[4];
        let len = u32::from_be_bytes([header[5], header[6], header[7], header[8]]) as usize;
        let expected = match kind {
            HELLO | OPEN => Some(1),
            WINDOW => Some(4),
            FIN | RESET => Some(0),
            DATA => None,
            other => return Err(FrameError::Invalid(format!("unknown frame type {other}"))),
        };
        match expected {
            Some(want) if len != want => {
                return Err(FrameError::Invalid(format!(
                    "frame type {kind} with a {len}-byte payload"
                )));
            }
            None if len == 0 || len > MAX_PAYLOAD => {
                return Err(FrameError::Invalid(format!("a {len}-byte data frame")));
            }
            _ => {}
        }
        if kind == HELLO && stream != 0 {
            return Err(FrameError::Invalid("hello on a stream".into()));
        }
        if kind != HELLO && stream == 0 {
            return Err(FrameError::Invalid("stream 0 is reserved".into()));
        }
        let mut payload = vec![0u8; len];
        reader
            .read_exact(&mut payload)
            .await
            .map_err(FrameError::Io)?;
        Ok(match kind {
            HELLO => Self::Hello {
                version: payload[0],
            },
            OPEN => Self::Open {
                stream,
                channel: Channel::from_byte(payload[0]).ok_or_else(|| {
                    FrameError::Invalid(format!("unknown channel {}", payload[0]))
                })?,
            },
            DATA => Self::Data {
                stream,
                data: payload,
            },
            WINDOW => Self::Window {
                stream,
                credit: u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]),
            },
            FIN => Self::Fin { stream },
            _ => Self::Reset { stream },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn round_trip(frame: Frame) -> Frame {
        let mut buf = Vec::new();
        frame.encode(&mut buf);
        Frame::read(&mut buf.as_slice()).await.unwrap()
    }

    #[tokio::test]
    async fn every_frame_reads_back_as_written() {
        for frame in [
            Frame::Hello { version: VERSION },
            Frame::Open {
                stream: 7,
                channel: Channel::Egress,
            },
            Frame::Data {
                stream: 7,
                data: vec![0, 3, 4, 0xff],
            },
            Frame::Window {
                stream: 7,
                credit: 65_536,
            },
            Frame::Fin { stream: 7 },
            Frame::Reset { stream: u32::MAX },
        ] {
            assert_eq!(round_trip(frame.clone()).await, frame);
        }
    }

    fn header(stream: u32, kind: u8, len: u32) -> Vec<u8> {
        let mut out = stream.to_be_bytes().to_vec();
        out.push(kind);
        out.extend_from_slice(&len.to_be_bytes());
        out
    }

    #[tokio::test]
    async fn a_hostile_header_is_refused_before_its_payload_is_read() {
        for (bytes, why) in [
            (header(1, DATA, u32::MAX), "data frame"),
            (header(1, DATA, 0), "data frame"),
            (header(1, 9, 0), "unknown frame type"),
            (header(1, WINDOW, 8), "payload"),
            (header(0, DATA, 1), "reserved"),
            (header(3, HELLO, 1), "hello on a stream"),
        ] {
            match Frame::read(&mut bytes.as_slice()).await {
                Err(FrameError::Invalid(message)) => assert!(message.contains(why), "{message}"),
                other => panic!("{why}: {other:?}"),
            }
        }
        let mut unknown_channel = header(1, OPEN, 1);
        unknown_channel.push(9);
        assert!(matches!(
            Frame::read(&mut unknown_channel.as_slice()).await,
            Err(FrameError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn a_pipe_that_ends_between_frames_is_closed_and_inside_one_is_an_error() {
        assert!(matches!(
            Frame::read(&mut [].as_slice()).await,
            Err(FrameError::Closed)
        ));
        let cut = header(1, DATA, 10);
        assert!(matches!(
            Frame::read(&mut cut.as_slice()).await,
            Err(FrameError::Io(_))
        ));
    }
}
