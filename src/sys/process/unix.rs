//! Unix process trees: one process group for each child, and one guardian for parent death.

use std::{
    ffi::{CString, OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    task::Poll,
    time::Duration,
};

#[cfg(target_os = "linux")]
use std::{mem::zeroed, ptr};

use crate::sys::rt::Mutex;

#[cfg(target_os = "linux")]
use super::linux::Observed;
#[cfg(target_os = "macos")]
use super::macos::Observed;

/// Groups that one guardian can hold. Process slots keep the live count far below it.
const GROUPS: usize = crate::sys::rt::MOST_TOKENS;

/// The write end of the guardian's pipe. Its end of file tells the guardian that `sr` is gone.
static GUARDIAN: Mutex<Option<Guardian>> = Mutex::new(None);

struct Guardian {
    writer: File,
    completion: String,
}

/// The guardian closes its completion writer only after every held group is empty.
#[derive(Debug)]
pub(crate) struct Completion {
    reader: File,
}

impl Completion {
    pub(crate) fn open(_process: u32, job: u64, name: &str) -> io::Result<Self> {
        if job != 0 || !crate::format::admission::delegation_name(name) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid process completion"));
        }
        let directory = crate::sys::rt::process_namespace()?;
        let reader = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(directory.join(format!("{name}.done")))?;
        let metadata = reader.metadata()?;
        if !metadata.file_type().is_fifo()
            || metadata.uid() != fs::metadata(directory)?.uid()
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "process completion is not a private FIFO",
            ));
        }
        let completion = Self { reader };
        completion.nonblocking(false)?;
        Ok(completion)
    }

    fn nonblocking(&self, enabled: bool) -> io::Result<()> {
        let value = libc::c_int::from(enabled);
        // SAFETY: FIONBIO reads one integer. The reader owns the descriptor.
        #[expect(unsafe_code, reason = "set nonblocking mode on the private completion FIFO")]
        if unsafe { libc::ioctl(self.reader.as_raw_fd(), libc::FIONBIO, &raw const value) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Waits in the kernel. Completion carries no data.
    pub(crate) fn wait(&mut self) -> io::Result<()> {
        loop {
            match self.reader.read(&mut [0]) {
                Ok(0) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "process completion carries data",
                    ));
                }
            }
        }
    }

    /// Only the guardian's closed writer proves cleanup after a failed read.
    pub(crate) fn confirmed(&self) -> bool {
        self.nonblocking(true).is_ok() && matches!((&self.reader).read(&mut [0; 256]), Ok(0))
    }
}

/// Ends this process with the default action of `signal`, so its parent sees which signal ended it. Gives the exit code
/// that a shell gives for that signal, 128 and the signal, when the process lives on.
pub(crate) fn end_by(signal: libc::c_int) -> std::process::ExitCode {
    // SAFETY: both calls take plain values and are safe in a signal handler.
    #[expect(unsafe_code, reason = "foreign calls")]
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
    std::process::ExitCode::from(u8::try_from(128 + signal).unwrap_or(u8::MAX))
}

/// The guardian of `slot`, which the first call starts.
fn started(slot: &mut Option<Guardian>) -> io::Result<&mut Guardian> {
    match slot {
        Some(guardian) => Ok(guardian),
        None => Ok(slot.insert(start_guardian()?)),
    }
}

/// Registers the native guardian before admission can expose a process permit.
pub(crate) fn completion_info() -> io::Result<(u64, String)> {
    Ok((0, started(&mut GUARDIAN.lock())?.completion.clone()))
}

/// The roots of the native trees that hold this process, innermost first: its process group, then its session. A child
/// of subrosa leads both, or only its group when it has a terminal. A descendant stays in them unless it leaves.
pub(crate) fn trees() -> io::Result<Vec<u32>> {
    // SAFETY: neither call takes a pointer. Both describe this process.
    #[expect(unsafe_code, reason = "foreign calls")]
    let (group, session) = unsafe { (libc::getpgrp(), libc::getsid(0)) };
    if session < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut roots = vec![group.cast_unsigned()];
    if session != group {
        roots.push(session.cast_unsigned());
    }
    Ok(roots)
}

/// Excludes child starts while a descriptor gets its close-on-exec flag.
#[cfg(target_os = "macos")]
pub(crate) fn exclude_start() -> impl Drop {
    GUARDIAN.lock()
}

