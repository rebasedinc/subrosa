//! A streaming reader of one xz stream (format 1.2.1), over the decoder of rscodec. Decompresses Rust dist toolchain
//! archives.
//!
//! The reader takes bytes as they come, from a download, and gives the decompressed bytes to a sink in order. The
//! decoder verifies the check that the stream names. A stream with no check also reads, because the Rust dist writes
//! none and names the SHA-256 of each archive. The window has the size of the dictionary that the first block names, at
//! most 1 GiB. Bytes after the stream are left, as the `XzDecoder` of rustup leaves them. A sink can stop the stream, so
//! the reader decompresses at most one give of 256 KiB past the decision of its caller.

use std::{mem, ops::ControlFlow};

pub use rscodec::xz::ErrorKind;
use rscodec::{
    stream::Status,
    xz::{BlockChecks, Decoder, Limits},
};

/// The most decompressed bytes of one give.
const GIVE: usize = 256 << 10;

/// The largest dictionary that a stream may name: eight times the 128 MiB of the Rust dist.
const DICTIONARY: u32 = 1 << 30;

/// The caller bounds the bytes: a download ends, and the entries of an archive have a bound.
const UNBOUNDED: Limits = Limits {
    input_bytes: u64::MAX,
    output_bytes: u64::MAX,
};

/// The reader of one xz stream.
#[derive(Debug, Default)]
pub struct Reader {
    /// The first bytes of the stream, until they name its dictionary: fewer than 1,036.
    head: Vec<u8>,
    decoder: Option<Box<Decoder<Vec<u8>>>>,
    output: Vec<u8>,
    ended: bool,
}

impl Reader {
    /// Reads `bytes` and gives each decompressed byte to `sink`, in order. A sink returning `Break` stops the stream and
    /// returns from the read immediately. Then [`Reader::finish`] fails, and the caller reads no more.
    ///
    /// # Errors
    ///
    /// The rule that the stream breaks, also in each later read. The sink can lack the last bytes before it.
    pub fn read(&mut self, bytes: &[u8], sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>) -> Result<(), ErrorKind> {
        let head;
        let (decoder, mut bytes) = match &mut self.decoder {
            Some(decoder) => (decoder, bytes),
            None => {
                self.head.extend_from_slice(bytes);
                let checks = BlockChecks::AllowNone;
                let Some(size) = checks.dictionary_bytes(&self.head)? else {
                    return Ok(());
                };
                if size > DICTIONARY {
                    return Err(ErrorKind::Dictionary(size));
                }
                head = mem::take(&mut self.head);
                self.output = vec![0; GIVE];
                let decoder = Decoder::with_checks(vec![0; size as usize], UNBOUNDED, checks);
                (self.decoder.insert(Box::new(decoder.one_stream())), &head[..])
            }
        };
        // Each turn takes the rest of `bytes`, fills `output`, or ends the stream.
        loop {
            let progress = decoder
                .decode(bytes, &mut self.output, usize::MAX)
                .map_err(|refusal| refusal.kind)?;
            bytes = &bytes[progress.read..];
            if progress.written > 0 && sink(&self.output[..progress.written]).is_break() {
                return Ok(());
            }
            match progress.status {
                Status::Input => return Ok(()),
                Status::Output => {}
                Status::Done => {
                    self.ended = true;
                    return Ok(());
                }
            }
        }
    }

    /// Checks that the stream ended, with its footer.
    ///
    /// # Errors
    ///
    /// The input ended inside the stream, a read failed, or the sink stopped the stream.
    pub fn finish(&self) -> Result<(), ErrorKind> {
        if self.ended { Ok(()) } else { Err(ErrorKind::Truncated) }
    }
}

#[cfg(test)]
mod tests;
