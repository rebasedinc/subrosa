//! Linux memory limits, cgroup peaks and OOM evidence, with a named footprint-sample fallback.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};

use super::{Memory, SAMPLING, Status};
use crate::{
    format::admission::{self, Measure},
    sys::rt::{Context, Mutex},
};

/// The bytes of `dir/stat`, at most one byte more than [`admission::process`] accepts.
fn stat(dir: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(dir.join("stat"))?.take(4097).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The process group of the process `pid`, from the kernel with no read of its `stat`, which a scan of `/proc` asks for
/// each process of the host. `Ok(None)` when the process has ended. A kernel that refuses the call gives the group of
/// the stat at `dir`, and `Err` when that does not read.
fn group_of(pid: u32, dir: impl FnOnce() -> PathBuf) -> Result<Option<u32>, ()> {
    let id = libc::pid_t::try_from(pid).map_err(drop)?;
    // SAFETY: `getpgid` takes a process ID by value and reads no memory of this process.
    #[expect(unsafe_code, reason = "a foreign call")]
    let group = unsafe { libc::getpgid(id) };
    match u32::try_from(group) {
        Ok(group) => Ok(Some(group)),
        Err(_) if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) => Ok(None),
        Err(_) => member(&dir()).map(|member| member.map(|(_, group)| group)),
    }
}

/// The footprint of `pid`. Linux omits the memory fields after a process releases its address space.
fn footprint(pid: u32) -> Option<u64> {
    let mut bytes = Vec::new();
    let limit = u64::try_from(admission::MAX_BYTES).ok()? + 1;
    (File::open(format!("/proc/{pid}/status")).ok()?.take(limit))
        .read_to_end(&mut bytes)
        .ok()?;
    admission::footprint(&bytes).or_else(|| {
        // Linux can still list the process as running. Its statm then reports seven zero page counts on one line.
        let mut pages = [0; 14];
        File::open(format!("/proc/{pid}/statm"))
            .ok()?
            .read_exact(&mut pages)
            .ok()?;
        (pages == *b"0 0 0 0 0 0 0\n").then_some(0)
    })
}

/// The most `/proc` entries that one zombie check reads. A larger host keeps the stricter rule: no member at all.
const MOST_ENTRIES: usize = 1 << 16;

