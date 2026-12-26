use std::{fs, ops::ControlFlow, path::PathBuf};

use rscodec::xz::ErrorKind;

use super::Reader;
use crate::digest::{Crc32, Sha256};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/xz")
        .join(name);
    fs::read(path).unwrap()
}

/// The bytes that `input` decompresses to, read in pieces of `size`, and the outcome.
fn decompress(input: &[u8], size: usize) -> (Vec<u8>, Result<(), ErrorKind>) {
    let (mut reader, mut output) = (Reader::default(), Vec::new());
    for piece in input.chunks(size) {
        if let Err(error) = reader.read(piece, &mut |bytes| {
            output.extend_from_slice(bytes);
            ControlFlow::Continue(())
        }) {
            return (output, Err(error));
        }
    }
    (output, reader.finish())
}

/// Conformance (the .xz file format 1.2.1): each stream that xz-utils wrote decompresses to the bytes of `xz -dc`, read
/// whole, in pieces of 1000 bytes, and one byte at a time. The streams cover each check and no check, blocks with their
/// sizes, a filter before LZMA2, a window that wraps, the range of the literal properties, a stored chunk, no block, and
/// each kind of chunk reset. Catches a window of the wrong size, a refused check, and bytes that the reader loses or
/// repeats between two reads or two gives. Oracle: the length and the SHA-256 of `xz -dc` (`cases.txt`).
#[test]
fn streams_of_xz_utils_decompress_to_the_bytes_of_xz_utils() {
    let cases = String::from_utf8(fixture("cases.txt")).unwrap();
    for line in cases.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let [name, length, digest] = fields[..] else {
            panic!("{line}");
        };
        let input = fixture(name);
        for size in [input.len(), 1000, 1] {
            let (output, result) = decompress(&input, size);
            assert_eq!(result, Ok(()), "{name} in pieces of {size}");
            assert_eq!(output.len().to_string(), length, "{name} in pieces of {size}");
            assert_eq!(
                Sha256::of(&output).to_string(),
                format!("sha256:{digest}"),
                "{name} in pieces of {size}"
            );
        }
    }
}

/// Contract: a stream that breaks a rule or that is cut fails with its cause. Bytes after the stream are left, and a
/// dictionary of 1 GiB reads. Catches a corrupt or cut download that unpacks, a header that makes the reader ask for
/// 1.5 GiB of memory, and a refusal of the bytes after a stream. Oracle: the format, and `text-crc32.xz` of xz-utils,
/// changed by hand. Its block header is at 12..24 with the dictionary at 16, and the check of its block is at 5836.
#[test]
fn broken_and_cut_streams_fail_with_their_cause() {
    let text = fixture("text-crc32.xz");
    let dictionary = |code: u8| {
        let mut bytes = text.clone();
        bytes[16] = code;
        let mut crc = Crc32::default();
        crc.update(&bytes[12..20]);
        bytes[20..24].copy_from_slice(&crc.value().to_le_bytes());
        bytes
    };
    let mut corrupt = text.clone();
    corrupt[5836] ^= 1;
    for (input, cause) in [
        (&b"no stream of xz"[..], ErrorKind::Header),
        (&corrupt, ErrorKind::BlockCheck),
        (&dictionary(37), ErrorKind::Dictionary(3 << 29)),
        (&text[..20], ErrorKind::Truncated),
        (&text[..text.len() - 1], ErrorKind::Truncated),
    ] {
        for size in [input.len(), 1] {
            assert_eq!(decompress(input, size).1, Err(cause), "in pieces of {size}");
        }
    }
    for input in [[&text[..], b"more bytes"].concat(), dictionary(36)] {
        let (output, result) = decompress(&input, input.len());
        assert_eq!((output.len(), result), (37_623, Ok(())));
    }
}

/// Contract: the reader gives at most 256 KiB at a time, and a sink that returns `Break` gets no more bytes and no good
/// finish. So an expansion bomb of 9,888 bytes holds no more than its window and one give. Catches a reader that holds
/// its output until the stream ends, and one that reads on after a stop. Oracle: `bomb-6.xz` holds 64 MiB of zeros.
#[test]
fn a_bomb_gives_bounded_pieces_and_stops_with_its_sink() {
    let bomb = fixture("bomb-6.xz");
    let read = |flow: ControlFlow<()>| {
        let (mut reader, mut gives, mut given) = (Reader::default(), 0, 0);
        let result = reader.read(&bomb, &mut |bytes| {
            gives += 1;
            given += bytes.len();
            flow
        });
        (gives, given, result, reader.finish())
    };
    assert_eq!(read(ControlFlow::Continue(())), (256, 64 << 20, Ok(()), Ok(())));
    assert_eq!(
        read(ControlFlow::Break(())),
        (1, 256 << 10, Ok(()), Err(ErrorKind::Truncated))
    );
}
