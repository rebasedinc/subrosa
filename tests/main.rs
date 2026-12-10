//! Integration tests of the `sr` commands.

mod import;
mod lock;
mod plan;
mod query;
mod release;
mod report;
mod support;

/// Starts a child that the test interrupts, including when the shell ignores SIGINT for background jobs.
fn spawn_interruptible(command: &mut std::process::Command) -> std::process::Child {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: the child calls only the async-signal-safe signal function before exec.
        #[expect(unsafe_code, reason = "set the signal disposition in the child only")]
        unsafe {
            command.pre_exec(|| {
                if libc::signal(libc::SIGINT, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    command.spawn().unwrap()
}