/// Whether each remaining member of process group `group` is a zombie. A zombie
/// cannot run or write. A process that ends during the scan is gone. A failed read, a stat that does not parse, or a
/// scan past [`MOST_ENTRIES`] counts as a live member.
pub(super) fn only_zombies(group: libc::pid_t) -> bool {
    let Ok(group) = u32::try_from(group) else {
        return false;
    };
    let mut left = MOST_ENTRIES;
    let Some(processes) = ids(Path::new("/proc"), &mut left) else {
        return false;
    };
    for id in processes {
        let dir = || PathBuf::from(format!("/proc/{id}"));
        // Only a member of the group needs the read of its state.
        match group_of(id, dir) {
            Ok(None) => continue,
            Ok(Some(other)) if other != group => continue,
            _ => {}
        }
        let process = dir();
        match member(&process) {
            Ok(None) => {}
            Ok(Some((_, other))) if other != group => {}
            // A zombie leader can have live threads. Each of its tasks must be a zombie too.
            Ok(Some((b'Z', _))) => {
                let Some(tasks) = ids(&process.join("task"), &mut left) else {
                    return false;
                };
                let task = |id: &u32| member(&process.join(format!("task/{id}")));
                if !(tasks.iter()).all(|id| matches!(task(id), Ok(None | Some((b'Z' | b'X', _))))) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

/// The ID and the start time of each member of process group `group` that is no zombie: a zombie ended before the
/// call. The start time is in the clock ticks since the boot of the host, as the tracer reads it. A process that ends
/// during the scan is gone, and a scan that fails or runs past [`MOST_ENTRIES`] finds what it read.
pub(super) fn members(group: libc::pid_t) -> Vec<(u32, u64)> {
    let mut left = MOST_ENTRIES;
    let processes = ids(Path::new("/proc"), &mut left).unwrap_or_default();
    (processes.into_iter())
        .filter_map(|id| {
            let dir = || PathBuf::from(format!("/proc/{id}"));
            // Only a member of the group needs the read of its state and its start time.
            if i64::from(group_of(id, dir).ok()??) != i64::from(group) {
                return None;
            }
            let (state, of, start) = admission::process(&stat(&dir()).ok()?)?;
            (i64::from(of) == i64::from(group) && !matches!(state, b'Z' | b'X')).then_some((id, start))
        })
        .collect()
}

/// The ID of each process or task in `dir`, `/proc` or the `task` directory of a process, while `left` entries remain
/// to read. A directory that is gone has none. `None` when the listing fails or runs past `left`.
fn ids(dir: &Path, left: &mut usize) -> Option<Vec<u32>> {
    let listing = match fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut found = Vec::new();
    for entry in listing {
        *left = left.checked_sub(1)?;
        let name = entry.ok()?.file_name();
        if name.as_bytes().iter().all(u8::is_ascii_digit) {
            found.extend(name.to_str().and_then(|name| name.parse::<u32>().ok()));
        }
    }
    Some(found)
}

/// The state and process group of the process or task at `dir`. `Ok(None)` when it has ended.
fn member(dir: &Path) -> Result<Option<(u8, u32)>, ()> {
    match stat(dir) {
        Ok(bytes) => (admission::process(&bytes))
            .map(|(state, group, _)| Some((state, group)))
            .ok_or(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH) => Ok(None),
        Err(_) => Err(()),
    }
}

fn controller() -> io::Result<Option<PathBuf>> {
    let bytes = fs::read("/proc/self/cgroup")?;
    let Some(path) = admission::cgroup(&bytes) else {
        return Ok(None);
    };
    let root = Path::new("/sys/fs/cgroup");
    let path = root.join(std::ffi::OsStr::from_bytes(&path[1..]));
    Ok(path.join("memory.current").exists().then_some(path))
}

/// Each finite ancestor limit and the bytes still free under all of them.
pub(in crate::sys) fn limits() -> io::Result<(Vec<admission::Limit>, Option<u64>)> {
    let Some(mut path) = controller()? else {
        return Ok((Vec::new(), None));
    };
    let mut limits = Vec::new();
    let mut available: Option<u64> = None;
    loop {
        let maximum = match fs::read_to_string(path.join("memory.max")) {
            Ok(maximum) => maximum,
            Err(error) if path == Path::new("/sys/fs/cgroup") && error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error),
        };
        if maximum.trim() != "max" {
            let maximum: u64 = maximum.trim().parse().map_err(io::Error::other)?;
            let current: u64 = fs::read_to_string(path.join("memory.current"))?
                .trim()
                .parse()
                .map_err(io::Error::other)?;
            let inactive = admission::inactive_file(&fs::read(path.join("memory.stat"))?)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing inactive file memory"))?;
            use std::os::unix::fs::MetadataExt as _;
            limits.push(admission::Limit {
                id: fs::metadata(&path)?.ino(),
                bytes: maximum,
            });
            let free = maximum.saturating_sub(current.saturating_sub(inactive));
            available = Some(available.map_or(free, |old| old.min(free)));
        }
        if path == Path::new("/sys/fs/cgroup") || !path.pop() {
            break;
        }
    }
    Ok((limits, available))
}

/// The action groups of this process that run now ([`Group::open`]).
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// The action groups of this process that started so far.
static STARTS: AtomicU64 = AtomicU64::new(0);

/// The private action group of this process under the nearest delegated memory controller.
/// All builds there share one action limit. The build processes stay outside that limit.
fn actions() -> Option<&'static Path> {
    static ACTIONS: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    const SHARED: &str = "sr-actions";
    let made = || {
        let mut parent = controller().ok()??;
        let (_, _, start) = admission::process(&stat(Path::new("/proc/self")).ok()?)?;
        let name = format!("sr-{}.{start}", std::process::id());
        let limit = crate::sys::rt::action_limit().ok()?.to_string();
        loop {
            let shared = parent.join(SHARED);
            let controls = fs::read_to_string(parent.join("cgroup.subtree_control")).ok()?;
            if controls.split_whitespace().any(|control| control == "memory")
                && fs::create_dir_all(&shared).is_ok()
                && configure(&shared, &limit).is_ok()
            {
                sweep(&parent);
                sweep(&shared);
                let request = shared.join(&name);
                if fs::create_dir(&request).is_ok() {
                    match configure(&request, &limit) {
                        Ok(()) => return Some(request),
                        // No action entered this group. The kernel keeps populated groups.
                        Err(_) => drop(fs::remove_dir(&request)),
                    }
                }
            }
            // A delegated child inside an action can enforce a smaller limit. Keep every child below each
            // enforced limit and inside the group that the kernel must kill as one action.
            if fs::read_to_string(parent.join("memory.max")).ok()?.trim() != "max"
                || fs::read_to_string(parent.join("memory.oom.group")).ok()?.trim() == "1"
                || !parent.pop()
            {
                return None;
            }
        }
    };
    ACTIONS.get_or_init(made).as_deref()
}

/// Sets the action limit and enables memory accounting for children. Other builds can initialize the same group.
fn configure(group: &Path, bytes: &str) -> io::Result<()> {
    let limit = group.join("memory.max");
    if fs::read_to_string(&limit)?.trim() != bytes {
        fs::write(limit, bytes)?;
    }
    let controls = group.join("cgroup.subtree_control");
    if !fs::read_to_string(&controls)?
        .split_whitespace()
        .any(|control| control == "memory")
    {
        fs::write(controls, b"+memory")?;
    }
    Ok(())
}

/// Removes each group of actions in `dir` whose subrosa ended, and each empty group of it. A group of
/// processes that run stays, because the kernel removes no populated group.
fn sweep(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((pid, start)) = name.to_str().and_then(|name| {
            let name = name.strip_prefix("sr-")?;
            match name.split_once('.') {
                Some((pid, start)) => Some((pid.parse::<u32>().ok()?, Some(start.parse::<u64>().ok()?))),
                None => Some((name.parse::<u32>().ok()?, None)),
            }
        }) else {
            continue;
        };
        let gone = match stat(&Path::new("/proc").join(pid.to_string())) {
            Ok(bytes) => admission::process(&bytes).is_some_and(|(_, _, now)| start.is_some_and(|then| then != now)),
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        };
        if gone {
            // A removal fails only for a group that still holds a process or a group, which stays.
            for group in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                if group.file_type().is_ok_and(|kind| kind.is_dir()) {
                    drop(fs::remove_dir(group.path()));
                }
            }
            drop(fs::remove_dir(entry.path()));
        }
    }
}

