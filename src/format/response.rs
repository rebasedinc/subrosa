//! Native response arguments, Windows command-line quoting, and the quoting of a word of a printed command.

use std::io::{self, Write};

/// `word` as the shell of the host reads it in a printed command, such as the help of a diagnostic: as it is when each
/// character is a letter, a digit, or one of `/ . _ - + : , = @ %` (and `\` on Windows), else in quotes. On Unix the
/// quotes are single, and each `'` becomes `'\''`. On Windows they are those of [`quote_windows`], which `cmd` and
/// PowerShell read.
#[must_use]
pub fn quote_shell(word: &str) -> String {
    let plain = |character: char| {
        character.is_ascii_alphanumeric() || "/._-+:,=@%".contains(character) || (cfg!(windows) && character == '\\')
    };
    if !word.is_empty() && word.chars().all(plain) {
        return word.to_owned();
    }
    match cfg!(windows) {
        true => String::from_utf16_lossy(&quote_windows(word.encode_utf16())),
        false => format!("'{}'", word.replace('\'', "'\\''")),
    }
}

/// Quotes one Windows argument. Doubles backslashes before a quote and before the closing quote.
#[must_use]
pub fn quote_windows(argument: impl IntoIterator<Item = u16>) -> Vec<u16> {
    let (quote, backslash) = (u16::from(b'"'), u16::from(b'\\'));
    let mut line = vec![quote];
    let mut backslashes = 0;
    for unit in argument {
        if unit == backslash {
            backslashes += 1;
        } else {
            if unit == quote {
                line.extend(std::iter::repeat_n(backslash, backslashes + 1));
            }
            backslashes = 0;
        }
        line.push(unit);
    }
    line.extend(std::iter::repeat_n(backslash, backslashes));
    line.push(quote);
    line
}

/// Writes one argument without changing its bytes.
pub fn write(argument: &[u8], output: &mut impl Write) -> io::Result<()> {
    output.write_all(b"\"")?;
    for &byte in argument {
        if matches!(byte, b'\\' | b'"') {
            output.write_all(b"\\")?;
        }
        output.write_all(&[byte])?;
    }
    output.write_all(b"\"\n")
}

/// Reads GNU response arguments as LLVM reads them. Backslash escapes the next byte, also inside either quote.
/// Whitespace means space, tab, carriage return, or newline. An unfinished quote keeps its remaining bytes.
#[must_use]
pub fn parse(input: &[u8]) -> Vec<Vec<u8>> {
    let mut arguments = Vec::new();
    let mut argument = Vec::new();
    let mut bytes = input.iter().copied();
    let mut active = false;
    while let Some(byte) = bytes.next() {
        if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            if active {
                arguments.push(std::mem::take(&mut argument));
                active = false;
            }
            continue;
        }
        active = true;
        match byte {
            b'\\' => argument.push(bytes.next().unwrap_or(b'\\')),
            quote @ (b'\'' | b'"') => {
                while let Some(byte) = bytes.next() {
                    if byte == quote {
                        break;
                    }
                    argument.push(if byte == b'\\' {
                        bytes.next().unwrap_or(b'\\')
                    } else {
                        byte
                    });
                }
            }
            byte => argument.push(byte),
        }
    }
    if active {
        arguments.push(argument);
    }
    arguments
}

/// Reads Windows response arguments as LLVM reads them. Quotes group units, and backslashes escape quotes.
/// Space, tab, carriage return, newline, and NUL separate unquoted arguments.
#[must_use]
pub fn parse_windows(input: &[u16]) -> Vec<Vec<u16>> {
    let (quote, backslash) = (u16::from(b'"'), u16::from(b'\\'));
    let mut arguments = Vec::new();
    let mut argument = Vec::new();
    let (mut quoted, mut active, mut at) = (false, false, 0);
    while let Some(&unit) = input.get(at) {
        if !quoted && matches!(unit, 0 | 9 | 10 | 13 | 32) {
            if active {
                arguments.push(std::mem::take(&mut argument));
                active = false;
            }
            at += 1;
            continue;
        }
        active = true;
        if unit == backslash {
            let start = at;
            while input.get(at) == Some(&backslash) {
                at += 1;
            }
            let count = at - start;
            if input.get(at) == Some(&quote) {
                argument.extend(std::iter::repeat_n(backslash, count / 2));
                if count % 2 == 1 {
                    argument.push(quote);
                    at += 1;
                }
            } else {
                argument.extend(std::iter::repeat_n(backslash, count));
            }
        } else if unit == quote {
            if quoted && input.get(at + 1) == Some(&quote) {
                argument.push(quote);
                at += 1;
            } else {
                quoted = !quoted;
            }
            at += 1;
        } else {
            argument.push(unit);
            at += 1;
        }
    }
    if active {
        arguments.push(argument);
    }
    arguments
}

#[cfg(test)]
mod tests {
    use super::{parse, quote_shell, write};

