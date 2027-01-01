//! Child processes: direct exec, bounded output capture, deadlines, and whole-tree cleanup.
//!
//! Each child runs in its own tree: a process group on Unix, a Job Object on Windows. After the child exits,
//! its tree is killed, so grandchildren never outlive it. Nothing passes through a shell.

#[cfg(target_os = "linux")]
mod case;
#[cfg(target_os = "linux")]
pub(in crate::sys) use case::Exits;
#[cfg(target_os = "linux")]
mod linux;
pub(crate) mod startup;
#[cfg(target_os = "linux")]
pub mod supervise;
#[cfg(target_os = "linux")]
pub(crate) use linux::LOADER;
#[cfg(target_os = "linux")]
pub(in crate::sys) use linux::limits;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(super) use macos::prepare_fork;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::Pipe as OverlappedPipe;
mod workload;
use workload::Workload;
pub use workload::{Measurement, measure};

use std::{
    ffi::OsString,
    fs::File,
    future::{Future, poll_fn},
    io::{self, IsTerminal, Read, Seek, Write},
    path::{Path, PathBuf},
    pin::Pin,
    process::{ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context as Waker, Poll, Wake},
    time::Duration,
};

#[cfg(unix)]
use tokio::io::AsyncWrite;
use tokio::{
    io::{AsyncRead, ReadBuf},
    time::{Instant, Sleep, sleep, sleep_until},
};
#[cfg(target_os = "macos")]
pub(crate) use unix::exclude_start;
#[cfg(unix)]
use unix::{Tree, spool};
#[cfg(unix)]
pub(crate) use unix::{direct, prepare};
#[cfg(windows)]
use windows::{Tree, spool};

use crate::sys::{
    fs::At,
    rt::{self, Budget, Charge, Context, Mutex, Reservation, Token},
};

/// Check after 1, 2, 4, 8 and then at most 16 ms. Linux can scan all of /proc on each check. 100 ms are ten checks.
/// The bound counts these waits and not the clock. So a pause of the machine takes one wait, and an event that comes with
/// the end of the pause still counts.
struct Backoff {
    left: Duration,
    delay: Duration,
}

impl Backoff {
    fn new(bound: Duration) -> Self {
        Self {
            left: bound,
            delay: Duration::from_millis(1),
        }
    }

    fn next(&mut self) -> Instant {
        let wait = self.delay.min(self.left);
        self.left -= wait;
        self.delay = (2 * self.delay).min(Duration::from_millis(16));
        Instant::now() + wait
    }

    fn over(&self) -> bool {
        self.left.is_zero()
    }
}

/// Ends when the output pipes of an ended program had [`DRAIN`] to close.
pub(in crate::sys) async fn drained() {
    let mut wait = Backoff::new(DRAIN);
    while !wait.over() {
        sleep_until(wait.next()).await;
    }
}

impl Tree {
    /// Waits up to one second for the process tree to have no live members.
    async fn wait_empty(&mut self) -> bool {
        let mut wait = Backoff::new(Duration::from_secs(1));
        while !self.empty() {
            if wait.over() {
                return false;
            }
            self.kill();
            sleep_until(wait.next()).await;
        }
        true
    }
}

#[cfg(target_os = "macos")]
pub(crate) use macos::gone;
#[cfg(unix)]
pub(crate) use unix::end_by;
#[cfg(unix)]
pub use unix::helper;
#[cfg(unix)]
pub(crate) use unix::{Completion, completion_info, trees};
#[cfg(target_os = "linux")]
pub(crate) use unix::{receive_descriptor, send_descriptor};
#[cfg(windows)]
pub(crate) use windows::{Completion, DraftSource, completion_info, gone, trees};

/// The setting that names subrosa to the tracer, which starts it in place of a program that loads no tracer.
#[cfg(unix)]
pub(crate) const SUPERVISOR: &str = "SUBROSA_TRACE_SUPERVISOR";

static PROGRAM: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Keeps `program` as the program of subrosa. Only the `main` of subrosa calls this, so a test harness or another program that
/// uses this library has no program of subrosa.
pub(crate) fn enter(program: PathBuf) {
    PROGRAM.get_or_init(|| program);
}

/// The program of subrosa, once its `main` entered.
pub(crate) fn program() -> Option<&'static std::path::Path> {
    PROGRAM.get().map(PathBuf::as_path)
}

/// Whether this process is the program subrosa, under each file name that an installer gives it, so it can start itself
/// again. A test harness or another program that runs this code starts nothing.
pub(crate) fn own() -> bool {
    let (Some(program), Ok(exe)) = (program(), std::env::current_exe()) else {
        return false;
    };
    exe == program
        || matches!(
            (std::fs::canonicalize(&exe), std::fs::canonicalize(program)),
            (Ok(exe), Ok(program)) if exe == program
        )
}

/// A one-shot editor request can end before its input pipe closes. A runtime job would hold
/// shutdown until EOF. Only this process reads its standard input.
pub(crate) async fn draft_input(context: &Context) -> io::Result<rt::Bytes> {
    let budget = context.buffers().clone();
    rt::request_io("sr-draft-input", move || budget.read(io::stdin().lock(), 0)).await
}

/// Only the caller owns the output streams. The worker has its own process group.
fn worker(args: &[OsString], id: &str, stdin: Stdio) -> io::Result<tokio::process::Child> {
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command
        .arg(rt::coordinator::WORKER)
        .arg(id)
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(false);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP);
    {
        #[cfg(target_os = "macos")]
        let _guard = exclude_start();
        command.spawn()
    }
}

// One receiver per running script. Each leaves on publication or when its last reader leaves.
static CALLER: std::sync::OnceLock<(u32, tokio::sync::watch::Sender<()>)> = std::sync::OnceLock::new();
static DETACHED: AtomicBool = AtomicBool::new(false);

/// The holder record names the command that the user can interrupt.
pub(crate) fn caller() -> u32 {
    CALLER.get().map_or_else(std::process::id, |caller| caller.0)
}

/// Keeps the caller of this build worker, whose role has the text `id`. Gives the facts of [`build_worker`].
pub(crate) fn build_caller(id: &std::ffi::OsStr) -> Option<Vec<u64>> {
    let (process, facts) = id.to_str()?.strip_prefix("build-")?.split_once('-')?;
    let facts = facts.split('-').map(|fact| fact.parse().ok()).collect::<Option<_>>()?;
    CALLER
        .set((process.parse().ok()?, tokio::sync::watch::Sender::new(())))
        .ok()?;
    Some(facts)
}

pub(crate) fn detached() -> bool {
    DETACHED.load(Ordering::Acquire)
}

/// Keep this receiver through the native wait. The sender counts the scripts that can still publish.
pub(crate) fn script() -> Option<impl Future<Output = impl Sized>> {
    let mut caller = CALLER.get()?.1.subscribe();
    Some(async move {
        // A closed pipe and a lost caller both end delivery.
        drop(caller.changed().await);
        caller
    })
}

/// EOF also covers an abrupt exit. A script can finish only for a live reader, for at most 15 minutes.
pub(crate) async fn disconnected() {
    // A pipe error also means that the caller cannot receive a reply.
    drop(rt::request_io("sr-caller", || io::stdin().read(&mut [0])).await);
    DETACHED.store(true, Ordering::Release);
    let caller = &CALLER.get().expect("a build worker has a caller").1;
    if caller.send(()).is_ok() {
        rt::until(rt::sleep(rt::coordinator::LIMIT), caller.closed())
            .await
            .unwrap_or_default();
    }
}

/// The `size` bytes of state that the caller of this build worker sent on its input ([`build_worker`]). Fewer bytes mean
/// that the caller left.
pub(crate) async fn sent_state(context: &Context, size: u64) -> io::Result<rt::Bytes> {
    let budget = context.state_buffers().clone();
    rt::request_io("sr-caller", move || budget.read(io::stdin().lock().take(size), size)).await
}

/// Runs the command line of this process in a worker, which gets `facts` ([`build_caller`]) and `state`
/// ([`sent_state`]). Gives its exit code.
///
/// Only the caller owns the downstream pipes. The worker sees EOF on its input
/// when the caller is interrupted or killed, even if the caller cannot send a message.
pub(crate) async fn build_worker(context: &Context, facts: &[u64], state: Option<rt::Bytes>) -> io::Result<u8> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let process = u64::from(std::process::id());
    let words: Vec<_> = std::iter::once(&process).chain(facts).map(u64::to_string).collect();
    let mut child = worker(&args, &format!("build-{}", words.join("-")), Stdio::piped())?;
    // Child::wait closes standard input. Keep the writer on the interruptible root, even during a blocked write.
    let mut caller = input_pipe(&mut child);
    let context = context.clone();
    let handle = tokio::runtime::Handle::current();
    let output = rt::request_io("sr-build-output", move || {
        let status = handle.block_on(worker_output(&context, &mut child, |i, bytes| {
            // A closed output discards the rest of the stream without changing the verdict.
            if i == 0 {
                drop(io::stdout().write_all(bytes));
            } else {
                drop(io::stderr().write_all(bytes));
            }
            Ok(())
        }))?;
        worker_exit(status)
    });
    // The send owns the bytes. The caller keeps the pipe open while the worker replies.
    let sent = async {
        if let (Some(pipe), Some(state)) = (caller.as_mut(), state) {
            let mut rest = &state[..];
            poll_fn(|cx| feed(cx, pipe, &mut rest)).await;
        }
    };
    rt::both(output, sent).await.0
}