#[derive(Debug)]
struct Group {
    path: PathBuf,
    /// The count of [`STARTS`] at the start of this group.
    start: u64,
    /// No other group of this process ran at its start.
    alone: bool,
    /// The count of `oom` of the group of the actions at its start: each time the actions reached the action capacity.
    oom: u64,
}

/// The start helper uses the path. A forked child writes the descriptor.
pub(super) struct Membership {
    path: PathBuf,
    procs: File,
}

impl Membership {
    fn open(path: PathBuf) -> io::Result<Self> {
        let procs = File::options().write(true).open(&path)?;
        Ok(Self { path, procs })
    }

    pub(super) fn join(self, command: &mut tokio::process::Command, helper: bool) {
        let Self { path, procs } = self;
        // A hook between fork and exec forces a fork of subrosa, so the start helper joins the group itself.
        if helper {
            drop(procs);
            command.env(super::unix::START, path);
            return;
        }
        // SAFETY: the child writes a prepared descriptor before exec. write is async-signal-safe and allocates nothing.
        #[expect(unsafe_code, reason = "the child joins its memory controller before it can execute")]
        unsafe {
            command.pre_exec(move || {
                if libc::write(procs.as_raw_fd(), b"0".as_ptr().cast(), 1) == 1 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
        }
    }
}

impl Group {
    /// One group for each child under the actions of this process.
    fn prepare() -> Option<(Self, Membership)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = actions()?.join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
        Self::open(path).ok()
    }

    fn open(path: PathBuf) -> io::Result<(Self, Membership)> {
        fs::create_dir(&path)?;
        let oom = oom(path.parent().unwrap_or(&path));
        let group = Self {
            path,
            start: STARTS.fetch_add(1, Ordering::SeqCst) + 1,
            alone: RUNNING.fetch_add(1, Ordering::SeqCst) == 0,
            oom,
        };
        let membership = Membership::open(group.path.join("cgroup.procs"))?;
        // A delegated controller supplies a whole-tree charge and a whole-tree OOM counter.
        fs::write(group.path.join("memory.oom.group"), b"1")?;
        if !group.path.join("memory.peak").exists() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the controller has no memory peak",
            ));
        }
        Ok((group, membership))
    }

    fn memory(&self, status: Status) -> Option<Memory> {
        let peak = fs::read_to_string(self.path.join("memory.peak"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let events = fs::read_to_string(self.path.join("memory.events")).ok()?;
        // `oom_kill` counts each kill of a process of the group by any OOM. `oom` counts each time the group reached its
        // own `memory.max`: a kill with no such count came from an ancestor limit or the host.
        let count = |name: &str| -> Option<u64> {
            (events.lines()).find_map(|line| line.strip_prefix(name)?.strip_prefix(' ')?.parse().ok())
        };
        let killed = count("oom_kill")? > 0 && status != Status::Exited(0);
        // The actions reached the action capacity while this one ran alone, so it cannot run in less.
        let alone = self.alone && STARTS.load(Ordering::SeqCst) == self.start;
        let capacity = self.path.parent().is_some_and(|actions| oom(actions) > self.oom);
        Some(Memory {
            peak,
            measure: Measure::ChargedKernel,
            oom: killed,
            limited: killed && alone && capacity,
        })
    }
}

/// Counts times this build reached its own memory limit. Pressure from another build can trigger a retry.
fn oom(dir: &Path) -> u64 {
    let events = fs::read_to_string(dir.join("memory.events.local")).unwrap_or_default();
    (events.lines())
        .find_map(|line| line.strip_prefix("oom ")?.parse().ok())
        .unwrap_or(0)
}

impl Drop for Group {
    /// Removes the group once its processes ended.
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
        // A group still in use remains eligible for the next sweep.
        drop(fs::remove_dir(&self.path));
    }
}