/// One child's process group.
pub(super) struct Tree {
    group: libc::pid_t,
    /// The group was seen empty. Its id can belong to another group after that, so it is never signaled again.
    gone: bool,
    /// The CPU time of the child and of each descendant that it waited for, once the child is reaped.
    cpu: Option<Duration>,
    memory: Observed,
}

impl Tree {
    /// Starts `spec` in a new process group. The child registers its group before exec closes its guardian
    /// writer. With no terminal, the child also leads a new session with no controlling terminal. The program takes the
    /// default action of each signal of an interrupt (`sys::rt::default_interrupts`), from the hook below or the start
    /// helper.
    pub(super) fn spawn(
        spec: &super::ProcessSpec,
        env: &[(OsString, OsString)],
        starter: Option<&Path>,
        inherit: Option<impl FnMut() -> io::Result<()> + Send + Sync + 'static>,
        workload: Option<&super::Workload>,
        #[cfg(target_os = "linux")] use_direct: bool,
        #[cfg(target_os = "macos")] helper_case: bool,
        #[cfg(target_os = "macos")] jobserver: Option<&Path>,
    ) -> io::Result<super::Started> {
        #[cfg(target_os = "macos")]
        let (mut command, helper) = command(spec, env, starter, helper_case, jobserver);
        let mut guardian = GUARDIAN.lock();
        let mut kept = started(&mut guardian)?.writer.try_clone()?;
        // Each writer owns a descriptor. Each process group occupies one atomic pipe write.
        #[cfg(target_os = "linux")]
        drop(guardian);
        #[cfg(target_os = "macos")]
        let mut memory = Observed::prepare(workload)?;
        #[cfg(target_os = "linux")]
        let (mut memory, membership) = Observed::prepare(workload)?;

        #[cfg(target_os = "linux")]
        let mut inherit = inherit;
        #[cfg(target_os = "linux")]
        if use_direct && let Some(started) = super::case::spawn(spec, env, memory.path(), &mut kept, inherit.as_mut())?
        {
            let group = started.id;
            if workload.is_none() {
                memory.attach(group);
            }
            let tree = Self {
                group,
                gone: false,
                cpu: None,
                memory,
            };
            return Ok(super::Started {
                tree,
                child: super::Running::Case(started.process),
                setup: started.setup,
                id: Some(group.cast_unsigned()),
                input: None,
                pipes: started.pipes,
            });
        }
        #[cfg(target_os = "linux")]
        let (mut command, helper) = command(spec, env, starter, false);
        super::configure(&mut command, spec)?;
        #[cfg(target_os = "linux")]
        if let Some(membership) = membership {
            membership.join(&mut command, helper);
        }
        if let Some(inherit) = inherit {
            // SAFETY: the parent prepares the descriptors and scope. The child uses only async-signal-safe operations.
            #[expect(unsafe_code, reason = "inherit the jobserver and name the child scope before exec")]
            unsafe {
                command.pre_exec(inherit);
            }
        }
        if spec.terminal {
            command.process_group(0);
        } else if helper {
            command.env(SESSION, "");
        } else {
            // SAFETY: the hook runs in the child between fork and exec, and `setsid` is async-signal-safe. The child is
            // no group leader yet, so `setsid` succeeds, and it makes the child the leader of a new group.
            #[expect(unsafe_code, reason = "a hook between fork and exec")]
            unsafe {
                command.pre_exec(|| match libc::setsid() {
                    -1 => Err(io::Error::last_os_error()),
                    _ => Ok(()),
                });
            }
        }
        if helper {
            // The start helper registers its group with this copy, which is its standard input, before it executes the
            // program. The copy prevents guardian EOF before registration, as the hook below does.
            command.stdin(std::process::Stdio::from(OwnedFd::from(kept)));
        } else {
            // SAFETY: the default actions, getpid, and the file write are async-signal-safe. The copied writer prevents
            // guardian EOF before registration, also when the parent dies during spawn. It closes on exec. This hook
            // allocates nothing.
            #[expect(unsafe_code, reason = "register the child before exec")]
            unsafe {
                command.pre_exec(move || {
                    crate::sys::rt::default_interrupts();
                    record(Some(&mut kept), libc::getpid())
                });
            }
        }
        // The variables of `command` are complete ([`command`]).
        if !helper {
            direct(command.as_std_mut(), spec.name.as_deref(), std::iter::empty());
        }
        let child = command.spawn()?;
        let group = child
            .id()
            .and_then(|id| libc::pid_t::try_from(id).ok())
            .ok_or_else(|| io::Error::other("a new child has no process id"))?;
        if workload.is_none() {
            memory.attach(group);
        }
        let tree = Self {
            group,
            gone: false,
            cpu: None,
            memory,
        };
        Ok((tree, child).into())
    }

