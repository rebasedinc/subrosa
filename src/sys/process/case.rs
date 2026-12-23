//! A Linux test case starts in its memory group, when it has one. The supervisor reaps it through its PID descriptor.

use std::{
    ffi::{CString, OsString},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{ffi::OsStrExt, process::ExitStatusExt},
    },
    path::Path,
    process::ExitStatus,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};

use tokio::signal::unix::{SignalKind, signal};

use super::{Pipe, ProcessSpec};

/// Either child returns its exit status to the same tree supervisor.
pub(super) enum Running {
    Command(tokio::process::Child),
    Case(Process),
}

impl Running {
    pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
        match self {
            Self::Command(child) => child.wait().await,
            Self::Case(child) => child.wait().await,
        }
    }

    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self {
            Self::Command(child) => child.try_wait(),
            Self::Case(child) => child.try_wait(),
        }
    }
}

/// The kernel supplies one descriptor at creation. The PID cannot name another child before this one is reaped.
pub(super) struct Process {
    ready: OwnedFd,
    error: std::io::PipeReader,
    status: Option<ExitStatus>,
    setup_error: Option<io::Error>,
}

impl Process {
    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_some() {
            return Ok(self.status);
        }
        // SAFETY: waitid fills one siginfo structure. si_status belongs to SIGCHLD and only a returned child has it.
        #[expect(unsafe_code, reason = "reap only the child that owns this PID descriptor")]
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(
                libc::P_PIDFD,
                self.ready.as_raw_fd().cast_unsigned(),
                &raw mut info,
                libc::WEXITED | libc::WNOHANG,
            ) < 0
            {
                return Err(io::Error::last_os_error());
            }
            if info.si_pid() == 0 {
                return Ok(None);
            }
            let value = info.si_status();
            let status = match info.si_code {
                libc::CLD_EXITED => value << 8,
                libc::CLD_KILLED => value,
                libc::CLD_DUMPED => value | 0x80,
                _ => return Err(io::Error::other("waitid returned a child that has not exited")),
            };
            self.status = Some(ExitStatus::from_raw(status));
        }
        if let Some(error) = self.setup_error.take() {
            return Err(error);
        }
        // The child writes one errno before a failed exec. A successful exec closes its writer.
        let mut errno = [0; size_of::<i32>()];
        match self.error.read(&mut errno) {
            Ok(0) => {}
            Ok(n) if n == errno.len() => return Err(io::Error::from_raw_os_error(i32::from_ne_bytes(errno))),
            Ok(_) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        Ok(self.status)
    }

    pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
        // Subscribe before the first check. An exit between the check and recv stays pending.
        // The tree supervisor supplies the deadline and cancellation for this wait.
        let mut exited = signal(SignalKind::child())?;
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            exited
                .recv()
                .await
                .ok_or_else(|| io::Error::other("the child-exit signal stream closed"))?;
        }
    }
}

pub(super) struct Started {
    pub(super) id: libc::pid_t,
    pub(super) process: Process,
    pub(super) pipes: [Option<Pipe>; 2],
}