/// Each process of the host that has a process group, with that group first. A kernel thread has none.
type Groups = Vec<(u32, u32)>;

/// The trees that sample their footprint with no delegated group, and the scan of `/proc` that serves them all.
#[derive(Debug)]
struct Sampler {
    /// The process group of each tree, with the peak footprint that the tree keeps. The scan forgets a tree that ended.
    trees: Vec<(u32, Weak<AtomicU64>)>,
    began: Option<Instant>,
    /// A scan runs on a worker.
    scanning: bool,
}

static SAMPLER: Mutex<Sampler> = Mutex::new(Sampler {
    trees: Vec::new(),
    began: None,
    scanning: false,
});

/// Raises the peak of each tree of [`SAMPLER`] to the sum of the footprint of each member of its group, from one scan
/// of `/proc`. It runs on a worker, because a scan costs too much time of the scheduler thread.
fn scan() {
    let groups = groups();
    let trees = SAMPLER.lock().trees.clone();
    for (group, peak) in trees {
        let Some(peak) = peak.upgrade() else { continue };
        let members = groups.iter().filter(|(of, _)| *of == group);
        let bytes = members
            .filter_map(|&(_, pid)| footprint(pid))
            .fold(0, u64::saturating_add);
        peak.fetch_max(bytes, Ordering::Relaxed);
    }
    let mut sampler = SAMPLER.lock();
    sampler.trees.retain(|(_, peak)| peak.strong_count() > 0);
    sampler.scanning = false;
}

/// The process group of each process in `/proc` ([`group_of`]). A listing that fails gives none.
fn groups() -> Groups {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Groups::new();
    };
    (entries.flatten())
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let group = group_of(pid, || entry.path()).ok()??;
            (group != 0).then_some((group, pid))
        })
        .collect()
}

