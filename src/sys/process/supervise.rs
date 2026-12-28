//! The supervisor of a program that the tracer cannot enter. A static program loads no tracer, a program of Go calls the
//! kernel itself, and AppArmor refuses the file of the tracer to a program that it confines. So the tracer starts subrosa
//! in place of such a program, with `--sr-supervise`. A subrosa server starts the program under a seccomp
//! user-notification filter. It records the program and permits each call to continue. A filter stays across each fork
//! and exec, so the record holds each process that the program starts. No process of that subtree loads the tracer, so
//! each call has one recorder.
//!
//! The filter gives the server each call at its entry, before the kernel answers it. So the server makes the lookup of
//! a metadata call (`stat`, `fstat`, `statx`) itself before the call goes on, and records that reply (`sampled`).
//!
//! The tracer routes each such program that a traced process starts. `route` routes the first process of a traced run,
//! which no traced process starts.
//!
//! A static program reads the clock through the vDSO, with no call, and Go seeds its maps from the bytes of `AT_RANDOM`
//! that each exec gives. So the server seizes each start of the subtree with ptrace at its call `execve`. The exec stops
//! before the image runs, and the server then gives the auxiliary vector no vDSO (`Record::prepare`). The image then
//! reads each clock through `clock_gettime`, which the filter sees. A test run also gives the bytes of `AT_RANDOM` from
//! its stream. A host that refuses ptrace (Yama `ptrace_scope` 2 or 3, or a container with no `CAP_SYS_PTRACE`) runs
//! the image as it is, and its record says that the image read the clock and requested entropy.
//!
//! A host with no user notification, with no `SECCOMP_USER_NOTIF_FLAG_CONTINUE` (Linux before 5.5), or of an
//! architecture whose calls subrosa does not read runs the program with no filter. Its record then has no end, so its
//! run keeps no result.

use std::{
    env,
    ffi::{CString, OsStr, OsString},
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, BufWriter, Read, Write},
    mem::zeroed,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{FileExt, MetadataExt},
            process::CommandExt,
        },
    },
    path::Path,
    process::{Command, ExitCode},
    ptr,
    sync::OnceLock,
};

use crate::format::trace::{
    self, Call,
    metadata::{NAMES, RIGHTS, part},
};
use crate::model::hash::FastSet;

/// Private arguments select the supervisor. An application can supply any environment name.
const STATIC: &str = "--sr-supervise";
pub(crate) const SUPERVISOR: &str = "SUBROSA_TRACE_SUPERVISOR";
pub(crate) const CONFINED: &str = "SUBROSA_TRACE_CONFINED";

/// The names of the AppArmor profiles that confine a program of the host, one on each line. A profile has the file name
/// or the path of its program. The kernel shows no path pattern of a profile to a normal user. A supervised program
/// keeps its profile.
pub(crate) fn confined() -> &'static str {
    static NAMES: OnceLock<String> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = String::new();
        for profile in fs::read_dir("/sys/kernel/security/apparmor/policy/profiles")
            .into_iter()
            .flatten()
            .flatten()
        {
            // The kernel gives an open file here a path that no lookup finds. A bounded read does not ask for the size of
            // the file, so the record of an outer trace never names that path.
            let text = |file| {
                let mut text = String::new();
                let file = File::open(profile.path().join(file)).ok()?;
                file.take(4096).read_to_string(&mut text).ok().map(|_| text)
            };
            // Each other mode refuses nothing.
            if text("mode").is_some_and(|mode| matches!(mode.trim_end(), "enforce" | "kill"))
                && let Some(name) = text("name")
                // The tracer holds this many bytes, and the NUL byte after them.
                && names.len() + name.len() < 4096
            {
                names.push_str(&name);
            }
        }
        names
    })
}

/// The `AUDIT_ARCH` of the host, which `seccomp_data` holds. `None` on an architecture whose calls subrosa does not read.
/// There the tracer does not run, so no traced action starts the supervisor. A filter with gaps would end a record that
/// does not hold each call.
#[cfg(target_arch = "x86_64")]
const ARCH: Option<u32> = Some(0xC000_003E);
#[cfg(target_arch = "aarch64")]
const ARCH: Option<u32> = Some(0xC000_00B7);
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const ARCH: Option<u32> = None;
/// The bit of each call of the x32 ABI, which subrosa does not read.
#[cfg(target_arch = "x86_64")]
const X32: u32 = 0x4000_0000;

/// `SECCOMP_USER_NOTIF_FLAG_CONTINUE`, in the type of a response: the call goes on.
const CONTINUE: u32 = 1;

/// BPF instructions: load a word of `seccomp_data`, jump when it equals a value, when it is greater, or when it has a
/// bit of one, keep the bits of the loaded word that a value has, and return.
const LOAD: u16 = 0x20;
const EQUAL: u16 = 0x15;
const GREATER: u16 = 0x25;
const ANY: u16 = 0x45;
const AND: u16 = 0x54;
const RETURN: u16 = 0x06;

/// The most bytes of the start of the stack of an image that the server reads for its auxiliary vector: the argument
/// count, the pointers to the arguments and to the environment, and the vector. The kernel gives the strings and their
/// pointers a quarter of the stack limit, 2 MiB at the default limit of 8 MiB.
const STACK: usize = 4 << 20;

/// What a call does to a path.
#[derive(Clone, Copy, Debug)]
enum Effect {
    /// It opens the path, to read or to write, by the flags in its argument.
    Open(usize),
    /// It opens the path by the flags of the `struct open_how` that its argument points to.
    OpenHow(usize),
    /// It reads the text of the path, which is a symbolic link.
    LookLink,
    /// It checks the rights of the process to the path for the mode in its first argument. It follows a symbolic link
    /// at the end, unless its second argument holds `AT_SYMLINK_NOFOLLOW`.
    Access(usize, Option<usize>),
    /// It makes the path the working directory.
    Enter,
    /// It executes the path: the program of a start.
    Read,
    /// It gives the file of the path another name (a hard link): it reads the path and moves its change time.
    Link,
    /// It writes, creates, renames, or removes the path. With `true`, it follows a symbolic link at the end.
    Write(bool),
    /// It makes the path, which can be a symbolic link. A rename can move one there.
    NewLink,
}