/// Runs a private copy of this command in its own process group. Only the coordinator can cancel
/// that worker. The worker never holds the editor's reply pipes.
pub(crate) async fn coordinated(
    context: &Context,
    args: &[OsString],
    id: &crate::digest::B3,
) -> io::Result<std::process::ExitCode> {
    // A background Unix process group cannot read its controlling terminal. Only that case
    // needs a foreground reader. Editor pipes and files pass straight to the worker.
    let stdin = if cfg!(unix) && io::stdin().is_terminal() {
        let bytes = draft_input(context).await?;
        let mut file = spool()?;
        file.write_all(&bytes)?;
        file.rewind()?;
        Stdio::from(file)
    } else {
        Stdio::inherit()
    };
    let mut child = worker(args, &id.to_string(), stdin)?;
    let memory = context.capture_buffers();
    let mut captures = [Capture::new(memory)?, Capture::new(memory)?];
    let status = worker_output(context, &mut child, |i, bytes| {
        captures[i].append(bytes, context.spool())
    })
    .await
    .map_err(|error| io::Error::new(error.kind(), format!("cannot capture the editor reply: {error}")))?;
    let code = worker_exit(status)?.into();
    let [stdout, stderr] = captures;
    // Keep the interrupt and deadline active even when the editor stops reading.
    rt::request_io("sr-draft-reply", move || {
        let mut stdout = stdout.reader()?;
        let mut stderr = stderr.reader()?;
        let copied = io::copy(&mut stdout, &mut io::stdout().lock())
            .and_then(|_| io::copy(&mut stderr, &mut io::stderr().lock()));
        // A closed editor pipe discards the reply. The worker still owns the verdict.
        if let Err(error) = copied
            && error.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(error);
        }
        Ok(code)
    })
    .await
}

/// Drain both streams until exit. A pipe that the worker passed to a child has a bounded drain.
async fn worker_output(
    context: &Context,
    child: &mut tokio::process::Child,
    mut keep: impl FnMut(usize, &[u8]) -> io::Result<()>,
) -> io::Result<ExitStatus> {
    let mut pipes = output_pipes(child);
    let memory = context.capture_buffers();
    let mut chunk = memory.vec(CHUNK)?;
    chunk.resize(CHUNK, 0);
    let mut read = std::pin::pin!(poll_fn(|cx| -> Poll<io::Result<()>> {
        for (i, pipe) in pipes.iter_mut().enumerate() {
            drain(cx, pipe, &mut chunk, |bytes| keep(i, bytes))?;
        }
        if pipes.iter().all(Option::is_none) {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }));
    let status = match rt::until(child.wait(), read.as_mut()).await {
        Ok(result) => {
            result?;
            child.wait().await?
        }
        Err(exit) => {
            let status = exit?;
            // An inherited pipe must not keep a finished worker's caller waiting.
            rt::until(drained(), read)
                .await
                .map_err(|()| io::ErrorKind::TimedOut)??;
            status
        }
    };
    Ok(status)
}

fn worker_exit(status: ExitStatus) -> io::Result<u8> {
    let code = status
        .code()
        .and_then(|value| u8::try_from(value).ok())
        .ok_or_else(|| io::Error::other(format!("the worker ended with {status}")))?;
    if code == 130 {
        return Err(io::Error::other("the worker stopped before delivery"));
    }
    Ok(code)
}

/// Runs `program` in place of subrosa: the program of `sr run`, or an extension. On Unix the
/// process becomes the program, so this returns only when the program does not start. The program gets the default
/// signal actions and an empty signal mask. Windows instead starts the program, ignores Ctrl-C delivered by the console
/// to that program, and waits. subrosa exits with the program's full 32-bit exit code.
pub fn replace(mut program: std::process::Command) -> io::Error {
    #[cfg(target_os = "macos")]
    let _guard = exclude_start();
    #[cfg(unix)]
    let failed = std::os::unix::process::CommandExt::exec(&mut program);
    #[cfg(windows)]
    let failed = {
        crate::sys::rt::pass_interrupts();
        match crate::sys::fs::unheld(|| program.spawn()).and_then(|mut child| child.wait()) {
            Ok(status) => std::process::exit(status.code().unwrap_or(1)),
            Err(error) => error,
        }
    };
    failed
}

#[cfg(unix)]
pub(crate) type Detached = std::process::Child;
#[cfg(windows)]
pub(crate) type Detached = std::os::windows::io::OwnedHandle;

/// Starts subrosa again in a process of its own in `dir`, and does not wait for it: null standard streams, no handle or
/// terminal of subrosa, and a process group of its own. Only the program subrosa starts itself ([`own`]). On Windows,
/// the process runs in the directory of its program. Under the tracer of an outer run, the process starts under a
/// trace of its own name, so that tracer gets no event of a process that outlives its run (`sys::tracer`).
pub(crate) fn detach(
    args: &[&std::ffi::OsStr],
    variables: &[(&std::ffi::OsStr, &std::ffi::OsStr)],
    dir: &std::path::Path,
) -> io::Result<Detached> {
    start_detached(
        args,
        variables,
        dir,
        #[cfg(unix)]
        Stdio::null(),
    )
}

fn start_detached(
    args: &[&std::ffi::OsStr],
    variables: &[(&std::ffi::OsStr, &std::ffi::OsStr)],
    #[cfg_attr(
        windows,
        expect(unused_variables, reason = "a Windows helper runs beside its program")
    )]
    dir: &std::path::Path,
    #[cfg(unix)] stdin: Stdio,
) -> io::Result<Detached> {
    if !own() {
        return Err(io::Error::other("only the program subrosa starts itself again"));
    }
    let leaving = crate::sys::tracer::leaving();
    #[cfg(unix)]
    let mut given = variables.to_vec();
    #[cfg(unix)]
    if let Some(name) = &leaving {
        given.push((std::ffi::OsStr::new("SUBROSA_TRACE"), std::ffi::OsStr::new(name)));
        given.push((
            std::ffi::OsStr::new(crate::sys::tracer::PRELOAD),
            std::ffi::OsStr::new(""),
        ));
    }
    #[cfg(windows)]
    let started = crate::sys::tracer::delegated(leaving.as_deref().map(str::as_bytes), || {
        windows::start_sr(args, variables)
    });
    #[cfg(unix)]
    let started = detach_program(&std::env::current_exe()?, args, &given, dir, stdin);
    if let (Ok(_), Some(name)) = (&started, &leaving) {
        crate::sys::tracer::left(name);
    }
    started
}

/// Starts `exe` with the native detached-process settings used by [`detach`].
pub(crate) fn detach_program(
    exe: &std::path::Path,
    args: &[&std::ffi::OsStr],
    variables: &[(&std::ffi::OsStr, &std::ffi::OsStr)],
    dir: &std::path::Path,
    #[cfg(unix)] stdin: Stdio,
) -> io::Result<Detached> {
    #[cfg(windows)]
    let started = windows::detach_program(exe, args, variables, dir);
    #[cfg(unix)]
    let started = {
        let mut program = std::process::Command::new(exe);
        program.args(args).envs(variables.iter().copied()).current_dir(dir);
        program.stdin(stdin).stdout(Stdio::null()).stderr(Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut program, 0);
        #[cfg(target_os = "macos")]
        let _guard = exclude_start();
        program.spawn()
    };
    started
}

#[cfg(unix)]
pub(crate) fn reap_bootstrap(child: &mut Detached) -> io::Result<()> {
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("the detached bootstrap fails: {status}")))
    }
}

