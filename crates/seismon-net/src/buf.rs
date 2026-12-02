//! [`ServerMessageBuf`], a server message under construction.

use std::{io, ops::Range};

use bevy_log::{error, warn_once};

use super::*;

/// A server message under construction: a sequence of structured [`ServerCmd`]s, interleaved with
/// raw bytes written by QuakeC (`WriteByte` and friends).
///
/// Writes are recorded in call order, so encoding produces the same bytes as writing everything
/// into one byte buffer would. When the receiver is in the same process, the message can be
/// handed over without being encoded at all (see [`ServerMessageBuf::decode_into`]).
///
/// Each run of raw bytes must be a sequence of complete messages: QuakeC never relies on a
/// structured command to complete a message that it started with raw bytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerMessageBuf {
    /// The raw bytes of every [`Segment::Raw`].
    raw: Vec<u8>,
    segments: Vec<Segment>,
}

#[derive(Clone, Debug, PartialEq)]
enum Segment {
    Cmd(ServerCmd),
    /// A range of [`ServerMessageBuf::raw`].
    Raw(Range<usize>),
}

/// A segment of a [`ServerMessageBuf`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SegmentRef<'a> {
    Cmd(&'a ServerCmd),
    Raw(&'a [u8]),
}

impl ServerMessageBuf {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a structured command.
    pub fn push(&mut self, cmd: ServerCmd) {
        self.segments.push(Segment::Cmd(cmd));
    }

    /// Appends raw bytes.
    pub fn raw(&mut self) -> RawWriter<'_> {
        RawWriter { buf: self }
    }

    /// Appends raw bytes.
    pub fn extend_raw(&mut self, bytes: &[u8]) {
        self.write_raw_with(|raw| raw.extend_from_slice(bytes));
    }

    /// Appends whatever `write` appends to the raw byte buffer.
    fn write_raw_with(&mut self, write: impl FnOnce(&mut Vec<u8>)) {
        let start = self.raw.len();
        write(&mut self.raw);
        let end = self.raw.len();

        if start == end {
            return;
        }

        match self.segments.last_mut() {
            Some(Segment::Raw(range)) if range.end == start => range.end = end,
            _ => self.segments.push(Segment::Raw(start..end)),
        }
    }

    /// Appends the contents of `other`.
    pub fn append(&mut self, other: &ServerMessageBuf) {
        for segment in other.segments() {
            match segment {
                SegmentRef::Cmd(cmd) => self.push(cmd.clone()),
                SegmentRef::Raw(bytes) => self.extend_raw(bytes),
            }
        }
    }

    pub fn segments(&self) -> impl ExactSizeIterator<Item = SegmentRef<'_>> + '_ {
        self.segments.iter().map(|segment| match segment {
            Segment::Cmd(cmd) => SegmentRef::Cmd(cmd),
            Segment::Raw(range) => SegmentRef::Raw(&self.raw[range.clone()]),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Empties the buffer, keeping its allocations.
    pub fn clear(&mut self) {
        self.raw.clear();
        self.segments.clear();
    }

    /// Appends the encoding of this message under `protocol` to `out`.
    ///
    /// Commands that `protocol` can't represent are dropped.
    pub fn encode(&self, protocol: &dyn NetProtocol, out: &mut Vec<u8>) {
        for segment in self.segments() {
            match segment {
                SegmentRef::Cmd(cmd) => {
                    if let Err(e) = protocol.encode_server_cmd(cmd, out) {
                        warn_once!("Dropping message: {e}");
                    }
                }
                SegmentRef::Raw(bytes) => out.extend_from_slice(bytes),
            }
        }
    }

    /// Encodes this message under `protocol`.
    pub fn to_bytes(&self, protocol: &dyn NetProtocol) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.raw.len());
        self.encode(protocol, &mut out);
        out
    }

    /// Decodes this message without encoding it: structured commands are passed through as-is,
    /// and raw bytes are decoded with `decoder`.
    ///
    /// Raw bytes that fail to decode are malformed. The error is logged, and the rest of that run
    /// of raw bytes is skipped.
    pub fn decode_into(&self, decoder: &mut ServerCmdDecoder, out: &mut impl Extend<ServerCmd>) {
        for segment in self.segments() {
            match segment {
                SegmentRef::Cmd(cmd) => out.extend([cmd.clone()]),
                SegmentRef::Raw(bytes) => {
                    if let Err(e) = decoder.decode_all(bytes, out) {
                        error!("Malformed message written by QuakeC: {e}");
                    }
                }
            }
        }
    }
}

impl From<ServerCmd> for ServerMessageBuf {
    fn from(cmd: ServerCmd) -> Self {
        Self { raw: Vec::new(), segments: vec![Segment::Cmd(cmd)] }
    }
}

impl FromIterator<ServerCmd> for ServerMessageBuf {
    fn from_iter<T: IntoIterator<Item = ServerCmd>>(iter: T) -> Self {
        Self { raw: Vec::new(), segments: iter.into_iter().map(Segment::Cmd).collect() }
    }
}

impl Extend<ServerCmd> for ServerMessageBuf {
    fn extend<T: IntoIterator<Item = ServerCmd>>(&mut self, iter: T) {
        self.segments.extend(iter.into_iter().map(Segment::Cmd));
    }
}

/// Appends raw bytes to a [`ServerMessageBuf`]. See [`ServerMessageBuf::raw`].
pub struct RawWriter<'a> {
    buf: &'a mut ServerMessageBuf,
}

impl RawWriter<'_> {
    /// Writes with `protocol`'s encoding of a coordinate.
    pub fn write_coord(&mut self, protocol: &dyn NetProtocol, coord: f32) {
        self.buf.write_raw_with(|raw| protocol.write_coord(raw, coord));
    }

    /// Writes with `protocol`'s encoding of an angle.
    pub fn write_angle(&mut self, protocol: &dyn NetProtocol, angle: f32) {
        self.buf.write_raw_with(|raw| protocol.write_angle(raw, angle));
    }

    /// Writes with `protocol`'s encoding of an entity.
    pub fn write_entity(&mut self, protocol: &dyn NetProtocol, ent: u32) {
        self.buf.write_raw_with(|raw| protocol.write_entity(raw, ent));
    }
}

impl io::Write for RawWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buf.extend_raw(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
