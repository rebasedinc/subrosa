use std::borrow::Cow;

use super::{Decoder, Encoder, Error, INITIAL, Indexing};
use crate::format::json::{Event, Reader};

/// The bytes of the hex text `hex`.
fn bytes(hex: &str) -> Vec<u8> {
    (hex.as_bytes().chunks(2))
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

/// The hex text of `bytes`.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Each field that `decoder` reads from `block`, as `name: value`.
fn decoded(decoder: &mut Decoder, block: &[u8]) -> Result<Vec<String>, Error> {
    let mut fields = Vec::new();
    decoder.decode(block, &mut |name, value| {
        fields.push(format!(
            "{}: {}",
            String::from_utf8_lossy(name),
            String::from_utf8_lossy(value)
        ));
    })?;
    Ok(fields)
}

/// The fields of the requests of RFC 7541, Appendix C.3 and C.4.
const REQUESTS: [&[&str]; 3] = [
    &[
        ":method: GET",
        ":scheme: http",
        ":path: /",
        ":authority: www.example.com",
    ],
    &[
        ":method: GET",
        ":scheme: http",
        ":path: /",
        ":authority: www.example.com",
        "cache-control: no-cache",
    ],
    &[
        ":method: GET",
        ":scheme: https",
        ":path: /index.html",
        ":authority: www.example.com",
        "custom-key: custom-value",
    ],
];

/// The fields of the responses of RFC 7541, Appendix C.5 and C.6.
const RESPONSES: [&[&str]; 3] = [
    &[
        ":status: 302",
        "cache-control: private",
        "date: Mon, 21 Oct 2013 20:13:21 GMT",
        "location: https://www.example.com",
    ],
    &[
        ":status: 307",
        "cache-control: private",
        "date: Mon, 21 Oct 2013 20:13:21 GMT",
        "location: https://www.example.com",
    ],
    &[
        ":status: 200",
        "cache-control: private",
        "date: Mon, 21 Oct 2013 20:13:22 GMT",
        "location: https://www.example.com",
        "content-encoding: gzip",
        "set-cookie: foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1",
    ],
];

/// The requests of C.4, with Huffman codes.
const C4: [&str; 3] = [
    "828684418cf1e3c2e5f23a6ba0ab90f4ff",
    "828684be5886a8eb10649cbf",
    "828785bf408825a849e95ba97d7f8925a849e95bb8e8b4bf",
];

/// The responses of C.6, with Huffman codes, in a table of 256 bytes. The first block starts with the update to 256.
/// The second block Huffman-codes `307` at a tie of 3 bytes. subrosa writes the raw `307` of C.5 there, which the decoder
/// copies with no work.
const C6: [&str; 3] = [
    "3fe101488264025885aec3771a4b6196d07abe941054d444a8200595040b8166e082a62d1bff6e919d29ad171863c78f0b97c8e9ae82ae43d3",
    "4883640effc1c0bf",
    "88c16196d07abe941054d444a8200595040b8166e084a62d1bffc05a839bd9ab77ad94e7821dd7f2e6c7b335dfdfcd5b3960d5af27087f3672c1ab270fb5291f9587316065c003ed4ee5b1063d5007",
];

/// Contract (RFC 7541, Appendix C): decodes example blocks with the dynamic tables built by earlier blocks. Includes
/// eviction from a 256-byte table. An encoder indexing every field reproduces the Huffman examples byte for byte.
/// Uses field indices when present, otherwise literals with first matching name indices. Huffman-codes strings only
/// when shorter. Ties stay raw. After a limit of 256 its first block starts with the update to 256, which the
/// examples leave out. Catches incorrect prefixes or representations and dynamic indices counted from oldest entries.
/// Catches incorrect eviction choices or sizes. Catches raw strings when Huffman is shorter, Huffman ties, and lost
/// updates. Oracle: the blocks of RFC 7541, Appendix C, and the update `3fe101` derived by hand from Sections 5.1 and
/// 6.3.
#[test]
fn the_examples_of_rfc_7541_decode_and_encode() {
    for (block, field) in [
        (
            "400a637573746f6d2d6b65790d637573746f6d2d686561646572",
            "custom-key: custom-header",
        ),
        ("040c2f73616d706c652f70617468", ":path: /sample/path"),
        ("100870617373776f726406736563726574", "password: secret"),
        ("82", ":method: GET"),
    ] {
        let mut decoder = Decoder::new(INITIAL, 1 << 16);
        assert_eq!(decoded(&mut decoder, &bytes(block)), Ok(vec![field.to_owned()]));
    }
    let c3 = [
        "828684410f7777772e6578616d706c652e636f6d",
        "828684be58086e6f2d6361636865",
        "828785bf400a637573746f6d2d6b65790c637573746f6d2d76616c7565",
    ];
    let c5 = [
        "3fe1014803333032580770726976617465611d4d6f6e2c203231204f637420323031332032303a31333a323120474d546e1768747470733a2f2f7777772e6578616d706c652e636f6d",
        "4803333037c1c0bf",
        "88c1611d4d6f6e2c203231204f637420323031332032303a31333a323220474d54c05a04677a69707738666f6f3d4153444a4b48514b425a584f5157454f50495541585157454f49553b206d61782d6167653d333630303b2076657273696f6e3d31",
    ];
    for (blocks, lists, limit) in [
        (c3, REQUESTS, INITIAL),
        (C4, REQUESTS, INITIAL),
        (c5, RESPONSES, 256),
        (C6, RESPONSES, 256),
    ] {
        let mut decoder = Decoder::new(limit, 1 << 16);
        for (block, fields) in blocks.iter().zip(lists) {
            assert_eq!(
                decoded(&mut decoder, &bytes(block)),
                Ok(fields.iter().map(|&field| field.to_owned()).collect())
            );
        }
    }
    let c6 = [C6[0], "4803333037c1c0bf", C6[2]];
    for (blocks, lists, limit) in [(C4, REQUESTS, INITIAL), (c6, RESPONSES, 256)] {
        let mut encoder = Encoder::default();
        encoder.limit(limit);
        for (block, fields) in blocks.iter().zip(lists) {
            let fields: Vec<(&[u8], &[u8], Indexing)> = (fields.iter())
                .map(|field| field.split_once(": ").unwrap())
                .map(|(name, value)| (name.as_bytes(), value.as_bytes(), Indexing::Incremental))
                .collect();
            let mut out = Vec::new();
            encoder.encode(&fields, &mut out);
            assert_eq!(hex(&out), *block);
        }
    }
}

/// Contract (RFC 7541, Appendix B): the Huffman code that the RFC gives each byte decodes to that byte, and a string
/// that holds EOS fails. Catches incorrect code lengths shifting later canonical codes. Catches decoders accepting
/// EOS as a symbol. Oracle: each row of Appendix B as the RFC text writes it.
#[test]
fn each_huffman_code_decodes_as_rfc_7541_writes_it() {
    let rows = include_str!("../../../../tests/fixtures/hpack/rfc7541-huffman.txt");
    assert_eq!(rows.lines().count(), 257);
    for row in rows.lines() {
        // The symbol is the number in parentheses. A symbol such as `(` comes before it in quotes.
        let symbol: u16 = (row.match_indices('('))
            .find_map(|(at, _)| row.get(at + 1..)?.split_once(')')?.0.trim().parse().ok())
            .unwrap();
        let (head, length) = row.rsplit_once('[').unwrap();
        let length: u32 = length.trim_end_matches(']').trim().parse().unwrap();
        let code = u64::from_str_radix(head.split_whitespace().last().unwrap(), 16).unwrap();
        // Pad to a whole byte with the first bits of EOS, each 1.
        let padding = (8 - length % 8) % 8;
        let padded = (code << padding) | ((1 << padding) - 1);
        let count = (length + padding) / 8;
        let value = &padded.to_be_bytes()[8 - count as usize..];
        // A literal without indexing: the raw name `x`, then the Huffman-coded value.
        let mut block = vec![0x00, 0x01, b'x', 0x80 | u8::try_from(count).unwrap()];
        block.extend_from_slice(value);
        let mut fields = Vec::new();
        let decoded = Decoder::new(INITIAL, 1 << 16).decode(&block, &mut |_, value| fields.push(value.to_vec()));
        match u8::try_from(symbol) {
            Ok(byte) => assert_eq!((decoded, fields), (Ok(()), vec![vec![byte]]), "{row}"),
            Err(_) => assert_eq!(decoded, Err(Error::Huffman), "{row}"),
        }
    }
}

/// The cases of a story of hpack-test-case: the limit before each one, its block, and its fields as `name: value`.
fn story(text: &[u8]) -> Vec<(Option<usize>, Vec<u8>, Vec<String>)> {
    let mut reader = Reader::new(text).unwrap();
    let (mut cases, mut depth) = (Vec::new(), 0);
    while let Some(event) = reader.next_event().unwrap() {
        match event {
            // A case is an object in the array `cases` of the top object.
            Event::ObjectStart | Event::ArrayStart => {
                depth += 1;
                if depth == 3 {
                    cases.push((None, Vec::new(), Vec::new()));
                }
            }
            Event::ObjectEnd | Event::ArrayEnd => depth -= 1,
            Event::Key(key) if depth == 3 => {
                let case: &mut (Option<usize>, Vec<u8>, Vec<String>) = cases.last_mut().unwrap();
                match key.decode().as_ref() {
                    // `null` is the default size, as no key is.
                    "header_table_size" => case.0 = reader.next_u64().map(|size| usize::try_from(size).unwrap()),
                    "wire" => case.1 = bytes(&reader.next_string::<Cow<'_, str>>().unwrap()),
                    "headers" => loop {
                        match reader.next_event().unwrap().unwrap() {
                            Event::Key(name) => {
                                let value = reader.next_string::<Cow<'_, str>>().unwrap();
                                case.2.push(format!("{}: {value}", name.decode()));
                            }
                            Event::ArrayEnd => break,
                            _ => {}
                        }
                    },
                    _ => reader.skip_value().unwrap(),
                }
            }
            _ => {}
        }
    }
    cases
}

/// Contract (RFC 7541): decodes request and response blocks from four other encoders in story order. Each block uses
/// the table built by previous blocks. One encoder changes the size of its table between blocks. Catches field or
/// table-state changes across blocks. Includes incorrect entry sizes, late or incorrect size updates, and
/// representations or Huffman codes absent from RFC examples. Oracle: the fields of each case of hpack-test-case,
/// which each encoder took as its input.
#[test]
fn the_blocks_of_other_encoders_decode_to_their_fields() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/hpack/hpack-test-case");
    for encoder in [
        "go-hpack",
        "haskell-http2-linear-huffman",
        "nghttp2-change-table-size",
        "swift-nio-hpack-plain-text",
    ] {
        for name in ["story_15.json", "story_24.json"] {
            let cases = story(&std::fs::read(format!("{root}/{encoder}/{name}")).unwrap());
            assert!(cases.len() >= 10, "{encoder}/{name}");
            let limit = cases.iter().filter_map(|case| case.0).fold(INITIAL, usize::max);
            let mut decoder = Decoder::new(limit, usize::MAX);
            for (index, (_, block, fields)) in cases.iter().enumerate() {
                assert_eq!(
                    decoded(&mut decoder, block).as_ref(),
                    Ok(fields),
                    "{encoder}/{name} case {index}"
                );
            }
        }
    }
}

/// Contract: blocks that no encoder can write for this decoder fail with reasons. Follows RFC 7541 Sections 4.2, 4.4,
/// 5.1, 5.2, 6 and RFC 9113 Section 6.5.2. Catches block overreads, integer overflow, and field indices of zero or
/// beyond tables. Catches an entry larger than the table that stays in it. Catches an eviction that counts the size
/// wrong, so an index past the table finds an entry. Catches accepted eight-bit padding (`0` five times, then `ff`) or
/// padding containing zero bits. Catches updates after fields or above limits and missing updates after limit
/// decreases. Catches repeated indexed entries bypassing list bounds. Oracle: each block derived by hand from the RFC.
/// In a table of 41 bytes (`3f0a`), `:method: GET` takes 42 bytes and empties it. In a table of 102 bytes (`3f47`),
/// five entries of 34 bytes leave the last three, so `c1` (dynamic index 4) is past the table.
#[test]
fn each_block_that_breaks_a_rule_fails_with_its_reason() {
    let fresh = || Decoder::new(INITIAL, 1 << 16);
    for (block, expected) in [
        ("41", Error::Truncated),
        ("400a6375", Error::Truncated),
        ("ff80808080", Error::Integer),
        ("80", Error::Index),
        ("be", Error::Index),
        ("3f0a40016101314203474554be", Error::Index),
        ("3f4740016101314001620132400163013340016401344001650135c1", Error::Index),
        ("000178860000000000ff", Error::Huffman),
        ("000178811e", Error::Huffman),
        ("823fe101", Error::Update),
        ("3f8120", Error::Update),
    ] {
        assert_eq!(decoded(&mut fresh(), &bytes(block)), Err(expected), "{block}");
    }
    // The string `a`, padded right.
    assert_eq!(decoded(&mut fresh(), &bytes("000178811f")), Ok(vec!["x: a".to_owned()]));
    // A limit below the initial size needs an update before the first field, at most the limit.
    assert_eq!(
        decoded(&mut Decoder::new(256, 1 << 16), &bytes("82")),
        Err(Error::Update)
    );
    assert_eq!(
        decoded(&mut Decoder::new(256, 1 << 16), &bytes("3fe201")),
        Err(Error::Update)
    );
    let mut limited = Decoder::new(256, 1 << 16);
    assert_eq!(
        decoded(&mut limited, &bytes("3fe10182")),
        Ok(vec![":method: GET".to_owned()])
    );
    assert_eq!(decoded(&mut limited, &bytes("82")), Ok(vec![":method: GET".to_owned()]));
    // `:method: GET` counts 7 + 3 + 32 = 42 bytes.
    let mut bounded = Decoder::new(INITIAL, 84);
    assert_eq!(decoded(&mut bounded, &bytes("8282")).map(|fields| fields.len()), Ok(2));
    assert_eq!(decoded(&mut bounded, &bytes("828282")), Err(Error::List));
}

/// Contract (RFC 7541, Sections 4.2 and 6.2.3): after limit changes, the next block starts with the smallest maximum
/// since the previous block. The current size follows. Encoder and decoder tables stay equal. An entry that fills the
/// table exactly stays. A limit above the initial size grows the table to the initial size only. A field never
/// indexed is a literal of that kind, also when the table holds its name, and enters no table. Catches skipped
/// minimum-size updates and updates repeated in later blocks. Catches a repeated limit that drops the update, and a
/// limit back at the size of the table that drops the smaller one before it. Catches an integer that fills its prefix
/// with no next byte. Catches eviction from exactly full tables and growth beyond initial sizes. Catches indexed
/// credentials making encoder and decoder indices differ. Oracle: hand-derived Section 5.1 and 6 encodings. Updates
/// are `20` (0), `3f00` (31), `3f7b` (154), and `3fe11f` (4096). Indices are `be` and `bf`. Literal `1f08` means
/// never-indexed name 23. A literal with incremental indexing and a new name starts with `40`.
#[test]
fn the_encoder_follows_the_limit_of_its_peer() {
    let (mut encoder, mut decoder) = (Encoder::default(), Decoder::new(INITIAL, 1 << 16));
    let long = "v".repeat(40);
    // Each field counts 5 + 40 + 32 = 77 bytes.
    let fields = [format!("x-one: {long}"), format!("x-two: {long}")];
    let mut block = |encoder: &mut Encoder, limits: &[usize], fields: &[String], indexing| {
        for &limit in limits {
            encoder.limit(limit);
        }
        let split: Vec<(&[u8], &[u8], Indexing)> = (fields.iter())
            .map(|field| field.split_once(": ").unwrap())
            .map(|(name, value)| (name.as_bytes(), value.as_bytes(), indexing))
            .collect();
        let mut out = Vec::new();
        encoder.encode(&split, &mut out);
        assert_eq!(decoded(&mut decoder, &out).as_deref(), Ok(fields));
        hex(&out)
    };
    assert_eq!(
        block(&mut encoder, &[], &fields, Indexing::Incremental).get(..2),
        Some("40")
    );
    // A table of 154 bytes holds both fields exactly.
    assert_eq!(
        block(&mut encoder, &[0, 154], &fields, Indexing::Incremental).get(..8),
        Some("203f7b40")
    );
    assert_eq!(
        block(&mut encoder, &[1 << 20], &fields, Indexing::Incremental),
        "3fe11fbfbe"
    );
    let secret = ["authorization: token".to_owned()];
    for _ in 0..2 {
        assert_eq!(
            block(&mut encoder, &[], &secret, Indexing::Never).get(..4),
            Some("1f08")
        );
    }
    assert_eq!(block(&mut encoder, &[], &fields, Indexing::Incremental), "bfbe");
    // A table of 31 bytes holds neither field, so the block after it starts with two updates and a literal.
    assert_eq!(
        block(&mut encoder, &[31, 31, INITIAL], &fields, Indexing::Incremental).get(..12),
        Some("3f003fe11f40")
    );
}
