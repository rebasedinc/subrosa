//! The output of a build script: the directives of Cargo, in the order of the output.
//!
//! Each line, without white space at its ends, that starts with `cargo::` or `cargo:` is a directive `KEY=VALUE`. A line
//! that is not UTF-8 or has neither prefix is text. With `cargo::`, a key that Cargo does not know is an error, and
//! `metadata=KEY=VALUE` is metadata. With `cargo:`, each key that Cargo does not reserve is metadata, also `error` and
//! `metadata`. `rustc-flags` holds only `-l` and `-L` flags.

use std::io::{self, BufRead};

/// One directive of a build script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Directive {
    /// `rustc-cfg`: a `--cfg` of each compile of the package.
    Cfg(String),
    /// `rustc-check-cfg`: a `--check-cfg` of each compile of the package.
    CheckCfg(String),
    /// `rustc-env=NAME=VALUE`: a variable of each compile of the package.
    Env(String, String),
    /// `rustc-link-lib`, or a `-l` of `rustc-flags`.
    Lib(String),
    /// `rustc-link-search`, or a `-L` of `rustc-flags`.
    Search(String),
    /// A `rustc-link-arg` directive: the crates that it applies to, and the argument.
    LinkArg(Scope, String),
    /// `metadata=KEY=VALUE`, or `KEY=VALUE` of a key that `cargo:` does not reserve.
    Metadata(String, String),
    /// `warning`.
    Warning(String),
    /// `error`: the run fails.
    Error(String),
    /// `rerun-if-changed`: a path, relative to the package directory or absolute.
    Changed(String),
    /// `rerun-if-env-changed`: the name of a variable.
    EnvChanged(String),
}

/// The crates of the package that a link argument applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// `rustc-link-arg`: each crate.
    All,
    /// `rustc-link-arg-cdylib`, or `rustc-cdylib-link-arg`.
    Cdylib,
    /// `rustc-link-arg-bins`.
    Bins,
    /// `rustc-link-arg-bin=NAME=`: the binary `NAME`.
    Bin(String),
    /// `rustc-link-arg-tests`.
    Tests,
    /// `rustc-link-arg-benches`.
    Benches,
    /// `rustc-link-arg-examples`.
    Examples,
}

/// A line that is no directive of Cargo, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalid {
    /// The line, without white space at its ends.
    pub line: String,
    /// Why it is no directive.
    pub reason: &'static str,
}

/// The keys that a line with `cargo:` can have. Each other key is metadata.
const RESERVED: &[&str] = &[
    "rustc-flags",
    "rustc-link-lib",
    "rustc-link-search",
    "rustc-link-arg-cdylib",
    "rustc-cdylib-link-arg",
    "rustc-link-arg-bins",
    "rustc-link-arg-bin",
    "rustc-link-arg-tests",
    "rustc-link-arg-benches",
    "rustc-link-arg-examples",
    "rustc-link-arg",
    "rustc-cfg",
    "rustc-check-cfg",
    "rustc-env",
    "warning",
    "rerun-if-changed",
    "rerun-if-env-changed",
];

/// Reads the standard output of a build script.
///
/// # Errors
///
/// The first line that is no directive of Cargo.
pub fn parse(output: &[u8]) -> Result<Vec<Directive>, Invalid> {
    let mut directives = Vec::new();
    for line in output.split(|&byte| byte == b'\n') {
        parse_line(line, &mut directives)?;
    }
    Ok(directives)
}

/// Reads captured output. Only a line with the Cargo prefix needs a buffer.
///
/// # Errors
///
/// The outer result reports a read failure. The inner result names the first invalid directive.
pub fn read(mut output: impl BufRead) -> io::Result<Result<Vec<Directive>, Invalid>> {
    const PREFIX: &[u8] = b"cargo:";
    let mut expected = PREFIX;
    let mut directives = Vec::new();
    let mut line = Vec::new();
    while let Some(byte) = peek(&mut output)? {
        output.consume(1);
        if byte == b'\n' {
            expected = PREFIX;
        } else if expected.len() == PREFIX.len() && whitespace(byte, &mut output)? {
            continue;
        } else if byte != expected[0] {
            output.skip_until(b'\n')?;
            expected = PREFIX;
        } else {
            expected = &expected[1..];
            if expected.is_empty() {
                line.clear();
                line.extend_from_slice(PREFIX);
                output.read_until(b'\n', &mut line)?;
                if let Err(invalid) = parse_line(&line, &mut directives) {
                    // A failure to read the capture takes precedence over a malformed directive.
                    io::copy(&mut output, &mut io::sink())?;
                    return Ok(Err(invalid));
                }
                expected = PREFIX;
            }
        }
    }
    Ok(Ok(directives))
}

