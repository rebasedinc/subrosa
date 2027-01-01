//! Machine admission messages. Each bounded message starts with `sr-admit` and version 1.
//! Fields use the canonical state encoding. A transport prefixes the message with its four-byte little-endian size.

use crate::{digest::B3, sys::rt::MOST_TOKENS};

use super::state::{Decoder, Persist, Writer};

const HEADER: &[u8] = b"sr-admit\x01";

/// The namespace version of the admission messages, native ledger, and shared files.
/// Processes with different versions use separate services.
pub const WIRE: u32 = 30;

/// The most additional choices in one offer for a waiting local place.
pub const CHOICES: usize = 64;

/// A private child-jobserver directory name. Native paths and separators are never accepted as names.
#[must_use]
pub fn delegation_name(name: &str) -> bool {
    name.strip_prefix("jobserver-").is_some_and(|id| {
        !id.is_empty()
            && id.len() <= 128
            && id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
            && id.split('-').count() == 4
            && id.split('-').all(|part| !part.is_empty())
    })
}
/// A case stores its delegation in one locked file. A jobserver with spare slots uses a directory.
#[must_use]
pub fn scope_name(name: &str) -> bool {
    delegation_name(name.strip_suffix(".case").unwrap_or(name))
}
/// Maximum bytes of one message, including its header.
pub const MAX_BYTES: usize = 128 * 1024;
/// Maximum memory observations that the history retains: the newest one of each unit of work. One cold build of Bevy
/// has 689 units. A full history fits one message: a sample has at most 44 bytes.
pub const HISTORY: usize = 2048;
const _: () = assert!(16 + 44 * HISTORY <= MAX_BYTES);
// An acknowledgement holds the last choice and each retained choice. A unit and two integers take at most 53 bytes.
const _: () = assert!(25 + 53 * (HISTORY + 2) <= MAX_BYTES);
/// Bytes of the shared ledger header. Counter rows follow it at 64-byte boundaries.
pub const LEDGER_HEADER: usize = 64;
/// The shared ledger ABI. All supported hosts store its integer fields in little-endian order.
pub const LEDGER_MAGIC: u64 = u64::from_le_bytes(*b"sr-ledg3");
/// Maximum bytes of one operation's flush manifest.
pub const MAX_FLUSH_BYTES: usize = 64 * 1024 * 1024;

/// Writes a native flush manifest. The existing native-path codec owns path validation.
#[must_use]
pub fn flush_write(root: &std::path::Path, files: &crate::sys::fs::Paths) -> Option<Vec<u8>> {
    let mut writer = Writer::into(b"sr-flush\x01".to_vec());
    root.to_path_buf().encode(&mut writer);
    files.encode(&mut writer);
    let bytes = writer.finish();
    (bytes.len() <= MAX_FLUSH_BYTES).then_some(bytes)
}

/// Reads one complete native flush manifest. Rejects excessive counts and trailing bytes.
#[must_use]
pub fn flush_read(bytes: &[u8]) -> Option<(std::path::PathBuf, crate::sys::fs::Paths)> {
    if bytes.len() > MAX_FLUSH_BYTES {
        return None;
    }
    let mut decoder = Decoder::new(bytes.strip_prefix(b"sr-flush\x01")?);
    let root = std::path::PathBuf::decode(&mut decoder)?;
    let files = crate::sys::fs::Paths::decode(&mut decoder)?;
    decoder.rest().is_empty().then_some((root, files))
}

/// Maximum bytes of a holder record. The record names one command and its directory.
pub const MAX_HOLDER_BYTES: usize = 8 * 1024;

/// Writes the holder record of a root: its process ID, its command, such as `sr build`, and its directory. A waiting
/// command names each root that holds the machine by this record (SR5029). Returns none for a record past its bound.
#[must_use]
pub fn holder_write(process: u32, command: &str, dir: &std::path::Path) -> Option<Vec<u8>> {
    let mut writer = Writer::into(b"sr-holder\x01".to_vec());
    writer.u32(process);
    writer.str(command);
    dir.to_path_buf().encode(&mut writer);
    let bytes = writer.finish();
    (bytes.len() <= MAX_HOLDER_BYTES).then_some(bytes)
}