#[derive(Debug)]
pub(super) struct Observed {
    group: Option<Group>,
    /// The peak footprint of the tree that [`scan`] samples, with no delegated group.
    peak: Arc<AtomicU64>,
}

impl Observed {
    /// The delegated group in which the kernel can create a test case.
    pub(super) fn path(&self) -> Option<&Path> {
        self.group.as_ref().map(|group| group.path.as_path())
    }

    pub(super) fn prepare(workload: Option<&super::Workload>) -> io::Result<(Self, Option<Membership>)> {
        let (group, membership) = match workload {
            Some(workload) => {
                let membership = workload
                    .group
                    .as_ref()
                    .map(|trial| Membership::open(trial.path.join("clients/cgroup.procs")))
                    .transpose()?;
                (None, membership)
            }
            None => Group::prepare().unzip(),
        };
        Ok((
            Self {
                group,
                peak: Arc::default(),
            },
            membership,
        ))
    }

    /// Adds the tree of process group `group` to the samples of [`scan`], when it has no delegated group.
    pub(super) fn attach(&mut self, group: libc::pid_t) {
        if self.group.is_none()
            && let Ok(group) = u32::try_from(group)
        {
            SAMPLER.lock().trees.push((group, Arc::downgrade(&self.peak)));
        }
    }

    /// Samples the footprint of the tree: starts a [`scan`] on a worker of `context`, unless one began less than
    /// [`SAMPLING`] ago, so one scan serves each tree that runs at that time. Do not read `smaps_rollup`: it walks the
    /// memory of each process, where a footprint is a counter of the kernel.
    pub(super) fn sample(&mut self, _: libc::pid_t, context: &Context) {
        if self.group.is_some() {
            return;
        }
        let mut sampler = SAMPLER.lock();
        if sampler.scanning || sampler.began.is_some_and(|began| began.elapsed() < SAMPLING) {
            return;
        }
        sampler.scanning = true;
        sampler.began = Some(Instant::now());
        drop(sampler);
        context.detach(scan);
    }

    /// The peak up to now: the charge that the kernel counts for a delegated group, or else that of the samples.
    pub(super) fn peak(&self) -> u64 {
        let charged = |group: &Group| {
            fs::read_to_string(group.path.join("memory.peak"))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        (self.group.as_ref().and_then(charged)).unwrap_or_else(|| self.peak.load(Ordering::Relaxed))
    }

    pub(super) fn finish(&self, status: Status) -> Memory {
        if let Some(memory) = self.group.as_ref().and_then(|group| group.memory(status)) {
            return memory;
        }
        Memory::sampled(self.peak.load(Ordering::Relaxed), false)
    }
}

/// The rights of Landlock that a write rule handles from ABI 2: each right that writes, makes, or removes an entry, and
/// `REFER`, which lets a rename or a link move an entry between two directories that both allow it. ABI 1 refuses each
/// such move, so no build runs under it.
const WRITES: u64 = (1 << 1) | (0b1_1111_1111 << 4) | (1 << 13);

/// The right to truncate a file (ABI 3).
const TRUNCATE: u64 = 1 << 14;

/// The rights that a rule of a file, not of a directory, can take: to write it, and to truncate it.
const FILE_WRITES: u64 = (1 << 1) | TRUNCATE;

/// `struct landlock_ruleset_attr` of ABI 1, which each later kernel takes.
#[repr(C)]
struct Ruleset {
    handled_access_fs: u64,
}

/// `struct landlock_path_beneath_attr`, which the kernel packs.
#[repr(C, packed)]
struct Beneath {
    allowed_access: u64,
    parent_fd: i32,
}

/// The ELF interpreter of the supported GNU compilers. The kernel opens it for execution with rustc.
pub(crate) const LOADER: &str = if cfg!(target_arch = "x86_64") {
    "/lib64/ld-linux-x86-64.so.2"
} else {
    "/lib/ld-linux-aarch64.so.1"
};

/// The ABI of Landlock that the kernel serves, or 0 when it serves none.
pub(super) fn landlock() -> i64 {
    /// `LANDLOCK_CREATE_RULESET_VERSION`: the call gives the ABI, and takes no ruleset.
    const VERSION: u32 = 1;
    // SAFETY: a query of the version takes no attributes and a size of 0.
    #[expect(unsafe_code, reason = "a foreign call")]
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<Ruleset>(),
            0usize,
            VERSION,
        )
    };
    abi.max(0)
}