/// What a call names.
#[derive(Clone, Copy, Debug)]
enum Kind {
    /// A native metadata call. The server gets no reply of it, so it makes the lookup of the call itself ([`sampled`]).
    Metadata,
    /// Paths, each with the argument of the directory that a relative path starts from, the argument of the path, and
    /// its effect.
    Paths(&'static [(Option<usize>, usize, Effect)]),
    /// It starts the program of its paths, as [`Kind::Paths`] names them: an exec, which the server seizes first.
    Start(&'static [(Option<usize>, usize, Effect)]),
    /// It lists or changes the open file of its first argument, which is the event of this tag.
    Open(u8),
    /// It connects the socket of its first argument to the address in its second argument.
    Connect,
    /// It makes a socket, which can reach past the tree also with no `connect`.
    Socket,
    /// It requests system entropy (`getrandom`), which a test run takes from the stream of its seed.
    Random,
    /// It reads the realtime clock. The filter gives `clock_gettime` only for a clock that can give the time of day.
    Clock,
}

/// Each call of each host that the filter gives to subrosa. It also gives `clock_gettime` for a clock that can give the
/// time of day ([`filter`]).
const CALLS: &[(libc::c_long, Kind)] = &[
    (libc::SYS_openat, Kind::Paths(&[(Some(0), 1, Effect::Open(2))])),
    (libc::SYS_openat2, Kind::Paths(&[(Some(0), 1, Effect::OpenHow(2))])),
    (libc::SYS_newfstatat, Kind::Metadata),
    (libc::SYS_statx, Kind::Metadata),
    (libc::SYS_fstat, Kind::Metadata),
    (
        libc::SYS_faccessat,
        Kind::Paths(&[(Some(0), 1, Effect::Access(2, None))]),
    ),
    (
        libc::SYS_faccessat2,
        Kind::Paths(&[(Some(0), 1, Effect::Access(2, Some(3)))]),
    ),
    (libc::SYS_readlinkat, Kind::Paths(&[(Some(0), 1, Effect::LookLink)])),
    (libc::SYS_chdir, Kind::Paths(&[(None, 0, Effect::Enter)])),
    (libc::SYS_execve, Kind::Start(&[(None, 0, Effect::Read)])),
    (libc::SYS_execveat, Kind::Start(&[(Some(0), 1, Effect::Read)])),
    (libc::SYS_mkdirat, Kind::Paths(&[(Some(0), 1, Effect::Write(false))])),
    (libc::SYS_unlinkat, Kind::Paths(&[(Some(0), 1, Effect::Write(false))])),
    // riscv64 has only `renameat2`.
    #[cfg(not(target_arch = "riscv64"))]
    (
        libc::SYS_renameat,
        Kind::Paths(&[(Some(0), 1, Effect::Write(false)), (Some(2), 3, Effect::NewLink)]),
    ),
    (
        libc::SYS_renameat2,
        Kind::Paths(&[(Some(0), 1, Effect::NewLink), (Some(2), 3, Effect::NewLink)]),
    ),
    (libc::SYS_symlinkat, Kind::Paths(&[(Some(1), 2, Effect::NewLink)])),
    (
        libc::SYS_linkat,
        Kind::Paths(&[(Some(0), 1, Effect::Link), (Some(2), 3, Effect::NewLink)]),
    ),
    (libc::SYS_getdents64, Kind::Open(b'L')),
    (libc::SYS_getxattr, Kind::Metadata),
    (libc::SYS_lgetxattr, Kind::Metadata),
    (libc::SYS_fgetxattr, Kind::Metadata),
    (libc::SYS_listxattr, Kind::Metadata),
    (libc::SYS_llistxattr, Kind::Metadata),
    (libc::SYS_flistxattr, Kind::Metadata),
    (libc::SYS_setxattr, Kind::Paths(&[(None, 0, Effect::Write(true))])),
    (libc::SYS_lsetxattr, Kind::Paths(&[(None, 0, Effect::Write(false))])),
    (libc::SYS_fsetxattr, Kind::Open(b'W')),
    (libc::SYS_removexattr, Kind::Paths(&[(None, 0, Effect::Write(true))])),
    (libc::SYS_lremovexattr, Kind::Paths(&[(None, 0, Effect::Write(false))])),
    (libc::SYS_fremovexattr, Kind::Open(b'W')),
    (libc::SYS_connect, Kind::Connect),
    (libc::SYS_socket, Kind::Socket),
    (libc::SYS_getrandom, Kind::Random),
    (libc::SYS_gettimeofday, Kind::Clock),
];

/// The calls of x86_64 alone, which take a path with no directory.
#[cfg(target_arch = "x86_64")]
const LEGACY: &[(libc::c_long, Kind)] = &[
    (libc::SYS_open, Kind::Paths(&[(None, 0, Effect::Open(1))])),
    (libc::SYS_creat, Kind::Paths(&[(None, 0, Effect::Write(true))])),
    (libc::SYS_stat, Kind::Metadata),
    (libc::SYS_lstat, Kind::Metadata),
    (libc::SYS_access, Kind::Paths(&[(None, 0, Effect::Access(1, None))])),
    (libc::SYS_readlink, Kind::Paths(&[(None, 0, Effect::LookLink)])),
    (libc::SYS_mkdir, Kind::Paths(&[(None, 0, Effect::Write(false))])),
    (libc::SYS_rmdir, Kind::Paths(&[(None, 0, Effect::Write(false))])),
    (libc::SYS_unlink, Kind::Paths(&[(None, 0, Effect::Write(false))])),
    (
        libc::SYS_rename,
        Kind::Paths(&[(None, 0, Effect::Write(false)), (None, 1, Effect::NewLink)]),
    ),
    (libc::SYS_symlink, Kind::Paths(&[(None, 1, Effect::NewLink)])),
    (
        libc::SYS_link,
        Kind::Paths(&[(None, 0, Effect::Link), (None, 1, Effect::NewLink)]),
    ),
    (libc::SYS_getdents, Kind::Open(b'L')),
    (libc::SYS_time, Kind::Clock),
];
#[cfg(not(target_arch = "x86_64"))]
const LEGACY: &[(libc::c_long, Kind)] = &[];

/// Supervises the program that `args` name when the tracer started subrosa in its place (`--sr-supervise`), and gives the
/// exit of subrosa. Else subrosa becomes the supervisor of each such program that a traced run starts.
pub fn enter(args: &[OsString]) -> Option<ExitCode> {
    if let Some((role, rest)) = args.split_first()
        && role == STATIC
    {
        return Some(supervise(rest));
    }
    if let Ok(program) = std::env::current_exe() {
        super::enter(program);
    }
    None
}

/// Only the supervisor receives the settings. The program inherits the caller's environment.
pub(super) fn route(spec: &super::ProcessSpec) -> Option<super::ProcessSpec> {
    let observer = spec.observation.as_ref()?;
    let (_, supervisor) = observer.settings.iter().find(|(name, _)| name == SUPERVISOR)?;
    let program = spec.program.as_os_str();
    if supervisor == program || !unhooked(&spec.program) {
        return None;
    }
    let mut routed = spec.clone();
    routed.program = supervisor.into();
    let setting = |key: &str| {
        observer
            .settings
            .iter()
            .find(|(name, _)| name == key)
            .map_or_else(|| OsStr::new(""), |(_, value)| value.as_os_str())
    };
    routed.args = [
        OsStr::new(STATIC),
        observer.prefix.as_os_str(),
        OsStr::new("0"),
        setting("SUBROSA_TRACE_SKIP"),
        setting("SUBROSA_TRACE_SOURCE"),
        setting("SUBROSA_TRACE_ENTROPY"),
        setting("SUBROSA_TRACE_DOCUMENT"),
        program,
    ]
    .into_iter()
    .chain(spec.argv())
    .map(OsStr::to_owned)
    .collect();
    routed.name = None;
    routed.observation = None;
    Some(routed)
}

/// The rule by which a program loads no tracer, which the tracer follows too.
#[path = "../../../tracer/src/elf.rs"]
mod elf;

/// Whether `program` is an executable ELF image of the host that loads no tracer, as the tracer decides ([`elf`], and
/// `supervised` in `tracer/src/unix.rs`). A program that gains privileges at its start, through a set-ID bit or file
/// capabilities, starts as it is, because a filter would take them. A mode that does not read counts as one that
/// gains them.
fn unhooked(program: &Path) -> bool {
    let Ok(path) = CString::new(program.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: the path ends with a NUL byte.
    #[expect(unsafe_code, reason = "a foreign call")]
    let executable = unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0;
    let Some(file) = executable.then(|| File::open(program).ok()).flatten() else {
        return false;
    };
    let read = |into: &mut [u8], offset| file.read_exact_at(into, offset).is_ok();
    if !elf::unhooked(read, &mut [0; elf::BYTES]) {
        return false;
    }
    // SAFETY: the name ends with a NUL byte, and a size of 0 asks only whether the attribute exists.
    #[expect(unsafe_code, reason = "a foreign call")]
    let capabilities =
        unsafe { libc::fgetxattr(file.as_raw_fd(), c"security.capability".as_ptr(), ptr::null_mut(), 0) } >= 0;
    (file.metadata()).is_ok_and(|file| !elf::privileged(u64::from(file.mode()), capabilities))
}

/// The supervisor consumes its own arguments and passes the caller's arguments through unchanged.
fn supervise(args: &[OsString]) -> ExitCode {
    let [prefix, token, skip, source, seed, document, program, name, rest @ ..] = args else {
        eprintln!("subrosa: `{STATIC}` names no program to run");
        return ExitCode::from(127);
    };
    // An outer tracer would route this static exec through a second supervisor with a different seed.
    // SAFETY: the supervisor runs before the runtime starts, on the sole thread of this image.
    #[expect(unsafe_code, reason = "transfer the trace to the syscall filter")]
    unsafe {
        crate::sys::tracer::Leave::find().leave(Some(prefix.as_bytes()));
    }
    let mut record = prefix.clone();
    record.push(token);
    let (skips, sources) = (Skips::read(skip), prefixes(source.as_bytes()));
    let stream = stream(seed, token);
    let mut image = DefaultHasher::new();
    (["CARGO_PKG_NAME", "CARGO_PKG_VERSION"].map(env::var_os), token).hash(&mut image);
    let mut command = Command::new(program);
    command.arg0(name).args(rest);
    let first = [b"H".as_slice(), token.as_bytes(), b"\0", program.as_bytes(), b"\0"].concat();
    // The server writes the record, and no kill at the end of the linger reaches it, so the record names
    // no process: its end is its own. Up to its end, the record says that the program read the clock and requested
    // entropy. The program can take its place from its memory with no call, so each record has that mark.
    let draft = !document.is_empty();
    let unseen = trace::CLOCK | trace::ENTROPY | trace::PLACE | if draft { trace::GAP } else { 0 };
    let first = trace::frame(&first)
        .map(|frame| [&trace::header(trace::HEADER + frame.len(), unseen, (0, 0))[..], &frame].concat());
    let file = File::options().write(true).create_new(true).open(&record);
    let Some((file, length)) = first.and_then(|first| {
        let mut file = file.ok()?;
        file.write_all(&first).ok()?;
        Some((file, first.len()))
    }) else {
        // With no record, the program is a tool of the run.
        return start(&mut command, program);
    };
    // The server of the calls writes the record, and the program is its child. Each process that the program leaves
    // becomes a child of the server too, and the server outlives subrosa while one runs. So the server may read the memory of
    // each process of the subtree, also where Yama lets a process read only its descendants (`ptrace_scope` 1).
    let Ok((mut status, report)) = io::pipe() else {
        return start(&mut command, program);
    };
    // SAFETY: subrosa runs one thread here, before its runtime starts, so the child may make any call.
    #[expect(unsafe_code, reason = "a foreign call")]
    let server = unsafe { libc::fork() };
    if server == 0 {
        drop(status);
        return match filtered(program, name, rest) {
            Ok(Some(started)) => {
                let record = Record {
                    file: BufWriter::new(file),
                    length,
                    seen: FastSet::default(),
                    skips,
                    sources,
                    gap: draft,
                    clock: false,
                    unverified: false,
                    unsampled: false,
                    entropy: stream.is_none(),
                    stream,
                    keys: [image.finish(), 0],
                    seized: FastSet::default(),
                };
                run_server(record, &started, report)
            }
            // A filter that does not install or serve leaves a record with no end.
            _ => start(&mut command, program),
        };
    }
    drop((file, report));
    if server < 0 {
        return start(&mut command, program);
    }
    let process = pidfd(server);
    if let Some(process) = &process {
        forward_signals(process.as_raw_fd());
    }
    // The server gives the status of the program, and whether it ends with the record. subrosa then reaps it, so the CPU
    // time of the program counts for the parent of subrosa. A server that gives nothing ran the program in its place, or
    // failed.
    let mut given = [0; 5];
    let code = match status.read_exact(&mut given) {
        Ok(()) => {
            if given[4] != 0 {
                wait(server);
            }
            libc::c_int::from_ne_bytes([given[0], given[1], given[2], given[3]])
        }
        Err(_) => wait(server),
    };
    exit(code)
}

/// Runs the program of `command` in place of this process. Gives 127 when it does not start, as a shell does.
fn start(command: &mut Command, program: &OsStr) -> ExitCode {
    let error = command.exec();
    eprintln!("subrosa: cannot start `{}`: {error}", Path::new(program).display());
    ExitCode::from(127)
}

/// Call server for `started`'s program subtree. Answers calls into `record` and sends program status over `report`.
/// When the program left no process, the server ends the record, gives the status, and ends. Else it gives the status
/// at once, so subrosa ends as the program ends.
fn run_server(mut record: Record, started: &Started, mut report: io::PipeWriter) -> ExitCode {
    // The server holds no input or output of the program, so a reader of one sees its end when the subtree closes it.
    if let Ok(null) = File::options().read(true).write(true).open("/dev/null") {
        for fd in 0..3 {
            // SAFETY: the call takes plain values.
            #[expect(unsafe_code, reason = "a foreign call")]
            unsafe {
                libc::dup2(null.as_raw_fd(), fd);
            }
        }
    }
    // The server leaves the process group of the program, so a kill of that group at the end of its action leaves it.
    // Thus a process that left the group too keeps its calls served, and the server ends with the last process.
    // SAFETY: the call takes plain values.
    #[expect(unsafe_code, reason = "a foreign call")]
    unsafe {
        libc::setpgid(0, 0);
    }
    forward_signals(started.process.as_raw_fd());
    let (status, live) = record.serve(started);
    let mut report = |status: libc::c_int, ends: bool| {
        let given = [&status.to_ne_bytes()[..], &[u8::from(ends)]].concat();
        report.write_all(&given).unwrap_or_default();
    };
    if live {
        report(status, false);
        record.serve_rest(started);
    } else {
        record.end();
        report(status, true);
    }
    ExitCode::SUCCESS
}

/// The program, its listener, a descriptor of its process, which becomes readable when it ends, and the descriptor of
/// [`children`].
struct Started {
    child: libc::pid_t,
    listener: OwnedFd,
    process: OwnedFd,
    children: OwnedFd,
}

/// Starts the program `program` with its name `name`, the arguments `rest`, and the inherited environment, under the
/// filter. `None` when the host has no filter or cannot serve it: then no child runs.
fn filtered(program: &OsStr, name: &OsStr, rest: &[OsString]) -> io::Result<Option<Started>> {
    let Some(filter) = filter() else {
        return Ok(None);
    };
    let text = |text: &[u8]| CString::new(text).map_err(io::Error::other);
    let path = text(program.as_bytes())?;
    let argv: Vec<CString> = std::iter::once(name)
        .chain(rest.iter().map(OsString::as_os_str))
        .map(|arg| text(arg.as_bytes()))
        .collect::<io::Result<_>>()?;
    let envp: Vec<CString> = std::env::vars_os()
        .map(|(name, value)| text(&[name.as_bytes(), b"=", value.as_bytes()].concat()))
        .collect::<io::Result<_>>()?;
    let pointers = |list: &[CString]| -> Vec<*const libc::c_char> {
        list.iter().map(|text| text.as_ptr()).chain([ptr::null()]).collect()
    };
    let (argv, envp) = (pointers(&argv), pointers(&envp));
    let code = libc::sock_fprog {
        len: u16::try_from(filter.len()).map_err(io::Error::other)?,
        filter: filter.as_ptr().cast_mut(),
    };
    let mut pair = [0; 2];
    // SAFETY: `pair` holds the two descriptors that the call writes.
    #[expect(unsafe_code, reason = "a foreign call")]
    if unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
            0,
            pair.as_mut_ptr(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptors are new, and each has one owner here.
    #[expect(unsafe_code, reason = "descriptors from a foreign call")]
    let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) };
    // SAFETY: subrosa runs one thread here, before its runtime starts, so the child may make any call.
    #[expect(unsafe_code, reason = "a foreign call")]
    let child = unsafe { libc::fork() };
    if child < 0 {
        return Err(io::Error::last_os_error());
    }
    if child == 0 {
        drop(ours);
        // SAFETY: each pointer names memory that lives until the exec. The child ends at the exec or at `_exit`.
        #[expect(unsafe_code, reason = "foreign calls in the child of a fork")]
        unsafe {
            install(theirs.as_raw_fd(), &code);
            // subrosa ignores `SIGPIPE`, which an exec would keep.
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr());
            eprintln!(
                "subrosa: cannot start `{}`: {}",
                Path::new(program).display(),
                io::Error::last_os_error()
            );
            libc::_exit(127)
        }
    }
    drop(theirs);
    let started = super::receive_descriptor(ours.as_raw_fd()).and_then(|listener| {
        let process = pidfd(child)?;
        let children = continues(&listener).then(children).flatten()?;
        Some(Started {
            child,
            listener,
            process,
            children,
        })
    });
    // The child waits for one byte before its exec. A host that cannot serve the filter ends it.
    if started.is_none() {
        // SAFETY: the child is ours, and not reaped yet.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            libc::kill(child, libc::SIGKILL);
        }
        wait(child);
        return Ok(None);
    }
    // Each process that the program leaves becomes a child of this process, which finds it when the program ends. The
    // program runs only after the byte.
    // SAFETY: the call takes plain values, and the byte lives across the call.
    #[expect(unsafe_code, reason = "foreign calls")]
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
        libc::send(ours.as_raw_fd(), [1u8].as_ptr().cast(), 1, libc::MSG_NOSIGNAL);
    }
    Ok(started)
}