/// Detaches this bootstrap and execs subrosa with `args`. The parent reaps only the short bootstrap.
#[cfg(unix)]
pub(crate) fn bootstrap(args: &[&std::ffi::OsStr]) -> io::Result<()> {
    use std::{
        ffi::CString,
        os::{fd::AsRawFd, unix::ffi::OsStrExt},
    };
    // A private service bootstrap forks before it creates a runtime.
    #[cfg(target_os = "macos")]
    prepare_fork();
    let exe = std::env::current_exe()?;
    let exe = CString::new(exe.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let arguments = args
        .iter()
        .map(|arg| CString::new(arg.as_bytes()).map_err(io::Error::other))
        .collect::<io::Result<Vec<_>>>()?;
    let args = std::iter::once(exe.as_ptr())
        .chain(arguments.iter().map(|arg| arg.as_ptr()))
        .chain([std::ptr::null()])
        .collect::<Vec<_>>();
    let environment = [std::ptr::null()];
    let fd = null_file()?.as_raw_fd();
    // SAFETY: all strings and descriptors are prepared. The grandchild uses only async-signal-safe calls and execs or exits.
    #[expect(unsafe_code, reason = "the bootstrap detaches and execs")]
    if unsafe { crate::sys::fs::detach([fd])? } {
        // SAFETY: as above. No Rust destructor runs in this child.
        unsafe {
            libc::setsid();
            for target in 0..3 {
                libc::dup2(fd, target);
            }
            libc::execve(exe.as_ptr(), args.as_ptr(), environment.as_ptr());
            libc::_exit(127);
        }
    }
    Ok(())
}

/// Whether a detached process still runs. Reaps an ended Unix child.
pub(crate) fn running(process: &mut Detached) -> io::Result<bool> {
    #[cfg(unix)]
    {
        process.try_wait().map(|status| status.is_none())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::WaitForSingleObject,
        };
        // SAFETY: the owned process handle stays live through the call.
        #[expect(unsafe_code, reason = "a Windows wait")]
        let status = unsafe { WaitForSingleObject(process.as_raw_handle(), 0) };
        match status {
            WAIT_TIMEOUT => Ok(true),
            WAIT_OBJECT_0 => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

/// Windows checks these files on a miss of its application compatibility cache.
/// The loader can map `apphelp.dll`. The two databases supply the merged `AppPatch\<stamp>.sysmain.sdb`.
pub(crate) fn compatibility_files() -> Option<[PathBuf; 3]> {
    if !cfg!(windows) {
        return None;
    }
    let root = PathBuf::from(std::env::var_os("SystemRoot")?);
    Some(
        [
            r"System32\apphelp.dll",
            r"AppPatch\sysmain.sdb",
            r"AppPatch\MergeSdbFilesSource\sysMerge.sdb",
        ]
        .map(|file| root.join(file)),
    )
}

/// A process variable has a nonempty name, separate from its value.
pub(crate) fn variable_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['=', '\0'])
}

/// Whether two environment names match under the current host rule.
#[cfg(not(windows))]
pub(crate) fn same_variable(left: &str, right: &str) -> bool {
    left == right
}

#[cfg(windows)]
pub use windows::{OPEN, opened, trace_self};
#[cfg(windows)]
pub(crate) use windows::{PDB_ENDPOINT, same_variable};

/// Opens the file `page` for the user. With `BROWSER` set, its program takes the path and the terminal of subrosa, and
/// subrosa waits for it, as Cargo does, so a browser of the terminal works. Else the opener of the host takes the page
/// with no wait. Each program starts outside the job of subrosa, so the browser outlives subrosa. An error names the
/// program, or `None` for the shell.
pub(crate) fn open(page: &std::path::Path) -> Result<(), (Option<OsString>, io::Error)> {
    let (program, waits) = match std::env::var_os("BROWSER") {
        Some(browser) => (browser, true),
        #[cfg(windows)]
        None => return windows::open(page).map_err(|error| (None, error)),
        #[cfg(target_os = "macos")]
        None => (OsString::from("/usr/bin/open"), false),
        #[cfg(all(unix, not(target_os = "macos")))]
        None => (OsString::from("xdg-open"), false),
    };
    let started = found(&program)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such program"))
        .and_then(|exe| match waits {
            true => attached(&exe, &[page.as_os_str()]).map(drop),
            false => detach_program(
                &exe,
                &[page.as_os_str()],
                &[],
                &std::env::current_dir()?,
                #[cfg(unix)]
                Stdio::null(),
            )
            .map(drop),
        });
    started.map_err(|error| (Some(program), error))
}

/// Runs `exe` with the arguments `args` and the terminal of subrosa, outside the job of subrosa on Windows, and waits
/// for it. So each process that it starts outlives subrosa.
fn attached(exe: &std::path::Path, args: &[&std::ffi::OsStr]) -> io::Result<ExitStatus> {
    let mut program = std::process::Command::new(exe);
    program.args(args);
    #[cfg(windows)]
    let mut child = windows::outside(|breakaway| {
        std::os::windows::process::CommandExt::creation_flags(&mut program, breakaway).spawn()
    })?;
    #[cfg(unix)]
    let mut child = {
        #[cfg(target_os = "macos")]
        let _guard = exclude_start();
        program.spawn()?
    };
    child.wait()
}

/// The program `name`: a path as written, else the first file of that name in an absolute directory of `PATH`.
pub fn found(name: impl AsRef<std::ffi::OsStr>) -> Option<std::path::PathBuf> {
    let name = name.as_ref();
    let path = std::path::PathBuf::from(name);
    if path.components().count() > 1 {
        return std::path::absolute(&path).ok().filter(|path| path.is_file());
    }
    let dirs = std::env::var_os("PATH").unwrap_or_default();
    let mut exe = name.to_owned();
    exe.push(".exe");
    let names = match cfg!(windows) {
        true => vec![exe, name.to_owned()],
        false => vec![name.to_owned()],
    };
    (std::env::split_paths(&dirs).filter(|dir| dir.is_absolute()))
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| candidate.is_file())
}

/// Bytes of each stream kept in memory. The rest goes to an anonymous spool file.
const HEAD: usize = 64 * 1024;
/// How long a stopped child has to exit before its tree is killed.
const GRACE: Duration = Duration::from_secs(1);
/// How long the output pipes may stay open after the tree is killed.
const DRAIN: Duration = Duration::from_secs(1);
/// Read size for each output pipe.
const CHUNK: usize = 64 * 1024;

/// The record prefix and platform configuration owned by the operation that observes a child.
#[derive(Clone, Debug)]
pub struct Observation {
    pub(crate) prefix: PathBuf,
    library: PathBuf,
    /// Private launch settings. Only the platform observer reads these values.
    pub(crate) settings: Vec<(OsString, OsString)>,
}

/// Reads a line of the standard output of a child that runs tests in rounds: the count of the tests that start there, 0
/// where the last ones ended, else `None`.
pub type Round = fn(&[u8]) -> Option<u32>;

/// One child process to run.
#[derive(Clone, Debug)]
pub struct ProcessSpec {
    /// The absolute path of the program. No search path applies.
    pub program: PathBuf,
    /// The first argument, which names the program to itself. Else it is the path of the program, as always on Windows.
    pub name: Option<OsString>,
    /// The arguments after the program name.
    pub args: Vec<OsString>,
    /// The complete environment. Nothing is inherited.
    pub env: Vec<(OsString, OsString)>,
    /// The observation requested for this child. An inherited environment cannot authorize another observation.
    pub observation: Option<Observation>,
    /// The working directory.
    pub dir: PathBuf,
    /// The time after which the child stops with [`Status::Deadline`].
    pub deadline: Option<Duration>,
    /// For a child that runs tests in rounds, `deadline` is the time of one test. From a count of this reader on, the
    /// child has that many times `deadline`. It has no end outside a round, where rustdoc compiles.
    pub rounds: Option<Round>,
    /// Whether the caller reads the standard output. Else it goes to the null device, and the result holds none.
    pub stdout: bool,
    /// The bytes of the standard input, of any length, which the supervisor writes as the pipe takes them, beside the
    /// drain of the output. Then the input closes. Else the standard input is the null device.
    pub stdin: Option<Vec<u8>>,
    /// Whether the child keeps the terminal of subrosa. Otherwise, starts a separate Unix session or uses no Windows
    /// console. Programs requesting terminal input, such as ssh passphrases, fail immediately.
    pub terminal: bool,
    /// The directories that the child, and each process that it starts, may write below. The kernel keeps each other
    /// path read-only to them, where the host can ([`contains`]). The rule of Windows keeps only the store: each path
    /// outside it stays as the user may write it. Empty: the child writes each path that its user may.
    pub writes: Vec<PathBuf>,
    /// The directories that the kernel keeps read-only to the child and to each process that it starts, but below a
    /// directory of `writes`. With one, each other path stays as the user may write it. Only a host that protects
    /// saved files takes one (`protects_saved_files`). On Windows the observer of the child keeps them instead.
    pub keeps: Vec<PathBuf>,
    /// The directory of which the child gets its own copy.
    pub own: Option<Own>,
    /// The kernel read policy of a qualified team compiler. The child cannot remove it.
    #[cfg(target_os = "macos")]
    pub read_policy: Option<String>,
    /// Declared compiler inputs. A missing rule permits ordinary host reads.
    #[cfg(not(target_os = "macos"))]
    pub read_policy: Option<Vec<PathBuf>>,
    /// The only children the protected compiler can execute. A read grant alone never grants execution.
    #[cfg(target_os = "linux")]
    pub link_programs: Vec<PathBuf>,
}

impl Observation {
    /// The operating system's NUL-terminated name and value entries. The observer alone consumes them.
    fn block(&self) -> Vec<u8> {
        let mut block = Vec::new();
        for (key, value) in self
            .settings
            .iter()
            .map(|(k, v)| (k.as_os_str(), v.as_os_str()))
            .chain([
                (crate::sys::tracer::PRELOAD.as_ref(), self.library.as_os_str()),
                ("SUBROSA_TRACE".as_ref(), self.prefix.as_os_str()),
            ])
        {
            block.extend_from_slice(key.as_encoded_bytes());
            block.push(b'=');
            block.extend_from_slice(value.as_encoded_bytes());
            block.push(0);
        }
        block
    }

    pub(crate) fn new(library: &Path, prefix: &Path, skip: OsString) -> Self {
        Self {
            prefix: prefix.to_owned(),
            library: library.to_owned(),
            settings: vec![
                ("SUBROSA_TRACE_SKIP".into(), skip),
                (
                    "SUBROSA_TRACE_VERSION".into(),
                    crate::format::trace::OBSERVATION.to_string().into(),
                ),
            ],
        }
    }
}

impl ProcessSpec {
    /// A child with the given arguments, complete environment and working directory.
    #[must_use]
    pub fn new(program: PathBuf, args: Vec<OsString>, env: Vec<(OsString, OsString)>, dir: PathBuf) -> Self {
        Self {
            program,
            name: None,
            args,
            env,
            dir,
            deadline: None,
            rounds: None,
            stdout: true,
            stdin: None,
            terminal: true,
            observation: None,
            writes: Vec::new(),
            keeps: Vec::new(),
            own: None,
            read_policy: None,
            #[cfg(target_os = "linux")]
            link_programs: Vec::new(),
        }
    }

    /// The arguments of the program, the first of which names it.
    #[cfg(unix)]
    fn argv(&self) -> impl Iterator<Item = &std::ffi::OsStr> {
        let name = self.name.as_deref().unwrap_or(self.program.as_os_str());
        std::iter::once(name).chain(self.args.iter().map(OsString::as_os_str))
    }
}

/// A directory of the store that a child writes ([`ProcessSpec::own`]). Each start makes the copy again, and each path
/// of the environment in the directory then names its place in the copy.
#[derive(Clone, Debug)]
pub struct Own {
    /// The tree that holds the directory. The copy has the same directories above it.
    pub top: PathBuf,
    /// The directory.
    pub from: PathBuf,
    /// The place of the copy, which the child may write.
    pub to: PathBuf,
}

