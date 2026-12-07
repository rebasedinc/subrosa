use std::{fs, ops::ControlFlow, path::PathBuf};

use super::{Error, Reader, Writer, compress};
use crate::digest::{Sha256, Sink};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// The bytes that `input` inflates to, read in pieces of `size`, and the outcome.
fn inflate(input: &[u8], size: usize) -> (Vec<u8>, Result<(), Error>) {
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

/// Conformance (RFC 1951 and RFC 1952): zlib members inflate to zlib's decoded bytes, read whole, in 1000-byte chunks,
/// and one byte at a time. It covers each level and strategy, each kind of block, and each optional header field.
/// Catches wrong code, length, or distance tables, broken overlapping copies, unskipped header fields, and symbols or
/// block headers split across reads. `codes.gz` catches a copy from before the first byte, a lost high byte of a
/// `FEXTRA` length, and a code longer than the fast table that reads wrong or never ends. Oracle: the length and the
/// SHA-256 of zlib (`cases.txt`), and the tar of `tests/fixtures/tar` for the archive of cfg-if 1.0.4.
#[test]
fn members_of_zlib_inflate_to_the_bytes_of_zlib() {
    let cases = fs::read_to_string(fixture("gzip/cases.txt")).unwrap();
    for line in cases.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let [name, length, digest] = fields[..] else {
            panic!("{line}");
        };
        let input = fs::read(fixture(&format!("gzip/{name}"))).unwrap();
        for size in [input.len(), 1000, 1] {
            let (output, result) = inflate(&input, size);
            result.unwrap_or_else(|error| panic!("{name} in pieces of {size}: {error:?}"));
            assert_eq!(output.len().to_string(), length, "{name} in pieces of {size}");
            assert_eq!(
                Sha256::of(&output).to_string(),
                format!("sha256:{digest}"),
                "{name} in pieces of {size}"
            );
        }
    }
    let tar = fs::read(fixture("tar/cfg-if-1.0.4.tar")).unwrap();
    assert!(inflate(&fs::read(fixture("gzip/cfg-if-1.0.4.crate")).unwrap(), 4096).0 == tar);
}