/// In the child: installs the filter `code`, sends its listener, or none, over `socket`, and waits for one byte.
///
/// # Safety
///
/// The caller is the child of a fork, and `code` lives across the call.
#[expect(unsafe_code, reason = "foreign calls in the child of a fork")]
unsafe fn install(socket: RawFd, code: &libc::sock_fprog) {
    // SAFETY: each call takes plain values, or pointers that live across it.
    unsafe {
        let listener = match libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) {
            0 => libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
                ptr::from_ref(code),
            ),
            _ => -1,
        };
        let listener = RawFd::try_from(listener).unwrap_or(-1);
        super::send_descriptor(socket, listener);
        if listener >= 0 {
            libc::close(listener);
        }
        let mut byte = 0u8;
        libc::recv(socket, (&raw mut byte).cast(), 1, 0);
    }
}

/// The filter: each call of `CALLS` goes to the listener, and so does each call of another architecture, whose
/// arguments subrosa does not read. So does `clock_gettime` of a clock that can give the time of day, as the tracer
/// takes a clock (`tracer/src/unix.rs`, `steady`). Each other call goes on: a monotonic clock, a boot clock, or the CPU
/// clock of a process or a thread. `None` on a host with no [`ARCH`].
fn filter() -> Option<Vec<libc::sock_filter>> {
    let arch = ARCH?;
    let instruction = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
    let mut tests: Vec<(u16, u32)> = Vec::new();
    #[cfg(target_arch = "x86_64")]
    tests.push((ANY, X32));
    for &(number, _) in CALLS.iter().chain(LEGACY) {
        tests.push((EQUAL, u32::try_from(number).expect("a call number fits 32 bits")));
    }
    // After the tests: the clock of `clock_gettime`, the return that lets a call go on, and the return of a
    // notification. The clock is an `int`, the low word of the first argument at 16 in `seccomp_data` on a
    // little-endian host. A negative clock is the CPU clock of a process or a thread, unless its low bits are 3: then it
    // is the clock of a descriptor.
    let clock_gettime = u32::try_from(libc::SYS_clock_gettime).expect("a call number fits 32 bits");
    let clock = [
        instruction(EQUAL, 0, 8, clock_gettime),
        instruction(LOAD, 0, 0, 16),
        instruction(ANY, 4, 0, 0x8000_0000),
        instruction(EQUAL, 6, 0, 0),
        instruction(EQUAL, 5, 0, 5),
        instruction(EQUAL, 4, 0, 8),
        instruction(GREATER, 3, 2, 9),
        instruction(AND, 0, 0, 7),
        instruction(EQUAL, 1, 0, 3),
        instruction(RETURN, 0, 0, libc::SECCOMP_RET_ALLOW),
        instruction(RETURN, 0, 0, libc::SECCOMP_RET_USER_NOTIF),
    ];
    let notify = 3 + tests.len() + clock.len() - 1;
    let to_notify = |at: usize| u8::try_from(notify - at - 1).expect("the filter holds fewer than 256 tests");
    // `seccomp_data` holds the number of the call at 0, and its architecture at 4.
    let mut filter = vec![
        instruction(LOAD, 0, 0, 4),
        instruction(EQUAL, 0, to_notify(1), arch),
        instruction(LOAD, 0, 0, 0),
    ];
    for (index, &(code, value)) in tests.iter().enumerate() {
        filter.push(instruction(code, to_notify(3 + index), 0, value));
    }
    filter.extend(clock);
    Some(filter)
}

