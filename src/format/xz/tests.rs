use std::{
    fs,
    ops::{ControlFlow, Range},
    path::PathBuf,
};

use super::{Error, Reader, crc32};
use crate::digest::Sha256;

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/xz")
        .join(name);
    fs::read(path).unwrap()
}

/// The bytes that `input` decompresses to, read in pieces of `size`, and the outcome.
fn decompress(input: &[u8], size: usize) -> (Vec<u8>, Result<(), Error>) {
    let (mut reader, mut output) = (Reader::default(), Vec::new());
    for piece in input.chunks(size.max(1)) {
        if let Err(error) = reader.read(piece, &mut |bytes| {
            output.extend_from_slice(bytes);
            ControlFlow::Continue(())
        }) {
            return (output, Err(error));
        }
    }
    (output, reader.finish())
}

/// `bytes` with the CRC-32 of `bytes[range]` at `at`, so that a check after the CRC-32 decides.
fn sealed(mut bytes: Vec<u8>, range: Range<usize>, at: usize) -> Vec<u8> {
    let crc = crc32(&bytes[range]).to_le_bytes();
    bytes[at..at + 4].copy_from_slice(&crc);
    bytes
}

/// `bytes` with `byte` at `at`.
fn patched(base: &[u8], at: usize, byte: u8) -> Vec<u8> {
    let mut bytes = base.to_vec();
    bytes[at] = byte;
    bytes
}

/// Conformance (the .xz file format 1.2.1): each stream that xz-utils wrote decompresses to the bytes of `xz -dc`, read
/// whole, in pieces of 1000 bytes, and one byte at a time. The streams cover each check that the reader verifies,
/// blocks with their sizes, a window that wraps, the range of the literal properties, a stored chunk, no block, and
/// each kind of chunk reset. Catches a wrong model, distance, length, or literal context, a copy that wraps or overlaps
/// wrongly, a reset that drops state, a part cut at the end of a read, a wrong state after a short rep that follows a
/// match, and the rest of a match that the window cut and lost. Oracle: the length and the SHA-256 of `xz -dc`
/// (`cases.txt`).
#[test]
fn streams_of_xz_utils_decompress_to_the_bytes_of_xz_utils() {
    let cases = fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/xz/cases.txt"));
    for line in cases.unwrap().lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let [name, length, digest] = fields[..] else {
            panic!("{line}");
        };
        let input = fixture(name);
        let sizes: &[usize] = if name == "bomb-6.xz" {
            &[input.len()]
        } else {
            &[input.len(), 1000, 1]
        };
        for &size in sizes {
            let (output, result) = decompress(&input, size);
            result.unwrap_or_else(|error| panic!("{name} in pieces of {size}: {error:?}"));
            assert_eq!(output.len().to_string(), length, "{name} in pieces of {size}");
            assert_eq!(
                Sha256::of(&output).to_string(),
                format!("sha256:{digest}"),
                "{name} in pieces of {size}"
            );
        }
    }
}