/// Lets this process, and each process that it starts, write only below `dirs` (Landlock), and gain no privilege by an
/// exec. A path of `dirs` that another process removed allows nothing. `false` when the kernel serves no ABI 2.
/// Landlock only allows, so it keeps no directory of `kept` among paths that stay writable.
/// A team compiler also needs ABI 3. It can read the source tree and the listed inputs.
pub(super) fn contain(
    dirs: &[PathBuf],
    kept: &[PathBuf],
    compiler: Option<(&Path, &[PathBuf], &[PathBuf])>,
) -> io::Result<bool> {
    if !kept.is_empty() {
        return Err(io::Error::other(
            "Landlock keeps no directory read-only among writable ones",
        ));
    }
    const EXECUTE: u64 = 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    use std::os::{
        fd::{FromRawFd, OwnedFd, RawFd},
        unix::fs::OpenOptionsExt,
    };
    /// `LANDLOCK_RULE_PATH_BENEATH`.
    const BENEATH: u32 = 1;
    let abi = landlock();
    if compiler.is_some() && abi < 3 {
        return Err(io::Error::other("the team compiler needs Landlock ABI 3"));
    }
    if abi < 2 {
        return Ok(false);
    }
    let writes = if abi >= 3 { WRITES | TRUNCATE } else { WRITES };
    let reads = if compiler.is_some() { READ_FILE | READ_DIR } else { 0 };
    let handled = writes | reads | if compiler.is_some() { EXECUTE } else { 0 };
    let attributes = Ruleset {
        handled_access_fs: handled,
    };
    // SAFETY: the attributes live through the call, and the size is theirs.
    #[expect(unsafe_code, reason = "a foreign call")]
    let ruleset = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const attributes,
            size_of::<Ruleset>(),
            0u32,
        )
    };
    let ruleset = RawFd::try_from(ruleset)
        .ok()
        .filter(|&fd| fd >= 0)
        .ok_or_else(io::Error::last_os_error)?;
    // SAFETY: the call returned a new descriptor, which nothing else owns.
    #[expect(unsafe_code, reason = "the descriptor of a new ruleset")]
    let ruleset = unsafe { OwnedFd::from_raw_fd(ruleset) };
    let allow = |dir: &Path, access: u64| -> io::Result<()> {
        let opened = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
            .open(dir);
        let entry = match opened {
            Ok(entry) => entry,
            Err(error) if compiler.is_none() && error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let rights = match entry.metadata()?.is_dir() {
            true if access & EXECUTE != 0 => return Err(io::Error::other("a team tool is a directory")),
            true if access == READ_FILE => READ_DIR,
            true => access,
            false => access & (FILE_WRITES | READ_FILE | EXECUTE),
        };
        let rule = Beneath {
            allowed_access: rights,
            parent_fd: entry.as_raw_fd(),
        };
        // SAFETY: the rule and both descriptors live through the call.
        #[expect(unsafe_code, reason = "a foreign call")]
        let added = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset.as_raw_fd(),
                BENEATH,
                &raw const rule,
                0u32,
            )
        };
        if added != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    for dir in dirs {
        allow(dir, writes | reads)?;
    }
    if let Some((program, inputs, tools)) = compiler {
        allow(program, EXECUTE | READ_FILE)?;
        for tool in tools {
            allow(tool, EXECUTE | READ_FILE)?;
        }
        allow(Path::new(LOADER), EXECUTE | READ_FILE)?;
        allow(Path::new("."), reads)?;
        allow(Path::new("/dev/null"), READ_FILE | (1 << 1))?;
        // The team policy checks OUT_DIR against the sealed script tree before starting this helper.
        let generated = std::env::var_os("OUT_DIR");
        for file in inputs {
            let tree = generated.as_deref() == Some(file.as_os_str());
            allow(file, if tree { reads } else { READ_FILE })?;
        }
    }
    // SAFETY: both calls take plain integers and the descriptor of the ruleset.
    #[expect(unsafe_code, reason = "foreign calls")]
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
            || libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0u32) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(true)
}