/// Whether the kernel lets a call go on after its notification (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`, Linux 5.5). A
/// response for no call fails with `ENOENT` where it does, and with `EINVAL` before.
fn continues(listener: &OwnedFd) -> bool {
    let response = libc::seccomp_notif_resp {
        id: 0,
        val: 0,
        error: 0,
        flags: CONTINUE,
    };
    // SAFETY: the call reads one response.
    #[expect(unsafe_code, reason = "a foreign call")]
    let sent = unsafe {
        libc::ioctl(
            listener.as_raw_fd(),
            libc::SECCOMP_IOCTL_NOTIF_SEND,
            &raw const response,
        )
    };
    sent != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT)
}

/// A descriptor of the process `pid`, which becomes readable when the process ends (Linux 5.3).
fn pidfd(pid: libc::pid_t) -> Option<OwnedFd> {
    // SAFETY: the call takes plain values, and gives a new descriptor.
    #[expect(unsafe_code, reason = "a foreign call")]
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let fd = RawFd::try_from(fd).ok().filter(|&fd| fd >= 0)?;
    // SAFETY: the descriptor is new, and has one owner here.
    #[expect(unsafe_code, reason = "a descriptor from a foreign call")]
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// A descriptor that becomes readable when a child of this process, or a start that it seized, ends or stops: it holds
/// each `SIGCHLD`, which stays blocked. The program was forked first, so its exec keeps the mask of subrosa.
fn children() -> Option<OwnedFd> {
    // SAFETY: a zeroed set is valid, and each call takes the set, which lives across it.
    #[expect(unsafe_code, reason = "foreign calls")]
    unsafe {
        let mut set: libc::sigset_t = zeroed();
        libc::sigemptyset(&raw mut set);
        libc::sigaddset(&raw mut set, libc::SIGCHLD);
        let fd = libc::signalfd(-1, &raw const set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
        if fd < 0 {
            return None;
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, ptr::null_mut());
        Some(OwnedFd::from_raw_fd(fd))
    }
}

/// Each line of `lines`, a list of path prefixes.
fn prefixes(lines: &[u8]) -> Vec<Vec<u8>> {
    (lines.split(|&byte| byte == b'\n').filter(|prefix| !prefix.is_empty()))
        .map(<[u8]>::to_vec)
        .collect()
}

/// Whether `path` starts with one of `prefixes`. One with a `/` at its end names its directory too.
fn under(prefixes: &[Vec<u8>], path: &[u8]) -> bool {
    (prefixes.iter()).any(|prefix| path.starts_with(prefix) || prefix.strip_suffix(b"/") == Some(path))
}

/// The prefixes of `SUBROSA_TRACE_SKIP`.
struct Skips {
    /// Those of the directories of the run, which come before the empty line.
    own: Vec<Vec<u8>>,
    all: Vec<Vec<u8>>,
}

impl Skips {
    fn read(skip: &OsStr) -> Self {
        let skip = skip.as_bytes();
        let own = skip.windows(2).position(|pair| pair == b"\n\n").unwrap_or(0);
        Self {
            own: prefixes(&skip[..own]),
            all: prefixes(skip),
        }
    }

    /// `path`, the absolute path of a call that follows a link at its end with `follow`, as the trace names it: a path
    /// that leaves each prefix through a link or `..` below a directory of the run takes that form.
    fn form(&self, path: Vec<u8>, follow: bool) -> Vec<u8> {
        let form = crate::sys::fs::led(
            Path::new(OsStr::from_bytes(&path)),
            follow || path.ends_with(b"/"),
            |path| under(&self.own, path.as_os_str().as_bytes()),
            |path| under(&self.all, path.as_os_str().as_bytes()),
        );
        form.map_or(path, |form| form.into_os_string().into_vec())
    }
}

/// The record of the program: each event once, and whether a call went by whose effect subrosa could not
/// read.
struct Record {
    file: BufWriter<File>,
    /// The bytes of the record that the server wrote: its header and each frame. The header holds it at the end.
    length: usize,
    seen: FastSet<Vec<u8>>,
    skips: Skips,
    /// The prefixes of `SUBROSA_TRACE_SOURCE`: the package of a run of a build script in the store.
    sources: Vec<Vec<u8>>,
    gap: bool,
    /// Whether an image of the subtree read the realtime clock, or can read it with no call that the filter sees.
    clock: bool,
    /// Whether an image made a metadata call that no lookup of a path repeats ([`sampled`]).
    unverified: bool,
    /// Whether the image wrote a path. The listener sees only the entry of a call, so it samples no directory.
    unsampled: bool,
    /// Whether an image requested system entropy that the stream did not give, or can get it with no call that the
    /// filter sees.
    entropy: bool,
    /// The stream of the entropy of a test run, which each process of the subtree takes in the order of its calls. None
    /// for each other run.
    stream: Option<rscrypto::Blake3XofReader>,
    /// The last keys that a run of a build gave to the hash maps of std (`tracer/src/entropy.rs`): the hash of its
    /// package and its token, and the number of the request.
    keys: [u64; 2],
    /// Each thread that the server seized at its call `execve` and did not let go yet: the exec stops before its image
    /// runs. A thread whose exec failed stays until its next stop.
    seized: FastSet<libc::pid_t>,
}

impl Record {
    /// Answers each call of the filter and each stop of a seized start until the program ends. Gives its status, and
    /// whether a process remains that the server waits for.
    fn serve(&mut self, started: &Started) -> (libc::c_int, bool) {
        let mut fds = [&started.process, &started.listener, &started.children].map(|fd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        loop {
            // SAFETY: `fds` holds three valid entries.
            #[expect(unsafe_code, reason = "a foreign call")]
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 3, -1) };
            // Only a signal fails a wait for three valid descriptors on the stack.
            if ready < 0 {
                continue;
            }
            if fds[1].revents & libc::POLLIN != 0 {
                self.answer(&started.listener);
            }
            if (fds[0].revents != 0 || fds[2].revents != 0)
                && let (Some(status), live) = self.reap(started)
            {
                return (status, live);
            }
        }
    }

    /// Answers calls from processes left by the program, and the stops of their starts. Ends the record when the last
    /// process ends, and the server reaps it, and the listener hangs up (Linux 5.10).
    fn serve_rest(&mut self, started: &Started) {
        let mut fds = [&started.listener, &started.children].map(|fd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        loop {
            // SAFETY: `fds` holds two valid entries.
            #[expect(unsafe_code, reason = "a foreign call")]
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            // Only a signal fails a wait for two valid descriptors on the stack.
            if ready < 0 {
                continue;
            }
            if fds[0].revents & libc::POLLIN != 0 {
                self.answer(&started.listener);
            } else if fds[0].revents & libc::POLLHUP != 0 {
                self.end();
                return;
            }
            if fds[1].revents & libc::POLLIN != 0 {
                self.reap(started);
            }
        }
    }

    /// Takes each change of a child or of a seized start, with no wait: it lets each stop go on, prepares the image of
    /// each exec stop, and reaps each process that ended. Each process that the program leaves becomes a child of the
    /// server, and a reaped process gives up the filter, so the listener hangs up after the last one. Gives the status
    /// of the program `started` when it ended in this pass, and whether a process remains that the server waits for.
    /// Each pass takes the changes that the subtree made up to its end.
    fn reap(&mut self, started: &Started) -> (Option<libc::c_int>, bool) {
        let mut signals = [0u8; 8 * size_of::<libc::signalfd_siginfo>()];
        // The descriptor only wakes the server: each change waits in the kernel until the server takes it, so the count
        // that the call gives counts for nothing.
        // SAFETY: the buffer holds 8 entries of the signal descriptor, which does not wait.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            libc::read(started.children.as_raw_fd(), signals.as_mut_ptr().cast(), signals.len());
        }
        let mut ended = None;
        loop {
            let mut status = 0;
            // SAFETY: `status` is one valid integer.
            #[expect(unsafe_code, reason = "a foreign call")]
            let pid = unsafe { libc::waitpid(-1, &raw mut status, libc::WNOHANG | libc::__WALL) };
            // WNOHANG never sleeps, so the call fails with no EINTR: only with no child or seized start.
            match pid {
                0 => return (ended, true),
                ..0 => return (ended, false),
                _ if libc::WIFSTOPPED(status) => self.stopped(pid, status),
                _ => {
                    self.seized.remove(&pid);
                    if pid == started.child {
                        ended = Some(status);
                    }
                }
            }
        }
    }

    /// Seizes the thread `pid` at its call `execve`, so its exec stops before the image runs. A thread that the server
    /// seized for an exec that failed stays seized. A host that refuses ptrace, or another tracer of the thread, leaves
    /// the vDSO and `AT_RANDOM` of the image unseen.
    fn seize(&mut self, pid: libc::pid_t) {
        // SAFETY: the call takes plain values.
        #[expect(unsafe_code, reason = "a foreign call")]
        let seized = unsafe {
            let options = ptr::without_provenance_mut::<libc::c_void>(libc::PTRACE_O_TRACEEXEC as usize);
            libc::ptrace(libc::PTRACE_SEIZE, pid, ptr::null_mut::<libc::c_void>(), options)
        } == 0;
        let error = io::Error::last_os_error().raw_os_error();
        if seized {
            self.seized.insert(pid);
        } else if error != Some(libc::ESRCH) && !self.seized.contains(&pid) {
            (self.clock, self.entropy) = (true, true);
        }
    }

    /// Lets the seized start `pid` go on from the stop of `status`, and lets it go. At the end of its exec, the server
    /// prepares its image first ([`Self::prepare`]). Each other stop comes after an exec that failed: a signal, which
    /// goes on to the start, or a stop of its group, which stays. The server seizes the start again at its next exec.
    fn stopped(&mut self, pid: libc::pid_t, status: libc::c_int) {
        let exec = status >> 8 == libc::SIGTRAP | libc::PTRACE_EVENT_EXEC << 8;
        if exec {
            // A thread that is not the leader takes the ID of the leader at its exec. The stop gives its former ID.
            let mut former: libc::c_ulong = 0;
            // SAFETY: the call writes one `unsigned long`.
            #[expect(unsafe_code, reason = "a foreign call")]
            unsafe {
                libc::ptrace(
                    libc::PTRACE_GETEVENTMSG,
                    pid,
                    ptr::null_mut::<libc::c_void>(),
                    &raw mut former,
                );
            }
            if let Ok(former) = libc::pid_t::try_from(former) {
                self.seized.remove(&former);
            }
            if !self.prepare(pid) {
                (self.clock, self.entropy) = (true, true);
            }
        }
        self.seized.remove(&pid);
        // A stop of an event (bits 16 and up) holds no signal for the start.
        let signal = if exec || status >> 16 != 0 {
            0
        } else {
            libc::WSTOPSIG(status)
        };
        // SAFETY: the call takes plain values.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            let signal = ptr::without_provenance_mut::<libc::c_void>(usize::try_from(signal).unwrap_or(0));
            libc::ptrace(libc::PTRACE_DETACH, pid, ptr::null_mut::<libc::c_void>(), signal);
        }
    }

    /// Prepares the image that the exec of the stopped start `pid` started, before its first instruction. Its auxiliary
    /// vector names no vDSO (`AT_SYSINFO_EHDR` becomes `AT_IGNORE`), so its C library or Go reads each clock through a
    /// call that the filter sees. A test run gives the 16 bytes of `AT_RANDOM` from its stream. `false` when the image
    /// keeps either one unseen.
    fn prepare(&mut self, pid: libc::pid_t) -> bool {
        let Some(entries) = stack(pid).and_then(|stack| vector(pid, stack)) else {
            return false;
        };
        entries.into_iter().all(|(at, kind, value)| match kind {
            libc::AT_SYSINFO_EHDR => poke(pid, at, &libc::AT_IGNORE.to_ne_bytes()) == 8,
            libc::AT_RANDOM => self.stream.as_mut().is_none_or(|stream| {
                let mut bytes = [0; 16];
                rscrypto::Xof::squeeze(stream, &mut bytes);
                poke(pid, value, &bytes) == 16
            }),
            _ => true,
        })
    }

    /// Takes the next call of `listener`, records it, and lets it go on.
    fn answer(&mut self, listener: &OwnedFd) {
        // SAFETY: a zeroed notification is valid, and the kernel wants it zeroed.
        #[expect(unsafe_code, reason = "a plain struct for a foreign call")]
        let mut notification: libc::seccomp_notif = unsafe { zeroed() };
        // SAFETY: the call writes one notification.
        #[expect(unsafe_code, reason = "a foreign call")]
        if unsafe {
            libc::ioctl(
                listener.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_RECV,
                &raw mut notification,
            )
        } != 0
        {
            // The process of the call ended first, or a signal came.
            return;
        }
        let events = events(&notification, &self.skips);
        // The lookup of a metadata call comes before the answer, so the call of the image comes after it.
        let reply = sampled(&notification, &self.skips);
        // A path that subrosa read from the memory of the process counts only while its call still waits.
        // SAFETY: the call reads one identity.
        #[expect(unsafe_code, reason = "a foreign call")]
        let valid = unsafe {
            libc::ioctl(
                listener.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_ID_VALID,
                &raw const notification.id,
            )
        } == 0;
        let (call, pid) = (kind(&notification.data), libc::pid_t::try_from(notification.pid));
        match (valid, call, pid) {
            (true, Some(Kind::Start(_)), Ok(pid)) => self.seize(pid),
            (true, Some(Kind::Clock), _) => self.clock = true,
            _ => {}
        }
        let response = (valid.then(|| self.random(&notification)).flatten()).unwrap_or(libc::seccomp_notif_resp {
            id: notification.id,
            val: 0,
            error: 0,
            flags: CONTINUE,
        });
        // SAFETY: the call reads one response. A process that ended takes none.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            libc::ioctl(
                listener.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_SEND,
                &raw const response,
            );
        }
        match (valid, events) {
            (false, _) => {}
            (true, Some(events)) => events.into_iter().for_each(|(head, path)| self.event(&head, &path)),
            (true, None) => self.gap = true,
        }
        match (valid, reply) {
            (true, Sampled::Reply(event)) => self.once(event),
            (true, Sampled::Unverified) => self.unverified = true,
            _ => {}
        }
    }

    /// Writes the event of `path`, unless the path starts with a prefix of `SUBROSA_TRACE_SKIP`. The event starts with
    /// `head`: its tag, a reply ([`reply`]), or the state of a file ([`updated`]). The reader counts the writes of a path,
    /// so only each other event is once in the record. A write below the package of the run is in the record all the same:
    /// it starts with a prefix of `SUBROSA_TRACE_SOURCE`.
    fn event(&mut self, head: &[u8], path: &[u8]) {
        let tag = head[0];
        // An open of a random device of the kernel, or of the UUID that it draws for each read, requests entropy, as
        // the tracer takes it.
        if matches!(tag, b'R' | b'W')
            && matches!(path, b"/dev/random" | b"/dev/urandom" | b"/proc/sys/kernel/random/uuid")
        {
            self.entropy = true;
        }
        let writes = matches!(tag, b'W' | b'y');
        if tag != b'N' && under(&self.skips.all, path) && !(writes && under(&self.sources, path)) {
            return;
        }
        self.unsampled |= writes;
        let event = [head, path, b"\0"].concat();
        match writes {
            true => self.write(&event),
            false => self.once(event),
        }
    }

    /// Writes `event`, unless the record holds it.
    fn once(&mut self, event: Vec<u8>) {
        if !self.seen.contains(&event) {
            self.write(&event);
            self.seen.insert(event);
        }
    }

    /// Writes the frame of `event`. An event past the bound of a record, or a write that fails, is a gap.
    fn write(&mut self, event: &[u8]) {
        let frame = trace::frame(event).filter(|frame| self.length + frame.len() <= trace::BOUND);
        match frame.map(|frame| (self.file.write_all(&frame), frame.len())) {
            Some((Ok(()), len)) => self.length += len,
            _ => self.gap = true,
        }
    }

    /// Ends the record, unless a call went by whose effect subrosa could not read, and writes its length into its
    /// header.
    fn end(&mut self) {
        if !self.gap {
            self.write(b"Z");
        }
        let flag = |set: bool, flag: u32| if set { flag } else { 0 };
        let flags = flag(self.unverified, trace::UNVERIFIED)
            | flag(self.unsampled, trace::UNSAMPLED)
            | flag(self.gap, trace::GAP)
            | flag(self.clock, trace::CLOCK)
            | flag(self.entropy, trace::ENTROPY)
            | trace::PLACE;
        let header = trace::header(self.length, flags, (0, 0));
        let written = self
            .file
            .flush()
            .and_then(|()| self.file.get_ref().write_all_at(&header, 0));
        // A record whose header does not hold its length reads as one with no end, so the run keeps no result.
        written.unwrap_or_default();
    }

    /// The answer of a test run to the call `getrandom` of `notification`: the next bytes of
    /// its stream, at most [`SERVED`], in the buffer of the call, and their count, as the kernel answers. A call takes a
    /// short count, as `getrandom` gives one. A buffer that takes no byte gets `EFAULT`, as from the kernel. A run of a
    /// build answers the request of std for the keys of its hash maps. `None` lets the call go on: another call, no
    /// stream, or flags that the kernel refuses.
    fn random(&mut self, notification: &libc::seccomp_notif) -> Option<libc::seccomp_notif_resp> {
        let data = &notification.data;
        let both = libc::GRND_RANDOM | libc::GRND_INSECURE;
        // The kernel takes the flags from the low 32 bits of their register.
        let flags = u32::try_from(data.args[2] & 0xFFFF_FFFF).ok()?;
        if ARCH != Some(data.arch)
            || libc::c_long::from(data.nr) != libc::SYS_getrandom
            || flags & !(both | libc::GRND_NONBLOCK) != 0
            || flags & both == both
        {
            return None;
        }
        let pid = libc::pid_t::try_from(notification.pid).ok()?;
        let mut bytes = vec![0; usize::try_from(data.args[1]).ok()?.min(SERVED)];
        match &mut self.stream {
            Some(stream) => rscrypto::Xof::squeeze(stream, &mut bytes),
            None if flags == libc::GRND_INSECURE && bytes.len() == 16 => {
                self.keys[1] += 1;
                for (bytes, key) in bytes.as_chunks_mut().0.iter_mut().zip(self.keys) {
                    *bytes = key.to_ne_bytes();
                }
            }
            None => return None,
        }
        // The process waits in its call, which takes no other answer.
        let written = poke(pid, data.args[0], &bytes);
        let (val, error) = match written {
            0.. => (i64::try_from(written).ok()?, 0),
            _ if bytes.is_empty() => (0, 0),
            _ => (0, -libc::EFAULT),
        };
        // As the tracer, which names the variable of the key once the image took bytes of the stream. At the start of a
        // static program, `malloc` of glibc takes 8 bytes with this flag for a check of its own, and no test sees them.
        if val > 0 && (val, flags) != (8, libc::GRND_NONBLOCK) {
            self.once(b"ESUBROSA_TRACE_ENTROPY\0".to_vec());
        }
        Some(libc::seccomp_notif_resp {
            id: notification.id,
            val,
            error,
            flags: 0,
        })
    }
}