/// Starts an ordinary test binary, in the memory group `group` when the host delegates one. The root does not wait for
/// the exec, so it starts the next case at once. A kernel or seccomp policy that refuses this leaves the helper available.
pub(super) fn spawn(
    spec: &ProcessSpec,
    env: &[(OsString, OsString)],
    group: Option<&Path>,
    guardian: &mut File,
    mut inherit: Option<&mut impl FnMut() -> io::Result<()>>,
) -> io::Result<Option<Started>> {
    static UNAVAILABLE: AtomicBool = AtomicBool::new(false);
    if UNAVAILABLE.load(Ordering::Relaxed) {
        return Ok(None);
    }
    // A tracer in this process must observe its normal spawn boundary.
    if crate::sys::tracer::traced() {
        return Ok(None);
    }
    let group = group.map(File::open).transpose()?;
    let dir = CString::new(spec.dir.as_os_str().as_bytes())?;
    let program = CString::new(spec.program.as_os_str().as_bytes())?;
    let args: Vec<_> = spec
        .args
        .iter()
        .map(|argument| CString::new(argument.as_bytes()))
        .collect::<Result<_, _>>()?;
    // execvp runs an executable text file without a shebang through the shell.
    let argv: Vec<_> = [c"/bin/sh".as_ptr(), program.as_ptr()]
        .into_iter()
        .chain(args.iter().map(|s| s.as_ptr()))
        .chain([ptr::null()])
        .collect();
    let original = argv[1..].as_ptr();
    // Command keeps the last value of each name.
    let names: std::collections::BTreeMap<_, _> = env.iter().map(|(key, value)| (key, value)).collect();
    let vars: Vec<_> = names
        .into_iter()
        .map(|(key, value)| {
            let mut entry = Vec::with_capacity(key.len() + value.len() + 1);
            entry.extend_from_slice(key.as_bytes());
            entry.push(b'=');
            entry.extend_from_slice(value.as_bytes());
            CString::new(entry)
        })
        .collect::<Result<_, _>>()?;
    let envp: Vec<_> = vars.iter().map(|s| s.as_ptr()).chain([ptr::null()]).collect();
    let null = super::null_file()?.as_raw_fd();
    let stdout = spec.stdout.then(std::io::pipe).transpose()?;
    let out = stdout.as_ref().map_or(null, |(_, w)| w.as_raw_fd());
    let (err_read, err_write) = std::io::pipe()?;
    let (failed, mut report) = std::io::pipe()?;
    let err = err_write.as_raw_fd();
    if [null, out, err, report.as_raw_fd(), guardian.as_raw_fd()]
        .into_iter()
        .any(|fd| fd <= 2)
    {
        return Ok(None);
    }
    // Prepare each fallible output registration before a child exists. The write ends stay blocking.
    let (output, _writer) = match stdout {
        Some((r, w)) => (
            Some(Box::pin(tokio::process::ChildStdout::from_std(OwnedFd::from(r).into())?) as Pipe),
            Some(w),
        ),
        None => (None, None),
    };
    let stderr = tokio::process::ChildStderr::from_std(OwnedFd::from(err_read).into())?;
    let mut pidfd: RawFd = -1;
    // The `struct clone_args` of the Linux UAPI up to `cgroup`, which is 88 bytes: flags, pidfd, child_tid, parent_tid,
    // exit_signal, stack, stack_size, tls, set_tid, set_tid_size, and cgroup. Each field is a u64 on each architecture.
    // libc defines no such type for s390x. Each unused argument is zero.
    let mut args = [0_u64; 11];
    args[0] = u64::from(libc::CLONE_PIDFD.cast_unsigned());
    args[1] = (&raw mut pidfd).addr() as u64;
    args[4] = u64::from(libc::SIGCHLD.cast_unsigned());
    if let Some(group) = &group {
        // CLONE_INTO_CGROUP is bit 33. The c_int definition in libc loses that bit.
        args[0] |= 1 << 33;
        args[10] = u64::from(group.as_raw_fd().cast_unsigned());
    }
    #[expect(
        unsafe_code,
        reason = "create the child in its cgroup and obtain its PID descriptor atomically"
    )]
    // SAFETY: the arguments hold the clone_args of the Linux UAPI. The kernel writes one PID descriptor.
    let child = unsafe {
        if libc::fcntl(failed.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
        libc::syscall(libc::SYS_clone3, &raw const args, size_of_val(&args))
    };
    if child < 0 {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            // Before Linux 5.7 the argument ends before the cgroup descriptor.
            Some(libc::ENOSYS | libc::E2BIG) => UNAVAILABLE.store(true, Ordering::Relaxed),
            Some(libc::EPERM | libc::EACCES | libc::EINVAL | libc::EOPNOTSUPP) => {}
            _ => return Err(error),
        }
        return Ok(None);
    }
    if child == 0 {
        // SAFETY: this child has its own memory and descriptor table. Every string and descriptor was prepared before clone.
        // The child uses only async-signal-safe operations and exits without running Rust destructors after any failure.
        #[expect(unsafe_code, reason = "establish the group, guardian and streams before exec")]
        unsafe {
            let mut setup = || -> io::Result<()> {
                if libc::setpgid(0, 0) < 0 || libc::chdir(dir.as_ptr()) < 0 {
                    return Err(io::Error::last_os_error());
                }
                crate::sys::rt::default_interrupts();
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                super::unix::record(Some(guardian), libc::getpid())?;
                for (from, to) in [(null, 0), (out, 1), (err, 2)] {
                    if libc::dup2(from, to) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                if let Some(inherit) = &mut inherit {
                    inherit()?;
                }
                libc::execve(program.as_ptr(), original, envp.as_ptr());
                if io::Error::last_os_error().raw_os_error() == Some(libc::ENOEXEC) {
                    libc::execve(c"/bin/sh".as_ptr(), argv.as_ptr(), envp.as_ptr());
                }
                Err(io::Error::last_os_error())
            };
            let errno = setup()
                .err()
                .and_then(|error| error.raw_os_error())
                .unwrap_or(libc::EIO);
            // A closed reader cannot receive the errno. The child still reports failure through its exit status.
            drop(report.write_all(&errno.to_ne_bytes()));
            libc::_exit(127);
        }
    }
    let pid = libc::pid_t::try_from(child).expect("Linux PIDs fit pid_t");
    // SAFETY: clone3 supplied one owned descriptor. The parent also establishes the group before cancellation can signal it.
    #[expect(unsafe_code, reason = "own the new PID descriptor and establish its process group")]
    let (ready, setup_error) = unsafe {
        let ready = OwnedFd::from_raw_fd(pidfd);
        let mut setup_error = None;
        if libc::setpgid(pid, pid) < 0 {
            let error = io::Error::last_os_error();
            // EACCES means the child already executed. ESRCH means it exited first.
            if !matches!(error.raw_os_error(), Some(libc::EACCES | libc::ESRCH)) {
                setup_error = Some(error);
                libc::kill(pid, libc::SIGKILL);
            }
        }
        (ready, setup_error)
    };
    Ok(Some(Started {
        id: pid,
        process: Process {
            ready,
            error: failed,
            status: None,
            setup_error,
        },
        pipes: [output, Some(Box::pin(stderr))],
    }))
}