/// A signal can interrupt a capture read. Retry that read before inspecting the next byte.
fn peek(output: &mut impl BufRead) -> io::Result<Option<u8>> {
    loop {
        match output.fill_buf() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result.map(|bytes| bytes.first().copied()),
        }
    }
}

/// Consumes one leading Unicode space. An invalid sequence leaves the next line's delimiter available.
fn whitespace(first: u8, output: &mut impl BufRead) -> io::Result<bool> {
    if first.is_ascii() {
        return Ok(char::from(first).is_whitespace());
    }
    let width = first.leading_ones() as usize;
    if !(2..=4).contains(&width) {
        return Ok(false);
    }
    let mut bytes = [first; 4];
    for next in &mut bytes[1..width] {
        let Some(byte @ 0x80..=0xbf) = peek(output)? else {
            return Ok(false);
        };
        *next = byte;
        output.consume(1);
    }
    Ok(str::from_utf8(&bytes[..width]).is_ok_and(|text| text.starts_with(char::is_whitespace)))
}

/// Adds the directives from one line in their original order.
fn parse_line(line: &[u8], directives: &mut Vec<Directive>) -> Result<(), Invalid> {
    let Ok(line) = std::str::from_utf8(line) else {
        return Ok(());
    };
    let line = line.trim();
    let invalid = |reason| Invalid {
        line: line.to_owned(),
        reason,
    };
    let (key, value) = if let Some(data) = line.strip_prefix("cargo::") {
        data.split_once('=').ok_or_else(|| invalid("it has no `=`"))?
    } else if let Some(data) = line.strip_prefix("cargo:") {
        match data.split_once('=') {
            Some((key, value)) if RESERVED.contains(&key) => (key, value),
            _ => ("metadata", data),
        }
    } else {
        return Ok(());
    };
    let pair = |reason| value.split_once('=').ok_or_else(|| invalid(reason));
    let link = |scope| Directive::LinkArg(scope, value.to_owned());
    match key {
        "rustc-flags" => flags(value, directives).map_err(invalid)?,
        "rustc-link-lib" => directives.push(Directive::Lib(value.to_owned())),
        "rustc-link-search" => directives.push(Directive::Search(value.to_owned())),
        "rustc-link-arg-cdylib" | "rustc-cdylib-link-arg" => directives.push(link(Scope::Cdylib)),
        "rustc-link-arg-bins" => directives.push(link(Scope::Bins)),
        "rustc-link-arg-bin" => {
            let (bin, arg) = pair("it has no `=` after the name of the binary")?;
            directives.push(Directive::LinkArg(Scope::Bin(bin.to_owned()), arg.to_owned()));
        }
        "rustc-link-arg-tests" => directives.push(link(Scope::Tests)),
        "rustc-link-arg-benches" => directives.push(link(Scope::Benches)),
        "rustc-link-arg-examples" => directives.push(link(Scope::Examples)),
        "rustc-link-arg" => directives.push(link(Scope::All)),
        "rustc-cfg" => directives.push(Directive::Cfg(value.to_owned())),
        "rustc-check-cfg" => directives.push(Directive::CheckCfg(value.to_owned())),
        "rustc-env" => {
            let (name, value) = pair("the variable has no `=`")?;
            directives.push(Directive::Env(name.to_owned(), value.to_owned()));
        }
        "warning" => directives.push(Directive::Warning(value.to_owned())),
        "error" => directives.push(Directive::Error(value.to_owned())),
        "rerun-if-changed" => directives.push(Directive::Changed(value.to_owned())),
        "rerun-if-env-changed" => directives.push(Directive::EnvChanged(value.to_owned())),
        "metadata" => {
            let (key, value) = pair("the metadata has no `=`")?;
            directives.push(Directive::Metadata(key.to_owned(), value.to_owned()));
        }
        _ => return Err(invalid("Cargo does not know its key")),
    }
    Ok(())
}

/// Adds each `-l` and `-L` of the value of `rustc-flags`. A flag takes its value from the next word when it has none.
fn flags(value: &str, directives: &mut Vec<Directive>) -> Result<(), &'static str> {
    let mut words = value.split_whitespace();
    while let Some(word) = words.next() {
        let (lib, mut value) = match (word.strip_prefix("-l"), word.strip_prefix("-L")) {
            (Some(value), _) => (true, value),
            (_, Some(value)) => (false, value),
            _ => return Err("`rustc-flags` holds a flag other than `-l` and `-L`"),
        };
        if value.is_empty() {
            value = words.next().ok_or("a flag of `rustc-flags` has no value")?;
        }
        directives.push(if lib {
            Directive::Lib(value.to_owned())
        } else {
            Directive::Search(value.to_owned())
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