/// The most bytes of entropy that the supervisor gives one call: a bound of its buffer.
const SERVED: usize = 1 << 20;

/// The stream of the entropy of the image `token` of a test run, under the key `key` (`SUBROSA_TRACE_ENTROPY`), as the
/// tracer gives it (`tracer/src/entropy.rs`): the BLAKE3 keyed XOF of the token. None for another key or a token with
/// more than digits and dots.
fn stream(key: &OsStr, token: &OsStr) -> Option<rscrypto::Blake3XofReader> {
    let (key, token) = (key.to_str().filter(|key| key.len() == 64)?, token.as_bytes());
    let key = crate::digest::unhex(key)?;
    (!token.is_empty() && token.iter().all(|&byte| byte.is_ascii_digit() || byte == b'.'))
        .then(|| rscrypto::Blake3::keyed_xof(&key, token))
}

/// The kind of the call of `data`, or `None` for a call of another architecture, whose arguments subrosa does not read.
fn kind(data: &libc::seccomp_data) -> Option<Kind> {
    let number = libc::c_long::from(data.nr);
    let call = (CALLS.iter().chain(LEGACY)).find(|(call, _)| *call == number);
    match call {
        _ if ARCH != Some(data.arch) => None,
        _ if number == libc::SYS_clock_gettime => Some(Kind::Clock),
        call => call.map(|&(_, kind)| kind),
    }
}