/// Reads one complete holder record ([`holder_write`]). Rejects a record past its bound and trailing bytes.
#[must_use]
pub fn holder_read(bytes: &[u8]) -> Option<(u32, String, std::path::PathBuf)> {
    if bytes.len() > MAX_HOLDER_BYTES {
        return None;
    }
    let mut decoder = Decoder::new(bytes.strip_prefix(b"sr-holder\x01")?);
    let process = decoder.u32()?;
    let command = decoder.str()?.to_owned();
    let dir = std::path::PathBuf::decode(&mut decoder)?;
    decoder.rest().is_empty().then_some((process, command, dir))
}

/// A memory controller that bounds a root. Linux supplies its cgroup inode in the unified hierarchy.
/// A host without a controller identity supplies zero and retains the conservative ordering of byte limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    /// The controller identity within this boot.
    pub id: u64,
    /// The enforced ceiling in bytes.
    pub bytes: u64,
}

impl Limit {
    /// Whether this controller must account for a root that registered `other`.
    pub(crate) fn covers(self, other: Self) -> bool {
        self.id == other.id && (self.id != 0 || self.bytes >= other.bytes)
    }
}

/// The immutable configuration of one boot's shared ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ledger {
    /// Machine memory ceiling, in bytes.
    pub memory: u64,
    /// Available CPU slots.
    pub cores: u16,
    /// Highest allocated native lease row plus one. An empty ledger has zero rows.
    pub rows: u16,
}

/// One complete ledger header. The word at byte 32 holds the highest published root row plus one. Reserved bytes must be
/// zero.
#[must_use]
pub fn ledger(bytes: &[u8]) -> Option<Ledger> {
    let bytes: &[u8; LEDGER_HEADER] = bytes.try_into().ok()?;
    if bytes[..8] != LEDGER_MAGIC.to_le_bytes() || bytes[40..].iter().any(|&byte| byte != 0) {
        return None;
    }
    let memory = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let cores = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
    let rows = u64::from_le_bytes(bytes[24..32].try_into().ok()?);
    (memory > 0 && cores > 0 && cores <= MOST_TOKENS as u64 && rows <= MOST_TOKENS as u64).then(|| Ledger {
        rows: u16::try_from(rows).expect("the validated native row count fits u16"),
        memory,
        cores: u16::try_from(cores).expect("the validated CPU count fits u16"),
    })
}

/// Linux `MemAvailable`, in bytes. Rejects missing, duplicate, malformed, and overflowing fields.
#[must_use]
pub fn available(bytes: &[u8]) -> Option<u64> {
    kib(bytes, b"MemAvailable:")
}

/// The field `name` of a Linux `/proc` file whose values are in KiB, in bytes. Rejects a missing, duplicate,
/// malformed, or overflowing field.
fn kib(bytes: &[u8], name: &[u8]) -> Option<u64> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let mut found = None;
    for line in bytes.split(|&byte| byte == b'\n') {
        let Some(value) = line.strip_prefix(name) else {
            continue;
        };
        if found.is_some() {
            return None;
        }
        let fields: Vec<_> = value
            .split(u8::is_ascii_whitespace)
            .filter(|field| !field.is_empty())
            .collect();
        let [number, unit] = fields.as_slice() else { return None };
        if *unit != b"kB" || number.is_empty() {
            return None;
        }
        let number = number.iter().try_fold(0u64, |number, &digit| {
            digit.is_ascii_digit().then_some(())?;
            number.checked_mul(10)?.checked_add(u64::from(digit - b'0'))
        })?;
        found = Some(number.checked_mul(1024)?);
    }
    found
}

/// Reclaimable inactive file bytes from Linux `memory.stat`. Rejects missing, duplicate, and malformed fields.
#[must_use]
pub fn inactive_file(bytes: &[u8]) -> Option<u64> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let mut found = None;
    for line in bytes.split(|&byte| byte == b'\n') {
        let Some(number) = line.strip_prefix(b"inactive_file ") else {
            continue;
        };
        if found.is_some() || number.is_empty() || !number.iter().all(u8::is_ascii_digit) {
            return None;
        }
        found = Some(std::str::from_utf8(number).ok()?.parse().ok()?);
    }
    found
}