impl Own {
    /// Makes the copy for a child with the environment `env`.
    async fn make(&self, context: &Context, env: &mut [(OsString, OsString)]) -> io::Result<()> {
        for (_, value) in env {
            if let Ok(below) = Path::new(value).strip_prefix(&self.from) {
                *value = (self.to.components().chain(below.components()))
                    .collect::<PathBuf>()
                    .into_os_string();
            }
        }
        let own = self.clone();
        let copy = move || crate::sys::fs::copy_stored(&own.top, &own.from, &own.to).at(&own.to);
        context.blocking(usize::MAX, copy).await
    }
}

/// Whether the kernel of this host keeps the writes of a child below its directories ([`ProcessSpec::writes`]): Seatbelt
/// on macOS, Landlock of ABI 2 or later on Linux, and a restricted token on Windows, which keeps only the store
/// (`windows::contain`).
#[must_use]
pub fn contains() -> bool {
    #[cfg(target_os = "linux")]
    let contains = linux::landlock() >= 2;
    #[cfg(any(target_os = "macos", windows))]
    let contains = true;
    contains
}

/// Whether this process can protect saved contents and metadata outside the action directories
/// ([`ProcessSpec::keeps`]). The Mac start helper installs the rule. A library client has no helper.
/// Windows protects the store. Linux Landlock permits changes to permissions and timestamps.
pub(crate) fn protects_saved_files() -> bool {
    cfg!(target_os = "macos") && program().is_some()
}

/// Whether this host keeps the contents and the names of saved files from each process of an action, which a rename check
/// needs: Landlock of ABI 3 or later on Linux, which also refuses a truncation, and the tracer on Windows
/// ([`ProcessSpec::keeps`]). The start helper installs the rule of Linux too.
pub(crate) fn protects_saved_contents() -> bool {
    #[cfg(target_os = "linux")]
    let protects = linux::landlock() >= 3 && program().is_some();
    #[cfg(not(target_os = "linux"))]
    let protects = cfg!(windows);
    protects
}

/// A successful child left a pipe with incomplete output.
#[derive(Debug)]
pub(crate) struct IncompleteOutput;

impl std::fmt::Display for IncompleteOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the process output is incomplete")
    }
}

impl std::error::Error for IncompleteOutput {}

/// How a child ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// It exited with this code.
    Exited(i32),
    /// A signal ended it (Unix).
    Signaled(i32),
    /// Its deadline passed, so it was stopped.
    Deadline,
    /// Its caller stopped it.
    Cancelled,
    /// Its output could not be stored, so it was stopped.
    CaptureFailed,
}

impl Status {
    /// How a child ended, as a clause of a message: "it exited with code 1". `deadline` is the deadline of its spec,
    /// which a message names when it passed.
    #[must_use]
    pub fn ended(self, deadline: Option<Duration>) -> String {
        match (self, deadline) {
            (Self::Exited(code), _) => format!("it exited with code {code}"),
            (Self::Signaled(signal), _) => format!("signal {signal} ended it"),
            (Self::Deadline, Some(deadline)) => format!("it ran longer than {} s", deadline.as_secs()),
            (Self::Deadline | Self::Cancelled, _) => "it was stopped".to_owned(),
            (Self::CaptureFailed, _) => "its output could not be kept".to_owned(),
        }
    }
}

/// What running a child produced.
#[derive(Debug)]
pub struct ProcessResult {
    /// How it ended.
    pub status: Status,
    /// Its standard output.
    pub stdout: Capture,
    /// Its standard error.
    pub stderr: Capture,
    /// Whether its whole tree is confirmed gone.
    pub cleaned: bool,
    /// The total time in test rounds, when the child reports them. This excludes compilation between rounds.
    pub round_time: Option<Duration>,
    /// Tree user and system CPU time. Windows includes every job process. Unix includes the child and descendants
    /// that it waits for.
    pub cpu: Duration,
    /// The observed tree peak and native OOM evidence. Admission estimates remain on the token.
    pub memory: Memory,
    /// Whether a process of the tree still ran 100 ms after the child exited, so that the tree killed it.
    pub leaked: bool,
}

/// Native process-tree memory observations. A sample is a lower bound, not a kernel high-water mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    /// Observed peak bytes, before admission margins or rounding.
    pub peak: u64,
    /// The native source and byte meaning.
    pub measure: crate::format::admission::Measure,
    /// Native evidence identifies an OOM termination. A signal alone supplies none.
    pub oom: bool,
    /// The actions reached the action capacity while the tree ran alone, when the kernel killed it (`oom` of
    /// `memory.events` of the group of the actions of Linux). Else other work ran beside it, or an ancestor limit or the
    /// host killed it.
    pub limited: bool,
}

impl Default for Memory {
    fn default() -> Self {
        Self {
            peak: 0,
            measure: crate::format::admission::Measure::Unknown,
            oom: false,
            limited: false,
        }
    }
}

#[cfg(unix)]
impl Memory {
    /// The memory of a tree from its footprint samples, of which `peak` is the largest. No sample gives no measure.
    fn sampled(peak: u64, oom: bool) -> Self {
        use crate::format::admission::Measure;
        Self {
            peak,
            measure: if peak == 0 {
                Measure::Unknown
            } else {
                Measure::ResidentSample
            },
            oom,
            limited: false,
        }
    }
}

/// The bytes of one output stream: a bounded head in memory, then an anonymous spool file. With a tail
/// ([`Child::tail`]), the bytes after the head go to the tail in memory in place of the spool.
#[derive(Debug)]
pub struct Capture {
    head: Vec<u8, Charge>,
    spool: Option<(File, Reservation)>,
    tail: Option<Tail>,
    bytes: u64,
    complete: bool,
}

/// The last bytes of a stream after its head, in a ring of at most `most` bytes under the capture class. Once the ring
/// is full, its oldest byte is at `at`.
#[derive(Debug)]
struct Tail {
    ring: Vec<u8, Charge>,
    most: usize,
    at: usize,
}

impl Tail {
    /// Keeps `bytes`, after the bytes that the ring holds. A full ring gives up its oldest bytes. The first byte
    /// reserves the whole ring at once, so the ring costs exactly its bound, and no growth holds two blocks.
    fn keep(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let free = self.most - self.ring.len();
        Charge::grow_exact(&mut self.ring, free)?;
        let bytes = &bytes[bytes.len().saturating_sub(self.most)..];
        let fill = bytes.len().min(self.most - self.ring.len());
        self.ring.extend_from_slice(&bytes[..fill]);
        let mut rest = &bytes[fill..];
        while !rest.is_empty() {
            let part = rest.len().min(self.most - self.at);
            self.ring[self.at..self.at + part].copy_from_slice(&rest[..part]);
            self.at = (self.at + part) % self.most;
            rest = &rest[part..];
        }
        Ok(())
    }
}

impl Capture {
    fn new(memory: &Budget) -> io::Result<Self> {
        Ok(Self {
            head: memory.vec(0)?,
            spool: None,
            tail: None,
            bytes: 0,
            complete: true,
        })
    }

    /// Keeps `chunk`. The first [`HEAD`] bytes stay in memory under the capture class. The rest goes to the tail, or
    /// else to the spool.
    fn append(&mut self, chunk: &[u8], disk: &Budget) -> io::Result<()> {
        let kept = chunk.len().min(HEAD - self.head.len());
        Charge::grow(&mut self.head, kept)?;
        self.head.extend_from_slice(&chunk[..kept]);
        // The count grows with each part that the capture takes, so a failed tail or spool leaves it exact.
        self.bytes += kept as u64;
        let rest = &chunk[kept..];
        if let Some(tail) = &mut self.tail {
            tail.keep(rest)?;
        } else if !rest.is_empty() {
            let (file, charge) = match &mut self.spool {
                Some(spool) => spool,
                None => self.spool.insert((spool()?, disk.reserve(0)?)),
            };
            charge.grow(rest.len())?;
            file.write_all(rest)?;
        }
        self.bytes += rest.len() as u64;
        Ok(())
    }

    /// The number of bytes that the capture took, also each byte that a tail left out.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Whether each byte of the stream reached the capture: it keeps the byte, or its tail counts the byte as left out.
    /// A storage failure or a pipe left open makes it partial.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.complete
    }

    /// The last 4 KiB as text, without white space at its end. A process that fails writes its error last. Empty when
    /// the capture is empty or does not read.
    #[must_use]
    pub fn end(&self) -> String {
        const MOST: usize = 4096;
        let mut last = Vec::new();
        let read = self.reader().and_then(|mut reader| {
            while reader.by_ref().take(MOST as u64).read_to_end(&mut last)? > 0 {
                last.drain(..last.len().saturating_sub(MOST));
            }
            Ok(())
        });
        match read {
            Ok(()) => String::from_utf8_lossy(&last).trim_end().to_owned(),
            Err(_) => String::new(),
        }
    }

    /// Reads the captured bytes from the start: the head, then the spool. With a tail, the head, then one line
    /// `[subrosa left out <n> bytes of this output]` when bytes went between them, then the tail.
    ///
    /// # Errors
    ///
    /// The spool cannot be read.
    pub fn reader(&self) -> io::Result<impl Read + '_> {
        let spool = match &self.spool {
            Some((file, _)) => {
                let mut file = file.try_clone()?;
                file.rewind()?;
                Some(file)
            }
            None => None,
        };
        let (older, newer, left) = match &self.tail {
            Some(tail) => {
                let (newer, older) = tail.ring.split_at(tail.at);
                let left = self.bytes - (self.head.len() + tail.ring.len()) as u64;
                (older, newer, left)
            }
            None => (&[][..], &[][..], 0),
        };
        let line = match (left, self.head.last()) {
            (0, _) => String::new(),
            (left, last) => {
                let start = if last == Some(&b'\n') { "" } else { "\n" };
                let unit = if left == 1 { "byte" } else { "bytes" };
                format!("{start}[subrosa left out {left} {unit} of this output]\n")
            }
        };
        let parts = self
            .head
            .as_slice()
            .chain(io::Cursor::new(line))
            .chain(older)
            .chain(newer);
        Ok(parts.chain(Rest(spool)))
    }
}