/// The events of the call of `notification`, each with its start (a tag or a [`reply`]) and its absolute path, in the
/// form of `skips`: `None` when subrosa cannot read what the call does.
fn events(notification: &libc::seccomp_notif, skips: &Skips) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    let data = &notification.data;
    let pid = libc::pid_t::try_from(notification.pid).ok()?;
    let kind = kind(data)?;
    let arg = |index: usize| data.args[index];
    let mut events = Vec::new();
    match kind {
        Kind::Open(tag) => {
            let file = link(&format!("/proc/{pid}/fd/{}", descriptor(arg(0))))?;
            events.extend(file.filter(|name| entry(name)).map(|path| (vec![tag], path)));
        }
        Kind::Connect => events.push((vec![b'N'], socket(pid, arg(1), arg(2))?)),
        Kind::Socket => events.push((vec![b'N'], b"socket".to_vec())),
        Kind::Metadata | Kind::Random | Kind::Clock => {}
        Kind::Paths(paths) | Kind::Start(paths) => {
            for &(dir, at, effect) in paths {
                let Some(name) = string(pid, arg(at))? else { continue };
                let Some(path) = absolute(pid, dir.map(|dir| descriptor(arg(dir))), name)? else {
                    continue;
                };
                let flags = match effect {
                    Effect::Open(flags) => arg(flags),
                    Effect::OpenHow(how) => long(pid, arg(how))?,
                    _ => 0,
                };
                let follow = match effect {
                    Effect::Open(_) | Effect::OpenHow(_) => follows(flags),
                    Effect::Access(_, flags) => flags.is_none_or(|flags| arg(flags) & NOFOLLOW == 0),
                    Effect::Enter | Effect::Read => true,
                    Effect::Write(follow) => follow,
                    Effect::LookLink | Effect::Link | Effect::NewLink => false,
                };
                let path = skips.form(path, follow);
                // The filter gives the server no reply, so the server makes each lookup itself, as [`sampled`] does.
                let tag = match effect {
                    Effect::Open(_) | Effect::OpenHow(_) => open_tag(&path, flags),
                    Effect::Enter => look(&path, true),
                    Effect::LookLink => {
                        events.push((reply(&path, Call::Link)?, path.clone()));
                        look(&path, false)
                    }
                    Effect::Access(mode, _) => {
                        // The kernel takes a mode of 0 to 7. A call with other bits fails before it looks for the path, so
                        // its event only adds a key.
                        let mode = u8::try_from(arg(mode) & 7).map_or(0, i32::from);
                        let tag = refused(&path, mode, follow).unwrap_or_else(|| look(&path, follow));
                        for (right, call) in RIGHTS {
                            if tag == b'S' && follow && mode & right != 0 {
                                events.push((reply(&path, call)?, path.clone()));
                            }
                        }
                        tag
                    }
                    Effect::Read => {
                        events.push((reply(&path, Call::Executable)?, path.clone()));
                        b'R'
                    }
                    Effect::Link => b'K',
                    Effect::Write(_) => b'W',
                    Effect::NewLink => b'y',
                };
                if leads(tag, &path) {
                    events.push((reply(&path, Call::Real)?, path.clone()));
                }
                events.extend(updated(&path, flags).map(|head| (head, path.clone())));
                events.push((vec![tag], path));
            }
        }
    }
    Some(events)
}

/// `AT_SYMLINK_NOFOLLOW`.
const NOFOLLOW: u64 = 0x100;
/// `AT_EMPTY_PATH`: a call with an empty name takes the file of its descriptor.
const EMPTY: u64 = 0x1000;

/// What a metadata call gives the record.
enum Sampled {
    /// The event of a metadata frame, with the reply of the lookup that the server made.
    Reply(Vec<u8>),
    /// No input. The call is no metadata call, or it names no file, an object with no name, or a path that the trace
    /// leaves out.
    Nothing,
    /// No lookup of a path repeats the call, or the server cannot read its name.
    Unverified,
}