/// The v2 memory-controller path from Linux `self/cgroup`. Rejects duplicate, relative, and parent paths.
#[must_use]
pub fn cgroup(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let mut found = None;
    for line in bytes.split(|&byte| byte == b'\n') {
        let Some(path) = line.strip_prefix(b"0::") else {
            continue;
        };
        if found.is_some()
            || !path.starts_with(b"/")
            || path.contains(&0)
            || path != b"/"
                && path[1..]
                    .split(|&byte| byte == b'/')
                    .any(|part| part.is_empty() || part == b".." || part == b".")
        {
            return None;
        }
        found = Some(path);
    }
    found
}

/// Linux `pid/stat` state, process group, and start time in clock ticks since the boot. The command can contain spaces
/// and parentheses.
#[must_use]
pub fn process(bytes: &[u8]) -> Option<(u8, u32, u64)> {
    if bytes.len() > 4096 {
        return None;
    }
    let end = bytes.iter().rposition(|&byte| byte == b')')?;
    let rest = std::str::from_utf8(bytes.get(end + 1..)?).ok()?;
    let fields: Vec<_> = rest.split_ascii_whitespace().collect();
    if fields.len() < 20 || fields[0].len() != 1 {
        return None;
    }
    Some((
        fields[0].as_bytes()[0],
        fields[2].parse().ok()?,
        fields[19].parse().ok()?,
    ))
}

/// The footprint of one Linux process from its `pid/status`, in bytes: its resident anonymous and shared memory, and its
/// swap (`RssAnon + RssShmem + VmSwap`). These are counters of the kernel, so a read does not walk the memory of the
/// process. Rejects a missing, duplicate, malformed, or overflowing field.
#[must_use]
pub fn footprint(bytes: &[u8]) -> Option<u64> {
    kib(bytes, b"RssAnon:")?
        .checked_add(kib(bytes, b"RssShmem:")?)?
        .checked_add(kib(bytes, b"VmSwap:")?)
}

/// The preference of one admission request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Work without a terminal.
    Ordinary,
    /// Work from a terminal.
    Interactive,
    /// A benchmark that holds the machine.
    Exclusive,
}

/// Why a request cannot start yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// All required CPU slots are held.
    Cpu,
    /// Its memory estimate does not fit.
    Memory,
    /// Live host memory pressure stops new work.
    Pressure,
    /// An exclusive request holds the machine or waits for it to drain.
    Exclusive,
}

impl Wait {
    /// Each machine wait, in its wire-tag order.
    pub const ALL: [Self; 4] = [Self::Cpu, Self::Memory, Self::Pressure, Self::Exclusive];
    /// The index of its per-process status counter.
    #[must_use]
    pub const fn index(self) -> usize {
        wait_tag(self) as usize
    }
    /// Its name in native wait spans and program status.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Pressure => "pressure",
            Self::Exclusive => "exclusive",
        }
    }
}

/// The reason for one scheduling decision and the memory available to that particular request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    /// The resource that holds the request back.
    pub reason: Wait,
    /// The memory reservation requested in bytes.
    pub requested: u64,
    /// The available bytes under the host and every applicable controller at that decision.
    pub available: u64,
}

/// The native source of one observed peak. These values are separate from admission estimates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    /// No native observation is available.
    Unknown,
    /// Periodic samples of the process tree. A sample sums the footprint of each process. On macOS, that is
    /// `ri_phys_footprint`: its dirty memory, also the part in the compressor. On Linux, it is [`footprint`]: its
    /// resident anonymous and shared memory, and its swap. A resident size falls under memory pressure, and it counts a
    /// shared clean page, such as the code of `librustc_driver`, once for each process.
    ResidentSample,
    /// A resident-byte peak from the kernel.
    ResidentKernel,
    /// A committed-byte peak from the kernel.
    CommittedKernel,
    /// A physical-footprint peak from the kernel.
    FootprintKernel,
    /// A cgroup's charged physical-byte peak, including its charged file cache.
    ChargedKernel,
}

impl Measure {
    /// The measurement name in process traces. It never presents committed or charged bytes as RSS.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::ResidentSample => "tree-rss-sample",
            Self::ResidentKernel => "tree-rss-kernel",
            Self::CommittedKernel => "job-committed-kernel",
            Self::FootprintKernel => "footprint-kernel",
            Self::ChargedKernel => "cgroup-charged-kernel",
        }
    }
}

