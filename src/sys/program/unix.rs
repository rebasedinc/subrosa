//! Give the program its own signal group. A foreground program keeps its controlling terminal.

use std::{
    fs::File,
    io,
    mem::MaybeUninit,
    os::fd::{AsRawFd, RawFd},
    process::ExitStatus,
};
use tokio::{
    process::{Child, Command},
    signal::unix::{Signal, SignalKind, signal},
};

use crate::sys::rt::{ProgramSignals, until};

pub(super) struct Job {
    pid: i32,
    signals: ProgramSignals,
    terminal: Option<Terminal>,
}

impl Job {
    pub(super) fn prepare(command: &mut Command) -> io::Result<Self> {
        command.process_group(0);
        Ok(Self {
            pid: 0,
            signals: ProgramSignals::listen()?,
            terminal: Terminal::prepare(command)?,
        })
    }

    /// The child owns its group until reaped. Caller signals reach it once, including signals sent to the caller's group.
    pub(super) async fn wait(&mut self, child: &mut Child) -> io::Result<ExitStatus> {
        self.pid = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .ok_or_else(|| io::Error::other("missing program PID"))?;
        loop {
            let control = async {
                let number = if let Some(tty) = &mut self.terminal {
                    match until(tty.changes.recv(), self.signals.next()).await {
                        Ok(number) => number,
                        Err(_) => return tty.follow_stop(self.pid),
                    }
                } else {
                    self.signals.next().await
                };
                send(self.pid, number)
            };
            match until(child.wait(), control).await {
                Err(status) => return status,
                Ok(delivered) => delivered?,
            }
        }
    }

    pub(super) fn kill(&self) -> io::Result<()> {
        send(self.pid, libc::SIGKILL)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(tty) = &self.terminal
            && (tty.foreground() == self.pid || (self.pid == 0 && tty.claimed))
        {
            // The terminal can close before the program ends. Its owner can only release a live terminal.
            drop(foreground(tty.file.as_raw_fd(), tty.parent));
        }
    }
}

/// Sends to the final program's group while its leader still belongs to the caller.
fn send(pid: i32, number: i32) -> io::Result<()> {
    assert!(pid > 0);
    // SAFETY: the caller holds the unreaped leader. A negative PID selects its group.
    #[expect(unsafe_code, reason = "signal the final program and its children")]
    if unsafe { libc::kill(-pid, number) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

struct Terminal {
    file: File,
    parent: i32,
    claimed: bool,
    mask: libc::sigset_t,
    changes: Signal,
}

impl Terminal {
    fn prepare(command: &mut Command) -> io::Result<Option<Self>> {
        let file = match File::open("/dev/tty") {
            Ok(file) => file,
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::ENXIO | libc::ENOTTY | libc::ENOENT | libc::EACCES)
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let changes = signal(SignalKind::child())?;
        let fd = file.as_raw_fd();
        // SAFETY: the file stays open through spawn. All calls in the child are async-signal-safe.
        #[expect(unsafe_code, reason = "hand the terminal to the new process group before exec")]
        unsafe {
            let parent = libc::getpgrp();
            let claimed = libc::tcgetpgrp(fd) == parent;
            let mut block = MaybeUninit::uninit();
            libc::sigemptyset(block.as_mut_ptr());
            let mut block = block.assume_init();
            libc::sigaddset(&raw mut block, libc::SIGTTOU);
            let mut old = MaybeUninit::uninit();
            let result = libc::pthread_sigmask(libc::SIG_BLOCK, &raw const block, old.as_mut_ptr());
            if result != 0 {
                return Err(io::Error::from_raw_os_error(result));
            }
            let mask = old.assume_init();
            command.pre_exec(move || {
                if claimed {
                    foreground(fd, libc::getpgrp())?;
                }
                let result = libc::sigprocmask(libc::SIG_SETMASK, &raw const mask, std::ptr::null_mut());
                if result == 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
            Ok(Some(Self {
                file,
                parent,
                claimed,
                mask,
                changes,
            }))
        }
    }

    fn foreground(&self) -> i32 {
        // SAFETY: the terminal owns the descriptor.
        #[expect(unsafe_code, reason = "read the foreground process group")]
        unsafe {
            libc::tcgetpgrp(self.file.as_raw_fd())
        }
    }

    /// When the program stops, let the shell suspend the same job. On resume, give the foreground back if the shell did.
    fn follow_stop(&self, pid: i32) -> io::Result<()> {
        // SAFETY: waitid initializes a siginfo value and requests only stops. Child::wait owns exit and reaping.
        #[expect(unsafe_code, reason = "observe a job stop without consuming the child's exit")]
        unsafe {
            let mut info = std::mem::zeroed::<libc::siginfo_t>();
            if libc::waitid(
                libc::P_PID,
                pid.cast_unsigned(),
                &raw mut info,
                libc::WSTOPPED | libc::WNOHANG,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            if info.si_code != libc::CLD_STOPPED {
                return Ok(());
            }
            if self.foreground() == pid {
                foreground(self.file.as_raw_fd(), self.parent)?;
            }
            if libc::raise(libc::SIGSTOP) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        if self.foreground() == self.parent {
            foreground(self.file.as_raw_fd(), pid)?;
        }
        send(pid, libc::SIGCONT)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // SAFETY: restore the calling thread's initialized mask. The kernel accepts this mask and SIG_SETMASK.
        #[expect(unsafe_code, reason = "restore the signal mask after releasing the terminal")]
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &raw const self.mask, std::ptr::null_mut());
        }
    }
}

fn foreground(fd: RawFd, group: i32) -> io::Result<()> {
    // SAFETY: the terminal descriptor is open. The caller blocks SIGTTOU while setting the foreground group.
    #[expect(unsafe_code, reason = "set the terminal's foreground process group")]
    if unsafe { libc::tcsetpgrp(fd, group) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