/// What the call of `notification` gives the record when it is a metadata call. The filter gives the server no reply
/// of a call, so the server makes the lookup of the call itself, before the call goes on. Its frame holds that reply
/// with the tag `m`, as the frame of an image that the tracer enters does. When the path changes before the call of
/// the image, the check after the run finds another state, and the run keeps no result.
///
/// The lookups are those of the tracer (`metadata`, `descriptor_metadata` and `attribute` in `tracer/src/unix.rs`). A
/// call of a path with no flag is `stat`, and one with `AT_SYMLINK_NOFOLLOW` is `lstat`. `statx` has both lookups only
/// with the mask of the trace. `fstat`, and an empty name with `AT_EMPTY_PATH`, take the name that the file of the
/// descriptor has now. Each path takes its form of `skips`.
fn sampled(notification: &libc::seccomp_notif, skips: &Skips) -> Sampled {
    let data = &notification.data;
    if !matches!(kind(data), Some(Kind::Metadata)) {
        return Sampled::Nothing;
    }
    let Ok(pid) = libc::pid_t::try_from(notification.pid) else {
        return Sampled::Unverified;
    };
    let arg = |index: usize| data.args[index];
    // The kernel takes the flags and the mask from the low half of their registers.
    let low = |index: usize| arg(index) & 0xFFFF_FFFF;
    // The lookup of the trace that repeats a call which follows the last link, and one which does not. `statx` has them
    // only with the mask of the trace.
    const STAT: Option<[Call; 2]> = Some([Call::Stat, Call::Lstat]);
    const ATTRIBUTE: Option<[Call; 2]> = Some([Call::Attribute, Call::LinkAttribute]);
    let number = libc::c_long::from(data.nr);
    // The directory of the call, the address of its name, its flags, and its lookups.
    let (dir, name, flags, lookups) = match number {
        libc::SYS_fstat => (Some(descriptor(arg(0))), None, EMPTY, STAT),
        libc::SYS_newfstatat => (Some(descriptor(arg(0))), Some(arg(1)), low(3), STAT),
        libc::SYS_statx => {
            let lookups = (low(3) == 0xfff).then_some([Call::Statx, Call::Lstatx]);
            (Some(descriptor(arg(0))), Some(arg(1)), low(2), lookups)
        }
        libc::SYS_fgetxattr | libc::SYS_flistxattr => (Some(descriptor(arg(0))), None, EMPTY, ATTRIBUTE),
        libc::SYS_lgetxattr | libc::SYS_llistxattr => (None, Some(arg(0)), NOFOLLOW, ATTRIBUTE),
        libc::SYS_getxattr | libc::SYS_listxattr => (None, Some(arg(0)), 0, ATTRIBUTE),
        #[cfg(target_arch = "x86_64")]
        libc::SYS_lstat => (None, Some(arg(0)), NOFOLLOW, STAT),
        // `stat` of x86_64, which takes a path with no directory, as its `lstat` does.
        _ => (None, Some(arg(0)), 0, STAT),
    };
    let lookup = |follow: bool| lookups.map(|[followed, link]| if follow { followed } else { link });
    let text = match name {
        // A null name with no `AT_EMPTY_PATH` names no file: the kernel refuses the call before a lookup.
        Some(0) if flags & EMPTY == 0 => return Sampled::Nothing,
        None | Some(0) => Vec::new(),
        Some(address) => match string(pid, address) {
            Some(Some(text)) => text,
            _ => return Sampled::Unverified,
        },
    };
    let (call, path) = if text.is_empty() {
        // The call takes the file of its descriptor, which the trace knows by the name that the file has now.
        let Some(fd) = dir.filter(|&fd| fd >= 0 && flags & EMPTY != 0) else {
            return Sampled::Unverified;
        };
        match link(&format!("/proc/{pid}/fd/{fd}")) {
            Some(Some(name)) if entry(&name) => (lookup(true), name),
            // A pipe, a socket, an unlinked file, or no open file: no later run gets its reply again.
            Some(_) => return Sampled::Nothing,
            None => return Sampled::Unverified,
        }
    } else {
        let call = match flags {
            0 => lookup(true),
            NOFOLLOW => lookup(false),
            _ => None,
        };
        match absolute(pid, dir, text) {
            Some(Some(path)) => (call, skips.form(path, flags & NOFOLLOW == 0)),
            // The process ended, or it holds no such directory descriptor: the call gives no reply of a file.
            Some(None) => return Sampled::Nothing,
            None => return Sampled::Unverified,
        }
    };
    if under(&skips.all, &path) {
        return Sampled::Nothing;
    }
    // The name of an attribute follows the path of its file.
    let path = match number {
        libc::SYS_getxattr | libc::SYS_lgetxattr | libc::SYS_fgetxattr => match string(pid, arg(1)) {
            Some(Some(name)) if part(&name) => [&*path, b"/", &name].concat(),
            _ => return Sampled::Unverified,
        },
        libc::SYS_listxattr | libc::SYS_llistxattr | libc::SYS_flistxattr => [&*path, b"/", NAMES].concat(),
        _ => path,
    };
    call.and_then(|call| reply(&path, call))
        .map_or(Sampled::Unverified, |head| {
            Sampled::Reply([&head, &*path, b"\0"].concat())
        })
}

/// The start of the frame of the reply that the lookup `call` of `path` gives the server now. `None` when the trace has
/// no such reply.
fn reply(path: &[u8], call: Call) -> Option<Vec<u8>> {
    crate::sys::fs::sample(Path::new(OsStr::from_bytes(path)), call, |value| {
        let len = u8::try_from(value.len()).expect("the trace bounds a native metadata result");
        [&[trace::Validation::Repeat as u8, call as u8, len], &*value].concat()
    })
}

/// Whether `path`, which gave `tag`, is a file that the program read, or a directory, with another real path. The program
/// names an entry of the directory, and asks for the fields of the open file, by the real path, so no other event shows a
/// link in `path`.
fn leads(tag: u8, path: &[u8]) -> bool {
    let path = Path::new(OsStr::from_bytes(path));
    (tag == b'R' || tag == b'S' && path.is_dir()) && crate::sys::fs::real(path).is_ok_and(|real| real != path)
}

/// Whether `name`, which `/proc` gives for an open file, is that of an entry. A pipe or a socket has the name of its
/// kind. The kernel adds ` (deleted)` to the last path of a file with no entry, and no lookup finds that text (`named` in
/// `tracer/src/unix.rs`).
fn entry(name: &[u8]) -> bool {
    name.starts_with(b"/") && !(name.ends_with(b" (deleted)") && !Path::new(OsStr::from_bytes(name)).exists())
}

/// Whether an open with `flags` follows a link at the end of its path. An open that must make the file follows none.
fn follows(flags: u64) -> bool {
    let set = |flag: i32| u32::try_from(flag).is_ok_and(|flag| flags & u64::from(flag) != 0);
    !set(libc::O_NOFOLLOW) && !(set(libc::O_CREAT) && set(libc::O_EXCL))
}

/// The tag of an open of `path` with `flags`: a write, or else the class of a refusal of the rights ([`refused`]), or
/// else the kind of a directory that it opens, or else a read. An open with `O_PATH` asks for no right of the path.
fn open_tag(path: &[u8], flags: u64) -> u8 {
    let flags = i32::from_ne_bytes(u32::try_from(flags & 0xFFFF_FFFF).unwrap_or(0).to_ne_bytes());
    let writes = flags & libc::O_ACCMODE != libc::O_RDONLY || flags & (libc::O_CREAT | libc::O_TRUNC) != 0;
    let mode = if flags & libc::O_PATH != 0 {
        libc::F_OK
    } else {
        libc::R_OK
    };
    match () {
        () if writes => b'W',
        () => match refused(path, mode, flags & libc::O_NOFOLLOW == 0) {
            Some(tag) => tag,
            None if flags & libc::O_DIRECTORY != 0 => look(path, true),
            None => b'R',
        },
    }
}

/// The start of the event `u` for an open of `path` with `flags`: the open can read a file and change it. The event holds
/// the state of the file before the call. `None` for each other open, and when no file is there.
fn updated(path: &[u8], flags: u64) -> Option<Vec<u8>> {
    let flags = i32::from_ne_bytes(u32::try_from(flags & 0xFFFF_FFFF).ok()?.to_ne_bytes());
    let new = libc::O_CREAT | libc::O_EXCL;
    if flags & libc::O_ACCMODE != libc::O_RDWR || flags & libc::O_TRUNC != 0 || flags & new == new {
        return None;
    }
    let at = crate::sys::fs::changes_from();
    let file = crate::sys::fs::metadata(Path::new(OsStr::from_bytes(path))).ok()?;
    let (_, index, size, _, changed, _) = file.tuple;
    let state = [
        index.to_le_bytes(),
        size.to_le_bytes(),
        changed.to_le_bytes(),
        at.to_le_bytes(),
    ];
    (file.kind == crate::sys::fs::EntryKind::File).then(|| [&b"u"[..], state.as_flattened()].concat())
}

/// The class of a refusal of the rights of the host to `path` for `mode` (`faccessat`), as the tracer gives it:
/// `U` for a path that exists and whose own rights refuse the process, and `D` for a path below a parent
/// with no search right. `None` when the rights give `mode`, or the check fails for another reason. The server runs as
/// the user of the program, and checks before the call of the program, so its own check gives the answer of the call.
fn refused(path: &[u8], mode: i32, follow: bool) -> Option<u8> {
    let path = CString::new(path).ok()?;
    let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    #[expect(unsafe_code, reason = "a foreign call")]
    // SAFETY: the path ends with a NUL byte, and the call keeps no pointer.
    let check = |mode| unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), mode, flags) } == 0;
    if check(mode) {
        return None;
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::EACCES | libc::EPERM) if check(libc::F_OK) => Some(b'U'),
        Some(libc::EACCES | libc::EPERM) => Some(b'D'),
        _ => None,
    }
}

/// `S` when `path` exists, `A` when it does not, and `D` when the process may not reach it, as the call that looks for
/// it finds it before it goes on. A link at the end counts as its target when `follow` holds.
fn look(path: &[u8], follow: bool) -> u8 {
    let path = Path::new(OsStr::from_bytes(path));
    let found = if follow {
        path.metadata()
    } else {
        path.symlink_metadata()
    };
    match found.map_err(|error| error.raw_os_error()) {
        Ok(_) => b'S',
        Err(Some(libc::ENOENT | libc::ENOTDIR | libc::ENAMETOOLONG | libc::ELOOP)) => b'A',
        Err(Some(libc::EACCES | libc::EPERM)) => b'D',
        Err(_) => b'S',
    }
}

/// The descriptor in the argument `arg`: an `int`, in the low half of its register.
fn descriptor(arg: u64) -> i32 {
    i32::from_ne_bytes(u32::try_from(arg & 0xFFFF_FFFF).unwrap_or(0).to_ne_bytes())
}

/// The bytes of `into` at `address` in the memory of the process `pid`: how many it read, or none when the memory is
/// not there. `Err` when subrosa may not read the process.
fn peek(pid: libc::pid_t, address: u64, into: &mut [u8]) -> Result<usize, ()> {
    let local = libc::iovec {
        iov_base: into.as_mut_ptr().cast(),
        iov_len: into.len(),
    };
    let remote = libc::iovec {
        iov_base: ptr::without_provenance_mut(usize::try_from(address).unwrap_or(0)),
        iov_len: into.len(),
    };
    // SAFETY: each vector names `into.len()` bytes: a buffer of subrosa, and memory of the process that the kernel checks.
    #[expect(unsafe_code, reason = "a foreign call")]
    let read = unsafe { libc::process_vm_readv(pid, &raw const local, 1, &raw const remote, 1, 0) };
    match usize::try_from(read) {
        Ok(read) => Ok(read),
        // A bad address fails the call itself, and a process that ended takes no answer.
        Err(_)
            if matches!(
                io::Error::last_os_error().raw_os_error(),
                Some(libc::EFAULT | libc::ESRCH)
            ) =>
        {
            Ok(0)
        }
        Err(_) => Err(()),
    }
}

