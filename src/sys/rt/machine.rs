//! One user's machine admission. The service owns order. Clients retain native CPU and memory leases.

mod bank;
mod client;
pub(crate) mod coordinator;
mod custody;
mod delegation;
#[cfg(unix)]
#[path = "machine/unix.rs"]
mod host;
#[cfg(windows)]
#[path = "machine/windows.rs"]
mod host;
mod policy;
mod server;
#[cfg(test)]
mod tests;

pub(super) use bank::Credits;
pub(super) use client::{Client, Lease, Spares};
pub(super) use custody::Exclusive;
pub(super) use delegation::{Inherited, Scope};
#[cfg(windows)]
pub(crate) use host::helper_program;
#[cfg(target_os = "linux")]
pub(crate) use host::memory_root;
#[cfg(unix)]
pub(crate) use host::private_root;
#[cfg(target_os = "macos")]
pub use host::short_temporary;
#[cfg(target_os = "macos")]
pub(crate) use host::user_temporary;

use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    process::ExitCode,
    time::{Duration, Instant},
};

use crate::{
    format::admission::{self, Message, WIRE},
    sys::{fs, process},
};

/// Synchronous flush handoff. The caller still holds its operation lock until the acknowledgement arrives. A service
/// that ends before it answers leaves the handoff to the next service ([`reached`]). That service answers also when it
/// holds the handoff already, from the pending record of the service that ended.
pub(crate) fn flush(mark: &std::path::Path, filesystem: [u64; 2]) -> io::Result<()> {
    use crate::format::state::Persist;
    let namespace = host::Namespace::open()?;
    let mut writer = crate::format::state::Writer::into(Vec::new());
    mark.to_path_buf().encode(&mut writer);
    let handoff = Message::Flush(1, writer.finish(), filesystem);
    let answer = reached(|| {
        let mut stream = connect(&namespace)?;
        send(&mut stream, &handoff)?;
        receive(&mut stream)
    })?;
    match answer {
        Message::Adopted(1) => Ok(()),
        Message::Failed(1, error) => Err(io::Error::other(error)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the service does not acknowledge its flush lock",
        )),
    }
}

/// Each root has a separate row. A lease, not a process ID, controls row reuse.
const CLIENTS: usize = 4096;
/// Credit growth and memory estimates use this quantum.
const QUANTUM: u64 = 8 * 1024 * 1024;
const START: &str = "--sr-admission-start";
const SERVE: &str = "--sr-admission-serve";

/// The variable that names the root of the admission namespaces of a process and of its children, in place of the root
/// of the user (`/tmp/sr-admission-v1-<uid>`, or `sr-admission-v1` in the local application data of the user on
/// Windows). Each root of subrosa that names one directory shares the admission of one service: its CPU slots and its
/// memory. A test fixture names one of its own, so that no other command waits for it or sees it.
pub(crate) const ROOT: &str = "SUBROSA_ADMISSION";

/// The service records each native lease's resource as a little-endian u64 at byte 24 of its ledger row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
enum Resource {
    Cpu = 0,
    TestMemory = 1,
    Exclusive = 2,
}

impl Resource {
    fn of(demand: &admission::Demand) -> Self {
        if demand.class == admission::Class::Exclusive {
            Self::Exclusive
        } else if demand.cores == 0 {
            Self::TestMemory
        } else {
            Self::Cpu
        }
    }
}

/// The name of the namespace directory of this boot and of [`WIRE`] below an admission root.
fn namespace() -> String {
    format!("{}-v{WIRE}", fs::boot().unwrap_or("unknown"))
}