    /// Polls the child's exit and records the CPU time from reaping.
    /// The root and native cleanup serialize their snapshots and waits.
    pub(super) fn reap<T>(&mut self, poll: impl FnOnce() -> Poll<T>) -> Poll<T> {
        static REAPING: Mutex<()> = Mutex::new(());
        let _reaping = REAPING.lock();
        let before = children();
        let polled = poll();
        if polled.is_ready() {
            self.cpu = before.and_then(|before| children()?.checked_sub(before));
        }
        polled
    }

    pub(super) const fn cpu(&self) -> Option<Duration> {
        self.cpu
    }

    /// Samples the memory of the tree. A scan of Linux runs on a worker of `context`.
    pub(super) fn sample(&mut self, context: &super::Context) {
        self.memory.sample(self.group, context);
    }

    /// A delegated Linux memory group already includes the nested action groups.
    pub(super) fn counts_descendants(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.memory.path().is_some();
        #[cfg(target_os = "macos")]
        false
    }

    /// The peak of the memory of the tree up to now, in the measure of [`Tree::memory`].
    pub(super) fn footprint(&self) -> u64 {
        self.memory.peak()
    }

    pub(super) fn memory(&self, status: super::Status) -> super::Memory {
        self.memory.finish(status)
    }

    /// Asks each member to stop.
    pub(super) fn terminate(&self) {
        if self.gone {
            return;
        }
        // A child with no terminal has no group until its start helper leads a new session, so then the leader gets the
        // signal itself. The supervisor asks only before it reaps the child, so the ID is still that of the child.
        // SAFETY: `killpg` and `kill` take plain integers.
        #[expect(unsafe_code, reason = "foreign calls")]
        unsafe {
            if libc::killpg(self.group, libc::SIGTERM) == -1
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                libc::kill(self.group, libc::SIGTERM);
            }
        }
    }

    pub(super) fn kill(&self) {
        if !self.gone {
            // SAFETY: `killpg` takes plain integers. A group with no member fails with ESRCH.
            #[expect(unsafe_code, reason = "a foreign call")]
            unsafe {
                libc::killpg(self.group, libc::SIGKILL);
            }
        }
    }

    /// The ID and the start time of each member that runs. A member that ends meanwhile is gone.
    pub(super) fn members(&mut self) -> Vec<(u32, u64)> {
        match self.gone {
            true => Vec::new(),
            #[cfg(target_os = "linux")]
            false => super::linux::members(self.group),
            #[cfg(target_os = "macos")]
            false => self.memory.members(self.group),
        }
    }

    /// Confirms an empty group and removes its guardian record once.
    pub(super) fn empty(&mut self) -> bool {
        if self.gone {
            return true;
        }
        // SAFETY: signal 0 only checks that a member exists.
        #[expect(unsafe_code, reason = "a foreign call")]
        let found = unsafe { libc::killpg(self.group, 0) } == 0;
        let absent = !found && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        // Linux keeps a zombie in its group until a reaper takes it, and a container can have none.
        #[cfg(target_os = "linux")]
        let absent = absent || (found && super::linux::only_zombies(self.group));
        if absent {
            self.gone = true;
            let mut guardian = GUARDIAN.lock();
            // A lost release only leaves a record for an empty group.
            drop(record(
                guardian.as_mut().map(|guardian| &mut guardian.writer),
                -self.group,
            ));
        }
        absent
    }
}

/// A dropped tree is killed at once.
impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The variable that makes subrosa the start helper of the program that its arguments name. Its value is the path of
/// the `cgroup.procs` file of the memory group that the helper joins first, or empty.
pub(super) const START: &str = "SUBROSA_START";

/// The prefix of each variable that the start helper holds for the program, under its own name.
const HELD: &str = "SUBROSA_START_";

