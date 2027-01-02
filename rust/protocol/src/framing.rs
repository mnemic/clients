// SPDX-License-Identifier: Apache-2.0

//! How bytes become frames (`framing.md`): a four-byte length that counts the opcode and the body, the opcode, and
//! the body.

use std::fmt;
use std::ops::Range;

use crate::error::{FaultCategory, ProtocolError};

/// The largest length of a server frame, and of a client frame once a `Connect` succeeded.
pub const MAX_FRAME_LENGTH: usize = 16_777_216;
/// The largest length of a client frame until a `Connect` succeeded.
pub const MAX_FRAME_LENGTH_BEFORE_CONNECT: usize = 16_384;

/// The kind of a frame (`framing.md#opcodes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Opcode {
    /// `Connect`, client to server.
    Connect = 0x60,
    /// `ResetSession`, client to server.
    ResetSession = 0x61,
    /// `CancelRequest`, client to server.
    CancelRequest = 0x62,
    /// `ConnectWithSessionParameters`, client to server.
    ConnectWithSessionParameters = 0x63,
    /// `Ping`, client to server.
    Ping = 0x70,
    /// `ExecuteMql`, client to server.
    ExecuteMql = 0xA0,
    /// `Pong`, server to client.
    Pong = 0x71,
    /// `ChangeNotification`, server to client.
    ChangeNotification = 0x72,
    /// `SchemaChanged`, server to client.
    SchemaChanged = 0x73,
    /// `PluginNotification`, server to client.
    PluginNotification = 0x74,
    /// `SessionTerminated`, server to client.
    SessionTerminated = 0x75,
    /// `SubscriptionEnded`, server to client.
    SubscriptionEnded = 0x76,
    /// `SessionEnded`, server to client.
    SessionEnded = 0x77,
    /// `ServerGroup`, server to client.
    ServerGroup = 0x78,
    /// `Ok`, server to client: Connect-Ok and Reset-Ok.
    Ok = 0x80,
    /// `Error`, server to client.
    Error = 0x81,
    /// `ResultEnd`, server to client.
    ResultEnd = 0xA2,
    /// `MqlOk`, server to client.
    MqlOk = 0xA3,
    /// `Row`, server to client.
    Row = 0xA4,
    /// `ResultSchema`, server to client.
    ResultSchema = 0xA5,
    /// `StatementAnnotations`, server to client.
    StatementAnnotations = 0xA6,
}

impl Opcode {
    /// The opcode a byte names, or `None` for a byte no frame has.
    #[must_use]
    pub const fn from_byte(byte: u8) -> Option<Self> {
        Some(match byte {
            0x60 => Self::Connect,
            0x61 => Self::ResetSession,
            0x62 => Self::CancelRequest,
            0x63 => Self::ConnectWithSessionParameters,
            0x70 => Self::Ping,
            0xA0 => Self::ExecuteMql,
            0x71 => Self::Pong,
            0x72 => Self::ChangeNotification,
            0x73 => Self::SchemaChanged,
            0x74 => Self::PluginNotification,
            0x75 => Self::SessionTerminated,
            0x76 => Self::SubscriptionEnded,
            0x77 => Self::SessionEnded,
            0x78 => Self::ServerGroup,
            0x80 => Self::Ok,
            0x81 => Self::Error,
            0xA2 => Self::ResultEnd,
            0xA3 => Self::MqlOk,
            0xA4 => Self::Row,
            0xA5 => Self::ResultSchema,
            0xA6 => Self::StatementAnnotations,
            _ => return None,
        })
    }

    /// The opcode's byte.
    #[must_use]
    pub const fn as_byte(self) -> u8 {
        self as u8
    }

    /// Whether a server sends frames of this opcode.
    #[must_use]
    pub const fn is_server_to_client(self) -> bool {
        !matches!(
            self,
            Self::Connect
                | Self::ConnectWithSessionParameters
                | Self::ResetSession
                | Self::CancelRequest
                | Self::Ping
                | Self::ExecuteMql
        )
    }

