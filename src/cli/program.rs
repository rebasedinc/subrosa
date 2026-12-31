//! JSON records for a program launched by `sr run`.

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(windows)]
use std::os::windows::process::ExitCodeExt;
use std::{
    io::{self, Write},
    process::{Command, ExitCode},
};

use crate::format::{
    base64,
    json::{self, Writer},
};

/// Writes output chunks and the final status. The caller receives the program's native status.
pub(super) fn run(command: Command) -> io::Result<ExitCode> {
    let mut out = io::stdout().lock();
    let mut record = Writer::new();
    let status = crate::sys::program::run(command, |stream, bytes| {
        let (before, text, after) = parts(bytes);
        for (field, data) in [
            ("base64", &*base64::encode(before)),
            ("text", text),
            ("base64", &*base64::encode(after)),
        ] {
            if !data.is_empty() {
                json::line(&mut out, &mut record, |w| {
                    w.key("type");
                    w.string(stream);
                    w.key(field);
                    w.string(data);
                })?;
            }
        }
        out.flush()
    })?;
    let mut exit = |field, value: u32| {
        json::line(&mut out, &mut record, |w| {
            w.key("type");
            w.string("exit");
            w.key(field);
            w.u64(u64::from(value));
        })?;
        out.flush()
    };
    #[cfg(unix)]
    if let Some(signal) = status.signal() {
        exit("signal", signal.cast_unsigned())?;
        return Ok(crate::sys::process::end_by(signal));
    }
    let code = status
        .code()
        .ok_or_else(|| io::Error::other("missing program exit status"))?
        .cast_unsigned();
    exit("code", code)?;
    #[cfg(windows)]
    let code = ExitCode::from_raw(code);
    #[cfg(unix)]
    let code = ExitCode::from(u8::try_from(code).map_err(io::Error::other)?);
    Ok(code)
}

/// The text of a read, with the bytes before and after it. A read can split the character at each of its ends, and the
/// text between them stays text. A read with other bytes is one part.
fn parts(bytes: &[u8]) -> (&[u8], &str, &[u8]) {
    let starts = |byte: &u8| byte & 0xc0 != 0x80;
    let first = bytes.iter().position(starts).unwrap_or(0);
    let last = bytes.iter().rposition(starts).unwrap_or(0);
    let split = str::from_utf8(&bytes[last..]).is_err_and(|error| error.error_len().is_none());
    let end = if split { last } else { bytes.len() };
    match str::from_utf8(&bytes[first..end]) {
        Ok(text) => (&bytes[..first], text, &bytes[end..]),
        Err(_) => (bytes, "", b""),
    }
}

/// Stay alive with the installation lock until the tool exits. Inherit the terminal and the editor pipes.
pub(super) fn tool(command: Command) -> io::Result<ExitCode> {
    #[cfg(windows)]
    return Err(crate::sys::process::replace(command));
    #[cfg(unix)]
    {
        let mut command = command;
        let status = command.status()?;
        if let Some(signal) = status.signal() {
            return Ok(crate::sys::process::end_by(signal));
        }
        let code = status
            .code()
            .ok_or_else(|| io::Error::other("missing tool exit status"))?;
        Ok(ExitCode::from(u8::try_from(code).map_err(io::Error::other)?))
    }
}