/// Contract (the .xz file format 1.2.1, and the LZMA2 rules of liblzma): a stream that breaks a rule fails with that
/// rule. A chunk that passes a size of its block header fails before the sink gets its bytes. Bytes after the stream
/// are left, and a dictionary of 1 GiB reads. Catches a check that a decoder skips in a header, a chunk, or the parts
/// after the chunks, a chunk that decodes before the sizes of its header are checked, a bound on the product of `lc`
/// and `lp` in place of their sum, a stored chunk that passes the end of a window, and a cut match that loses its rest
/// or passes its chunk. Oracle: the format, the rules of liblzma, and streams that xz-utils wrote, changed by hand.
#[test]
fn broken_streams_fail_with_their_rule() {
    let text = fixture("text-crc32.xz");
    let threads = fixture("text-threads.xz");
    let chunks = fixture("chunks.xz");
    // `text-crc32.xz` layout: stream header 0..12, block header 12..24, and chunk 24..5835 with properties at 29.
    // Padding is at 5835. Check spans 5836..5840, index 5840..5852, and footer 5852..5864.
    let (index, footer) = (5840, text.len() - 12);
    // A block of `chunk` after the headers of `text-crc32.xz`.
    let block = |chunk: &[u8]| [&text[..24], chunk].concat();
    // A chunk that starts with a rep match of distance 1: its code of ones takes the bit 1 at each decision.
    let rep = [0x00, 0x00, 0x00, 0x04, 0x5d, 0x00, 0xff, 0xff, 0xff, 0xff];
    // Stored chunks of 1, 65,536, and 65,534 bytes: the second passes the end of the first window of 64 KiB, and the
    // third stops 1 byte before the end of the second window. Then `rep` with properties: the end of the window cuts
    // its match of 273 bytes after 1 byte. With 2 bytes, the rest passes the chunk. With 273, the rest fits.
    let stored = [
        &[0x01, 0x00, 0x00, b'a', 0x02, 0xff, 0xff][..],
        &[0; 65_536],
        &[0x02, 0xff, 0xfd],
        &[0; 65_534],
    ];
    let cut = |unpacked: [u8; 2]| block(&[&stored.concat()[..], &[0xc0], &unpacked, &rep[2..]].concat());
    // `chunks.xz` with its second chunk (control 0xc0 at 35) set to reset only the state, with no properties byte.
    let unset = [&chunks[..35], &[0xa0], &chunks[36..40], &chunks[41..]].concat();
    // The chunk with one more byte of data than its range coder takes.
    let mut long = text[..5834].to_vec();
    long[28] += 1;
    long.push(0);
    // `text-threads.xz`: its first block header (12..28) names 1,511 compressed bytes (14..16) and 8,192 bytes (16..18).
    // Its first chunk takes 1,510 bytes and gives 8,192. A header that names fewer stops the chunk before it decodes.
    let small = sealed([&threads[..16], &[0xff, 0x3f], &threads[18..]].concat(), 12..24, 24);
    let short = sealed(patched(&threads, 14, 0xe5), 12..24, 24);
    let large = sealed(patched(&threads, 14, 0xe8), 12..24, 24);
    // The size of 8,192 bytes in three bytes with a last byte of zero, where two bytes hold it.
    let overlong = [&threads[..17], &[0xc0, 0x00], &threads[18..21], &threads[22..]].concat();
    let mut record = text.clone();
    record[index + 3] ^= 1;
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (patched(&text, 0, 0), "the input is not xz"),
        (
            patched(&text, 8, text[8] ^ 1),
            "the CRC-32 of the stream flags does not match them",
        ),
        (
            sealed(patched(&text, 7, 0x11), 6..8, 8),
            "the stream flags set a reserved bit",
        ),
        (
            fixture("text-crc64.xz"),
            "the stream has a CRC-64 check, which subrosa does not verify",
        ),
        (
            sealed(patched(&text, 7, 0x02), 6..8, 8),
            "the stream has a check of a reserved ID",
        ),
        (
            patched(&text, 20, text[20] ^ 1),
            "the CRC-32 of a block header does not match it",
        ),
        (
            sealed(patched(&text, 13, 0x04), 12..20, 20),
            "a block header sets a reserved flag",
        ),
        (sealed(overlong, 12..24, 24), "a size of a block header does not read"),
        (fixture("text-x86.xz"), "a block has a filter other than LZMA2"),
        (
            sealed(patched(&text, 13, 0x01), 12..20, 20),
            "a block has a filter other than LZMA2",
        ),
        (
            sealed(patched(&text, 15, 2), 12..20, 20),
            "the properties of LZMA2 are not one byte",
        ),
        (
            sealed(patched(&text, 16, 41), 12..20, 20),
            "the dictionary size of LZMA2 is out of range",
        ),
        (
            sealed(patched(&text, 16, 40), 12..20, 20),
            "the dictionary of a block is larger than the reader allows",
        ),
        (
            sealed(patched(&text, 17, 1), 12..20, 20),
            "the padding of a block header is not zero",
        ),
        (patched(&text, 24, 0x03), "a chunk has a reserved control byte"),
        (
            patched(&text, 24, 0xc0),
            "the first chunk of a block does not reset the dictionary",
        ),
        (unset, "a chunk after a dictionary reset does not set the properties"),
        // `lc` 1 and `lp` 4: their sum passes 4, and their product does not.
        (patched(&text, 29, 37), "the properties of a chunk are out of range"),
        (
            patched(&text, 30, 1),
            "the range coder of a chunk does not start with a zero byte",
        ),
        (long, "the range coder of a chunk does not end with its data"),
        (
            block(&[&[0xe0], &rep[..]].concat()),
            "a match reaches before the first byte of the dictionary",
        ),
        (cut([0x00, 0x01]), "a match passes the end of its chunk"),
        (
            cut([0x01, 0x10]),
            "the range coder of a chunk does not end with its data",
        ),
        (patched(&text, 5835, 1), "the padding of a block is not zero"),
        (
            patched(&text, 5836, text[5836] ^ 1),
            "the check of a block does not match its bytes",
        ),
        (
            patched(&fixture("text-sha256.xz"), 5836, 0x88 ^ 1),
            "the check of a block does not match its bytes",
        ),
        (large, "a block does not match the compressed size of its header"),
        (
            sealed(record, index..index + 8, index + 8),
            "the index does not match the blocks",
        ),
        (
            patched(&text, footer, text[footer] ^ 1),
            "the CRC-32 of the stream footer does not match it",
        ),
        (
            patched(&text, text.len() - 1, 0),
            "the stream footer does not end with its magic",
        ),
        (
            sealed(patched(&text, footer + 9, 0), footer + 4..footer + 10, footer),
            "the stream flags of the footer differ from those of the header",
        ),
        (
            sealed(patched(&text, footer + 4, 3), footer + 4..footer + 10, footer),
            "the stream footer does not match the size of the index",
        ),
        (text[..text.len() - 1].to_vec(), "the input ends inside the stream"),
    ];
    for (input, rule) in cases {
        for size in [input.len(), 1] {
            assert_eq!(
                decompress(&input, size).1,
                Err(Error { rule }),
                "{rule} in pieces of {size}"
            );
        }
    }
    for (input, rule) in [
        (small, "a block does not match the uncompressed size of its header"),
        (short, "a block does not match the compressed size of its header"),
    ] {
        assert_eq!(
            decompress(&input, input.len()),
            (Vec::new(), Err(Error { rule })),
            "{rule}"
        );
    }
    let bound = sealed(patched(&text, 16, 36), 12..20, 20);
    let mut after = text;
    after.extend(b"more bytes");
    for input in [after, bound] {
        let (output, result) = decompress(&input, input.len());
        assert_eq!((output.len(), result), (37_623, Ok(())));
    }
}