/// The kind of work of an action on its unit. Each kind of one unit has a peak of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Work {
    /// A compile that writes metadata only.
    Check,
    /// A compile of a library.
    Compile,
    /// A compile that links.
    Link,
    /// The run of a build script.
    Script,
    /// The run of a test crate.
    Test,
    /// A run of rustdoc.
    Doc,
}

/// The work whose last peak supplies an estimate: a unit, and the kind of work on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Unit {
    /// The executor's stable unit identity. It holds the package, the crate, the target, the profile, and the
    /// toolchain, and no path of a worktree, so each worktree of a project shares the samples of its units.
    pub key: B3,
    /// The kind of work.
    pub work: Work,
}

/// The complete admission needed before work starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Demand {
    /// Required machine CPU slots. A shared test can request zero when the runner supplies its CPU.
    pub cores: u16,
    /// Minimum estimated bytes, including a heavier retry estimate.
    pub memory: u64,
    /// The remaining critical path, in microseconds.
    pub priority: u64,
    /// Its preference class.
    pub class: Class,
    /// The unit whose past peaks can supply its estimate.
    pub unit: Option<Unit>,
}

/// An alternative for one waiting place. It shares the CPU count, class and limits of the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    /// The unit whose history supplies the estimate.
    pub unit: Unit,
    /// The minimum number of bytes for this unit.
    pub memory: u64,
    /// The remaining critical path of this unit, in microseconds.
    pub priority: u64,
}

/// One completed unit's observed peak.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    /// The unit and its execution class.
    pub unit: Unit,
    /// Observed bytes, before rounding or admission margins.
    pub peak: u64,
    /// How the host observes this peak.
    pub measure: Measure,
}

/// One complete message. Request IDs belong to one control connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// The process ID, memory row, and whether this connection holds only the row's lifetime.
    Hello(u32, u32, bool),
    /// The CPU count, memory ceiling, and service process ID.
    Welcome(u16, u64, u32),
    /// A request ID and its demand.
    Ask(u64, Demand),
    /// A request ID, its native slot indices, and its admitted memory estimate.
    Granted(u64, Vec<u16>, u64),
    /// Alternatives in preference order for one waiting request.
    Offer(u64, Vec<Choice>),
    /// The selected alternative, its native slot and its memory reservation.
    Selected(u64, u16, u64, Choice),
    /// The last choice of an offer and the choices that still improve its request.
    Offered(u64, Choice, Vec<Choice>),
    /// A returned grant's request ID. Its native locks close before this message is sent.
    Returned(u64),
    /// A cancelled request ID. An already granted request returns its grant.
    Cancelled(u64),
    /// A request ID and its current wait reason.
    Waiting(u64, Decision),
    /// A failed request ID and its bounded error text.
    Failed(u64, String),
    /// An observed unit peak.
    Observed(Sample),
    /// The bounded history saved by the service.
    History(Vec<Sample>),
    /// A request ID, native mark bytes, and the store filesystem identity.
    Flush(u64, Vec<u8>, [u64; 2]),
    /// An acknowledged request. For a flush handoff, the client can release its operation lock. The service holds that
    /// lock in a journal of the mark, opened for this request or held from a pending record. Or the mark is gone and
    /// needs no flush. The answer does not say that the flush ended. Native custody acknowledges each of its requests
    /// with this message too.
    Adopted(u64),
    /// An optional request. It either takes currently free capacity or returns unavailable without a queue wait.
    Try(u64, Demand),
    /// The optional request has no currently free capacity.
    Unavailable(u64),
    /// Requests idle-capacity notifications for a child jobserver.
    Listen,
    /// Required work leaves spare machine capacity.
    Spare,
    /// Required work needs unread child permits returned.
    Recall,
    /// A private delegation frame. Its parent already owns the exclusive class when true.
    Delegation(bool, String),
    /// A custody root: its process, Windows job handle, and Unix completion name.
    Custody(u32, u64, String),
    /// Requests confirmation that closing descendants have completed cleanup.
    Quiesce(u64),
    /// Requests the machine's native exclusive reservation in custody.
    CustodyExclusive(u64),
    /// The caller opens a request. Its connection owns delivery.
    Caller(B3),
    /// This worker runs the request with this ID.
    Worker(B3),
    /// The worker needs the scoped claim.
    Need(B3),
    /// The worker acquired the native claim.
    Hold(B3),
    /// The worker finished waiting or released the claim.
    Release(B3),
}