    /// Contract: a word of a printed command, such as the path of a blob in a store, stays one
    /// word when a user copies the command into the shell of the host. A plain word stays as it is. Catches a path that
    /// its space splits, a quote that ends the quotes, and quotes around a plain word. Oracle: the quotes of POSIX `sh`,
    /// and those of the Windows command line that `cmd` and PowerShell read, by hand.
    #[test]
    fn a_word_of_a_printed_command_stays_one_word() {
        #[cfg(unix)]
        let cases = [
            (
                "/home/a/.cache/subrosa/blobs-v1/0f1e",
                "/home/a/.cache/subrosa/blobs-v1/0f1e",
            ),
            (
                "/Users/John Smith/store/blobs-v1/0f1e",
                "'/Users/John Smith/store/blobs-v1/0f1e'",
            ),
            ("/tmp/it's", "'/tmp/it'\\''s'"),
            ("simd,avx", "simd,avx"),
        ];
        #[cfg(windows)]
        let cases = [
            (
                r"C:\Users\a\AppData\Local\subrosa\blobs-v1\0f1e",
                r"C:\Users\a\AppData\Local\subrosa\blobs-v1\0f1e",
            ),
            (
                r"C:\Users\John Smith\AppData\Local\subrosa\blobs-v1\0f1e",
                r#""C:\Users\John Smith\AppData\Local\subrosa\blobs-v1\0f1e""#,
            ),
            ("simd,avx", "simd,avx"),
        ];
        for (word, quoted) in cases {
            assert_eq!(quote_shell(word), quoted, "{word}");
        }
    }

    /// Contract: Windows responses keep native units and use LLVM's quote and backslash rules.
    /// Catches GNU tokenization, lost empty arguments, terminal escapes, and incorrect doubled quotes.
    /// Oracle: LLVM's Windows tokenizer examples and literal UTF-16 quoting, applied by hand.
    #[test]
    fn windows_arguments_follow_the_llvm_rules() {
        let cases: &[(&str, &[&str])] = &[
            (" \t\r\n\0", &[]),
            ("one two", &["one", "two"]),
            (
                r#"a\b c\\d e\\"f g" h\"i j\\\"k"#,
                &[r"a\b", r"c\\d", r"e\f g", "h\"i", "j\\\"k"],
            ),
            (r#"a b "" "unterminated"#, &["a", "b", "", "unterminated"]),
            (r#"-DFOO="""ABC""""#, &["-DFOO=\"ABC\""]),
            ("a\"b\"c \"de\"fg", &["abc", "defg"]),
            ("'one two'", &["'one", "two'"]),
            ("a\u{b}b\u{c}c", &["a\u{b}b\u{c}c"]),
            ("one\\\ntwo", &["one\\", "two"]),
            ("\"a\nb\"", &["a\nb"]),
            (r#""C:\path with space\\""#, &[r"C:\path with space\"]),
        ];
        for &(input, expected) in cases {
            let input: Vec<_> = input.encode_utf16().collect();
            let expected: Vec<Vec<_>> = expected.iter().map(|text| text.encode_utf16().collect()).collect();
            assert_eq!(super::parse_windows(&input), expected, "{input:?}");
        }
        assert_eq!(super::quote_windows([]), [34, 34]);
        assert_eq!(super::quote_windows([92, 34, 92]), [34, 92, 92, 92, 34, 92, 92, 34]);
        let native = [0xd800, 92, 34];
        let written = super::quote_windows(native);
        assert_eq!(written, [34, 0xd800, 92, 92, 92, 34, 34]);
        assert_eq!(super::parse_windows(&written), [native]);
    }

    /// Contract: GNU response tokenization keeps literal bytes, joins adjacent quotes, and accepts terminal escapes.
    /// The writer quotes each argument on a line of its own, and the reader gives back each of its bytes. Catches shell
    /// comments, C escapes, single-quote exceptions, empty arguments lost, and extra whitespace rules. Also catches a
    /// writer that drops a quote, an escape, or an argument. Oracle: LLVM's tokenization rules, applied by hand to each
    /// literal.
    #[test]
    fn gnu_arguments_follow_the_llvm_rules() {
        let cases: &[(&[u8], &[&[u8]])] = &[
            (b" \t\r\n", &[]),
            (b"alpha beta", &[b"alpha", b"beta"]),
            (b"'' \"\"", &[b"", b""]),
            (br#"ab" cd"'ef'"#, &[b"ab cdef"]),
            (br#"'a\ b' "c\"d" e\ f"#, &[b"a b", b"c\"d", b"e f"]),
            (b"end\\", &[b"end\\"]),
            (br#""unfinished with spaces"#, &[b"unfinished with spaces"]),
            (b"#word = value", &[b"#word", b"=", b"value"]),
            (b"a\x0bb\x0cc", &[b"a\x0bb\x0cc"]),
            (b"\xff\xfe \"\x80\"", &[b"\xff\xfe", b"\x80"]),
            (b"one\\\ntwo", &[b"one\ntwo"]),
            (b"\"\\\"", &[b"\""]),
        ];
        for &(input, expected) in cases {
            assert_eq!(parse(input), expected, "{input:?}");
        }
        let arguments: [&[u8]; 3] = [b"a b", b"\"\\", b""];
        let mut written = Vec::new();
        for argument in arguments {
            write(argument, &mut written).unwrap();
        }
        assert_eq!(written, b"\"a b\"\n\"\\\"\\\\\"\n\"\"\n");
        assert_eq!(parse(&written), arguments);
    }
}
