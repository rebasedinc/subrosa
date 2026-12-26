//! macOS process startup, memory samples, and the kernel's memory information at exit.

use super::{Memory, Status};
use std::{
    fs,
    io::{self, Read as _},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

/// The rule by which a program loads no tracer, which the tracer follows too.
#[path = "../../../tracer/src/macho.rs"]
pub(super) mod macho;

/// Whether the kernel runs a program that loads no tracer for the file `program`: the file, or the interpreter of a script.
pub(super) fn foreign(program: &Path) -> bool {
    // A file that does not read has no such program. Its start then gives the error.
    let head = |path: &Path| -> io::Result<Vec<u8>> {
        let mut head = Vec::with_capacity(macho::BYTES);
        fs::File::open(path)?.take(macho::BYTES as u64).read_to_end(&mut head)?;
        Ok(head)
    };
    let own = head(program).unwrap_or_default();
    match macho::interpreter(&own) {
        Some(path) => head(Path::new(std::ffi::OsStr::from_bytes(path))).is_ok_and(|head| macho::foreign(&head)),
        None => macho::foreign(&own),
    }
}

/// Initializes libnotify in the parent. A fork during the first name lookup can otherwise copy its held initialization lock.
pub(in crate::sys) fn prepare_fork() {
    static READY: std::sync::Once = std::sync::Once::new();
    READY.call_once(|| {
        // The public query in notify.h initializes the same state as libSystem's fork handler.
        #[expect(unsafe_code, reason = "initialize libnotify through its public token query")]
        unsafe extern "C" {
            safe fn notify_is_valid_token(token: libc::c_int) -> bool;
        }
        let _ = notify_is_valid_token(0);
    });
}

/// Darwin has one PID space. Only ESRCH proves that the process no longer exists.
pub(crate) fn gone(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal zero checks a positive process ID and sends no signal.
    #[expect(unsafe_code, reason = "query a recorded process ID")]
    let absent = unsafe { libc::kill(pid, 0) } == -1;
    absent && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

pub(super) struct Observed {
    queue: Option<OwnedFd>,
    peak: u64,
    pids: Vec<libc::pid_t>,
}

/// One kernel reading supplies footprint and disk traffic for one live process.
#[expect(unsafe_code, reason = "reads one native physical footprint")]
pub(super) fn usage(pid: libc::pid_t) -> Option<libc::rusage_info_v4> {
    // SAFETY: the buffer has the size of this usage flavor and the kernel checks the PID.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        (libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut info).cast()) == 0).then_some(info)
    }
}

impl Observed {
    #[expect(unsafe_code, reason = "opens a close-on-exec native exit-detail queue")]
    pub(super) fn prepare(
        _: &mut tokio::process::Command,
        _: bool,
        workload: Option<&super::Workload>,
    ) -> io::Result<Self> {
        if workload.is_some() {
            return Ok(Self {
                queue: None,
                peak: 0,
                pids: Vec::new(),
            });
        }
        // SAFETY: kqueue returns one new descriptor. Child-start exclusion covers setting close-on-exec.
        let raw = unsafe { libc::kqueue() };
        let queue = if raw < 0 {
            None
        } else {
            // SAFETY: kqueue returns a new descriptor. This owner closes it on every path.
            let queue = unsafe { OwnedFd::from_raw_fd(raw) };
            // SAFETY: child-start exclusion still holds. The descriptor is live and the flag is valid.
            if unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) } == 0 {
                Some(queue)
            } else {
                None
            }
        };
        Ok(Self {
            queue,
            peak: 0,
            pids: vec![0; 64],
        })
    }

    #[expect(unsafe_code, reason = "registers the child's native memory-exit detail")]
    pub(super) fn attach(&mut self, group: libc::pid_t) {
        let Some(queue) = &self.queue else { return };
        let event = libc::kevent {
            ident: usize::try_from(group).expect("a live process group has a positive ID"),
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT | libc::NOTE_EXIT_DETAIL,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: the queue and one initialized change record stay live through the call.
        if unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                &raw const event,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        } < 0
            && io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
        {
            self.queue = None;
        }
    }

    /// Samples the sum of the physical footprint of each process of `group` (`ri_phys_footprint`): its dirty memory,
    /// also the part in the compressor, as jetsam counts it. Do not sample the resident size: it falls when memory
    /// pressure compresses or pages out memory, and it counts a shared clean page once for each process.
    pub(super) fn sample(&mut self, group: libc::pid_t, _: &super::Context) {
        let mut footprint = 0u64;
        for &pid in self.listed(group) {
            footprint = footprint.saturating_add(usage(pid).map_or(0, |info| info.ri_phys_footprint));
        }
        self.peak = self.peak.max(footprint);
    }

    /// The peak of the samples up to now.
    pub(super) const fn peak(&self) -> u64 {
        self.peak
    }

    /// The ID and the start time of each member of `group` that is no zombie: a zombie ended before the call. The start
    /// time is in microseconds since 1970, as the tracer reads it.
    pub(super) fn members(&mut self, group: libc::pid_t) -> Vec<(u32, u64)> {
        self.listed(group)
            .iter()
            .filter_map(|&pid| {
                let pid = u32::try_from(pid).ok()?;
                Some((pid, parentage(pid)?.1))
            })
            .collect()
    }

    /// Each process of `group`, at most 32768.
    #[expect(unsafe_code, reason = "lists one native process group")]
    fn listed(&mut self, group: libc::pid_t) -> &[libc::pid_t] {
        // SAFETY: PROC_PGRP_ONLY is 2 in libproc.h. Each output buffer has its stated byte length.
        unsafe {
            let count = libc::proc_listpids(
                2,
                u32::try_from(group).expect("a live process group has a positive ID"),
                std::ptr::null_mut(),
                0,
            );
            let count = usize::try_from(count)
                .unwrap_or(0)
                .div_ceil(size_of::<libc::pid_t>())
                .min(32768);
            if count > self.pids.len() {
                self.pids.resize(count, 0);
            }
            let bytes = self.pids.len() * size_of::<libc::pid_t>();
            let count = libc::proc_listpids(
                2,
                u32::try_from(group).expect("a live process group has a positive ID"),
                self.pids.as_mut_ptr().cast(),
                i32::try_from(bytes).expect("the bounded PID list fits i32"),
            );
            &self.pids[..(usize::try_from(count).unwrap_or(0) / size_of::<libc::pid_t>()).min(self.pids.len())]
        }
    }

    #[expect(unsafe_code, reason = "reads queued native OOM exit evidence after cleanup")]
    pub(super) fn finish(&self, status: Status) -> Memory {
        let mut oom = false;
        if let Some(queue) = &self.queue {
            let mut event = libc::kevent {
                ident: 0,
                filter: 0,
                flags: 0,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: the queue retains its exit detail after reap. A zero timeout never blocks the root.
            if unsafe {
                libc::kevent(
                    queue.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    &raw mut event,
                    1,
                    &raw const zero,
                )
            } == 1
            {
                oom = event.fflags & libc::NOTE_EXIT_MEMORY != 0 && status != Status::Exited(0);
            }
        }
        Memory::sampled(self.peak, oom)
    }
}

