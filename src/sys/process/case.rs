//! A Linux child starts in its memory group, when it has one. The supervisor reaps it through its PID descriptor.

use std::{
    collections::BTreeMap,
    ffi::{CString, OsString},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{ffi::OsStrExt, process::ExitStatusExt},
    },
    path::Path,
    process::ExitStatus,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::sync::oneshot;

use super::{Context, Mutex, Pipe, ProcessSpec, unix::Image};

/// Either child returns its exit status to the same tree supervisor.
pub(super) enum Running {
    Command(tokio::process::Child),
    Case(Process),
}

impl Running {
    pub(super) async fn wait(&mut self, context: &Context) -> io::Result<ExitStatus> {
        match self {
            Self::Command(child) => child.wait().await,
            Self::Case(child) => child.wait(context).await,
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
    status: Option<ExitStatus>,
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
        Ok(self.status)
    }

    async fn wait(&mut self, context: &Context) -> io::Result<ExitStatus> {
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        // An exit before registration leaves the descriptor readable. Only the supervisor reaps and charges CPU time.
        let (key, ready) = Exits::register(context, self.ready.as_raw_fd())?;
        let cancel = std::mem::DropGuard::new(key, |key| {
            // The last close removes the descriptor from epoll. A queued event cannot wake a later owner of its number.
            context.exits.lock().waiting.remove(&key);
        });
        ready
            .await
            .map_err(|_| io::Error::other("the process exit worker stopped"))??;
        std::mem::DropGuard::dismiss(cancel);
        self.try_wait()?
            .ok_or_else(|| io::Error::other("the PID descriptor became ready before exit"))
    }
}

/// One poller for the test cases of this runtime. Each live case owns one admission token and at most one entry.
#[derive(Debug, Default)]
pub(in crate::sys) struct Exits {
    poll: Option<OwnedFd>,
    running: bool,
    next: u64,
    waiting: BTreeMap<u64, oneshot::Sender<io::Result<()>>>,
}

impl Exits {
    fn register(context: &Context, pid: RawFd) -> io::Result<(u64, oneshot::Receiver<io::Result<()>>)> {
        let mut exits = context.exits.lock();
        let key = exits.next;
        exits.next = key
            .checked_add(1)
            .ok_or_else(|| io::Error::other("process exit limit reached"))?;
        let mut event = libc::epoll_event {
            events: (libc::EPOLLIN | libc::EPOLLONESHOT).cast_unsigned(),
            u64: key,
        };
        // SAFETY: epoll_create1 returns an owned descriptor. Both descriptors stay open while the kernel copies event.
        #[expect(unsafe_code, reason = "register only the PID descriptor of this child")]
        let poll = unsafe {
            if exits.poll.is_none() {
                let fd = libc::epoll_create1(libc::EPOLL_CLOEXEC);
                if fd < 0 {
                    return Err(io::Error::last_os_error());
                }
                exits.poll = Some(OwnedFd::from_raw_fd(fd));
            }
            let poll = exits.poll.as_ref().expect("the exit poller is open").as_raw_fd();
            if libc::epoll_ctl(poll, libc::EPOLL_CTL_ADD, pid, &raw mut event) < 0 {
                return Err(io::Error::last_os_error());
            }
            poll
        };
        let (send, ready) = oneshot::channel();
        exits.waiting.insert(key, send);
        if !exits.running {
            exits.running = true;
            let exits = Arc::clone(&context.exits);
            context.detach(move || Self::watch(&exits, poll));
        }
        Ok((key, ready))
    }

