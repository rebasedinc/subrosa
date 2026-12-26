//! Base64 (RFC 4648, section 4) of rscodec: the message of a program status report, the keys and signatures of a
//! checksum log, and the credentials of a proxy.

use rscodec::{base64::Profile::Standard, with_dit};

/// The standard base64 of `bytes` (RFC 4648, section 4), with padding. No branch and no memory address depends on
/// `bytes`, because the password of a proxy takes this path too.
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    let mut text = vec![0; Standard.encoded_len(bytes.len()).expect("the length fits `usize`")];
    let encoded = with_dit(|dit| Standard.encode_secret(dit, bytes, &mut text).is_ok());
    assert_eq!(encoded, Ok(true), "the buffer holds the text, and `std` knows the CPU");
    String::from_utf8(text).expect("base64 is ASCII")
}

/// The bytes of the standard base64 `text` (RFC 4648, section 4), with padding. Returns `None` for invalid
/// characters, lengths not divisible by four, early padding, or nonzero bits after the last byte. Thus each text has
/// at most one decoding.
#[must_use]
pub fn decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = vec![0; Standard.decoded_len(text.as_bytes()).ok()?];
    Standard.decode(text.as_bytes(), &mut bytes).ok()?;
    Some(bytes)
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