/// The longest line that the caller gets. A longer line does not go to the caller, and the capture keeps it.
const LINE: usize = 1024 * 1024;

/// Splits a stream into lines while the child runs. A line that spans reads waits here, under the capture class.
struct Lines {
    partial: Vec<u8, Charge>,
    /// The current line is longer than [`LINE`], so it does not go to the caller.
    long: bool,
}

impl Lines {
    /// Gives `line` each line that `chunk` completes, without its `\n`. Keeps the incomplete rest.
    fn feed(&mut self, mut chunk: &[u8], line: &mut impl FnMut(&[u8])) -> io::Result<()> {
        loop {
            let end = chunk.iter().position(|&byte| byte == b'\n');
            let piece = &chunk[..end.unwrap_or(chunk.len())];
            if self.partial.len() + piece.len() > LINE {
                self.long = true;
                self.partial.clear();
            }
            let Some(end) = end else {
                if !self.long {
                    Charge::grow(&mut self.partial, piece.len())?;
                    self.partial.extend_from_slice(piece);
                }
                return Ok(());
            };
            if self.long {
                self.long = false;
            } else if self.partial.is_empty() {
                line(piece);
            } else {
                Charge::grow(&mut self.partial, piece.len())?;
                self.partial.extend_from_slice(piece);
                line(&self.partial);
                self.partial.clear();
            }
            chunk = &chunk[end + 1..];
        }
    }

    /// Gives `line` the last line of a stream that ends without `\n`.
    fn end(&self, line: &mut impl FnMut(&[u8])) {
        if !self.partial.is_empty() {
            line(&self.partial);
        }
    }
}

struct Rest(Option<File>);

impl Read for Rest {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.as_mut().map_or(Ok(0), |file| file.read(buffer))
    }
}

fn null() -> io::Result<Stdio> {
    #[cfg(unix)]
    return Ok(Stdio::from(null_file()?.try_clone()?));
    #[cfg(windows)]
    Ok(Stdio::null())
}

#[cfg(unix)]
fn null_file() -> io::Result<&'static File> {
    static NULL: std::sync::OnceLock<File> = std::sync::OnceLock::new();
    if let Some(null) = NULL.get() {
        return Ok(null);
    }
    let opened = File::options().read(true).write(true).open("/dev/null")?;
    Ok(NULL.get_or_init(|| opened))
}

/// Runs `spec` until it exits, its deadline passes, or `stop` completes. Then the whole tree is killed. A token of the
/// pool pays for the child: the caller holds it at least until `run` returns, when the tree is gone.
///
/// `line` gets each line of standard error, without its `\n`, as the child writes it: at most 1 MiB. The capture
/// still keeps the whole stream. Dropping the future kills the tree at once.
///
/// # Errors
///
/// The service cannot start the child or confirm its end. A successful child leaves incomplete output.
pub async fn run(
    context: &Context,
    spec: &ProcessSpec,
    token: &Token,
    stop: impl Future<Output = ()>,
    line: impl FnMut(&[u8]),
) -> io::Result<ProcessResult> {
    start(context, spec, token, stop, line).await?.end().await
}

/// Runs a child and holds its output guard until the process tree is gone.
pub(crate) async fn run_holding_output(
    context: &Context,
    spec: &ProcessSpec,
    token: &Token,
    stop: impl Future<Output = ()>,
    line: impl FnMut(&[u8]),
    output: Option<Box<dyn Send>>,
    #[cfg(windows)] draft: Option<windows::Prepared>,
) -> io::Result<ProcessResult> {
    start_for(
        context,
        spec,
        token,
        stop,
        line,
        (false, output, None),
        #[cfg(windows)]
        draft,
    )
    .await?
    .end()
    .await
}

/// Runs one test case under its process and memory limits.
pub(crate) async fn run_case(
    context: &Context,
    spec: &ProcessSpec,
    token: &Token,
    stop: impl Future<Output = ()>,
) -> io::Result<ProcessResult> {
    start_for(
        context,
        spec,
        token,
        stop,
        |_| {},
        (true, None, None),
        #[cfg(windows)]
        None,
    )
    .await?
    .end()
    .await
}

#[cfg(target_os = "linux")]
use case::Running;
#[cfg(not(target_os = "linux"))]
type Running = tokio::process::Child;

/// A child that runs, from [`start`] to [`Child::end`]: its tree, its pipes, and what supervises it. A dropped child
/// kills its tree at once.
pub struct Child<'c, S, L> {
    spec: &'c ProcessSpec,
    held: HeldTree,
    /// When the child started, for its span in the trace.
    started: Option<u64>,
    pipes: [Option<Pipe>; 2],
    streams: Streams<'c, L>,
    supervisor: Supervisor<'c, S>,
    chunk: Vec<u8>,
}

/// A new process and the streams its supervisor must drain.
struct Started {
    tree: Tree,
    #[cfg(target_os = "linux")]
    setup: io::Result<()>,
    child: Running,
    id: Option<u32>,
    input: Option<Input>,
    pipes: [Option<Pipe>; 2],
}

/// Takes both output pipes. Windows needs overlapped reads so a canceled caller can leave.
fn output_pipes(child: &mut tokio::process::Child) -> [Option<Pipe>; 2] {
    #[cfg(windows)]
    return [
        child
            .stdout
            .take()
            .map(|pipe| Box::pin(OverlappedPipe::new(pipe)) as Pipe),
        child
            .stderr
            .take()
            .map(|pipe| Box::pin(OverlappedPipe::new(pipe)) as Pipe),
    ];
    #[cfg(unix)]
    [
        child.stdout.take().map(|pipe| Box::pin(pipe) as Pipe),
        child.stderr.take().map(|pipe| Box::pin(pipe) as Pipe),
    ]
}

/// Writes what `pipe` takes of `rest` now. Ready after the last byte, and when the child closed its end, which is no
/// failure: it reads what it needs.
fn feed(cx: &mut Waker<'_>, pipe: &mut Input, rest: &mut &[u8]) -> Poll<()> {
    while !rest.is_empty() {
        match Pin::new(&mut *pipe).poll_write(cx, rest) {
            Poll::Ready(Ok(count)) if count > 0 => *rest = &rest[count..],
            Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::Interrupted => {}
            Poll::Ready(_) => break,
            Poll::Pending => return Poll::Pending,
        }
    }
    Poll::Ready(())
}

/// Takes the input pipe. Windows needs overlapped writes so a canceled caller can leave.
fn input_pipe(child: &mut tokio::process::Child) -> Option<Input> {
    let pipe = child.stdin.take();
    #[cfg(windows)]
    let pipe = pipe.map(OverlappedPipe::new);
    pipe
}

impl From<(Tree, tokio::process::Child)> for Started {
    fn from((tree, mut child): (Tree, tokio::process::Child)) -> Self {
        Self {
            tree,
            id: child.id(),
            input: input_pipe(&mut child),
            pipes: output_pipes(&mut child),
            #[cfg(target_os = "linux")]
            child: Running::Command(child),
            #[cfg(target_os = "linux")]
            setup: Ok(()),
            #[cfg(not(target_os = "linux"))]
            child,
        }
    }
}

/// A start retains the token and the child together. On cancellation the handle returns before cleanup starts.
struct Launched {
    waiting: WaitedChild,
    held: HeldTree,
    id: io::Result<Option<u32>>,
    input: Option<Input>,
    pipes: [Option<Pipe>; 2],
}

impl Started {
    fn hold(self, context: Context, token: Token, output: Option<Box<dyn Send>>) -> Launched {
        // The scope must know which file to remove even if the caller drops the start before handoff.
        let id = self.id.map(|id| token.started(id).map(|()| id)).transpose();
        #[cfg(target_os = "linux")]
        let id = id.and_then(|id| self.setup.map(|()| id));
        let held = HeldTree {
            context,
            token,
            tree: Some(self.tree),
            child: Arc::new(Mutex::new(None)),
            output,
        };
        Launched {
            waiting: WaitedChild {
                child: Some(self.child),
                retained: Arc::clone(&held.child),
            },
            held,
            id,
            input: self.input,
            pipes: self.pipes,
        }
    }
}

/// The process tree and the token that pays for its lifetime stay in one owner.
struct HeldTree {
    context: Context,
    token: Token,
    tree: Option<Tree>,
    child: Arc<Mutex<Option<Running>>>,
    output: Option<Box<dyn Send>>,
}

/// The exit future returns its child handle to the tree owner when it ends or drops.
struct WaitedChild {
    child: Option<Running>,
    retained: Arc<Mutex<Option<Running>>>,
}

impl Drop for WaitedChild {
    fn drop(&mut self) {
        *self.retained.lock() = self.child.take();
    }
}

/// Native cleanup retains the full token until its completion check succeeds.
struct RetiredProcess {
    empty: Box<dyn FnMut() -> bool + Send>,
    token: Token,
    context: Context,
    output: Option<Box<dyn Send>>,
}

struct Retired {
    processes: Vec<RetiredProcess>,
    running: bool,
}

static RETIRED: Mutex<Retired> = Mutex::new(Retired {
    processes: Vec::new(),
    running: false,
});

impl Drop for HeldTree {
    fn drop(&mut self) {
        let Some(mut tree) = self.tree.take() else { return };
        tree.kill();
        let child = Arc::clone(&self.child);
        RetiredProcess::keep(&self.context, &self.token, self.output.take(), move || {
            let reaped = tree
                .reap(|| {
                    let exited = child
                        .lock()
                        .as_mut()
                        .is_some_and(|child| child.try_wait().is_ok_and(|exit| exit.is_some()));
                    if exited { Poll::Ready(()) } else { Poll::Pending }
                })
                .is_ready();
            reaped && tree.empty()
        });
    }
}