/// A fresh accounting group. Its clients inherit the host limits and can delegate action groups below it.
pub(super) struct TrialGroup {
    path: PathBuf,
}

impl TrialGroup {
    pub(super) fn new() -> io::Result<Option<Self>> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let explicit = std::env::var_os("SUBROSA_BENCH_CGROUP").map(PathBuf::from);
        let current = controller()?;
        let parent = match (&explicit, current) {
            (Some(path), current) => {
                let dir = fs::canonicalize(path)?;
                if !dir.starts_with("/sys/fs/cgroup") || !dir.join("cgroup.controllers").is_file() {
                    return Err(io::Error::other(
                        "SUBROSA_BENCH_CGROUP must name a delegated cgroup v2 directory",
                    ));
                }
                if let Some(current) = current
                    && !dir.starts_with(&current)
                {
                    // A delegated runner can occupy a leaf beside the trials. Keep its enclosing CPU and memory limits.
                    let unlimited = |name: &str, default: &str| match fs::read_to_string(current.join(name)) {
                        Ok(value) => value.split_whitespace().next() == Some(default),
                        Err(error) => error.kind() == io::ErrorKind::NotFound,
                    };
                    if current.parent() != Some(&dir)
                        || ["memory.max", "memory.high", "memory.swap.max", "cpu.max", "pids.max"]
                            .iter()
                            .any(|name| !unlimited(name, "max"))
                        || ["cpuset.cpus.effective", "cpuset.mems.effective"].iter().any(|name| {
                            match fs::read(current.join(name)) {
                                Ok(effective) => fs::read(dir.join(name)).ok().as_ref() != Some(&effective),
                                Err(error) => error.kind() != io::ErrorKind::NotFound,
                            }
                        })
                    {
                        return Err(io::Error::other(
                            "the trial group would leave the runner's resource limits",
                        ));
                    }
                }
                dir
            }
            (None, Some(parent)) => parent,
            (None, None) => return Ok(None),
        };
        let path = parent.join(format!(
            "subrosa-lab-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let make = || {
            fs::create_dir(&path)?;
            let group = Self { path: path.clone() };
            File::options()
                .write(true)
                .open(path.join("cgroup.subtree_control"))?
                .write_all(b"+memory")?;
            fs::create_dir(path.join("clients"))?;
            File::open(path.join("memory.peak"))?;
            Ok(group)
        };
        match make() {
            Ok(group) => Ok(Some(group)),
            Err(error) if explicit.is_some() => Err(error),
            // A host without delegation uses simultaneous process footprint samples.
            Err(_) => Ok(None),
        }
    }

    /// Each device contributes its own charge for this group and its descendants.
    pub(super) fn io_bytes(&self) -> Option<[u64; 2]> {
        let file = File::open(self.path.join("io.stat")).ok()?;
        let limit = u64::try_from(admission::MAX_BYTES).ok()? + 1;
        let text = io::read_to_string(file.take(limit)).ok()?;
        crate::format::io_stat::read(&text)
    }