/// The variable that makes the start helper lead a new session, for a child with no terminal.
const SESSION: &str = "SUBROSA_SESSION";

/// File access rules require the start helper.
pub(super) fn ruled(spec: &super::ProcessSpec) -> bool {
    !spec.writes.is_empty() || !spec.keeps.is_empty() || spec.read_policy.is_some()
}

/// A case with one implicit slot can register its scope and group before exec.
/// Keep the helper for file access rules. Other children can use it to avoid a fork.
pub(super) fn starter(
    spec: &super::ProcessSpec,
    use_helper: bool,
    case: bool,
) -> (Option<&'static Path>, crate::sys::rt::CaseStart) {
    use crate::sys::rt::CaseStart;
    let ruled = ruled(spec);
    if case && use_helper && !ruled && spec.stdin.is_none() {
        return (None, CaseStart::Direct);
    }
    let executable = |path: &Path| fs::metadata(path).is_ok_and(|file| file.is_file() && file.mode() & 0o111 != 0);
    let helper = (spec.stdin.is_none() && (ruled || use_helper && executable(&spec.program)))
        .then(super::program)
        .flatten();
    #[cfg(target_os = "macos")]
    if case && helper.is_some() {
        return (helper, CaseStart::Helper);
    }
    (helper, CaseStart::Ordinary)
}

/// The only injected loader entry names a link in the private report directory. Each image uses
/// its own link name for its record token. All images read the same settings, including after exec.
pub(crate) fn prepare(observer: &super::Observation, original: Option<&OsStr>) -> io::Result<Option<OsString>> {
    let mut path = observer.prefix.as_os_str().to_owned();
    // The loader cannot quote its separators. Leave this run without a record in that case.
    if path
        .as_bytes()
        .iter()
        .any(|&c| c == b':' || cfg!(target_os = "linux") && c == b' ')
    {
        return Ok(None);
    }
    path.push(".sr");
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?
        .write_all(&observer.block())?;
    path.push(if original.is_some_and(OsStr::is_empty) {
        "+0"
    } else {
        "-0"
    });
    std::os::unix::fs::symlink(&observer.library, &path)?;
    if let Some(value) = original.filter(|value| !value.is_empty()) {
        path.push(":");
        path.push(value);
    }
    Ok(Some(path))
}

/// A program, its arguments and its variables, as `execve` takes them.
pub(super) struct Image {
    program: CString,
    argv: Vec<*const libc::c_char>,
    envp: Vec<*const libc::c_char>,
    _text: [Vec<CString>; 2],
}

// SAFETY: the pointers name the text that the image owns, and nothing changes it.
#[expect(unsafe_code, reason = "a hook between fork and exec holds the image")]
unsafe impl Send for Image {}
// SAFETY: as above.
#[expect(unsafe_code, reason = "a hook between fork and exec holds the image")]
unsafe impl Sync for Image {}

impl Image {
    /// The first of `args` names the program to itself. The last value of a variable counts, as in `Command`.
    pub(super) fn new<'a>(
        program: &OsStr,
        args: impl Iterator<Item = &'a OsStr>,
        vars: impl Iterator<Item = (&'a OsStr, &'a OsStr)>,
    ) -> io::Result<Self> {
        let vars: std::collections::BTreeMap<_, _> = vars.collect();
        let args = args
            .map(|arg| CString::new(arg.as_bytes()))
            .collect::<Result<Vec<_>, _>>()?;
        let vars = (vars.into_iter())
            .map(|(name, value)| CString::new([name.as_bytes(), b"=", value.as_bytes()].concat()))
            .collect::<Result<Vec<_>, _>>()?;
        let pointers = |text: &[CString]| {
            (text.iter().map(|text| text.as_ptr()))
                .chain([std::ptr::null()])
                .collect()
        };
        Ok(Self {
            program: CString::new(program.as_bytes())?,
            argv: pointers(&args),
            envp: pointers(&vars),
            _text: [args, vars],
        })
    }

    /// Runs the program in place of this process, and gives why it does not start. The `execvp` of std gives a file
    /// that the kernel refuses to `/bin/sh`, which would run the test binary of another target as a script.
    pub(super) fn execute(&self) -> io::Error {
        // SAFETY: each list ends with null and names text that the image owns. `execve` is async-signal-safe.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            libc::execve(self.program.as_ptr(), self.argv.as_ptr(), self.envp.as_ptr());
        }
        io::Error::last_os_error()
    }
}