/// Contract (RFC 1951 and RFC 1952): invalid members fail with the violated rule, as Cargo's `GzDecoder` rejects them.
/// Bytes after the member remain unread. A member cut after a whole symbol gives the byte of that symbol. Catches
/// omitted magic, method, reserved-flag, reserved-block, and code-count checks, unchecked stored-length complements,
/// copies before the first byte, wrong CRC-32 or length, truncated members, a symbol at the last bit of the input that
/// waits for more, bad repeats of code lengths, and a reserved distance code in the careful step. Oracle: RFC 1951 and
/// RFC 1952, and members derived by hand from those of zlib.
#[test]
fn broken_members_fail_with_their_rule() {
    let text = fs::read(fixture("gzip/text-6.gz")).unwrap();
    let stored = fs::read(fixture("gzip/text-0.gz")).unwrap();
    let patched = |base: &[u8], at: usize, byte: u8| {
        let mut bytes = base.to_vec();
        bytes[at] = byte;
        bytes
    };
    let last = text.len() - 1;
    // A fixed block whose first symbol copies from distance 1. Bits, least significant first: block header `1` then
    // `01`. Length 3 uses `0000001` (seven bits). Distance 1 uses `00000` (five bits).
    let mut copy = text[..10].to_vec();
    copy.extend([0b0000_0011, 0b0000_0010, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    // The first block of `text-6.gz` is dynamic. Its byte 10 with all five bits of HLIT set names 288 literal codes.
    // Hand-made blocks, with four bytes of zero after them. Dynamic blocks of 257 literal codes, whose code length
    // codes give 1 bit to 0 and to 16 or 18: the first code length is a repeat (16). Or two repeats of 138 zeros (18)
    // pass the 259 code lengths of 2 distance codes. A fixed block copies 3 bytes with the reserved distance code 30.
    let block = |bits: &[u8]| [&text[..10], bits, &[0; 4]].concat();
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (patched(&text, 0, 0x1e), "the input is not gzip"),
        (patched(&text, 2, 7), "the method of the member is not deflate"),
        (patched(&text, 3, 0x20), "the header sets a reserved flag"),
        (patched(&text, 10, 0x07), "a block has the reserved type"),
        (
            patched(&text, 10, text[10] | 0xf8),
            "a dynamic block has too many codes",
        ),
        (
            patched(&stored, 13, stored[13] ^ 1),
            "the length of a stored block does not match its complement",
        ),
        (block(&[0x05, 0x00, 0x02, 0x24]), "a repeat has no length before it"),
        (
            block(&[0x05, 0x01, 0x80, 0xe4, 0xff, 0x1f]),
            "a repeat passes the last code length",
        ),
        (block(&[0x03, 0x3e]), "a distance symbol is reserved"),
        (copy, "a copy reaches before the first byte"),
        (
            patched(&text, last - 7, text[last - 7] ^ 1),
            "the CRC-32 of the member does not match its bytes",
        ),
        (
            patched(&text, last, text[last] ^ 1),
            "the length of the member does not match its bytes",
        ),
        (text[..text.len() - 1].to_vec(), "the input ends inside the member"),
    ];
    for (input, rule) in cases {
        for size in [input.len(), 1] {
            assert_eq!(
                inflate(&input, size).1,
                Err(Error { rule }),
                "{rule} in pieces of {size}"
            );
        }
    }
    // A fixed block cut after the literal `a`: block header `1` then `01`, the code `10010001`, and five bits of zero.
    let cut = [&text[..10], &[0b0100_1011, 0b0000_0100]].concat();
    let rule = "the input ends inside the member";
    assert_eq!(inflate(&cut, cut.len()), (b"a".to_vec(), Err(Error { rule })));
    let mut after = text;
    after.extend(b"more bytes");
    let (output, result) = inflate(&after, after.len());
    assert_eq!((output.len(), result), (37_623, Ok(())));
}

/// Contract: a sink that returns `Break` stops the member at once. The reader gives
/// it no more bytes, and each later read and the finish fail with "the sink stopped the stream". After a sink stops
/// an expansion bomb, inflation exceeds the stop by at most one delivery. That bound is 1 MiB plus one copy's final
/// bytes, at most 258 bytes. Catches reading after `Break`, further sink calls after a stop, and successful finish
/// after a sink stop. Oracle: `bomb-6.gz`, 16 MiB of zeros from zlib (`make.py`), and the bound of the design.
#[test]
fn a_sink_stops_a_bomb_one_give_past_its_decision() {
    let bomb = fs::read(fixture("gzip/bomb-6.gz")).unwrap();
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
    assert_eq!(gives, 1);
    assert!((1 << 20..(1 << 20) + 258).contains(&given), "{given}");
}

/// Contract: `compress` gives one member that zlib inflates to its input. Equal inputs give equal bytes, at most 1.01
/// times the size of each reference archive. Random bytes, long literal codes, zeros, one byte, and no bytes inflate
/// back through our reader. Catches long codes, short lazy matches, wrong CRC-32 values, changed format bytes, and
/// rejected useful distant matches. Oracle: zlib, `make.py`, `cases.txt`, and the sizes of `text-9.gz` and of the
/// published `process-wrap 9.1.0` archive. `SUBROSA_BLESS=1` writes `sr-text.gz` again.
#[test]
fn the_deflate_writer_gives_what_zlib_inflates() {
    let read = |name: &str| fs::read(fixture(&format!("gzip/{name}"))).unwrap();
    for name in ["text-9.gz", "process-wrap-9.1.0.crate"] {
        let reference = read(name);
        let member = compress(&inflate(&reference, reference.len()).0);
        if name == "text-9.gz" {
            if std::env::var_os("SUBROSA_BLESS").is_some() {
                fs::write(fixture("gzip/sr-text.gz"), &member).unwrap();
            }
            assert!(
                member == read("sr-text.gz"),
                "the member of `text` differs from `sr-text.gz`"
            );
        }
        assert!(
            member.len() * 100 <= reference.len() * 101,
            "{name}: {} bytes, and the reference gives {}",
            member.len(),
            reference.len()
        );
    }
    for name in [
        "random-6.gz",
        "literals-6.gz",
        "zeros-6.gz",
        "short-6.gz",
        "empty-6.gz",
        "process-wrap-9.1.0.crate",
    ] {
        let input = read(name);
        let input = inflate(&input, input.len()).0;
        let member = compress(&input);
        let (output, result) = inflate(&member, member.len());
        assert_eq!(result, Ok(()), "{name}");
        assert!(output == input, "{name} inflates to other bytes");
    }
}

/// Format 2 stores each block of 16,383 literals when every byte pair recurs only at distance 32,768.
/// Catches a changed match distance or stored block after a slide. Python zlib verifies the trailer and the complete member.
#[test]
fn stored_blocks_keep_their_bytes_across_input_windows() {
    let period = (1u8..=255)
        .step_by(2)
        .flat_map(|step| (0u8..=255).map(move |byte| byte.wrapping_mul(step)));
    let input: Vec<_> = period.cycle().take(331_776).collect();
    let mut expected = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 2, 0xff];
    for (at, block) in input.chunks(16_383).enumerate() {
        let length = u16::try_from(block.len()).unwrap();
        expected.push(u8::from((at + 1) * 16_383 >= input.len()));
        expected.extend_from_slice(&length.to_le_bytes());
        expected.extend_from_slice(&(!length).to_le_bytes());
        expected.extend_from_slice(block);
    }
    expected.extend_from_slice(&[0xe0, 0x27, 0x1c, 0x84, 0, 0x10, 5, 0]);
    let mut writer = Writer::new(Vec::new());
    for bytes in input.chunks(8191) {
        writer.put(bytes);
    }
    let (member, length) = writer.finish().unwrap();
    assert_eq!(length, 331_776);
    assert!(member == expected, "the stored blocks or their trailer differ");
}