    /// The opcode's name, as the framing page writes it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Connect => "Connect",
            Self::ResetSession => "ResetSession",
            Self::CancelRequest => "CancelRequest",
            Self::ConnectWithSessionParameters => "ConnectWithSessionParameters",
            Self::Ping => "Ping",
            Self::ExecuteMql => "ExecuteMql",
            Self::Pong => "Pong",
            Self::ChangeNotification => "ChangeNotification",
            Self::SchemaChanged => "SchemaChanged",
            Self::PluginNotification => "PluginNotification",
            Self::SessionTerminated => "SessionTerminated",
            Self::SubscriptionEnded => "SubscriptionEnded",
            Self::SessionEnded => "SessionEnded",
            Self::ServerGroup => "ServerGroup",
            Self::Ok => "Ok",
            Self::Error => "Error",
            Self::ResultEnd => "ResultEnd",
            Self::MqlOk => "MqlOk",
            Self::Row => "Row",
            Self::ResultSchema => "ResultSchema",
            Self::StatementAnnotations => "StatementAnnotations",
        }
    }
}

impl fmt::Display for Opcode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Appends a whole frame: the length, which counts the opcode and the body, the opcode and the body.
///
/// # Panics
///
/// When the body is longer than any frame may be; the frame builders check their bodies before they call it.
pub fn encode_frame(out: &mut Vec<u8>, opcode: Opcode, body: &[u8]) {
    let length = u32::try_from(body.len() + 1).expect("a frame body fits a 32-bit length");
    out.extend_from_slice(&length.to_le_bytes());
    out.push(opcode.as_byte());
    out.extend_from_slice(body);
}

/// A frame cut from the stream: its opcode byte and where its body lies in the reader's buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameSpan {
    /// The opcode byte, which may name no opcode.
    pub opcode: u8,
    /// The body's bytes in [`FrameReader::buffer`].
    pub body: Range<usize>,
}

/// Buffers the bytes of a stream and cuts them into frames: it checks a frame's length as soon as its four bytes
/// arrive, then waits for exactly that many bytes.
#[derive(Debug, Default)]
pub struct FrameReader {
    buf: Vec<u8>,
    start: usize,
}

impl FrameReader {
    /// A reader that has read nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends bytes read from the stream.
    pub fn feed(&mut self, data: &[u8]) {
        if self.start > 0 && (self.start == self.buf.len() || self.start >= self.buf.len() / 2) {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        self.buf.extend_from_slice(data);
    }

    /// The number of bytes read and not yet cut into a frame.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.start
    }

    /// The buffer a [`FrameSpan`]'s body lies in, until the next [`FrameReader::feed`].
    #[must_use]
    pub fn buffer(&self) -> &[u8] {
        &self.buf
    }

    /// Cuts the next complete frame, `None` until one has arrived. A length below 1 or above 16 777 216 is a framing
    /// fault.
    pub fn next_frame(&mut self) -> Result<Option<FrameSpan>, ProtocolError> {
        let pending = &self.buf[self.start..];
        if pending.len() < 4 {
            return Ok(None);
        }
        let length = i32::from_le_bytes([pending[0], pending[1], pending[2], pending[3]]);
        let Some(length) = usize::try_from(length).ok().filter(|n| (1..=MAX_FRAME_LENGTH).contains(n)) else {
            return Err(ProtocolError::new(
                FaultCategory::Framing,
                format!("a frame has the length {length}, outside 1 to {MAX_FRAME_LENGTH}"),
            ));
        };
        if pending.len() < 4 + length {
            return Ok(None);
        }
        let frame = FrameSpan { opcode: pending[4], body: self.start + 5..self.start + 4 + length };
        self.start += 4 + length;
        Ok(Some(frame))
    }

    /// Takes the end of the stream: a framing fault unless it ended between frames.
    pub fn end(&self) -> Result<(), ProtocolError> {
        match self.buffered() {
            0 => Ok(()),
            n => Err(ProtocolError::new(
                FaultCategory::Framing,
                format!("the stream ended inside a frame, {n} bytes into it"),
            )),
        }
    }
}