/// Writes `bytes` at `address` in the memory of the process `pid`, and gives how many it wrote, or -1 when it wrote none,
/// as `process_vm_writev` gives it.
fn poke(pid: libc::pid_t, address: u64, bytes: &[u8]) -> isize {
    let local = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    let remote = libc::iovec {
        iov_base: ptr::without_provenance_mut(usize::try_from(address).unwrap_or(0)),
        iov_len: bytes.len(),
    };
    // SAFETY: each vector names `bytes.len()` bytes: a buffer of subrosa, which the call only reads, and memory of the
    // process that the kernel checks.
    #[expect(unsafe_code, reason = "a foreign call")]
    unsafe {
        libc::process_vm_writev(pid, &raw const local, 1, &raw const remote, 1, 0)
    }
}

/// The string at `address` in the memory of the process `pid`, without its NUL byte. `Some(None)` when there is none:
/// the call fails then. `None` when subrosa may not read the process.
fn string(pid: libc::pid_t, address: u64) -> Option<Option<Vec<u8>>> {
    let mut text = Vec::new();
    let mut at = address;
    let mut page = [0u8; 4096];
    while text.len() < 4096 {
        // Each read stays in one page, so a string at the end of its mapping reads. A name of 4096 bytes or more fails
        // with ENAMETOOLONG, so no read goes past that.
        let len = (4096 - usize::try_from(at % 4096).unwrap_or(0)).min(4096 - text.len());
        let read = peek(pid, at, &mut page[..len]).ok()?;
        if read == 0 {
            return Some(None);
        }
        if let Some(end) = page[..read].iter().position(|&byte| byte == 0) {
            text.extend_from_slice(&page[..end]);
            return Some(Some(text));
        }
        text.extend_from_slice(&page[..read]);
        at += read as u64;
    }
    Some(None)
}

/// The 8 bytes at `address` in the memory of the process `pid`: the flags of a `struct open_how`.
fn long(pid: libc::pid_t, address: u64) -> Option<u64> {
    let mut bytes = [0u8; 8];
    (peek(pid, address, &mut bytes).ok()? == 8).then(|| u64::from_ne_bytes(bytes))
}

/// The target of the link `link` in `/proc`: `Some(None)` when the process ended, and `None` when subrosa may not read it.
fn link(link: &str) -> Option<Option<Vec<u8>>> {
    match std::fs::read_link(link) {
        Ok(target) => Some(Some(target.into_os_string().into_vec())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

/// The path that `name` names for the process `pid`: absolute, or relative to its directory descriptor `dir`, or to its
/// working directory. `Some(None)` for an empty name, which names the descriptor itself, and for a process that ended.
fn absolute(pid: libc::pid_t, dir: Option<i32>, name: Vec<u8>) -> Option<Option<Vec<u8>>> {
    if name.is_empty() || name.starts_with(b"/") {
        return Some((!name.is_empty()).then_some(name));
    }
    let base = match dir {
        Some(dir) if dir != libc::AT_FDCWD => link(&format!("/proc/{pid}/fd/{dir}"))?,
        _ => link(&format!("/proc/{pid}/cwd"))?,
    };
    Some(base.map(|base| [base.as_slice(), b"/", &name].concat()))
}

/// The address at `address`, of `len` bytes in process `pid`, as `sr why rebuild` displays it. Gives a Unix socket
/// path or `inet`.
fn socket(pid: libc::pid_t, address: u64, len: u64) -> Option<Vec<u8>> {
    let mut bytes = [0u8; 110];
    let len = usize::try_from(len).map_or(bytes.len(), |len| len.min(bytes.len()));
    let read = peek(pid, address, &mut bytes[..len]).ok()?;
    let bytes = &bytes[..read];
    match bytes.get(..2).map(|family| u16::from_ne_bytes([family[0], family[1]])) {
        Some(family) if i32::from(family) == libc::AF_UNIX => {
            let path = &bytes[2..];
            Some(path[..path.iter().position(|&byte| byte == 0).unwrap_or(path.len())].to_vec())
        }
        _ => Some(b"inet".to_vec()),
    }
}

/// The stack pointer of the stopped start `pid`: at the end of an exec, the address of the argument count of its image.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn stack(pid: libc::pid_t) -> Option<u64> {
    // SAFETY: zeroed registers are valid.
    #[expect(unsafe_code, reason = "a plain struct for a foreign call")]
    let mut registers: libc::user_regs_struct = unsafe { zeroed() };
    let mut vector = libc::iovec {
        iov_base: (&raw mut registers).cast(),
        iov_len: size_of::<libc::user_regs_struct>(),
    };
    let set = ptr::without_provenance_mut::<libc::c_void>(usize::try_from(libc::NT_PRSTATUS).ok()?);
    // SAFETY: the vector names the registers, which the call writes.
    #[expect(unsafe_code, reason = "a foreign call")]
    let read = unsafe { libc::ptrace(libc::PTRACE_GETREGSET, pid, set, &raw mut vector) };
    #[cfg(target_arch = "x86_64")]
    let stack = registers.rsp;
    #[cfg(target_arch = "aarch64")]
    let stack = registers.sp;
    // An image of 32 bits gives fewer registers, and its vector has words of 4 bytes.
    (read == 0 && vector.iov_len == size_of::<libc::user_regs_struct>()).then_some(stack)
}

/// No architecture without [`ARCH`] runs the filter.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn stack(_: libc::pid_t) -> Option<u64> {
    None
}

/// The entries of the auxiliary vector of the image whose stack starts at `stack` in the process `pid`: the address of
/// each, its type, and its value. The stack holds the argument count, the pointers to the arguments, a null, the
/// pointers to the environment, a null, and then the vector: pairs of words that end with `AT_NULL`. `None` when they
/// do not read in the first [`STACK`] bytes.
fn vector(pid: libc::pid_t, stack: u64) -> Option<Vec<(u64, u64, u64)>> {
    let mut words: Vec<u64> = Vec::new();
    let mut word = |index: usize| -> Option<u64> {
        while words.len() <= index && words.len() < STACK / 8 {
            let mut page = [0; 4096];
            let read = peek(pid, address(stack, words.len())?, &mut page).ok()?;
            let (read, _) = page[..read].as_chunks::<8>();
            if read.is_empty() {
                return None;
            }
            words.extend(read.iter().map(|word| u64::from_ne_bytes(*word)));
        }
        words.get(index).copied()
    };
    let mut index = usize::try_from(word(0)?).ok()?.checked_add(2)?;
    while word(index)? != 0 {
        index += 1;
    }
    let mut entries = Vec::new();
    index += 1;
    while word(index)? != libc::AT_NULL {
        entries.push((address(stack, index)?, word(index)?, word(index + 1)?));
        index += 2;
    }
    Some(entries)
}

fn address(stack: u64, index: usize) -> Option<u64> {
    stack.checked_add(u64::try_from(index).ok()?.checked_mul(8)?)
}

/// Waits for the child `child`, and gives its status. Each signal handler of subrosa restarts the call (`SA_RESTART`), so it
/// fails with no EINTR.
fn wait(child: libc::pid_t) -> libc::c_int {
    let mut status = 0;
    // SAFETY: `status` is one valid integer.
    #[expect(unsafe_code, reason = "a foreign call")]
    unsafe {
        libc::waitpid(child, &raw mut status, 0)
    };
    status
}

/// The exit of subrosa with the status `status` of the program: its code, or the signal that ended it, which then ends subrosa.
fn exit(status: libc::c_int) -> ExitCode {
    if libc::WIFSIGNALED(status) {
        // The signal ends subrosa, as it ended the program.
        return super::end_by(libc::WTERMSIG(status));
    }
    ExitCode::from(u8::try_from(libc::WEXITSTATUS(status)).unwrap_or(u8::MAX))
}

/// Passes each signal that would end this process to the process of the descriptor `process` instead, so a signal for
/// the program reaches it. The descriptor names that process alone, so a signal after its end reaches no process that
/// takes its pid.
fn forward_signals(process: RawFd) {
    for signal in [
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGTERM,
        libc::SIGUSR1,
        libc::SIGUSR2,
        libc::SIGALRM,
    ] {
        let forward = move || {
            // SAFETY: the call takes plain values and a null pointer, and is safe in a signal handler.
            #[expect(unsafe_code, reason = "a foreign call in a signal handler")]
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    process,
                    signal,
                    ptr::null::<libc::siginfo_t>(),
                    0,
                );
            }
        };
        // SAFETY: the action makes only a call that is safe in a signal handler.
        #[expect(unsafe_code, reason = "a signal action is unsafe to register")]
        let registered = unsafe { signal_hook_registry::register(signal, forward) };
        registered.map(drop).unwrap_or_default();
    }
}