impl RetiredProcess {
    /// Keeps the complete token until `empty` confirms native cleanup and the child account closes. A grant keeps a
    /// token for the process until then ([`Token::cleaning`]).
    fn keep(
        context: &Context,
        token: &Token,
        output: Option<Box<dyn Send>>,
        empty: impl FnMut() -> bool + Send + 'static,
    ) {
        token.cleaning();
        let mut retired = RETIRED.lock();
        retired.processes.push(Self {
            empty: Box::new(empty),
            token: token.retained(),
            context: context.clone(),
            output,
        });
        if !retired.running {
            retired.running = crate::sys::rt::io_thread()
                .name("sr-process-cleanup".to_owned())
                .spawn(retire)
                .is_ok();
        }
    }
}

/// A failed helper start retains its processes and tokens until a later start or process exit.
fn retire() {
    loop {
        let mut processes = {
            let mut retired = RETIRED.lock();
            if retired.processes.is_empty() {
                retired.running = false;
                return;
            }
            std::mem::take(&mut retired.processes)
        };
        processes.retain_mut(|held| {
            let cleaned = (held.empty)() && held.context.finish_process_blocking(&held.token).is_ok();
            if cleaned {
                // A peer that gets the token can take the slot and its store operation immediately.
                drop(held.output.take());
                held.token.cleaned();
            }
            !cleaned
        });
        RETIRED.lock().processes.extend(processes);
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl<S, L> std::fmt::Debug for Child<'_, S, L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Child")
            .field("program", &self.spec.program)
            .finish_non_exhaustive()
    }
}

/// Starts `spec`, as [`run`] does, and gives the child that runs.
///
/// # Errors
///
/// The program path is not absolute, the child cannot start, or its standard input cannot be written.
pub async fn start<'c, S: Future<Output = ()>, L: FnMut(&[u8])>(
    context: &'c Context,
    spec: &'c ProcessSpec,
    token: &'c Token,
    stop: S,
    line: L,
) -> io::Result<Child<'c, S, L>> {
    start_for(
        context,
        spec,
        token,
        stop,
        line,
        (false, None, None),
        #[cfg(windows)]
        None,
    )
    .await
}

fn configure(command: &mut tokio::process::Command, spec: &ProcessSpec) -> io::Result<()> {
    command
        .current_dir(&spec.dir)
        .stdin(match &spec.stdin {
            Some(_) => Stdio::piped(),
            None => null()?,
        })
        .stdout(if spec.stdout { Stdio::piped() } else { null()? })
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    Ok(())
}