/// Makes [`Image::execute`] the last step of the start of `command`, which gets the variables `env` and its own. Its first
/// argument is `name`, or else its program. Call it after each other change of `command`.
pub(crate) fn direct(
    command: &mut std::process::Command,
    name: Option<&OsStr>,
    env: impl Iterator<Item = (OsString, OsString)>,
) {
    let env: Vec<(OsString, OsString)> = env
        .filter(|(name, _)| !command.get_envs().any(|(own, _)| own == name))
        .collect();
    let vars = (env.iter().map(|(name, value)| (name.as_os_str(), value.as_os_str())))
        .chain(command.get_envs().filter_map(|(name, value)| Some((name, value?))));
    let program = command.get_program();
    let args = std::iter::once(name.unwrap_or(program)).chain(command.get_args());
    // The start itself reports a text that holds a NUL.
    let Ok(image) = Image::new(program, args, vars) else {
        return;
    };
    // SAFETY: the hook runs last in the child of a fork, or in place of this process. It allocates nothing.
    #[expect(unsafe_code, reason = "a hook between fork and exec")]
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, move || Err(image.execute()));
    }
}

fn command(
    spec: &super::ProcessSpec,
    env: &[(OsString, OsString)],
    helper: Option<&Path>,
    helper_case: bool,
    #[cfg(target_os = "macos")] jobserver: Option<&Path>,
) -> (tokio::process::Command, bool) {
    let Some(helper) = helper else {
        let mut command = tokio::process::Command::new(&spec.program);
        command
            .args(&spec.args)
            .env_clear()
            .envs(env.iter().map(|(name, value)| (name, value)));
        return (command, false);
    };
    let mut command = tokio::process::Command::new(helper);
    let scope = if helper_case {
        env.iter()
            .find(|(key, _)| key == crate::format::trace::JOBSERVER_VARIABLE)
            .map(|(_, value)| value.as_os_str())
    } else {
        None
    };
    // One native argument carries one directory, including any line breaks in its name.
    command
        .arg(spec.writes.len().to_string())
        .args(&spec.writes)
        .arg(spec.keeps.len().to_string())
        .args(&spec.keeps)
        .arg(scope.unwrap_or_default());
    #[cfg(target_os = "macos")]
    if let Some(profile) = &spec.read_policy {
        let mut profile = profile.clone();
        let pipe = jobserver.and_then(|file| fs::canonicalize(file).ok());
        if let Some(name) = pipe.as_deref().and_then(Path::to_str) {
            let literal = name.replace('\\', "\\\\").replace('"', "\\\"");
            use std::fmt::Write as _;
            write!(profile, "(allow file-read-metadata (literal \"{literal}\"))").expect("writing a String succeeds");
        }
        command.arg("--team-profile").arg(profile);
    }
    #[cfg(target_os = "linux")]
    if let Some(reads) = &spec.read_policy {
        command.arg("--team-profile");
        for paths in [reads, &spec.link_programs] {
            command.arg(paths.len().to_string()).args(paths);
        }
    }
    command.arg(&spec.program).args(spec.argv()).env_clear();
    for (name, value) in env {
        if loads(name) {
            let mut held = OsString::from(HELD);
            held.push(name);
            command.env(held, value);
        } else {
            command.env(name, value);
        }
    }
    command.env(START, "");
    (command, true)
}

/// Whether `name` is a variable of the loader or of the tracer, which the start helper holds.
fn loads(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    bytes.starts_with(b"LD_") || bytes.starts_with(b"DYLD_") || bytes.starts_with(b"SUBROSA_TRACE")
}