/// The canonical bytes of a bounded `message`. Returns none when a field exceeds its protocol bound.
#[must_use]
pub fn write(message: &Message) -> Option<Vec<u8>> {
    if !valid(message) {
        return None;
    }
    let mut w = Writer::into(HEADER.to_vec());
    match message {
        Message::Offer(id, choices) | Message::Offered(id, _, choices) => {
            w.u8(if matches!(message, Message::Offer(..)) { 21 } else { 23 });
            w.u64(*id);
            if let Message::Offered(_, last, _) = message {
                choice_write(&mut w, *last);
            }
            w.count(choices.len());
            for choice in choices {
                choice_write(&mut w, *choice);
            }
        }
        Message::Selected(id, slot, memory, choice) => {
            w.u8(22);
            w.u64(*id);
            w.u32(u32::from(*slot));
            w.u64(*memory);
            choice_write(&mut w, *choice);
        }
        Message::Caller(id) => {
            w.u8(24);
            w.digest(id);
        }
        Message::Worker(id) => {
            w.u8(25);
            w.digest(id);
        }
        Message::Need(id) => {
            w.u8(26);
            w.digest(id);
        }
        Message::Hold(id) => {
            w.u8(27);
            w.digest(id);
        }
        Message::Release(id) => {
            w.u8(28);
            w.digest(id);
        }
        Message::Listen => w.u8(14),
        Message::Spare => w.u8(15),
        Message::Recall => w.u8(16),
        Message::Delegation(exclusive, endpoint) => {
            w.u8(17);
            w.bool(*exclusive);
            w.str(endpoint);
        }
        Message::Custody(process, job, completion) => {
            w.u8(18);
            w.u32(*process);
            w.u64(*job);
            w.str(completion);
        }
        Message::Quiesce(id) | Message::CustodyExclusive(id) => {
            w.u8(if matches!(message, Message::Quiesce(_)) { 19 } else { 20 });
            w.u64(*id);
        }
        Message::Hello(pid, row, lifetime) => {
            w.u8(0);
            w.u32(*pid);
            w.u32(*row);
            w.bool(*lifetime);
        }
        Message::Welcome(cores, bytes, pid) => {
            w.u8(1);
            w.u32(u32::from(*cores));
            w.u64(*bytes);
            w.u32(*pid);
        }
        Message::Ask(id, demand) | Message::Try(id, demand) => {
            w.u8(if matches!(message, Message::Try(..)) { 12 } else { 2 });
            w.u64(*id);
            w.u32(u32::from(demand.cores));
            w.u64(demand.memory);
            w.u64(demand.priority);
            w.u8(class_tag(demand.class));
            w.bool(demand.unit.is_some());
            if let Some(unit) = demand.unit {
                unit_write(&mut w, unit);
            }
        }
        Message::Granted(id, slots, memory) => {
            w.u8(3);
            w.u64(*id);
            w.count(slots.len());
            for &slot in slots {
                w.u32(u32::from(slot));
            }
            w.u64(*memory);
        }
        Message::Returned(id) | Message::Cancelled(id) | Message::Adopted(id) | Message::Unavailable(id) => {
            w.u8(match message {
                Message::Returned(_) => 4,
                Message::Cancelled(_) => 5,
                Message::Unavailable(_) => 13,
                _ => 11,
            });
            w.u64(*id);
        }
        Message::Waiting(id, wait) => {
            w.u8(6);
            w.u64(*id);
            w.u8(wait_tag(wait.reason));
            w.u64(wait.requested);
            w.u64(wait.available);
        }
        Message::Failed(id, error) => {
            w.u8(7);
            w.u64(*id);
            w.str(error);
        }
        Message::Observed(sample) => {
            w.u8(8);
            sample_write(&mut w, *sample);
        }
        Message::History(samples) => {
            w.u8(9);
            w.count(samples.len());
            for &sample in samples {
                sample_write(&mut w, sample);
            }
        }
        Message::Flush(id, mark, filesystem) => {
            w.u8(10);
            w.u64(*id);
            w.bytes(mark);
            for &part in filesystem {
                w.u64(part);
            }
        }
    }
    let bytes = w.finish();
    (bytes.len() <= MAX_BYTES).then_some(bytes)
}