/// The chosen root of a detached helper of subrosa: the last argument of its role ([`connect_endpoint`]). A Unix
/// bootstrap gives a helper no variable.
static GIVEN: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// The root of this process: the one of its role ([`GIVEN`]), or the one that [`ROOT`] names, or `None` for the root
/// of the user. A detached helper runs in another directory, so a relative path names no root.
fn chosen() -> io::Result<Option<std::path::PathBuf>> {
    if let Some(root) = GIVEN.get() {
        return Ok(Some(root.clone()));
    }
    match std::env::var_os(ROOT).filter(|value| !value.is_empty()) {
        Some(root) if std::path::Path::new(&root).is_absolute() => Ok(Some(root.into())),
        Some(root) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{ROOT}` names no absolute directory: `{}`", root.display()),
        )),
        None => Ok(None),
    }
}

/// The chosen root of this process ([`chosen`]), which each child gets in [`ROOT`]: `None` for the root of the user, and
/// for a value that names no root, which fails the admission of this process first.
pub(crate) fn chosen_root() -> Option<std::path::PathBuf> {
    chosen().ok().flatten()
}

/// The directory of the checked user namespace of this boot. On Unix it also owns native process completion files.
pub fn process_namespace() -> io::Result<std::path::PathBuf> {
    Ok(host::Namespace::open()?.dir)
}

/// Wait intervals in this process. A memory sample belongs to one live request on one connection.
#[derive(Default)]
struct Waits {
    reasons: [Option<(usize, Instant)>; 4],
    memory: std::collections::BTreeMap<(usize, u64), admission::Decision>,
}

impl Waits {
    fn change(
        &mut self,
        key: (usize, u64),
        old: Option<admission::Wait>,
        new: Option<admission::Decision>,
        now: Instant,
    ) {
        if let Some(old) = old {
            if old == admission::Wait::Memory {
                self.memory.remove(&key);
            }
            let entry = &mut self.reasons[old.index()];
            let (count, _) = entry.as_mut().expect("the request holds its wait reason");
            *count -= 1;
            if *count == 0 {
                *entry = None;
            }
        }
        if let Some(new) = new {
            if new.reason == admission::Wait::Memory {
                self.memory.insert(key, new);
            }
            self.reasons[new.reason.index()].get_or_insert((0, now)).0 += 1;
        }
    }
}

static WAITING: super::Mutex<Waits> = super::Mutex::new(Waits {
    reasons: [None; 4],
    memory: std::collections::BTreeMap::new(),
});

/// One resource that currently holds back work in this process.
pub(crate) struct Waiting {
    pub(crate) reason: admission::Wait,
    pub(crate) count: usize,
    pub(crate) since: Instant,
    /// The memory decision of one request that still waits for this resource.
    pub(crate) memory: Option<admission::Decision>,
}

/// Each continuous wait in the process, in wire order.
pub(crate) fn waiting() -> impl Iterator<Item = Waiting> {
    let waits = WAITING.lock();
    let memory = waits.memory.first_key_value().map(|(_, decision)| *decision);
    admission::Wait::ALL
        .map(|reason| {
            let (count, since) = waits.reasons[reason.index()]?;
            Some(Waiting {
                reason,
                count,
                since,
                memory: memory.filter(|decision| decision.reason == reason),
            })
        })
        .into_iter()
        .flatten()
}

/// A nested build must stay in its parent's native tree to keep the counted slot.
/// On a failed lookup the ordinary admission path reports the error.
pub(crate) fn independent() -> bool {
    matches!(delegation::endpoint(), Ok(None))
}

/// The holder record of this root, which [`name`] makes once.
static RECORD: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();

/// Names this root `command`, such as `sr build`, in the directory where it runs, for each holder record that it writes
/// ([`record`]). The first name stays.
pub(super) fn name(command: &str) {
    let dir = std::env::current_dir().unwrap_or_default();
    // The first record identifies the root for its lifetime. A later command in the same process keeps it.
    drop(RECORD.set(admission::holder_write(process::caller(), command, &dir).unwrap_or_default()));
}

/// The holder record of this root: its process ID, its command, and its directory ([`admission::holder_write`]). A
/// record past its bound, or a root with no [`name`], gives an empty record, which names nothing.
pub(crate) fn record() -> &'static [u8] {
    RECORD.get().map_or(&[], Vec::as_slice)
}

/// Another root that holds CPU slots of the machine, by its holder record (SR5029).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Holder {
    pub(crate) process: u32,
    /// The command of the root, such as `sr build`.
    pub(crate) command: String,
    /// The directory where the command runs.
    pub(crate) dir: std::path::PathBuf,
    pub(crate) slots: u16,
    /// The memory of its slots and its retained bytes.
    pub(crate) bytes: u64,
}

/// Each root that holds machine CPU or memory, the most CPU slots first. A root whose record does not read, as the
/// root of an older subrosa, has no name. Status only: this grants no resource.
pub(crate) fn holders() -> Vec<Holder> {
    let Ok(namespace) = host::Namespace::open() else {
        return Vec::new();
    };
    let Ok(bank) = namespace.file("ledger").and_then(bank::Bank::open) else {
        return Vec::new();
    };
    let named = |(row, slots, bytes): (usize, u16, u64)| {
        let mut record = Vec::new();
        let file = namespace.file(&format!("root-{row:04}.holder")).ok()?;
        (file.take(admission::MAX_HOLDER_BYTES as u64 + 1))
            .read_to_end(&mut record)
            .ok()?;
        let (process, command, dir) = admission::holder_read(&record)?;
        Some(Holder {
            process,
            command,
            dir,
            slots,
            bytes,
        })
    };
    let Ok(held) = bank.holders() else { return Vec::new() };
    let mut holders: Vec<Holder> = held.into_iter().filter_map(named).collect();
    holders.sort_by_key(|holder| std::cmp::Reverse((holder.slots, holder.bytes)));
    holders
}

/// Native memory facts of the host, and of the enforced limit of this process. A host without a direct available-byte
/// value still reports its pressure signal.
#[derive(Clone, Copy, Debug)]
struct Memory {
    total: u64,
    /// The smallest enforced limit of this process, and the bytes still free under each such limit when the host
    /// reports them.
    limit: Option<(u64, Option<u64>)>,
    /// The bytes available on the host.
    available: Option<u64>,
    /// Whether the host reports memory pressure.
    pressure: bool,
}

impl Memory {
    /// The ceiling of the host: three quarters of physical memory. The service takes it, so the limit of the process
    /// that started the service limits no other root.
    fn host(self) -> u64 {
        self.total - self.total / 4
    }

    /// The machine ceiling of this process: the ceiling of the host, reduced by a smaller enforced limit.
    fn ceiling(self) -> u64 {
        let host = self.host();
        self.limit.map_or(host, |(limit, _)| limit.min(host))
    }

    /// Whether this process meets memory pressure: the host reports it, or less than a sixteenth of its limit is free.
    fn pressed(self) -> bool {
        self.pressure || matches!(self.limit, Some((limit, Some(free))) if free < limit / 16)
    }
}

/// The runtime reserve of a machine of the ceiling `ceiling`: a quarter of
/// the ceiling, and at most 2 GiB. The action capacity is the ceiling less it.
fn reserve(ceiling: u64) -> u64 {
    (ceiling / 4).min(2 * 1024 * 1024 * 1024)
}

/// The budget for action reservations of this process.
/// `None` for a host that gives no memory facts.
pub(crate) fn capacity() -> Option<u64> {
    static CAPACITY: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAPACITY.get_or_init(|| memory().ok().map(|(capacity, _)| capacity))
}

/// The action capacity of this host, its machine ceiling less the runtime reserve, and whether the host reports memory
/// pressure now, from one sample of the host.
pub(crate) fn memory() -> io::Result<(u64, bool)> {
    let memory = host::memory()?;
    let ceiling = memory.ceiling();
    Ok((ceiling - reserve(ceiling), memory.pressed()))
}

/// The physical memory of the host, and the smallest enforced memory limit of this process, in bytes.
pub(crate) fn installed() -> io::Result<(u64, Option<u64>)> {
    let memory = host::memory()?;
    Ok((memory.total, memory.limit.map(|(limit, _)| limit)))
}

/// The hard limit of all action trees. The host ceiling already leaves a quarter of physical memory outside them.
/// A smaller controller must also leave room for the build processes that share it.
#[cfg(target_os = "linux")]
pub(crate) fn action_limit() -> io::Result<u64> {
    let memory = host::memory()?;
    Ok(memory
        .host()
        .min(memory.limit.map_or(u64::MAX, |(limit, _)| limit - reserve(limit))))
}

/// Handles the private admission roles before the command starts its runtime.
pub(super) fn enter(args: &[OsString]) -> Option<ExitCode> {
    // A helper of a chosen root takes it as its last argument.
    let given = |chosen: &[OsString]| {
        if let Some(root) = chosen.first() {
            // A process runs one role, so its root is not set yet.
            drop(GIVEN.set(root.into()));
        }
    };
    let result = match args {
        [role, chosen @ ..] if role == OsStr::new(START) && chosen.len() < 2 => {
            given(chosen);
            bootstrap()
        }
        [role, chosen @ ..] if role == OsStr::new(SERVE) && chosen.len() < 2 => {
            given(chosen);
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            crate::sys::small_heaps(true);
            server::serve()
        }
        [role, endpoint, chosen @ ..]
            if (role == OsStr::new(custody::START) || role == OsStr::new(custody::SERVE)) && chosen.len() < 2 =>
        {
            given(chosen);
            let endpoint = endpoint
                .to_str()
                .ok_or_else(|| io::Error::other("invalid native custody endpoint"));
            endpoint.and_then(|endpoint| {
                if role == OsStr::new(custody::START) {
                    custody::start(endpoint)
                } else {
                    custody::serve(endpoint)
                }
            })
        }
        _ => return None,
    };
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let diagnostic =
                crate::diagnostic::Diagnostic::error("SR5023", format!("machine admission service fails: {error}"));
            crate::cli::error(args, &diagnostic)
        }
    })
}

/// Connects under the startup lock. This runs on a file worker before work needs admission.
fn connect(namespace: &host::Namespace) -> io::Result<host::Stream> {
    connect_endpoint(namespace, "control", &[OsStr::new(START)])
}

/// Connects to the service of `endpoint` in `namespace`, and starts it with the role `args` when none listens. The
/// detached service of a chosen root ([`ROOT`]) takes that root as its last argument, because a Unix bootstrap gives it
/// no variable. So a list of the processes of the host names the root of each service too.
fn connect_endpoint(namespace: &host::Namespace, endpoint: &str, args: &[&OsStr]) -> io::Result<host::Stream> {
    let lock = if endpoint == "control" {
        "start.lock".to_owned()
    } else {
        format!("{endpoint}-start.lock")
    };
    if let Ok(stream) = namespace.connect(endpoint) {
        return Ok(stream);
    }
    let starting = fs::Lock::from(namespace.file(&lock)?);
    fs::wait_lock(&starting)?;
    if let Ok(stream) = namespace.connect(endpoint) {
        return Ok(stream);
    }
    let args: Vec<&OsStr> = (args.iter().copied())
        .chain(namespace.chosen.as_deref().map(std::path::Path::as_os_str))
        .collect();
    let mut child = process::detach(&args, &[], &namespace.dir)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match namespace.connect(endpoint) {
            Ok(stream) => {
                #[cfg(unix)]
                process::reap_bootstrap(&mut child)?;
                return Ok(stream);
            }
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => {}
        }
        // Unix reaps the short bootstrap. The long-lived service is not a child of subrosa.
        let _ = process::running(&mut child)?;
        // A helper listens a few milliseconds after its start, and each build waits for its custody helper. A failed
        // connect costs microseconds, so a short period adds at most 1 ms to the start.
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Reaches the service through `reach`, at most three times while a reach fails with no invalid answer. A live service
/// answers each valid request, so a connection that ends before its answer reached a service that ends. The host closes
/// the connections of a killed service before its endpoint, which can take one more. The third reach finds the next
/// service.
fn reached<T>(mut reach: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..2 {
        match reach() {
            Err(error) if error.kind() != io::ErrorKind::InvalidData => {}
            reached => return reached,
        }
    }
    reach()
}

#[cfg(windows)]
fn bootstrap() -> io::Result<()> {
    server::serve()
}

/// The first child detaches and execs. Its parent reaps only that short child.
#[cfg(unix)]
fn bootstrap() -> io::Result<()> {
    process::bootstrap(&helper(&[OsStr::new(SERVE)]))
}

/// The arguments `role` of a detached helper of this process, and the root of this helper ([`GIVEN`]) after them.
#[cfg(unix)]
fn helper<'a>(role: &[&'a OsStr]) -> Vec<&'a OsStr> {
    (role.iter().copied())
        .chain(GIVEN.get().map(|root| root.as_os_str()))
        .collect()
}

/// Sends `message` in one write, so its reader wakes one time.
fn send(stream: &mut host::Stream, message: &Message) -> io::Result<()> {
    let bytes = admission::write(message)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid machine admission message"))?;
    let size = u32::try_from(bytes.len()).map_err(io::Error::other)?.to_le_bytes();
    stream.write_all(&[&size[..], &bytes].concat())
}

fn receive(stream: &mut host::Stream) -> io::Result<Message> {
    let mut size = [0; 4];
    stream.read_exact(&mut size)?;
    let size = usize::try_from(u32::from_le_bytes(size)).map_err(io::Error::other)?;
    if size > admission::MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the machine message exceeds its bound",
        ));
    }
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes)?;
    admission::read(&bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid machine admission message"))
}
