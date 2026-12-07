//! A final program that inherits stdin and streams both output pipes after the build runtime shuts down.

#[cfg(unix)]
mod unix;

use std::{
    future::{Future, poll_fn},
    io,
    pin::{Pin, pin},
    process::{Command, ExitStatus, Stdio},
    task::Poll,
    time::Duration,
};

use tokio::io::{AsyncRead, ReadBuf};

use super::rt::until;

/// No queue sits between the pipes and the caller.
const CHUNK: usize = 16 * 1024;
/// A descendant can retain a pipe after the main program exits. Drain ready output before this deadline takes effect.
const DRAIN: Duration = Duration::from_secs(1);

/// Runs the prepared program until it exits or the caller closes its output.
pub(crate) fn run(command: Command, emit: impl FnMut(&str, &[u8]) -> io::Result<()>) -> io::Result<ExitStatus> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let mut command = tokio::process::Command::from(command);
        command.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(unix)]
        let mut job = unix::Job::prepare(&mut command)?;
        #[cfg(windows)]
        super::rt::pass_interrupts();
        #[cfg(windows)]
        let mut child = super::fs::unheld(|| command.spawn())?;
        #[cfg(unix)]
        let mut child = {
            #[cfg(target_os = "macos")]
            let _guard = super::process::exclude_start();
            command.spawn()?
        };
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing program stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("missing program stderr"))?;
        #[cfg(windows)]
        let (stdout, stderr) = (
            super::process::OverlappedPipe::new(stdout),
            super::process::OverlappedPipe::new(stderr),
        );
        let (mut stdout, mut stderr) = (stdout, stderr);
        #[cfg(unix)]
        let wait = job.wait(&mut child);
        #[cfg(windows)]
        let wait = child.wait();
        let result = capture(wait, drain([Some(&mut stdout), Some(&mut stderr)], emit)).await;
        if result.is_err() && child.id().is_some() {
            #[cfg(unix)]
            job.kill()?;
            child.kill().await?;
        }
        result
    })
}

async fn capture(
    exit: impl Future<Output = io::Result<ExitStatus>>,
    output: impl Future<Output = io::Result<()>>,
) -> io::Result<ExitStatus> {
    let mut output = pin!(output);
    let mut exit = pin!(exit);
    match until(exit.as_mut(), output.as_mut()).await {
        Ok(drained) => {
            drained?;
            exit.await
        }
        Err(status) => {
            let status = status?;
            if let Err(drained) = until(output, tokio::time::sleep(DRAIN)).await {
                drained?;
            }
            Ok(status)
        }
    }
}

/// Reads whichever pipe has data. Each read gives the other ready pipe the next turn.
async fn drain(
    mut pipes: [Option<&mut (dyn AsyncRead + Unpin)>; 2],
    mut emit: impl FnMut(&str, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut bytes = [0; CHUNK];
    let mut first = 0;
    while pipes.iter().any(Option::is_some) {
        let (index, size) = poll_fn(|cx| {
            for index in [first, 1 - first] {
                if let Some(pipe) = pipes[index].as_deref_mut() {
                    let mut read = ReadBuf::new(&mut bytes);
                    if let Poll::Ready(result) = Pin::new(pipe).poll_read(cx, &mut read) {
                        return Poll::Ready(result.map(|()| (index, read.filled().len())));
                    }
                }
            }
            Poll::Pending
        })
        .await?;
        first = 1 - index;
        if size == 0 {
            pipes[index] = None;
        } else {
            emit(["stdout", "stderr"][index], &bytes[..size])?;
        }
    }
    Ok(())
}