/// One canonical bounded message. Rejects unknown tags, invalid counts, duplicate slots, and trailing bytes.
#[must_use]
pub fn read(bytes: &[u8]) -> Option<Message> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let mut d = Decoder::new(bytes.strip_prefix(HEADER)?);
    let tag = d.u8()?;
    let message = match tag {
        21 | 23 => {
            let id = d.u64()?;
            let last = if tag == 23 { Some(choice_read(&mut d)?) } else { None };
            let count = d.count()?;
            if count > if last.is_some() { HISTORY + 1 } else { CHOICES } {
                return None;
            }
            let choices = (0..count).map(|_| choice_read(&mut d)).collect::<Option<_>>()?;
            match last {
                Some(last) => Message::Offered(id, last, choices),
                None => Message::Offer(id, choices),
            }
        }
        22 => Message::Selected(d.u64()?, u16::try_from(d.u32()?).ok()?, d.u64()?, choice_read(&mut d)?),
        24 => Message::Caller(d.digest()?),
        25 => Message::Worker(d.digest()?),
        26 => Message::Need(d.digest()?),
        27 => Message::Hold(d.digest()?),
        28 => Message::Release(d.digest()?),
        14 => Message::Listen,
        15 => Message::Spare,
        16 => Message::Recall,
        17 => Message::Delegation(d.bool()?, d.str()?.to_owned()),
        18 => Message::Custody(d.u32()?, d.u64()?, d.str()?.to_owned()),
        19 => Message::Quiesce(d.u64()?),
        20 => Message::CustodyExclusive(d.u64()?),
        0 => Message::Hello(d.u32()?, d.u32()?, d.bool()?),
        1 => Message::Welcome(cores(&mut d)?, d.u64()?, d.u32()?),
        2 | 12 => {
            let id = d.u64()?;
            let demand = Demand {
                cores: u16::try_from(d.u32()?).ok()?,
                memory: d.u64()?,
                priority: d.u64()?,
                class: class(d.u8()?)?,
                unit: match d.bool()? {
                    true => Some(unit_read(&mut d)?),
                    false => None,
                },
            };
            if tag == 2 {
                Message::Ask(id, demand)
            } else {
                Message::Try(id, demand)
            }
        }
        3 => {
            let id = d.u64()?;
            let count = d.count()?;
            if count == 0 || count > MOST_TOKENS {
                return None;
            }
            let mut slots = Vec::with_capacity(count);
            for _ in 0..count {
                let slot = u16::try_from(d.u32()?).ok()?;
                slots.push(slot);
            }
            Message::Granted(id, slots, d.u64()?)
        }
        4 => Message::Returned(d.u64()?),
        5 => Message::Cancelled(d.u64()?),
        6 => Message::Waiting(
            d.u64()?,
            Decision {
                reason: wait(d.u8()?)?,
                requested: d.u64()?,
                available: d.u64()?,
            },
        ),
        7 => {
            let id = d.u64()?;
            let error = d.str()?;
            if error.len() > 4096 {
                return None;
            }
            Message::Failed(id, error.to_owned())
        }
        8 => Message::Observed(sample_read(&mut d)?),
        9 => {
            let count = d.count()?;
            if count > HISTORY {
                return None;
            }
            let mut samples = Vec::with_capacity(count);
            for _ in 0..count {
                samples.push(sample_read(&mut d)?);
            }
            Message::History(samples)
        }
        10 => Message::Flush(d.u64()?, d.bytes()?.to_vec(), [d.u64()?, d.u64()?]),
        11 => Message::Adopted(d.u64()?),
        13 => Message::Unavailable(d.u64()?),
        _ => return None,
    };
    (d.rest().is_empty() && valid(&message)).then_some(message)
}