/// Contract: the reader gives the bytes of each chunk as it decodes them. So an expansion bomb holds no more than its
/// window and one chunk. 9,888 bytes of `bomb-6.xz` decompress to 64 MiB of zeros, and the largest piece is its largest
/// chunk. Catches a reader that holds its output until the stream ends. Oracle: the chunks of
/// `bomb-6.xz`, read by hand: one of 2,096,914 bytes, then 32 of at most 2,096,913.
#[test]
fn an_expansion_bomb_gives_its_bytes_one_chunk_at_a_time() {
    let (mut reader, mut length, mut largest, mut zeros) = (Reader::default(), 0, 0, true);
    let bomb = fixture("bomb-6.xz");
    let result = reader.read(&bomb, &mut |bytes| {
        length += bytes.len();
        largest = largest.max(bytes.len());
        zeros &= bytes.iter().all(|&byte| byte == 0);
        ControlFlow::Continue(())
    });
    assert_eq!((result, reader.finish()), (Ok(()), Ok(())));
    assert_eq!((length, largest, zeros), (64 << 20, 2_096_914, true));
}

/// Contract: a sink that returns `Break` stops the stream at once. The reader gives
/// it no more bytes, and each later read and the finish fail with "the sink stopped the stream". So an expansion bomb
/// that its sink stops decodes at most one chunk past the stop. Catches reading after `Break`, further sink calls
/// after a stop, and successful finish after a sink stop. Oracle: the first chunk of `bomb-6.xz`, 2,096,914 bytes,
/// read by hand.
#[test]
fn a_sink_stops_a_bomb_one_chunk_past_its_decision() {
    let bomb = fixture("bomb-6.xz");
    let (mut reader, mut gives, mut given) = (Reader::default(), 0, 0);
    let mut stop = |bytes: &[u8]| {
        gives += 1;
        given += bytes.len();
        ControlFlow::Break(())
    };
    assert_eq!(reader.read(&bomb, &mut stop), Ok(()));
    let stopped = Err(Error {
        rule: "the sink stopped the stream",
    });
    assert_eq!((reader.read(&bomb, &mut stop), reader.finish()), (stopped, stopped));
    assert_eq!((gives, given), (1, 2_096_914));
}