async fn start_for<'c, S: Future<Output = ()>, L: FnMut(&[u8])>(
    context: &'c Context,
    spec: &'c ProcessSpec,
    token: &'c Token,
    stop: S,
    line: L,
    (_case, output, workload): (bool, Option<Box<dyn Send>>, Option<&'c Workload>),
    #[cfg(windows)] draft: Option<windows::Prepared>,
) -> io::Result<Child<'c, S, L>> {
    if !token.alive() {
        return Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "the machine admission connection closes",
        ));
    }
    if !spec.program.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{}` is not an absolute program path", spec.program.display()),
        ));
    }
    if !spec.keeps.is_empty() && !protects_saved_files() && !(cfg!(windows) && spec.observation.is_some()) {
        return Err(io::Error::other("this host keeps no directory read-only to a child"));
    }
    #[cfg(not(target_os = "linux"))]
    use crate::sys::rt::CaseStart;
    #[cfg(windows)]
    let case_start = CaseStart::Ordinary;
    #[cfg(target_os = "linux")]
    let routed = supervise::route(spec);
    #[cfg(target_os = "linux")]
    let launch = routed.as_ref().unwrap_or(spec);
    #[cfg(not(target_os = "linux"))]
    let launch = spec;
    #[cfg(unix)]
    let preload = if let Some(observer) = &launch.observation {
        let observer = observer.clone();
        let value = launch
            .env
            .iter()
            .rev()
            .find(|(key, _)| key == crate::sys::tracer::PRELOAD)
            .map(|(_, value)| value.clone());
        #[cfg(target_os = "macos")]
        let program = launch.program.clone();
        context
            .blocking(0, move || {
                #[cfg(target_os = "macos")]
                if macos::foreign(&program) {
                    return Ok(None);
                }
                unix::prepare(&observer, value.as_deref())
            })
            .await?
    } else {
        None
    };
    #[cfg(unix)]
    let (starter, case_start) = unix::starter(launch, workload.is_none(), token.test_memory());
    let mut environment = token.environment(context, &launch.env, case_start)?;
    #[cfg(unix)]
    if let Some(path) = preload {
        // Both Command and the direct Linux case launch keep the last value of a name.
        environment.to_mut().push((crate::sys::tracer::PRELOAD.into(), path));
    }
    if let Some(own) = &spec.own {
        own.make(context, environment.to_mut()).await?;
    }
    #[cfg(unix)]
    if launch.read_policy.is_some() && starter.is_none() {
        return Err(io::Error::other("cannot start the team compiler under its read policy"));
    }
    #[cfg(windows)]
    let mut command = tokio::process::Command::new(&spec.program);
    #[cfg(windows)]
    command
        .args(&spec.args)
        .env_clear()
        .envs(environment.iter().map(|(name, value)| (name, value)));
    #[cfg(windows)]
    configure(&mut command, spec)?;
    let started = context.trace().map(|trace| trace.now());
    let local = |started: Started| started.hold(context.clone(), token.retained(), output);
    #[cfg(target_os = "macos")]
    let spawned = Tree::spawn(
        launch,
        &environment,
        starter,
        token.inherit(),
        workload,
        case_start == CaseStart::Helper,
        launch
            .read_policy
            .as_ref()
            .and_then(|_| token.jobserver_fifo())
            .as_deref(),
    )
    .map(local);
    #[cfg(target_os = "linux")]
    let direct = launch.stdin.is_none() && !unix::ruled(launch);
    #[cfg(target_os = "linux")]
    let spawned = if _case && direct {
        let environment = match environment {
            std::borrow::Cow::Borrowed(_) => None,
            std::borrow::Cow::Owned(values) => Some(values),
        };
        // A direct case has no input pipe or filesystem rules. The parent keeps the observation and deadline.
        let spec = if let Some(mut routed) = routed {
            if let Some(values) = environment {
                routed.env = values;
            }
            routed
        } else {
            let env = environment.unwrap_or_else(|| spec.env.clone());
            ProcessSpec {
                name: spec.name.clone(),
                stdout: spec.stdout,
                terminal: spec.terminal,
                ..ProcessSpec::new(spec.program.clone(), spec.args.clone(), env, spec.dir.clone())
            }
        };
        let runtime = context.clone();
        // Keep the CPU grant if the caller leaves during launch. The worker returns the grant after the child handle.
        token.cleaning();
        let paid = std::mem::DropGuard::new(token.retained(), |token| token.cleaned());
        let (result, _paid) = context
            .launch(move || {
                let result = Tree::spawn(&spec, &spec.env, starter, paid.inherit(), None, true)
                    .map(|started| started.hold(runtime, paid.retained(), None));
                (result, paid)
            })
            .await;
        result
    } else {
        // A library caller has no start helper. Avoid a fork and its allocator locks.
        // A measured group joins through the command hook that owns its clients directory.
        let direct = direct && starter.is_none() && workload.is_none_or(|scope| scope.group.is_none());
        Tree::spawn(launch, &environment, starter, token.inherit(), workload, direct).map(local)
    };
    #[cfg(windows)]
    let spawned = Tree::spawn(command, spec, &environment, context, token, workload)
        .await
        .map(Started::from)
        .map(local);
    // A child that did not start ends its count on the token, as a child that ran does.
    let Launched {
        mut waiting,
        held,
        id,
        input,
        pipes,
    } = match spawned {
        Ok(started) => started,
        Err(error) => {
            token.finish_process().await?;
            return Err(error);
        }
    };
    #[cfg(windows)]
    let (held, draft) = {
        let mut held = held;
        let source = draft.and_then(|prepared| {
            held.tree
                .as_mut()
                .expect("the suspended child owns its job")
                .protect(prepared)
        });
        (held, source)
    };
    let id = id?;
    #[cfg(unix)]
    if let Some((scope, id)) = workload.zip(id) {
        scope.started(id);
    }
    let input = input.zip(spec.stdin.as_deref());
    let lines = || -> io::Result<Lines> {
        Ok(Lines {
            partial: context.capture_buffers().vec(0)?,
            long: false,
        })
    };
    let rounds = match spec.rounds {
        Some(read) => Some(Rounds {
            lines: lines()?,
            read,
            limit: spec.deadline,
            started: None,
            since: None,
            elapsed: Duration::ZERO,
        }),
        None => None,
    };
    let deadline = spec.deadline.filter(|_| rounds.is_none());
    let streams = Streams {
        captures: [
            Capture::new(context.capture_buffers())?,
            Capture::new(context.capture_buffers())?,
        ],
        lines: lines()?,
        line,
        rounds,
        disk: context.spool(),
    };
    let exit_wake = Arc::new(ExitWake {
        woken: AtomicBool::new(true),
        task: Mutex::new(None),
    });
    #[cfg(unix)]
    let family = id
        .filter(|_| token.test_memory() && !held.tree.as_ref().is_some_and(Tree::counts_descendants))
        .map(|pid| {
            let mut family = workload::Family::default();
            family.started(pid);
            family
        });
    let supervisor = Supervisor {
        #[cfg(unix)]
        family,
        context,
        token,
        exit: Box::pin(async move {
            let child = waiting.child.as_mut().expect("the exit future owns its child");
            #[cfg(windows)]
            windows::start(child, &environment, spec, draft.as_deref()).await?;
            #[cfg(target_os = "linux")]
            return child.wait(context).await;
            #[cfg(not(target_os = "linux"))]
            child.wait().await
        }),
        stop: Box::pin(stop),
        admission: Box::pin(token.lost(context)),
        admission_failed: false,
        timer: Box::pin(sleep(deadline.unwrap_or(NEVER))),
        workload,
        id,
        sampling: Box::pin(sleep(Duration::ZERO)),
        input,
        deadline: deadline.is_some(),
        ending: None,
        exited: None,
        wait: Backoff::new(LINGER),
        linger: false,
        leaked: false,
        killed: spec.observation.as_ref().map(|observation| {
            let mut killed = observation.prefix.as_os_str().to_owned();
            killed.push(crate::format::trace::KILLED);
            PathBuf::from(killed)
        }),
        exit_wake: Arc::clone(&exit_wake),
        exit_waker: exit_wake.into(),
    };
    Ok(Child {
        spec,
        held,
        started,
        pipes,
        streams,
        supervisor,
        chunk: vec![0; CHUNK],
    })
}

impl<S: Future<Output = ()>, L: FnMut(&[u8])> Child<'_, S, L> {
    /// The child with captures that keep only the head of each stream and its last `bytes` bytes, both in memory. So a
    /// child that writes with no end, such as a campaign of libFuzzer, needs no spool. A tail takes its `bytes` of the
    /// capture class at its first byte, and a class that cannot pay ends the child with [`Status::CaptureFailed`].
    ///
    /// # Errors
    ///
    /// The capture class cannot start an empty buffer.
    pub fn tail(mut self, bytes: usize) -> io::Result<Self> {
        for capture in &mut self.streams.captures {
            capture.tail = Some(Tail {
                ring: self.held.context.capture_buffers().vec(0)?,
                most: bytes,
                at: 0,
            });
        }
        Ok(self)
    }

    /// The next chunk of the standard output of the child, at most 64 KiB, as it writes it. `None` at its end. Each
    /// chunk goes to the caller, not to the capture, and the child waits while the pipe holds a chunk that no one
    /// takes. Standard error, the exit, the deadline, and the stop go on while the caller pulls.
    ///
    /// # Errors
    ///
    /// The exit of the child cannot be observed, or its standard output cannot be read.
    pub async fn stdout(&mut self) -> io::Result<Option<Vec<u8>>> {
        let Self {
            held,
            pipes,
            streams,
            supervisor,
            chunk,
            ..
        } = self;
        let tree = held.tree.as_mut().expect("a running child owns its tree");
        poll_fn(|cx| supervisor.pull(cx, tree, pipes, streams, chunk)).await
    }

    /// Waits until the child exits and its pipes close, or its deadline or its stop ends it, then until its tree is
    /// gone. The standard output that the caller did not pull goes to the capture.
    ///
    /// # Errors
    ///
    /// The exit of the child or the end of its tree cannot be confirmed. A successful child leaves incomplete output.
    pub async fn end(mut self) -> io::Result<ProcessResult> {
        let Self {
            held,
            pipes,
            streams,
            supervisor,
            chunk,
            ..
        } = &mut self;
        let tree = held.tree.as_mut().expect("a running child owns its tree");
        let exit = poll_fn(|cx| supervisor.poll(cx, tree, pipes, streams, chunk, false)).await?;
        let Self {
            mut held,
            spec,
            started,
            streams,
            supervisor,
            ..
        } = self;
        let context = &held.context;
        let token = &held.token;
        let tree = held.tree.as_mut().expect("a completed child owns its tree");
        let Streams {
            captures: [stdout, stderr],
            lines,
            mut line,
            ..
        } = streams;
        lines.end(&mut line);
        let cleaned = tree.wait_empty().await;
        let settled = if cleaned { token.finish_process().await } else { Ok(()) };
        let cpu = tree.cpu().unwrap_or_default();
        let status = supervisor.ending.unwrap_or_else(|| status(exit));
        let mut memory = tree.memory(status);
        #[cfg(unix)]
        if let Some(family) = &supervisor.family
            && family.peak() > memory.peak
        {
            memory.peak = family.peak();
            memory.measure = crate::format::admission::Measure::ResidentSample;
        }
        if supervisor.ending.is_some() {
            memory.oom = false;
        }
        if let (Some(trace), Some(started)) = (context.trace(), started) {
            let name = spec.program.file_name().unwrap_or_default().to_string_lossy();
            // A process overlaps the spans of the root thread, so it takes a lane of its own.
            trace.span_alone("process", &name, started, |w| {
                w.key("status");
                w.display(format_args!("{status:?}"));
                w.key("cleaned");
                w.bool(cleaned);
                w.key("stdout_complete");
                w.bool(stdout.complete());
                w.key("stderr_complete");
                w.bool(stderr.complete());
                w.key("cpu");
                w.u64(crate::sys::rt::micros(cpu));
                if let Some(estimate) = token.memory_estimate() {
                    w.key("memory_estimate");
                    w.u64(estimate);
                }
                w.key("memory_observed");
                w.u64(memory.peak);
                w.key("memory_measure");
                w.string(memory.measure.name());
                w.key("oom");
                w.bool(memory.oom);
            });
        }
        if !cleaned {
            return Err(io::Error::other("cannot confirm that the process tree is empty"));
        }
        settled?;
        held.tree = None;
        if supervisor.admission_failed {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the machine admission connection closes",
            ));
        }
        if status == Status::Exited(0) && (!stdout.complete() || !stderr.complete()) {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, IncompleteOutput));
        }
        if matches!(status, Status::Exited(0)) {
            token.observe(memory);
        }
        Ok(ProcessResult {
            status,
            stdout,
            stderr,
            cleaned,
            cpu,
            memory,
            round_time: streams.rounds.map(|rounds| rounds.elapsed),
            leaked: supervisor.leaked,
        })
    }
}

const NEVER: Duration = Duration::from_secs(60 * 60 * 24 * 365);

/// How long a process that a child left behind can run after the child exits before the tree kills it as a leak.
pub(crate) const LINGER: Duration = Duration::from_millis(100);

/// The period of the usage samples of a running tree.
pub const SAMPLING: Duration = Duration::from_millis(25);

#[cfg(unix)]
type Input = tokio::process::ChildStdin;
#[cfg(windows)]
type Input = OverlappedPipe<tokio::process::ChildStdin>;

type Pipe = Pin<Box<dyn AsyncRead + Send>>;

/// Where the output of a child goes: a capture for each stream, each line of standard error to the caller, and each line
/// of standard output to the rounds of its tests.
struct Streams<'d, L> {
    captures: [Capture; 2],
    lines: Lines,
    line: L,
    rounds: Option<Rounds>,
    disk: &'d Budget,
}

/// The rounds of the tests of a child ([`ProcessSpec::rounds`]).
struct Rounds {
    lines: Lines,
    read: Round,
    limit: Option<Duration>,
    /// The tests of the round that started or ended since the supervisor set its timer.
    started: Option<u32>,
    since: Option<Instant>,
    elapsed: Duration,
}

impl Rounds {
    fn finish(&mut self) {
        if let Some(since) = self.since.take() {
            self.elapsed += since.elapsed();
        }
    }
}

impl<L: FnMut(&[u8])> Streams<'_, L> {
    /// Keeps `chunk` of stream `index`: 0 is standard output, and 1 is standard error.
    fn keep(&mut self, index: usize, chunk: &[u8]) -> io::Result<()> {
        self.captures[index].append(chunk, self.disk)?;
        match (index, &mut self.rounds) {
            (0, Some(rounds)) => {
                let (read, started) = (rounds.read, &mut rounds.started);
                rounds.lines.feed(chunk, &mut |line| *started = read(line).or(*started))
            }
            (0, None) => Ok(()),
            _ => self.lines.feed(chunk, &mut self.line),
        }
    }
}

struct Supervisor<'c, S> {
    context: &'c Context,
    /// The token that pays for the tree, whose grant follows the footprint of the tree.
    token: &'c Token,
    exit: Pin<Box<dyn Future<Output = io::Result<ExitStatus>> + 'c>>,
    stop: Pin<Box<S>>,
    admission: Pin<Box<dyn Future<Output = ()> + 'c>>,
    admission_failed: bool,
    /// The next due time: the deadline, then the kill, then the drain bound.
    timer: Pin<Box<Sleep>>,
    /// The enclosing lab trial takes its counters when the last client exits.
    workload: Option<&'c Workload>,
    id: Option<u32>,
    /// A delegated test can start another process group. One outer sample includes all nested groups.
    #[cfg(unix)]
    family: Option<workload::Family>,
    /// A bounded native sample observes quiet processes too.
    sampling: Pin<Box<Sleep>>,
    /// The pipe of the standard input, with the bytes that it has yet to take. The drop of the pipe closes the input.
    input: Option<(Input, &'c [u8])>,
    deadline: bool,
    /// Why the child was stopped, when it was.
    ending: Option<Status>,
    exited: Option<ExitStatus>,
    /// The waits after the exit: for the rest of the tree, then for the end of the pipes.
    wait: Backoff,
    /// The child exited on its own, and its tree still held a process, which can end within [`LINGER`].
    linger: bool,
    /// A process of the tree ran past [`LINGER`] after the child exited, so the tree killed it.
    leaked: bool,
    /// The file beside the records of a traced child that names each process that the tree killed at the end of the
    /// linger ([`crate::format::trace::KILLED`]).
    killed: Option<PathBuf>,
    /// The waker of `exit`. Schedulers poll every running child at each wake. The exit is polled only after its own
    /// wake, since polling reads reaped-child CPU (`Tree::reap`).
    exit_wake: Arc<ExitWake>,
    exit_waker: std::task::Waker,
}

/// Marks a wake of the exit of a child, then wakes the task of its supervisor.
struct ExitWake {
    woken: AtomicBool,
    task: Mutex<Option<std::task::Waker>>,
}

impl Wake for ExitWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Release);
        if let Some(task) = &*self.task.lock() {
            task.wake_by_ref();
        }
    }
}

impl<S: Future<Output = ()>> Supervisor<'_, S> {
    /// Drains both pipes, watches the child and its stop conditions, and returns its exit status.
    /// `pulled` leaves the standard output to the caller, which reads it with [`Supervisor::pull`].
    fn poll(
        &mut self,
        cx: &mut Waker<'_>,
        tree: &mut Tree,
        pipes: &mut [Option<Pipe>; 2],
        streams: &mut Streams<'_, impl FnMut(&[u8])>,
        chunk: &mut [u8],
        pulled: bool,
    ) -> Poll<io::Result<ExitStatus>> {
        if self.exited.is_none()
            && self.workload.is_none_or(Workload::samples)
            && self.sampling.as_mut().poll(cx).is_ready()
        {
            if let Some(workload) = self.workload {
                workload.sample();
            } else {
                tree.sample(self.context);
                let footprint = tree.footprint();
                #[cfg(unix)]
                let footprint = self.family.as_mut().map_or(footprint, |family| {
                    family.sample();
                    footprint.max(family.peak())
                });
                self.token.grow(footprint);
            }
            self.sampling.as_mut().reset(Instant::now() + SAMPLING);
        }
        self.feed(cx);
        for (index, pipe) in pipes.iter_mut().enumerate().skip(usize::from(pulled)) {
            if drain(cx, pipe, chunk, |bytes| streams.keep(index, bytes)).is_err() {
                // A storage failure stops the work that feeds it.
                streams.captures[index].complete = false;
                *pipe = None;
                self.end(tree, Status::CaptureFailed);
            }
        }
        if self.exited.is_none()
            && self.ending.is_none()
            && let Some(rounds) = &mut streams.rounds
            && let Some(tests) = rounds.started.take()
        {
            rounds.finish();
            let now = Instant::now();
            rounds.since = (tests > 0).then_some(now);
            if let Some(limit) = rounds.limit {
                self.deadline = tests > 0;
                let time = if self.deadline {
                    limit.saturating_mul(tests).min(NEVER)
                } else {
                    NEVER
                };
                self.timer.as_mut().reset(now + time);
            }
        }
        if self.exited.is_none()
            && self.exit_woke(cx)
            && let Poll::Ready(exit) = tree.reap(|| self.exit.as_mut().poll(&mut Waker::from_waker(&self.exit_waker)))
        {
            if let Some(workload) = self.workload {
                workload.exited(self.id, tree);
            }
            // The child is gone. What it left behind after an exit of its own can end within the linger time.
            // Then the tree kills it, so its pipes close.
            self.exited = Some(exit?);
            self.linger = self.ending.is_none() && !tree.empty();
            if !self.linger {
                tree.kill();
                self.wait = Backoff::new(DRAIN);
            }
            self.timer.as_mut().reset(self.wait.next());
        }
        // `stop` is polled only until some ending starts, so a completed future is never polled again.
        if self.exited.is_none() && self.ending.is_none() {
            if self.admission.as_mut().poll(cx).is_ready() {
                self.admission_failed = true;
                self.end(tree, Status::Cancelled);
            } else if self.stop.as_mut().poll(cx).is_ready() {
                self.end(tree, Status::Cancelled);
            }
        }
        if self.timer.as_mut().poll(cx).is_ready() {
            match (self.exited, self.ending) {
                (Some(_), _) if self.linger => {
                    let live = !tree.empty();
                    if live && !self.wait.over() {
                        self.timer.as_mut().reset(self.wait.next());
                        cx.waker().wake_by_ref();
                        return Poll::Pending;
                    }
                    self.linger = false;
                    self.leaked = live;
                    let members = tree.members();
                    tree.kill();
                    // The record of a process that the kill ends has no end, and it can still hold each event of the
                    // process. A file that does not write leaves such a record with no end, so the run
                    // keeps no result.
                    if let Some(killed) = self.killed.as_ref().filter(|_| !members.is_empty()) {
                        drop(std::fs::write(killed, crate::format::trace::killed(&members)));
                    }
                    self.wait = Backoff::new(DRAIN);
                    self.timer.as_mut().reset(self.wait.next());
                    cx.waker().wake_by_ref();
                }
                (Some(_), _) if !self.wait.over() => {
                    self.timer.as_mut().reset(self.wait.next());
                    cx.waker().wake_by_ref();
                }
                (Some(_), _) => {
                    // A process outside the tree still holds a pipe. Its capture is partial.
                    for (pipe, capture) in pipes.iter_mut().zip(streams.captures.iter_mut()) {
                        if pipe.take().is_some() {
                            capture.complete = false;
                        }
                    }
                }
                (None, Some(_)) => {
                    tree.kill();
                    self.timer.as_mut().reset(Instant::now() + NEVER);
                }
                (None, None) if self.deadline => self.end(tree, Status::Deadline),
                (None, None) => {}
            }
        }
        // A timeout or an early exit can end a round without a final line from libtest.
        if (self.ending.is_some() || self.exited.is_some())
            && let Some(rounds) = &mut streams.rounds
        {
            rounds.finish();
        }
        match self.exited {
            Some(exit) if !self.linger && pipes.iter().all(Option::is_none) => Poll::Ready(Ok(exit)),
            _ => Poll::Pending,
        }
    }

    /// Writes what the pipe of the standard input takes now, and closes it when it takes no more.
    fn feed(&mut self, cx: &mut Waker<'_>) {
        if let Some((pipe, rest)) = &mut self.input
            && feed(cx, pipe, rest).is_ready()
        {
            self.input = None;
        }
    }

    /// Reads the next chunk of the standard output for the caller, and moves the rest of the child as `poll` does.
    /// The exit stays in `exited`, so the `poll` of [`Child::end`] gives it again.
    fn pull(
        &mut self,
        cx: &mut Waker<'_>,
        tree: &mut Tree,
        pipes: &mut [Option<Pipe>; 2],
        streams: &mut Streams<'_, impl FnMut(&[u8])>,
        chunk: &mut [u8],
    ) -> Poll<io::Result<Option<Vec<u8>>>> {
        loop {
            let Some(pipe) = &mut pipes[0] else {
                return Poll::Ready(Ok(None));
            };
            let mut buffer = ReadBuf::new(chunk);
            match pipe.as_mut().poll_read(cx, &mut buffer) {
                Poll::Ready(Ok(())) if !buffer.filled().is_empty() => {
                    return Poll::Ready(Ok(Some(buffer.filled().to_vec())));
                }
                Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::Interrupted => continue,
                Poll::Ready(Err(error)) => {
                    streams.captures[0].complete = false;
                    pipes[0] = None;
                    self.end(tree, Status::CaptureFailed);
                    return Poll::Ready(Err(error));
                }
                Poll::Ready(Ok(())) => pipes[0] = None,
                Poll::Pending => {}
            }
            if let Poll::Ready(Err(error)) = self.poll(cx, tree, pipes, streams, chunk, true) {
                return Poll::Ready(Err(error));
            }
            // The drain bound after the exit closes a pipe that another process holds.
            if pipes[0].is_some() {
                return Poll::Pending;
            }
        }
    }

    /// Whether the exit woke since its last poll. Keeps the waker of the task, which the next wake of the exit wakes.
    fn exit_woke(&self, cx: &Waker<'_>) -> bool {
        let mut task = self.exit_wake.task.lock();
        if !task.as_ref().is_some_and(|task| task.will_wake(cx.waker())) {
            *task = Some(cx.waker().clone());
        }
        drop(task);
        self.exit_wake.woken.swap(false, Ordering::AcqRel)
    }

    /// Asks the tree to stop, then kills it after the grace period.
    fn end(&mut self, tree: &Tree, ending: Status) {
        if self.ending.is_none() && self.exited.is_none() {
            self.ending = Some(ending);
            tree.terminate();
            self.timer.as_mut().reset(Instant::now() + GRACE);
        }
    }
}

/// Reads what `pipe` has now, and gives each read to `keep`. Closes the pipe at end of file.
fn drain(
    cx: &mut Waker<'_>,
    pipe: &mut Option<Pipe>,
    chunk: &mut [u8],
    mut keep: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    // A bounded number of reads keeps one noisy stream from starving the other.
    for _ in 0..16 {
        let Some(open) = pipe else {
            return Ok(());
        };
        let mut buffer = ReadBuf::new(chunk);
        match open.as_mut().poll_read(cx, &mut buffer) {
            Poll::Ready(Ok(())) if buffer.filled().is_empty() => *pipe = None,
            Poll::Ready(Ok(())) => keep(buffer.filled())?,
            Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::Interrupted => {}
            Poll::Ready(Err(error)) => return Err(error),
            Poll::Pending => return Ok(()),
        }
    }
    cx.waker().wake_by_ref();
    Ok(())
}

#[cfg(unix)]
fn status(exit: ExitStatus) -> Status {
    use std::os::unix::process::ExitStatusExt;
    match (exit.code(), exit.signal()) {
        (Some(code), _) => Status::Exited(code),
        (None, Some(signal)) => Status::Signaled(signal),
        (None, None) => Status::Exited(-1),
    }
}

#[cfg(windows)]
fn status(exit: ExitStatus) -> Status {
    Status::Exited(exit.code().unwrap_or(-1))
}

#[cfg(test)]
pub(crate) mod tests;
