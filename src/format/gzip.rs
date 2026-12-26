//! A streaming reader of one gzip member (RFC 1952), over the decoder of rscodec, and the writer of one member.
//! Inflates `.crate` and toolchain archives.
//!
//! The reader takes bytes as they come, from a download, and gives the inflated bytes to a sink in order. The member
//! ends with the CRC-32 and the length of its bytes, which the decoder checks, as the `GzDecoder` of Cargo does.
//! Bytes after the member are left, as that decoder leaves them. A sink can stop the member, so the reader inflates at
//! most one give of 256 KiB past the decision of its caller.
//!
//! The package writer feeds tar bytes into one gzip member as each file becomes available.
//! [`compress`] uses the same deflate encoder for a complete slice.

mod deflate;

use std::{
    io::{self, Write},
    ops::ControlFlow,
};

use rscodec::{
    deflate::ErrorKind::{BlockType, Code, CodeLengths, Distance, StoredLength},
    gzip::{
        self,
        ErrorKind::{Checksum, Deflate, Header, Length},
    },
    stream::Status,
    zlib,
};

use crate::digest::{Crc32, Sink};

/// The most inflated bytes of one give. The reader keeps the window of deflate, 32 KiB, in the same buffer.
const GIVE: usize = 256 << 10;

/// Why a member does not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// The rule that the member breaks.
    pub rule: &'static str,
}

const fn error(rule: &'static str) -> Error {
    Error { rule }
}

/// The rule that a refusal of rscodec names.
const fn broken(refusal: gzip::Error) -> Error {
    error(match (refusal.kind(), refusal.offset()) {
        (Header, 0 | 1) => "the input is not gzip",
        (Header, 2) => "the method of the member is not deflate",
        (Header, _) => "the header sets a reserved flag",
        (Deflate(BlockType), _) => "a block has the reserved type",
        (Deflate(StoredLength), _) => "the length of a stored block does not match its complement",
        (Deflate(CodeLengths), _) => "the code lengths of a block give no code",
        (Deflate(Code), _) => "a code names no length or distance",
        (Deflate(Distance), _) => "a copy reaches before the first byte",
        (Checksum, _) => "the CRC-32 of the member does not match its bytes",
        (Length, _) => "the length of the member does not match its bytes",
        _ => "the member breaks RFC 1952",
    })
}

/// The reader of one gzip member.
#[derive(Debug)]
pub struct Reader {
    member: Box<gzip::Decoder>,
    /// The window, then the inflated bytes.
    output: Vec<u8>,
    /// Where the next inflated byte goes in `output`.
    at: usize,
    /// The result, after the end of the member, a broken rule, or the stop of the sink.
    ended: Option<Result<(), Error>>,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            member: Box::new(gzip::Decoder::one_member()),
            output: vec![0; GIVE],
            at: 0,
            ended: None,
        }
    }
}

impl Reader {
    /// Reads `bytes` and gives each inflated byte to `sink`, in order. A sink returning `Break` stops the member and
    /// returns from the read immediately. Later reads and [`Reader::finish`] fail with "the sink stopped the stream".
    ///
    /// # Errors
    ///
    /// The [`Error`] of a broken rule. The reader then takes no more bytes. The sink can lack the last bytes before it.
    pub fn read(&mut self, mut bytes: &[u8], sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>) -> Result<(), Error> {
        // Each turn takes the rest of `bytes`, fills `output`, or ends the member.
        loop {
            if let Some(result) = self.ended {
                return result;
            }
            let progress = match self.member.decode_at(bytes, &mut self.output, self.at) {
                Ok(progress) => progress,
                Err(refusal) => {
                    self.ended = Some(Err(broken(refusal)));
                    continue;
                }
            };
            bytes = &bytes[progress.read..];
            let new = self.at..self.at + progress.written;
            self.at = new.end;
            if !new.is_empty() && sink(&self.output[new]).is_break() {
                self.ended = Some(Err(error("the sink stopped the stream")));
                return Ok(());
            }
            match progress.status {
                Status::Input => return Ok(()),
                Status::Output => self.at = self.member.slide(&mut self.output),
                Status::Done => self.ended = Some(Ok(())),
            }
        }
    }

    /// Checks that the member ended, with its trailer.
    ///
    /// # Errors
    ///
    /// The input ended inside the member, or an earlier read failed.
    pub fn finish(&self) -> Result<(), Error> {
        self.ended.unwrap_or(Err(error("the input ends inside the member")))
    }
}

/// The bytes of one zlib stream (RFC 1950) with no dictionary, at most `limit`. No byte follows its Adler-32.
pub(super) fn zlib(bytes: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut output = vec![0; limit];
    let progress = zlib::Decoder::new().decode(bytes, &mut output).ok()?;
    output.truncate(progress.written);
    (progress.status == Status::Done).then_some(output)
}

/// One gzip member of `bytes`: a header with no name, time 0, the flag of the best
/// compression, and an unknown system. Then our deflate stream, the CRC-32, and the length. The same bytes always give
/// the same member.
#[must_use]
pub fn compress(bytes: &[u8]) -> Vec<u8> {
    let mut writer = Writer::new(Vec::new());
    writer.put(bytes);
    writer.finish().expect("a vector accepts the gzip trailer").0
}

/// A gzip member with bounded input history and bounded compressed output.
pub(crate) struct Writer<W> {
    // The first I/O error ends all writes and returns to the caller at finish.
    out: io::Result<W>,
    encoder: deflate::Encoder,
    crc: Crc32,
    length: u64,
}

impl<W: Write> Writer<W> {
    pub(crate) fn new(out: W) -> Self {
        Self {
            out: Ok(out),
            encoder: deflate::Encoder::new(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 2, 0xff]),
            crc: Crc32::default(),
            length: 0,
        }
    }

    /// Writes the last block and the RFC 1952 trailer. Returns the sink and the uncompressed length.
    pub(crate) fn finish(self) -> io::Result<(W, u64)> {
        let mut out = self.out?;
        let mut last = self.encoder.finish();
        last.extend_from_slice(&self.crc.value().to_le_bytes());
        last.extend_from_slice(&self.length.to_le_bytes()[..4]);
        out.write_all(&last)?;
        out.flush()?;
        Ok((out, self.length))
    }
}

impl<W: Write> Sink for Writer<W> {
    fn put(&mut self, bytes: &[u8]) {
        let Ok(out) = &mut self.out else { return };
        // Draining complete bytes keeps both partial bits and the match history across input boundaries.
        for chunk in bytes.chunks(64 << 10) {
            self.encoder.compress(chunk);
            if let Err(error) = self.encoder.drain(out) {
                self.out = Err(error);
                return;
            }
        }
        self.crc.update(bytes);
        self.length += bytes.len() as u64;
    }
}

#[cfg(test)]
mod tests;