    pub(super) fn read(&self) -> (Option<std::time::Duration>, Memory) {
        let cpu = fs::read_to_string(self.path.join("cpu.stat"))
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("usage_usec "))?
                    .parse()
                    .ok()
            })
            .map(std::time::Duration::from_micros);
        let memory = fs::read_to_string(self.path.join("memory.peak"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .map_or_else(Memory::default, |peak| Memory {
                peak,
                measure: Measure::ChargedKernel,
                ..Memory::default()
            });
        (cpu, memory)
    }

    /// The counters stop at the last client exit. Its helpers can leave within the original trial deadline.
    pub(super) fn finish(self, started: Instant, limit: std::time::Duration) -> io::Result<()> {
        use std::io::Seek;
        let mut events = File::open(self.path.join("cgroup.events"))?;
        let mut state = String::new();
        loop {
            state.clear();
            events.rewind()?;
            events.read_to_string(&mut state)?;
            if state.lines().any(|line| line == "populated 0") {
                return self.remove();
            }
            let left = limit.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "workload cgroup {} still has processes at the trial deadline",
                        self.path.display()
                    ),
                ));
            }
            let mut watch = libc::pollfd {
                fd: events.as_raw_fd(),
                events: libc::POLLPRI,
                revents: 0,
            };
            let millis = i32::try_from(left.as_millis().max(1)).unwrap_or(i32::MAX);
            // SAFETY: poll borrows one initialized descriptor for the bounded wait.
            #[expect(unsafe_code, reason = "waits for the cgroup's population change")]
            if unsafe { libc::poll(&raw mut watch, 1, millis) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }

    fn remove(&self) -> io::Result<()> {
        // The filesystem removes only empty groups. Never kill an independent service to obtain a reading.
        let mut dirs = vec![self.path.clone()];
        let mut at = 0;
        while at < dirs.len() {
            for entry in fs::read_dir(&dirs[at])? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    if dirs.len() == 65536 {
                        return Err(io::Error::other("too many workload cgroups"));
                    }
                    dirs.push(entry.path());
                }
            }
            at += 1;
        }
        dirs.iter().rev().try_for_each(fs::remove_dir)
    }
}

impl Drop for TrialGroup {
    fn drop(&mut self) {
        if self.path.exists()
            && let Err(error) = self.remove()
        {
            eprintln!("cannot remove the workload cgroup {}: {error}", self.path.display());
        }
    }
}

pub(super) fn parentage(pid: u32) -> Option<(u32, u64)> {
    let bytes = stat(&Path::new("/proc").join(pid.to_string())).ok()?;
    let (state, _, birth) = admission::process(&bytes)?;
    if matches!(state, b'Z' | b'X') {
        return None;
    }
    let (_, fields) = bytes.rsplit_once(|&byte| byte == b')')?;
    let parent = std::str::from_utf8(fields)
        .ok()?
        .split_ascii_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    Some((parent, birth))
}

pub(super) fn physical_bytes(pid: u32) -> Option<u64> {
    footprint(pid)
}

/// Each thread has its own children file. An unreadable list requires the host snapshot.
pub(super) fn childless(pid: u32) -> bool {
    let tasks = PathBuf::from(format!("/proc/{pid}/task"));
    let mut left = MOST_ENTRIES;
    ids(&tasks, &mut left).is_some_and(|threads| {
        threads.into_iter().all(|tid| {
            File::open(tasks.join(format!("{tid}/children")))
                .and_then(|mut file| file.read(&mut [0]))
                .is_ok_and(|bytes| bytes == 0)
        })
    })
}

/// The children of each process of the host, by the ID of the parent.
type ChildLists = std::collections::BTreeMap<u32, Vec<u32>>;

/// One snapshot of parent IDs, which serves each tree that samples within [`SAMPLING`]. It reads each process of the
/// host on the root thread. A snapshot for each running test filled that thread on a host with many CPUs. The caller
/// checks each child again, so an old entry adds no process. Some kernels omit the optional per-thread children files.
pub(super) fn child_lists() -> Option<Arc<ChildLists>> {
    static LAST: Mutex<Option<(Instant, Arc<ChildLists>)>> = Mutex::new(None);
    let mut last = LAST.lock();
    if let Some((began, lists)) = &*last
        && began.elapsed() < SAMPLING
    {
        return Some(Arc::clone(lists));
    }
    let began = Instant::now();
    let mut children = ChildLists::new();
    for (index, entry) in fs::read_dir("/proc").ok()?.enumerate() {
        if index >= MOST_ENTRIES {
            return None;
        }
        let entry = entry.ok()?;
        if let Some(pid) = entry.file_name().to_str().and_then(|id| id.parse::<u32>().ok())
            && let Some((parent, _)) = parentage(pid)
        {
            children.entry(parent).or_default().push(pid);
        }
    }
    let lists = Arc::new(children);
    *last = Some((began, Arc::clone(&lists)));
    Some(lists)
}
