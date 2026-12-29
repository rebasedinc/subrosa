//! A streaming reader of bzip2 files for custom toolchains.
//! The caller keeps the output private until the stream checks and the archive digest match.

use std::ops::ControlFlow;

pub use rscodec::bzip2::ErrorKind;
use rscodec::{
    bzip2::{Decoder, Limits, WORKSPACE_WORDS_MAX},
    stream::Status,
};

/// The decoder keeps one block and gives the sink at most 256 KiB at a time.
#[derive(Debug)]
pub struct Reader {
    decoder: Box<Decoder<Vec<u32>>>,
    output: Vec<u8>,
    ended: bool,
}

impl Reader {
    /// Bounds the compressed file and the combined output of all its streams.
    #[must_use]
    pub fn new(input_bytes: u64, output_bytes: u64) -> Self {
        let limits = Limits {
            input_bytes,
            output_bytes,
        };
        Self {
            decoder: Box::new(Decoder::new(vec![0; WORKSPACE_WORDS_MAX], limits)),
            output: vec![0; 256 << 10],
            ended: false,
        }
    }

    /// Gives each decoded part to `sink` in order. A refusal from the sink stops the read.
    ///
    /// # Errors
    ///
    /// The file breaks a bzip2 rule or exceeds a byte limit.
    pub fn read(&mut self, mut bytes: &[u8], sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>) -> Result<(), ErrorKind> {
        self.ended = false;
        // Each turn consumes the input or fills the output buffer.
        loop {
            let progress = self
                .decoder
                .decode(bytes, &mut self.output, usize::MAX)
                .map_err(|error| error.kind)?;
            bytes = &bytes[progress.read..];
            if progress.written > 0 && sink(&self.output[..progress.written]).is_break() {
                return Ok(());
            }
            match progress.status {
                Status::Output => {}
                Status::Input => return Ok(()),
                Status::Done => {
                    self.ended = true;
                    return Ok(());
                }
            }
        }
    }

    /// Checks that the file ended after a complete stream.
    ///
    /// # Errors
    ///
    /// The input ended early or the sink stopped the read.
    pub fn finish(&self) -> Result<(), ErrorKind> {
        if self.ended { Ok(()) } else { Err(ErrorKind::Truncated) }
    }
}