/// The start helper: subrosa in place of a child that `posix_spawn` started, with a copy of the guardian writer as its
/// standard input. For a child with no terminal it leads a new session, and so a new process group. It joins the memory
/// group that `SUBROSA_START` names, records its process group, then executes the program that its arguments name. The
/// program gets the null device as its input, each held variable under its own name and no other variable of the loader
/// or of the tracer, and the default action of each signal of an interrupt (`sys::rt::default_interrupts`).
/// The first argument counts the write directories that follow it. The next one counts the kept directories. The kernel
/// enforces their rule for each descendant. The program comes next, then its own arguments, the first of which names it.
/// A session, a join, a record, or a rule that fails ends the helper with 127, so no program runs outside
/// its session, its group, its rule, or the guardian. `None` when this process is no start helper.
#[must_use]
pub fn helper() -> Option<std::process::ExitCode> {
    use std::os::unix::process::CommandExt;
    let memory = std::env::var_os(START)?;
    let failed = |message: String| {
        let diagnostic = crate::diagnostic::Diagnostic::error("SR5071", message);
        eprint!(
            "{}",
            crate::cli::render::human(&diagnostic, crate::cli::term::Style { color: false })
        );
        Some(std::process::ExitCode::from(127))
    };
    // SAFETY: `setsid` takes no argument. `posix_spawn` made no group of a helper with no terminal, so it is no group
    // leader, and `setsid` makes it the leader of a new session and of a new group.
    #[expect(unsafe_code, reason = "a foreign call")]
    if std::env::var_os(SESSION).is_some() && unsafe { libc::setsid() } == -1 {
        return failed(format!("cannot start a session: {}", io::Error::last_os_error()));
    }
    // The helper joins the group before it allocates more, so the group charges the program and each child of it.
    let joined = || File::options().write(true).open(&memory)?.write_all(b"0");
    if !memory.is_empty()
        && let Err(error) = joined()
    {
        return failed(format!("cannot join the memory group of a child: {error}"));
    }
    // SAFETY: the parent gave this process a copy of the guardian writer as its standard input, which nothing else owns.
    // Keep descriptor 0 open until exec replaces it with the null device.
    #[expect(unsafe_code, reason = "the guardian writer that the parent gave")]
    let mut writer = unsafe { File::from_raw_fd(0) };
    // SAFETY: `getpid` has no precondition.
    #[expect(unsafe_code, reason = "a foreign call")]
    let group = unsafe { libc::getpid() };
    if let Err(error) = record(Some(&mut writer), group) {
        return failed(format!("cannot register a child with its guardian: {error}"));
    }
    let mut args = std::env::args_os().skip(1);
    fn listed(args: &mut impl Iterator<Item = OsString>) -> Option<Vec<PathBuf>> {
        let count = args.next()?.to_str()?.parse().ok()?;
        Some(args.take(count).map(PathBuf::from).collect())
    }
    let (Some(dirs), Some(kept)) = (listed(&mut args), listed(&mut args)) else {
        return failed("the start helper has an invalid directory count".to_owned());
    };
    let (Some(scope), Some(program)) = (args.next(), args.next()) else {
        return failed("the start helper names no program".to_owned());
    };
    #[cfg(target_os = "linux")]
    let (program, reads) = if program == "--team-profile" {
        if dirs.is_empty() {
            return failed("the team compiler has no output directory".to_owned());
        }
        let (Some(reads), Some(tools), Some(program)) = (listed(&mut args), listed(&mut args), args.next()) else {
            return failed("the start helper lacks the team compiler inputs or program".to_owned());
        };
        (program, Some((reads, tools)))
    } else {
        (program, None)
    };
    #[cfg(target_os = "macos")]
    let program = if program == "--team-profile" {
        let (Some(profile), Some(program)) = (args.next(), args.next()) else {
            return failed("the start helper lacks the team compiler policy or program".to_owned());
        };
        if let Err(error) = super::macos::apply(profile.as_os_str().as_bytes()) {
            return failed(format!("cannot enforce the team compiler read policy: {error}"));
        }
        program
    } else {
        program
    };
    let Some(name) = args.next() else {
        return failed("the start helper has no name for its program".to_owned());
    };
    let mut command = std::process::Command::new(&program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .env_remove(START)
        .env_remove(SESSION);
    if !dirs.is_empty() || !kept.is_empty() {
        // The rule needs an existing directory for each writable path, including a new incremental slot.
        let made = dirs
            .iter()
            .filter(|dir| fs::symlink_metadata(dir).is_err_and(|error| error.kind() == io::ErrorKind::NotFound))
            .try_for_each(fs::create_dir_all);
        if let Err(error) = made.and_then(|()| {
            contain(
                &dirs,
                &kept,
                #[cfg(target_os = "linux")]
                reads
                    .as_ref()
                    .map(|(inputs, tools)| (Path::new(&program), inputs.as_slice(), tools.as_slice())),
            )
        }) {
            return failed(format!("cannot enforce the file access rule of a child: {error}"));
        }
    }
    // The program gets the variables of its spec alone. A tracer that entered this helper, such as that of a subrosa that
    // runs this one, added its own, which the program does not get. So the tracer of the program traces it as alone.
    for (name, _) in std::env::vars_os().filter(|(name, _)| loads(name)) {
        command.env_remove(name);
    }
    for (name, value) in std::env::vars_os() {
        if let Some(held) = name.as_bytes().strip_prefix(HELD.as_bytes()) {
            command.env_remove(&name).env(OsStr::from_bytes(held), value);
        }
    }
    let _pipe = if scope.is_empty() {
        None
    } else {
        match crate::sys::rt::start_case(Path::new(&scope), &mut command) {
            Ok(pipe) => Some(pipe),
            Err(error) => return failed(format!("cannot prepare the case jobserver: {error}")),
        }
    };
    crate::sys::rt::default_interrupts();
    direct(&mut command, Some(&name), std::env::vars_os());
    let error = command.exec();
    failed(format!("cannot start `{}`: {error}", Path::new(&program).display()))
}

#[cfg(target_os = "linux")]
use super::linux::contain;
#[cfg(target_os = "macos")]
use super::macos::contain;

/// The user and system time of each reaped child of `sr`.
fn children() -> Option<Duration> {
    // SAFETY: a `rusage` of zeros is valid, and `getrusage` writes into the struct that it takes.
    #[expect(unsafe_code, reason = "a foreign call")]
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        (libc::getrusage(libc::RUSAGE_CHILDREN, &raw mut usage) == 0).then_some(usage)?
    };
    let time = |time: libc::timeval| {
        let seconds = u64::try_from(time.tv_sec).unwrap_or(0);
        Duration::from_secs(seconds) + Duration::from_micros(u64::try_from(time.tv_usec).unwrap_or(0))
    };
    time(usage.ru_utime).checked_add(time(usage.ru_stime))
}

