use super::{Directive, Invalid, Scope, parse, read};
use std::io::{self, BufReader, Read};

/// A signal interrupts alternate reads of the captured file, including reads inside a Unicode space.
struct Interrupted<'a> {
    bytes: &'a [u8],
    signal: bool,
}

impl Read for Interrupted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.signal = !self.signal;
        if self.signal {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            self.bytes.read(buf)
        }
    }
}

/// Script output covering each form of each key. Includes text, invalid UTF-8, whitespace, and CRLF endings.
const OUTPUT: &[u8] = b"running the script
cargo::rustc-cfg=has_atomics
  cargo:rustc-cfg= spaced value  \r
cargo::rustc-check-cfg=cfg(has_atomics)
cargo:rustc-env=GIT_HASH=abc=def
cargo::rustc-link-lib=static=z
cargo:rustc-link-search=native=/out/lib
cargo::rustc-flags=-lssl -L /usr/lib  -l crypto
cargo::rustc-link-arg=-Wl,--as-needed
cargo:rustc-cdylib-link-arg=-Wl,-soname
cargo::rustc-link-arg-cdylib=-shared
cargo::rustc-link-arg-bins=-Tbin.ld
cargo::rustc-link-arg-bin=tool=-Ttool.ld
cargo::rustc-link-arg-tests=-Ttests.ld
cargo::rustc-link-arg-benches=-Tbenches.ld
cargo::rustc-link-arg-examples=-Texamples.ld
cargo::metadata=include=/out/include
cargo:root=/out
cargo:error=old form
cargo::warning=deprecated feature
cargo::error=no compiler
cargo::rerun-if-changed=src/wrapper.h
cargo:rerun-if-env-changed=CC
\xff\xfecargo::rustc-cfg=lost
\xe2\x80
carg
\xe3\x80\x80cargo::rustc-cfg=last";

/// Contract (module doc): Cargo-prefixed lines produce directives in output order. Whitespace at each line's ends is
/// removed. `rustc-flags` gives its `-l` and `-L` flags, with a value in the flag or in the next word. A key that
/// `cargo:` does not reserve is metadata, also `error`. Catches lost or reordered directives, incorrect key mappings,
/// and values split at their second `=`. Also catches retained carriage returns, removed leading value whitespace,
/// and `cargo:error` treated as an error. Oracle: `BuildOutput::parse` of the pinned Cargo (3d7cf6e93), read by hand.
#[test]
fn each_key_of_each_form_reads_in_order() {
    let text = |text: &str| text.to_owned();
    let arg = |scope, value: &str| Directive::LinkArg(scope, text(value));
    let expected = Ok(vec![
        Directive::Cfg(text("has_atomics")),
        Directive::Cfg(text(" spaced value")),
        Directive::CheckCfg(text("cfg(has_atomics)")),
        Directive::Env(text("GIT_HASH"), text("abc=def")),
        Directive::Lib(text("static=z")),
        Directive::Search(text("native=/out/lib")),
        Directive::Lib(text("ssl")),
        Directive::Search(text("/usr/lib")),
        Directive::Lib(text("crypto")),
        arg(Scope::All, "-Wl,--as-needed"),
        arg(Scope::Cdylib, "-Wl,-soname"),
        arg(Scope::Cdylib, "-shared"),
        arg(Scope::Bins, "-Tbin.ld"),
        arg(Scope::Bin(text("tool")), "-Ttool.ld"),
        arg(Scope::Tests, "-Ttests.ld"),
        arg(Scope::Benches, "-Tbenches.ld"),
        arg(Scope::Examples, "-Texamples.ld"),
        Directive::Metadata(text("include"), text("/out/include")),
        Directive::Metadata(text("root"), text("/out")),
        Directive::Metadata(text("error"), text("old form")),
        Directive::Warning(text("deprecated feature")),
        Directive::Error(text("no compiler")),
        Directive::Changed(text("src/wrapper.h")),
        Directive::EnvChanged(text("CC")),
        Directive::Cfg(text("last")),
    ]);
    assert_eq!(parse(OUTPUT), expected);
    // A capture can split a Unicode space or a Cargo prefix between two reads.
    for size in [1, 5, 1024] {
        let capture = Interrupted {
            bytes: OUTPUT,
            signal: false,
        };
        assert_eq!(read(BufReader::with_capacity(size, capture)).unwrap(), expected);
    }
}

/// Contract (module doc): errors name their lines. Reject missing `=`, unknown `cargo::` keys, malformed pairs, and
/// `rustc-flags` options other than valued `-l` or `-L`. Text without a prefix is never an error. Catches a broken
/// directive that is dropped, and a key that `cargo::` accepts but Cargo rejects. Oracle: the errors of
/// `BuildOutput::parse`, `parse_rustc_flags`, and `parse_rustc_env` of the pinned Cargo.
#[test]
fn a_broken_directive_names_its_line() {
    let invalid = |line: &str, reason| {
        Err(Invalid {
            line: line.to_owned(),
            reason,
        })
    };
    assert_eq!(parse(b"cargo::rustc-cfg"), invalid("cargo::rustc-cfg", "it has no `=`"));
    assert_eq!(
        parse(b"cargo:rustc-cfg"),
        invalid("cargo:rustc-cfg", "the metadata has no `=`")
    );
    assert_eq!(
        parse(b"cargo::rustc-cfgs=x"),
        invalid("cargo::rustc-cfgs=x", "Cargo does not know its key")
    );
    assert_eq!(
        parse(b"cargo::metadata=root"),
        invalid("cargo::metadata=root", "the metadata has no `=`")
    );
    assert_eq!(
        parse(b"cargo::rustc-env=NAME"),
        invalid("cargo::rustc-env=NAME", "the variable has no `=`")
    );
    assert_eq!(
        parse(b"cargo::rustc-link-arg-bin=tool"),
        invalid(
            "cargo::rustc-link-arg-bin=tool",
            "it has no `=` after the name of the binary"
        )
    );
    let flags = "`rustc-flags` holds a flag other than `-l` and `-L`";
    assert_eq!(
        parse(b"cargo:rustc-flags=-lz -Wl"),
        invalid("cargo:rustc-flags=-lz -Wl", flags)
    );
    assert_eq!(
        parse(b"cargo:rustc-flags=-L"),
        invalid("cargo:rustc-flags=-L", "a flag of `rustc-flags` has no value")
    );
    assert_eq!(parse(b"cargo is building\nwarning: cargo:\n"), Ok(vec![]));
}