    fn watch(exits: &Mutex<Self>, poll: RawFd) {
        let mut events = [libc::epoll_event { events: 0, u64: 0 }; 64];
        // A drop can remove the last waiter while the worker sleeps. Recheck within one sampling period.
        let timeout = i32::try_from(super::SAMPLING.as_millis()).expect("the sample interval fits milliseconds");
        loop {
            // SAFETY: the worker holds the poller. The array has space for all 64 events.
            #[expect(unsafe_code, reason = "wake only the cases whose PID descriptors are readable")]
            let count = unsafe { libc::epoll_wait(poll, events.as_mut_ptr(), 64, timeout) };
            let failure = (count < 0).then(io::Error::last_os_error);
            let mut state = exits.lock();
            if let Some(error) = failure.filter(|error| error.kind() != io::ErrorKind::Interrupted) {
                for (_, sender) in std::mem::take(&mut state.waiting) {
                    // A canceled caller no longer needs the error.
                    drop(sender.send(Err(error.kind().into())));
                }
            }
            for event in events.iter().take(usize::try_from(count).unwrap_or(0)) {
                let key = event.u64;
                if let Some(sender) = state.waiting.remove(&key) {
                    // Cancellation can drop the receiver just before the exit.
                    drop(sender.send(Ok(())));
                }
            }
            if state.waiting.is_empty() {
                state.running = false;
                return;
            }
        }
    }
}

pub(super) struct Started {
    pub(super) id: libc::pid_t,
    pub(super) process: Process,
    pub(super) setup: io::Result<()>,
    pub(super) pipes: [Option<Pipe>; 2],
}

/// Start a child in its memory group. The caller resumes after exec or exit.
/// A kernel or policy that refuses this start leaves the ordinary helper available.
pub(super) fn spawn(
    spec: &ProcessSpec,
    env: &[(OsString, OsString)],
    group: Option<&Path>,
    guardian: &mut File,
    mut inherit: Option<&mut impl FnMut() -> io::Result<()>>,
) -> io::Result<Option<Started>> {
    // Only the two stack-switching entry points below use the 64-bit kernel signal mask.
    static UNAVAILABLE: AtomicBool = AtomicBool::new(!cfg!(any(target_arch = "x86_64", target_arch = "aarch64")));
    if UNAVAILABLE.load(Ordering::Relaxed) {
        return Ok(None);
    }
    // A tracer in this process must observe its normal spawn boundary.
    if crate::sys::tracer::traced() {
        return Ok(None);
    }
    let group = group.map(File::open).transpose()?;
    let dir = CString::new(spec.dir.as_os_str().as_bytes())?;
    let image = Image::new(
        spec.program.as_os_str(),
        spec.argv(),
        env.iter().map(|(name, value)| (name.as_os_str(), value.as_os_str())),
    )?;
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
    // CLONE_CLEAR_SIGHAND is bit 32. The c_int definition in libc loses that bit.
    // No signal can run a handler of the parent on the shared memory before exec.
    args[0] = u64::from((libc::CLONE_PIDFD | libc::CLONE_VM | libc::CLONE_VFORK).cast_unsigned()) | (1 << 32);
    args[1] = (&raw mut pidfd).addr() as u64;
    args[4] = u64::from(libc::SIGCHLD.cast_unsigned());
    if let Some(group) = &group {
        // CLONE_INTO_CGROUP is bit 33. The c_int definition in libc loses that bit.
        args[0] |= 1 << 33;
        args[10] = u64::from(group.as_raw_fd().cast_unsigned());
    }
    // A concurrent fork can briefly hold the error writer. Never wait for an unrelated child.
    // SAFETY: fcntl checks the descriptor and takes an integer flag.
    #[expect(unsafe_code, reason = "read the setup error without waiting for unrelated children")]
    if unsafe { libc::fcntl(failed.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let previous = mask(u64::MAX)?;
    let mut run = || -> std::convert::Infallible {
        // SAFETY: the child has its own descriptor table. The parent prepared all strings and storage.
        // Use only async-signal-safe calls. Exit without allocation or destructors on failure.
        #[expect(unsafe_code, reason = "establish the group, guardian and streams before exec")]
        unsafe {
            let mut setup = || -> io::Result<()> {
                let group = if spec.terminal {
                    libc::setpgid(0, 0)
                } else {
                    libc::setsid()
                };
                if group < 0 || libc::chdir(dir.as_ptr()) < 0 {
                    return Err(io::Error::last_os_error());
                }
                crate::sys::rt::default_interrupts();
                if libc::signal(libc::SIGPIPE, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(io::Error::last_os_error());
                }
                super::unix::record(Some(&mut *guardian), libc::getpid())?;
                for (from, to) in [(null, 0), (out, 1), (err, 2)] {
                    if libc::dup2(from, to) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                if let Some(inherit) = &mut inherit {
                    inherit()?;
                }
                mask(previous)?;
                Err(image.execute())
            };
            let errno = setup()
                .err()
                .and_then(|error| error.raw_os_error())
                .unwrap_or(libc::EIO);
            // A closed reader cannot receive the errno. The child still reports failure through its exit status.
            drop(report.write_all(&errno.to_ne_bytes()));
            libc::_exit(127);
        }
    };
    let child = launch(&mut args, &mut run);
    let restored = mask(previous);
    if child < 0 {
        restored?;
        let error = io::Error::from_raw_os_error(-child);
        match error.raw_os_error() {
            // Before Linux 5.7 the argument ends before the cgroup descriptor.
            Some(libc::ENOSYS | libc::E2BIG) => UNAVAILABLE.store(true, Ordering::Relaxed),
            Some(libc::EPERM | libc::EACCES | libc::EINVAL | libc::EOPNOTSUPP) => {}
            _ => return Err(error),
        }
        return Ok(None);
    }
    drop(report);
    let pid = child;
    // SAFETY: clone3 wrote one descriptor. The child established its group before the parent resumed.
    #[expect(unsafe_code, reason = "own the new PID descriptor")]
    let ready = unsafe { OwnedFd::from_raw_fd(pidfd) };
    if restored.is_err() {
        // SAFETY: this child is still ours. An exited child already needs only reaping.
        #[expect(unsafe_code, reason = "stop the child if the parent cannot restore its signal mask")]
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    Ok(Some(Started {
        id: pid,
        process: Process { ready, status: None },
        setup: restored.and_then(|_| setup_result(failed)),
        pipes: [output, Some(Box::pin(stderr))],
    }))
}

/// `CLONE_VFORK` releases the parent after exec or exit. A failed child has already written one errno.
/// Another child can still hold a writer. An empty pipe then gives `WouldBlock` instead of EOF.
fn setup_result(mut failed: std::io::PipeReader) -> io::Result<()> {
    let mut errno = [0; size_of::<i32>()];
    match failed.read(&mut errno) {
        Ok(0) => Ok(()),
        Ok(n) if n == errno.len() => Err(io::Error::from_raw_os_error(i32::from_ne_bytes(errno))),
        Ok(_) => Err(io::ErrorKind::UnexpectedEof.into()),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
        Err(error) => Err(error),
    }
}

/// Set all 64 signals of the Linux kernel, including the two that the C library reserves for threads.
fn mask(signals: u64) -> io::Result<u64> {
    let mut old = 0_u64;
    // SAFETY: both masks have the exact kernel size. The call changes only the calling thread.
    #[expect(unsafe_code, reason = "block all handlers while the child shares memory")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_rt_sigprocmask,
            libc::SIG_SETMASK,
            &raw const signals,
            &raw mut old,
            size_of::<u64>(),
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(old)
    }
}

/// The child of clone3 starts on an empty stack. It must call the entry point before any access to a parent stack slot.
/// The parent gets a PID or a negative errno. Its stack stays live until the child exits or replaces its image.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn launch<F: FnMut() -> std::convert::Infallible>(args: &mut [u64; 11], run: &mut F) -> libc::pid_t {
    extern "C" fn enter<F: FnMut() -> std::convert::Infallible>(run: &mut F) -> ! {
        match run() {}
    }

    // The child uses at most 64 KiB for the setup calls and no heap. Both ABIs require 16-byte alignment.
    let mut stack = std::mem::MaybeUninit::<[u128; 4096]>::uninit();
    args[5] = stack.as_mut_ptr().addr() as u64;
    args[6] = size_of_val(&stack) as u64;
    let result: i64;
    // SAFETY: the kernel reads clone_args and writes the PID descriptor. The child alone calls enter.
    // CLONE_VFORK keeps the caller suspended during the exclusive borrow of run and the child stack.
    #[expect(unsafe_code, reason = "clone3 has no C wrapper that switches stacks")]
    unsafe {
        #[cfg(target_arch = "x86_64")]
        std::arch::asm!(
            "syscall",
            "test rax, rax",
            "jnz 2f",
            "mov rdi, rdx",
            "call {enter}",
            "2:",
            inlateout("rax") libc::SYS_clone3 => result,
            in("rdi") args.as_ptr(), in("rsi") size_of_val(args), in("rdx") run,
            lateout("rcx") _, lateout("r11") _,
            enter = sym enter::<F>,
        );
        #[cfg(target_arch = "aarch64")]
        std::arch::asm!(
            "svc 0",
            "cbnz x0, 2f",
            "mov x0, x2",
            "bl {enter}",
            "2:",
            in("x8") libc::SYS_clone3,
            inlateout("x0") args.as_ptr() => result,
            in("x1") size_of_val(args), in("x2") run,
            enter = sym enter::<F>,
        );
    }
    libc::pid_t::try_from(result).expect("Linux PIDs and errors fit pid_t")
}

/// On other architectures the ordinary helper establishes the same process group and memory limit.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn launch(_: &mut [u64; 11], _: &mut impl FnMut() -> std::convert::Infallible) -> libc::pid_t {
    -libc::ENOSYS
}