/// Sends one group record to the guardian: positive to hold the group, negative to release it.
pub(super) fn record(guardian: Option<&mut File>, group: libc::pid_t) -> io::Result<()> {
    guardian
        .ok_or_else(|| io::Error::other("the guardian is not running"))?
        .write_all(&group.to_ne_bytes())
}

/// Starts the guardian, a detached process. It runs only async-signal-safe calls and never returns to Rust code.
fn start_guardian() -> io::Result<Guardian> {
    let (reader, writer) = io::pipe()?;
    let kept = reader.as_raw_fd();
    let completion = format!("jobserver-{}", crate::sys::fs::operation_id());
    let path = crate::sys::rt::process_namespace()?.join(format!("{completion}.done"));
    let native = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: the private path ends with NUL. A pre-existing path is an error.
    #[expect(unsafe_code, reason = "one native completion FIFO")]
    if unsafe { libc::mkfifo(native.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let complete = match File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) => {
            // The open error is primary. No reader uses the failed capture file.
            drop(fs::remove_file(&path));
            return Err(error);
        }
    };
    // SAFETY: the detached process runs only `guardian`, which makes async-signal-safe calls and exits.
    #[expect(unsafe_code, reason = "a detached process")]
    if unsafe { crate::sys::fs::detach([kept, complete.as_raw_fd()])? } {
        guardian(kept, complete.as_raw_fd(), &native);
    }
    drop(reader);
    Ok(Guardian {
        writer: File::from(OwnedFd::from(writer)),
        completion,
    })
}

