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
        json::line(&mut out, &mut record, |w| {
            w.key("type");
            w.string(stream);
            match std::str::from_utf8(bytes) {
                Ok(text) => {
                    w.key("text");
                    w.string(text);
                }
                Err(_) => {
                    w.key("base64");
                    w.string(&base64::encode(bytes));
                }
            }
        })?;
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