#[expect(
    unsafe_code,
    reason = "the calls of Seatbelt, which the crate `libc` does not declare"
)]
unsafe extern "C" {
    fn sandbox_init(profile: *const libc::c_char, flags: u64, error: *mut *mut libc::c_char) -> libc::c_int;
    fn sandbox_free_error(error: *mut libc::c_char);
}

/// Lets this process, and each process that it starts, write only below `dirs` (Seatbelt). With `kept`, the rule
/// refuses only a write below a directory of `kept`, and `dirs` names what they may write there. It also refuses a
/// write of each directory above a directory of `kept`, so no process moves it and gives a kept file a path that no
/// rule names. A write in such a directory stays allowed. Each other operation stays allowed. Seatbelt matches the
/// real path of an entry, so each directory takes its real path. A directory that another process removed allows
/// nothing, and keeps nothing. The last rule that matches a path decides.
pub(super) fn contain(dirs: &[std::path::PathBuf], kept: &[std::path::PathBuf]) -> io::Result<bool> {
    // Each directory of `dirs` that exists, as the filters of one rule, with the directories above it when `above`
    // holds. `None` with none: a rule with no filter matches each path.
    let filters = |dirs: &[std::path::PathBuf], above: bool| -> io::Result<Option<String>> {
        let mut filters = String::new();
        let mut filter = |kind: &str, path: &std::path::Path| -> io::Result<()> {
            let text = (path.to_str()).ok_or_else(|| io::Error::other("a directory of a write rule is not UTF-8"))?;
            filters.push_str(kind);
            filters.push_str(&text.replace('\\', "\\\\").replace('"', "\\\""));
            filters.push_str("\")");
            Ok(())
        };
        for dir in dirs {
            let real = match std::fs::canonicalize(dir) {
                Ok(real) => real,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            filter(" (subpath \"", &real)?;
            for parent in real.ancestors().skip(1).filter(|_| above) {
                filter(" (literal \"", parent)?;
            }
        }
        Ok((!filters.is_empty()).then_some(filters))
    };
    let (kept, dirs) = (
        filters(kept, true)?.or_else(|| kept.is_empty().then(String::new)),
        filters(dirs, false)?,
    );
    let mut profile = String::from("(version 1)(allow default)");
    for (rule, filters) in [("(deny file-write*", kept), ("(allow file-write*", dirs)] {
        if let Some(filters) = filters {
            profile.push_str(rule);
            profile.push_str(&filters);
            profile.push(')');
        }
    }
    apply(profile.as_bytes())?;
    Ok(true)
}

/// Installs the kernel policy before the helper executes the child.
pub(super) fn apply(profile: &[u8]) -> io::Result<()> {
    let profile = std::ffi::CString::new(profile).map_err(io::Error::other)?;
    let mut error = std::ptr::null_mut();
    // SAFETY: the profile ends with NUL and lives through the call, which writes a message into `error` when it fails.
    #[expect(unsafe_code, reason = "a foreign call")]
    if unsafe { sandbox_init(profile.as_ptr(), 0, &raw mut error) } == 0 {
        return Ok(());
    }
    // SAFETY: a failed call gave a message that ends with NUL, or none, and the message goes back once.
    #[expect(unsafe_code, reason = "the message of a failed call")]
    let message = unsafe {
        let message = (!error.is_null()).then(|| std::ffi::CStr::from_ptr(error).to_string_lossy().into_owned());
        sandbox_free_error(error);
        message
    };
    Err(io::Error::other(
        message.unwrap_or_else(|| "the profile does not apply".to_owned()),
    ))
}

#[expect(unsafe_code, reason = "reads the parent and birth time for a workload sample")]
pub(super) fn parentage(pid: u32) -> Option<(u32, u64)> {
    let pid = i32::try_from(pid).ok()?;
    // SAFETY: the kernel checks the PID and fills the BSD information record of the given size.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = i32::try_from(size_of_val(&info)).ok()?;
        const SZOMB: u32 = 5;
        (libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) == size
            && info.pbi_status != SZOMB)
            .then(|| {
                (
                    info.pbi_ppid,
                    info.pbi_start_tvsec
                        .saturating_mul(1_000_000)
                        .saturating_add(info.pbi_start_tvusec),
                )
            })
    }
}

/// Darwin's PROC_PPID_ONLY lists children across sessions and process groups.
#[expect(unsafe_code, reason = "lists the direct children of one live process")]
pub(super) fn children(pid: u32, children: &mut Vec<u32>) -> bool {
    // SAFETY: each call receives the full byte size of the initialized PID buffer.
    unsafe {
        let mut count = children.capacity().clamp(32, 32768);
        loop {
            children.resize(count, 0);
            let bytes = i32::try_from(size_of_val(children.as_slice())).expect("the PID list is bounded");
            let read = libc::proc_listpids(6, pid, children.as_mut_ptr().cast(), bytes);
            if read < bytes || count == 32768 {
                children.truncate(usize::try_from(read).unwrap_or(0) / size_of::<u32>());
                return (0..bytes).contains(&read);
            }
            count = (count * 2).min(32768);
        }
    }
}