/// The guardian process. Kills each held group when `sr` closes the pipe, also when `sr` dies.
fn guardian(reader: RawFd, complete: RawFd, path: &CString) -> ! {
    // SAFETY: each call below is async-signal-safe, as POSIX requires after `fork`. Nothing allocates.
    #[expect(unsafe_code, reason = "the guardian runs only foreign calls")]
    unsafe {
        libc::setpgid(0, 0);
        let mut groups = [0; GROUPS];
        let mut held = 0;
        let mut record = [0u8; 4];
        let mut filled = 0;
        loop {
            let read = libc::read(reader, record[filled..].as_mut_ptr().cast(), record.len() - filled);
            if read == 0 || (read < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted) {
                break;
            }
            filled += usize::try_from(read).unwrap_or(0);
            if filled < record.len() {
                continue;
            }
            filled = 0;
            let group = libc::pid_t::from_ne_bytes(record);
            if group > 0 {
                if held < GROUPS {
                    groups[held] = group;
                    held += 1;
                } else {
                    libc::killpg(group, libc::SIGKILL);
                }
            } else if let Some(at) = groups[..held].iter().position(|&kept| kept == -group) {
                held -= 1;
                groups[at] = groups[held];
            }
        }
        while held != 0 {
            let mut at = 0;
            while at < held {
                let group = groups[at];
                let killed = libc::killpg(group, libc::SIGKILL);
                let absent = killed == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                if absent
                    || (libc::killpg(group, 0) == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
                {
                    held -= 1;
                    groups[at] = groups[held];
                } else {
                    at += 1;
                }
            }
            if held != 0 {
                let delay = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 10_000_000,
                };
                libc::nanosleep(&raw const delay, std::ptr::null_mut());
            }
        }
        libc::close(complete);
        libc::unlink(path.as_ptr());
        libc::_exit(0)
    }
}

/// An anonymous file for spooled output. Its name is removed at once, so nothing remains after a crash.
pub(super) fn spool() -> io::Result<File> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "sr-spool-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    fs::remove_file(&path)?;
    Ok(file)
}

/// Sends the descriptor `fd`, or none when it is negative, over the socket `socket`.
#[cfg(target_os = "linux")]
pub(crate) fn send_descriptor(socket: RawFd, fd: RawFd) {
    let mut byte = [0u8; 1];
    let mut control = [0u64; 4];
    let mut io = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    // SAFETY: a zeroed header is valid, and each pointer names a buffer that lives across the call. The control buffer
    // holds the header and one descriptor.
    #[expect(unsafe_code, reason = "foreign calls")]
    unsafe {
        let mut header: libc::msghdr = zeroed();
        header.msg_iov = &raw mut io;
        header.msg_iovlen = 1;
        if fd >= 0 {
            let len = u32::try_from(size_of::<RawFd>()).unwrap_or(0);
            header.msg_control = control.as_mut_ptr().cast();
            // A length is a `size_t` of glibc and a `socklen_t` of musl.
            header.msg_controllen = libc::CMSG_SPACE(len).try_into().unwrap_or_default();
            let message = libc::CMSG_FIRSTHDR(&raw const header);
            (*message).cmsg_level = libc::SOL_SOCKET;
            (*message).cmsg_type = libc::SCM_RIGHTS;
            (*message).cmsg_len = libc::CMSG_LEN(len).try_into().unwrap_or_default();
            ptr::write_unaligned(libc::CMSG_DATA(message).cast::<RawFd>(), fd);
        }
        libc::sendmsg(socket, &raw const header, libc::MSG_NOSIGNAL);
    }
}

/// Receives a descriptor over `socket`. Returns `None` when the sender sends none.
#[cfg(target_os = "linux")]
pub(crate) fn receive_descriptor(socket: RawFd) -> Option<OwnedFd> {
    let mut byte = [0u8; 1];
    let mut control = [0u64; 4];
    let mut io = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    // SAFETY: a zeroed header is valid, and each pointer names a buffer that lives across the call. A descriptor that
    // comes is new, and has one owner here.
    #[expect(unsafe_code, reason = "foreign calls")]
    unsafe {
        let mut header: libc::msghdr = zeroed();
        header.msg_iov = &raw mut io;
        header.msg_iovlen = 1;
        header.msg_control = control.as_mut_ptr().cast();
        header.msg_controllen = u32::try_from(size_of_val(&control))
            .unwrap_or(0)
            .try_into()
            .unwrap_or_default();
        if libc::recvmsg(socket, &raw mut header, libc::MSG_CMSG_CLOEXEC) <= 0 {
            return None;
        }
        let message = libc::CMSG_FIRSTHDR(&raw const header);
        if message.is_null() || (*message).cmsg_type != libc::SCM_RIGHTS {
            return None;
        }
        Some(OwnedFd::from_raw_fd(ptr::read_unaligned(
            libc::CMSG_DATA(message).cast::<RawFd>(),
        )))
    }
}
