//! Base64 (RFC 4648, section 4): the message of a program status report, and the keys and signatures of a checksum log.

/// The standard base64 of `bytes` (RFC 4648, section 4), with padding.
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = chunk
            .iter()
            .enumerate()
            .fold(0u32, |group, (at, &byte)| group | u32::from(byte) << (16 - 8 * at));
        for at in 0..4 {
            let index = (group >> (18 - 6 * at)) & 63;
            out.push(if at <= chunk.len() {
                char::from(ALPHABET[index as usize])
            } else {
                '='
            });
        }
    }
    out
}

/// The bytes of the standard base64 `text` (RFC 4648, section 4), with padding. Returns `None` for invalid
/// characters, lengths not divisible by four, early padding, or nonzero bits after the last byte. Thus each text has
/// at most one decoding.
#[must_use]
pub fn decode(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let groups = text.len() / 4;
    let mut out = Vec::with_capacity(groups * 3);
    for (at, group) in text.chunks(4).enumerate() {
        let pad = group.iter().rev().take_while(|&&byte| byte == b'=').count();
        if pad > 2 || (pad > 0 && at + 1 < groups) {
            return None;
        }
        let mut bits = 0u32;
        for &byte in &group[..4 - pad] {
            bits = bits << 6 | u32::from(value(byte)?);
        }
        bits <<= 6 * pad;
        if bits & ((1 << (8 * pad)) - 1) != 0 {
            return None;
        }
        out.extend_from_slice(&bits.to_be_bytes()[1..4 - pad]);
    }
    Some(out)
}

/// The value of one character of the standard alphabet.
const fn value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};

    /// Contract (RFC 4648, sections 4 and 10): standard padded base64 with canonical decoding. Signed notes require
    /// this rule. Catches incorrect alphabets, lost or extra padding bytes, padding before the final
    /// group, and nonzero trailing bits. The latter permit multiple encodings of one value. Oracle: the test vectors
    /// of RFC 4648, section 10, and by hand: `Zg==` is `f`, so `Zh==` has a bit after `f`. `Zm8=` is the canonical
    /// group of `fo`, so only its place makes `Zm8=Zm9v` invalid.
    #[test]
    fn base64_follows_rfc_4648() {
        let vectors = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (bytes, text) in vectors {
            assert_eq!(encode(bytes.as_bytes()), text);
            assert_eq!(decode(text).as_deref(), Some(bytes.as_bytes()), "{text}");
        }
        assert_eq!(decode("+/+/").as_deref(), Some(&[0xfb, 0xff, 0xbf][..]));
        for broken in [
            "Zg=", "Zg", "Zg===", "Zm9=Zm9v", "Zm8=Zm9v", "Z===", "Zh==", "Zm9=", "Zm-v", "Zm9v\n",
        ] {
            assert_eq!(decode(broken), None, "{broken}");
        }
    }
}