fn valid(message: &Message) -> bool {
    let valid_cores = |cores: u16| cores > 0 && usize::from(cores) <= MOST_TOKENS;
    match message {
        Message::Delegation(_, endpoint) => delegation_name(endpoint),
        Message::Custody(process, job, completion) => {
            *process != 0 && ((*job == 0 && delegation_name(completion)) || (*job != 0 && completion.is_empty()))
        }
        Message::Offer(_, choices) => (1..=CHOICES).contains(&choices.len()),
        Message::Offered(_, _, choices) => choices.len() <= HISTORY + 1,
        Message::Selected(_, slot, ..) => usize::from(*slot) < MOST_TOKENS,
        Message::Welcome(cores, ..) => valid_cores(*cores),
        Message::Ask(_, demand) | Message::Try(_, demand) => {
            valid_cores(demand.cores)
                || demand.cores == 0
                    && demand.class != Class::Exclusive
                    && demand.unit.is_some_and(|unit| unit.work == Work::Test)
        }
        Message::Granted(_, slots, _) => {
            !slots.is_empty()
                && slots.len() <= MOST_TOKENS
                && slots.iter().all(|&slot| usize::from(slot) < MOST_TOKENS)
                && slots.windows(2).all(|pair| pair[0] < pair[1])
        }
        Message::Waiting(_, decision) => decision.reason != Wait::Memory || decision.requested > decision.available,
        Message::Failed(_, error) => error.len() <= 4096,
        Message::History(samples) => samples.len() <= HISTORY,
        _ => true,
    }
}

fn cores(d: &mut Decoder<'_>) -> Option<u16> {
    let cores = u16::try_from(d.u32()?).ok()?;
    (cores > 0 && usize::from(cores) <= MOST_TOKENS).then_some(cores)
}

fn choice_write(w: &mut Writer<'_>, choice: Choice) {
    unit_write(w, choice.unit);
    w.u64(choice.memory);
    w.u64(choice.priority);
}

fn choice_read(d: &mut Decoder<'_>) -> Option<Choice> {
    Some(Choice {
        unit: unit_read(d)?,
        memory: d.u64()?,
        priority: d.u64()?,
    })
}

fn unit_write(w: &mut Writer<'_>, unit: Unit) {
    w.digest(&unit.key);
    w.u8(match unit.work {
        Work::Check => 0,
        Work::Compile => 1,
        Work::Link => 2,
        Work::Script => 3,
        Work::Test => 4,
        Work::Doc => 5,
    });
}

fn unit_read(d: &mut Decoder<'_>) -> Option<Unit> {
    Some(Unit {
        key: d.digest()?,
        work: match d.u8()? {
            0 => Work::Check,
            1 => Work::Compile,
            2 => Work::Link,
            3 => Work::Script,
            4 => Work::Test,
            5 => Work::Doc,
            _ => return None,
        },
    })
}

fn sample_write(w: &mut Writer<'_>, sample: Sample) {
    unit_write(w, sample.unit);
    w.u64(sample.peak);
    w.u8(match sample.measure {
        Measure::Unknown => 0,
        Measure::ResidentSample => 1,
        Measure::ResidentKernel => 2,
        Measure::CommittedKernel => 3,
        Measure::FootprintKernel => 4,
        Measure::ChargedKernel => 5,
    });
}

fn sample_read(d: &mut Decoder<'_>) -> Option<Sample> {
    Some(Sample {
        unit: unit_read(d)?,
        peak: d.u64()?,
        measure: match d.u8()? {
            0 => Measure::Unknown,
            1 => Measure::ResidentSample,
            2 => Measure::ResidentKernel,
            3 => Measure::CommittedKernel,
            4 => Measure::FootprintKernel,
            5 => Measure::ChargedKernel,
            _ => return None,
        },
    })
}

const fn class_tag(class: Class) -> u8 {
    match class {
        Class::Ordinary => 0,
        Class::Interactive => 1,
        Class::Exclusive => 2,
    }
}

const fn class(tag: u8) -> Option<Class> {
    match tag {
        0 => Some(Class::Ordinary),
        1 => Some(Class::Interactive),
        2 => Some(Class::Exclusive),
        _ => None,
    }
}

const fn wait_tag(wait: Wait) -> u8 {
    match wait {
        Wait::Cpu => 0,
        Wait::Memory => 1,
        Wait::Pressure => 2,
        Wait::Exclusive => 3,
    }
}

const fn wait(tag: u8) -> Option<Wait> {
    match tag {
        0 => Some(Wait::Cpu),
        1 => Some(Wait::Memory),
        2 => Some(Wait::Pressure),
        3 => Some(Wait::Exclusive),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
