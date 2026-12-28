//! The records of the tracer: what each program image of an action did.
//!
//! A record is a header of [`HEADER`] bytes, then events in frames. Each field is little-endian:
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 0..4 | The magic word `SRT1` |
//! | 4..8 | The length: the end of the bytes that the events reserved, at most [`BOUND`] |
//! | 8..12 | [`GAP`] (bit 0), [`CLOCK`] (bit 1), [`ENTROPY`] (bit 2), [`UNVERIFIED`] (bit 3), [`UNSAMPLED`] (bit 4), [`ENVIRON`] (bit 5), [`LOADED`] (bit 6), [`UNATTRIBUTED`] (bit 7), [`PLACE`] (bit 8) |
//! | 12..16 | The ID of the process that made the record |
//! | 16..24 | The start time of that process, in the units of its host |
//!
//! Each frame starts at an offset that is a multiple of 4: a word, then the event, then zeros up to the next multiple
//! of 4. Bits 0 to 29 of the word hold the bytes of the event. Bit 31 (`PENDING`) marks an event that its writer did
//! not end: a kill or an exit cut it. Bit 30 (`BEFORE`) marks the event of a call that the frame holds before the
//! call: a write, a start, or the read of a draft. A word of 0 is a frame of a page that the disk lost (macOS,
//! Windows).
//!
//! Each event is a tag byte, then fields that each end with a NUL byte. The first event is the header `H`: the name of
//! the record, then the program of the image. A start (`P` or `X`) holds the count of its arguments in decimal, then
//! each argument. On macOS one optional NUL-terminated field gives the absolute interpreter path (at most 512 bytes).
//! The end `Z` has no field, and `-` is no event: a call that changed nothing. `V` is a write that the
//! host refused, which changed nothing either. `G` holds the prefix of the records of a child that started under the
//! trace of another subrosa, and `O` the same prefix: the observations of that child, which that subrosa read from its
//! records, come before `O` (`sr_observe` of the tracer).
//!
//! The events of a socket that can stay inside the tree of the run hold fields of a fixed size in place of text, with no
//! NUL byte. Each number is little-endian. A socket is the descriptor of the image, in 8 bytes: a file descriptor on
//! Unix, and a handle on Windows. A time is a reading of the monotonic clock of the host in 8 bytes, in the units of the
//! host: the nanoseconds of `CLOCK_MONOTONIC` on Unix, and the ticks of `QueryPerformanceCounter` on Windows. Each
//! process of the host reads the same clock, so the times of all records of a run compare. An address is its family in 1 byte (4 or
//! 6), its port in 2 bytes, then its IP address in 4 or 16 bytes in the order of the network, then for family 6 its scope
//! in 4 bytes.
//!
//! | Tag | Fields | Event |
//! | --- | --- | --- |
//! | `I` | socket | It made a socket of the internet |
//! | `Y` | socket | The socket listens |
//! | `J` | socket, time, local address, remote address | The socket connected, at a time after the call |
//! | `T` | socket, time, local address, remote address | An accept gave the socket, at a time after the call |
//! | `n` | socket, time, local address, named address | A bind gave the datagram socket its address, at a time after the call (Unix) |
//! | `s` | socket, time, local address, remote address | The datagram socket sends to the remote address, at a time before the call, or it connected to it, at a time after the call (Unix) |
//! | `t` | socket, time, local address, remote address | The datagram socket took a datagram from the remote address, at a time after the call (Unix) |
//! | `B` | socket, time | The socket closes, at a time before the call or at the end of the image |
//! | `M` | process (4 bytes), start time (8 bytes) | A Unix stream socket has its peer in that process |
//!
//! The first datagram of a socket to a peer has the event `s`, and the first one from there has the event `t`. A later one
//! can have an event too. A receive that asks for no sender, of a socket that did not connect, is the event `N`. A receive
//! through a function with no hook has no event: `read`, `__recvfrom_chk` of glibc, and `recvmsg_x` of macOS.

//! Tag `o` is a read that opened its file, with what the descriptor or the handle of the open gave of the file: its
//! index on its volume, its size, its change time, and the time before that query, by the clock that stamps a change
//! of a file. Each field has 8 bytes and is little-endian. Both times count nanoseconds since the Unix epoch. The
//! NUL-terminated path follows. So a change of the file after the open has no stamp before that time ([`Held`]).
//! Tag `l` is a listing with the same fields of its directory (Unix). Its time comes before the read of an entry. On
//! Windows the loader opens and maps an image with no handle for the tracer, so the read of an image takes these fields
//! from the path of the file after the map.
//! Tag `u` is an open of a file that can read it and change it, with the same fields. It has a `W` too. The fields tell
//! whether the image could read bytes, and whether they are from before the run.
//! Tag `w` is a `W` whose call made a directory at the path, and tag `y` one after which a link can be there (Unix). A
//! run that made a directory as often as it wrote its path took it away each time.

//! Tag `g` describes the first Windows metadata refusal in an image. It carries a one-byte API tag from [`FileApi`].
//! Four little-endian u32 fields give the class, status, buffer capacity, and flags. A NUL terminates the path.
//! An empty path means that the image could not name the file.
//!
//! Windows directory operations 17 and 18 use a little-endian u32 byte count after their operation byte.
//! The value holds the ordered class 78 entries. Their alignment padding is zero. The NUL-terminated path follows.
//! Operation 17 checks the complete directory. Operation 18 checks one name in its parent.
//! Operation 19 records the one byte that Windows returned for FileIsRemoteDeviceInformation.
//! Operation 20 records the 32-byte BLAKE3 digest of the entries of one complete Windows directory query. Its path is
//! the directory, `/`, and the search name of the query, `*` for none. The validator repeats the query. A query that
//! its program stopped early records the digest of the entries that it returned. Its path then ends with `|` and
//! their count in decimal, and the validator takes that many entries.
//! Operation 21 repeats the 104-byte Windows FILE_ALL_INFORMATION query. It records 82 little-endian bytes.
//! They hold the basic, standard, internal, extended-attribute, alignment, and name fields, without padding.
//! The name contains its full byte length and the four bytes that the caller received. The length determines the status.
//! Access, mode, and position belong to the open handle. The file's change time also tracks changes to its permissions.
//! Operation 22 records the 32-byte BLAKE3 digest of the text of a link, or of no text for a path that is no link.
//! The text on Windows is the whole reparse data.
//! Operation 23 records the BLAKE3 digest of the way from a path to its real path: `../` for each part of the path
//! after the last directory that both share, then each other part of the real path with a `/` after it.
//! Operations 24 to 26 record the byte 1 when the host gives a right to a path (Unix): to read, to write, or to execute.
//! Operation 27 records the 32-byte BLAKE3 digest of the value of an extended attribute (Unix). Its path is the file, `/`,
//! and the name of the attribute, or `*` for the names of all attributes of the file. Operation 28 follows no last link.
//! A metadata frame starts with `m` for a repeatable lookup or `v` for comparison during this run only.
//! The tracer samples a directory around each call of the image that changed one of its entries.
//! The frame of the sample before the call starts with `b`. The frame of the sample after it starts with `a`.
//! The one-byte operation and the one-byte result length of a frame follow its tag.
//! Bit 7 of the operation ([`LATER`]) marks a reply that code which the image loaded after its start received. A sample
//! never has it.
//! The result contains little-endian native fields or one nonzero little-endian `i32` error. A NUL-terminated path follows.

//! Metadata operation 16 returns the 8-byte little-endian volume serial and the 16 opaque bytes of a Windows file ID.
//! The validator reopens the recorded path and compares all 24 bytes.
//!
//! Windows tag `r` certifies the source handle of an unchanged draft file after its reads complete.
//! Its fields are an 8-byte little-endian volume ID, a 16-byte opaque file ID, and an 8-byte signed little-endian change time.
//! The change time counts 100-nanosecond intervals since 1601. A NUL terminates the private UTF-8 path of 1 to 4095 bytes.

pub mod loader;

use crate::model::hash::FastSet;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};

#[path = "../../tracer/src/metadata.rs"]
#[expect(
    unsafe_code,
    reason = "the shared encoder copies only initialized fields from native calls"
)]
pub(crate) mod metadata;
pub(crate) use metadata::Identity;
pub use metadata::{Call, FileApi, FileQuery, LATER, Validation};
pub use observation::OBSERVATION;

impl Call {
    /// Whether a reply holds times or an identity of a file. A new checkout gives other ones to each file.
    pub(crate) const fn timed(self) -> bool {
        !matches!(
            self,
            Self::Listing | Self::Link | Self::Real | Self::Readable | Self::Writable | Self::Executable
        ) && !self.attribute()
    }

    /// Whether a reply is about an extended attribute.
    pub(crate) const fn attribute(self) -> bool {
        matches!(self, Self::Attribute | Self::LinkAttribute)
    }

    /// Whether the last part of the path of a reply names no entry: the search name of a directory query, or an
    /// attribute. The reply is about the entry above it.
    pub(crate) const fn within(self) -> bool {
        matches!(self, Self::Listing) || self.attribute()
    }
}

/// Private CPU-delegation capability. It is never an observed project input.
pub(crate) const JOBSERVER_VARIABLE: &str = "SUBROSA_JOBSERVER";

/// The bytes of the header of a record.
pub const HEADER: usize = 24;
/// The most bytes of a record: 64 windows of 4 MiB, as the tracer maps it.
pub const BOUND: usize = 256 << 20;
const MAGIC: &[u8; 4] = b"SRT1";
/// The flag of a record that misses an event.
pub const GAP: u32 = 1;
/// The flag of a record whose image read the realtime clock, or can read it with no call that its writer sees.
pub const CLOCK: u32 = 1 << 1;
/// The flag of a record whose image requested system entropy, or can get it with no call that its writer sees.
pub const ENTROPY: u32 = 1 << 2;
/// The image received native metadata that its trace cannot validate.
pub const UNVERIFIED: u32 = 1 << 3;
/// The image changed an entry of a directory at a time when its writer could take no sample of the directory.
pub const UNSAMPLED: u32 = 1 << 4;
/// The image read its whole environment. The reader takes it as set on a host of [`UNSEEN_ENVIRONMENT`].
pub const ENVIRON: u32 = 1 << 5;
/// Code that the image loaded after its start read its whole environment, or asked for its place, or can read its
/// environment with no call that the tracer sees. rustc loads proc macros so. A read of one variable is an event
/// ([`Event::Variable`]).
pub const LOADED: u32 = 1 << 6;
/// Code that the image loaded after its start can have received a native metadata reply that no event marks
/// ([`LATER`]): one that its trace cannot validate, or one through a library of the start, as a proc macro with
/// `-C prefer-dynamic` calls the standard library of rustc.
pub const UNATTRIBUTED: u32 = 1 << 7;
/// The image learned where its checkout is, or named a path there by its absolute name, so its result can depend on that
/// place. The tracer looks for it in a test only.
pub const PLACE: u32 = 1 << 8;
/// Whether the C library of the host gives the environment of an image in a variable that no hook sees, so that each
/// image can read its whole environment with no call (Linux). A record then holds [`ENVIRON`] as set.
pub const UNSEEN_ENVIRONMENT: bool = cfg!(target_os = "linux");
/// Whether each program of the host learns where it is with no call that the tracer sees: Windows gives it its absolute
/// path as the first argument. A record then holds [`PLACE`] as set.
pub const UNSEEN_PLACE: bool = cfg!(windows);
/// Each flag that the tracer sets.
const FLAGS: u32 = GAP | CLOCK | ENTROPY | UNVERIFIED | UNSAMPLED | ENVIRON | LOADED | UNATTRIBUTED | PLACE;
/// The bit of the word of a frame whose writer did not end its event.
const PENDING: u32 = 1 << 31;
/// The bit of the word of a frame that holds the event of a call before the call.
const BEFORE: u32 = 1 << 30;

/// What one program image did.
#[derive(Debug, PartialEq, Eq)]
pub struct Record<'a> {
    /// The program of the image.
    pub program: &'a [u8],
    /// Each event after the header, in its order.
    pub events: Vec<Event<'a>>,
    /// The process that made the record, and its start time in the units of its host.
    pub process: (u32, u64),
    /// Whether the record misses an event of the process: the tracer could not record it, the disk lost it, or a kill or
    /// an exit cut a call that can have its effect before its event ends, and that is no write.
    pub missed: bool,
    /// Whether the image observed unverifiable native metadata.
    pub unverified: bool,
    /// The first Windows metadata refusal and its path, when the image recorded them.
    pub refusal: Option<(FileQuery, &'a [u8])>,
    /// Whether the image changed an entry of a directory with no sample of the directory ([`UNSAMPLED`]), or a kill or an
    /// exit cut its write.
    pub unsampled: bool,
    /// Whether the image read the realtime clock ([`CLOCK`]).
    pub clock: bool,
    /// Whether the image requested system entropy ([`ENTROPY`]).
    pub entropy: bool,
    /// Whether the image read its whole environment ([`ENVIRON`], [`UNSEEN_ENVIRONMENT`]).
    pub environ: bool,
    /// Whether code that the image loaded after its start learned its environment or its place ([`LOADED`]).
    pub loaded: bool,
    /// Whether code that the image loaded after its start can have received a metadata reply that no event marks
    /// ([`UNATTRIBUTED`]).
    pub unattributed: bool,
    /// Whether the image learned where its checkout is ([`PLACE`], [`UNSEEN_PLACE`]).
    pub place: bool,
}

/// One event of a record, with each path absolute.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// `R`: the image opened the path to read. With `o`, the open gave the identity of its file.
    Read(Option<Held>, &'a [u8]),
    /// `i`: the loader mapped a library of the system for the image. On macOS, the path of the version of the system
    /// stands for them all.
    Mapped(&'a [u8]),
    /// `L`: it listed the directory. With `l`, the open gave the identity of the directory.
    Listed(Option<Held>, &'a [u8]),
    /// `S`: it examined the path, which exists.
    Examined(&'a [u8]),
    /// Native operation, validation, whether code that the image loaded after its start received the reply ([`LATER`]),
    /// returned fields or native error, and exact path.
    Metadata(Call, Validation, bool, &'a [u8], &'a [u8]),
    /// The source handle of an unchanged Windows draft file. Its actual reads matched the private file.
    Projected {
        /// The volume serial from FILE_ID_INFO.
        volume: u64,
        /// The full file ID from FILE_ID_INFO.
        id: [u8; 16],
        /// The change time from FILE_BASIC_INFO.
        changed: i64,
        /// The logical path inside the draft.
        path: &'a str,
    },
    /// `A`: it looked for the path, which does not exist.
    Absent(&'a [u8]),
    /// `D`: it looked for the path, which the host does not let it reach.
    Denied(&'a [u8]),
    /// `U`: it looked for the path, which exists, and its rights refused the process.
    Refused(&'a [u8]),
    /// `W`: it wrote, created, renamed, or removed the path. `w` and `y` tell what it made there.
    Written(&'a [u8], Option<Made>),
    /// `u`: it opened the file to read it and to change it.
    Updated(Held, &'a [u8]),
    /// `V`: the host refused its write of the path, for the rights of the path or for a write rule. It changed nothing.
    RefusedWrite(&'a [u8]),
    /// `K`: it gave the file of the path another name (a hard link). That reads the path and moves its change time.
    Linked(&'a [u8]),
    /// `E`: it read the variable. `e`, with `true`: code that the image loaded after its start read it, such as a proc
    /// macro in rustc. With an empty name, that code can list the environment.
    Variable(&'a [u8], bool),
    /// `N`: it made a socket that can reach past the tree (`socket`), used a socket with the address, or looked up the
    /// name.
    Socket(&'a [u8]),
    /// `I`: it made a socket of the internet with this descriptor.
    Opened(u64),
    /// `Y`: the socket of this descriptor listens.
    Listened(u64),
    /// `J` or `T`: the socket connected, or an accept gave it.
    Joined(Joined),
    /// `B`: the socket of this descriptor closes at this time.
    Closed(u64, u64),
    /// `M`: a Unix stream socket has its peer in the process with this ID and start time, as the header of its record
    /// names it.
    Peer(u32, u64),
    /// `Q`: it searched `PATH` for the program of this name.
    Searched(&'a [u8]),
    /// `P` or `X`: it started a program.
    Start(Start<'a>),
    /// `F`: the start of the image with this token failed.
    Failed(&'a [u8]),
    /// `C`: an image took the record of this name with the token of this image.
    Took(&'a [u8]),
    /// `G`: it started a child under the trace of another subrosa, whose records have this prefix. The record misses
    /// what the child does until an `O` event of the same prefix.
    Foreign(&'a [u8]),
    /// `O`: that subrosa gave the observations of the child under the trace of this prefix, which come before it.
    Observed(&'a [u8]),
    /// `j`: this library can call a library of the compiler that returns native file metadata.
    MetadataLibrary(&'a [u8]),
    /// `Z`: the image ended.
    End,
}

/// What a call made at a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Made {
    /// `w`: a directory.
    Directory,
    /// `y`: a symbolic link, another name of a file, or an entry that can be or hold one: a clone, or an entry of a
    /// directory whose links have no event.
    Link,
}

/// What the open of a read gave of its file, by its descriptor or its handle (`o`, `u`), or that of a listing of its
/// directory (`l`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    /// The index of the file on its volume: the inode on Unix, and the file ID on Windows.
    pub index: u64,
    /// The size in bytes.
    pub size: u64,
    /// The change time, in ns since the Unix epoch.
    pub changed: i64,
    /// The time before the query that gave the three fields, in ns since the Unix epoch, by the clock that stamps a
    /// change of a file. A change after the query never has an earlier stamp.
    pub at: i64,
}

/// A start of a program.
#[derive(Debug, PartialEq, Eq)]
pub struct Start<'a> {
    /// The token of the image that runs the program, which names its record.
    pub token: &'a [u8],
    /// The working directory of the image that started it.
    pub dir: &'a [u8],
    /// The program, or nothing for a fork.
    pub program: &'a [u8],
    /// Its arguments, the first of which names it.
    pub args: Vec<&'a [u8]>,
    /// The interpreter of a script at the start, for diagnostics only.
    pub interpreter: Option<&'a [u8]>,
    /// Whether the image became the program (`X`), and started no child (`P`).
    pub replaced: bool,
}

/// A connection or a datagram of a socket of the internet.
#[derive(Debug, PartialEq, Eq)]
pub struct Joined {
    /// The call of the event.
    pub contact: Contact,
    /// The descriptor of the socket.
    pub socket: u64,
    /// The time of the event.
    pub time: u64,
    /// The address of the socket.
    pub local: SocketAddr,
    /// The address of its peer.
    pub remote: SocketAddr,
}

/// A call that gives a socket of the internet its address or a peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contact {
    /// A connect (`J`).
    Connect,
    /// An accept, which gave the socket (`T`).
    Accept,
    /// A bind of a datagram socket (`n`).
    Bind,
    /// A send of a datagram socket to its peer, or its connect (`s`).
    Send,
    /// A receive of a datagram socket from its peer (`t`).
    Receive,
}

impl<'a> Record<'a> {
    /// Whether the image ended: the record holds its end, or a start that replaced the image and did not fail.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.starts().0
    }

    /// Whether this image ended, and which starts the reader must omit from its child tree.
    pub(crate) fn starts(&self) -> (bool, FastSet<&'a [u8]>) {
        let failed: FastSet<_> = self
            .events
            .iter()
            .filter_map(|event| match event {
                Event::Failed(token) => Some(*token),
                _ => None,
            })
            .collect();
        let ended = self.events.iter().any(|event| match event {
            Event::End => true,
            Event::Start(start) => start.replaced && !failed.contains(start.token),
            _ => false,
        });
        (ended, failed)
    }
}

/// The length of the record whose header is `header`: the bytes that its events reserved, with the header. `None` for a
/// header that the tracer does not write, or a length past [`BOUND`].
#[must_use]
pub fn length(header: &[u8; HEADER]) -> Option<usize> {
    let length = usize::try_from(word(header, 4)).ok()?;
    (header[..4] == *MAGIC && (HEADER..=BOUND).contains(&length)).then_some(length)
}

/// The record in `bytes`: its header and each byte up to its length ([`length`]). A pending frame holds no event, and
/// with `BEFORE` the record misses an event. Only a write that a kill or an exit cut counts as done: its frame names the
/// path, and a kill after the call leaves the same event. A kill of the tree and an exit read alike: the record does not
/// say which one cut a writer. Returns `None` for a header that the tracer does not write, a frame past the length, an
/// ended frame with `BEFORE`, a record that does not start with the event `H`, an unknown tag, a field with no NUL byte,
/// a frame with more than one event, a count of arguments that is no number, a socket event of another size, an address
/// of another family, a sample with the bit [`LATER`], and a flag that the tracer does not set.
#[must_use]
pub fn parse(bytes: &[u8]) -> Option<Record<'_>> {
    let header: &[u8; HEADER] = bytes.first_chunk()?;
    let flags = word(header, 8);
    if length(header)? != bytes.len() || flags & !FLAGS != 0 {
        return None;
    }
    let mut record = Record {
        program: &[],
        events: Vec::new(),
        process: (
            word(header, 12),
            u64::from(word(header, 16)) | u64::from(word(header, 20)) << 32,
        ),
        missed: flags & GAP != 0,
        unverified: flags & UNVERIFIED != 0,
        refusal: None,
        unsampled: flags & UNSAMPLED != 0,
        clock: flags & CLOCK != 0,
        entropy: flags & ENTROPY != 0,
        environ: UNSEEN_ENVIRONMENT || flags & ENVIRON != 0,
        loaded: flags & LOADED != 0,
        unattributed: flags & UNATTRIBUTED != 0,
        place: UNSEEN_PLACE || flags & PLACE != 0,
    };
    let mut at = HEADER;
    let mut first = true;
    while at < bytes.len() {
        let word = word(bytes, at);
        if word == 0 {
            record.missed = true;
            break;
        }
        let len = usize::try_from(word & (BEFORE - 1)).ok().filter(|&len| len > 0)?;
        let event = bytes.get(at + 4..)?.get(..len)?;
        at = (at + 4 + len).next_multiple_of(4);
        let (pending, before) = (word & PENDING != 0, word & BEFORE != 0);
        if pending && !(before && event[0] == b'W') {
            // A kill or an exit cut the writer. Inside the call of an event before its call, the call can have had its
            // effect. Else the process got no answer of the call, so the event is no input.
            record.missed |= before;
            continue;
        }
        if before && !pending {
            return None;
        }
        // No sample of the directory follows a write that was cut.
        record.unsampled |= pending;
        let mut fields = Fields(event);
        let tag = fields.tag()?;
        match (first, tag) {
            (true, b'H') => {
                fields.next()?;
                record.program = fields.next()?;
            }
            (false, b'-') => fields.0 = &[],
            (false, b'g') if record.refusal.is_none() => {
                let query = FileQuery {
                    api: FileApi::of(fields.tag()?)?,
                    class: u32::from_le_bytes(fields.take()?),
                    status: u32::from_le_bytes(fields.take()?),
                    capacity: u32::from_le_bytes(fields.take()?),
                    flags: u32::from_le_bytes(fields.take()?),
                };
                let path = fields.next()?;
                if path.len() >= 4096 {
                    return None;
                }
                record.refusal = Some((query, path));
                record.unverified = true;
            }
            (false, tag) => {
                record.unverified |= tag == b'v';
                record.events.push(fields.event(tag)?);
            }
            (true, _) => return None,
        }
        if !fields.0.is_empty() {
            return None;
        }
        first = false;
    }
    (!first).then_some(record)
}

/// The header of a record of `length` bytes with the flags `flags` ([`GAP`] to [`UNATTRIBUTED`]), which the process
/// `process` made, which started at `start`.
#[must_use]
pub fn header(length: usize, flags: u32, (process, start): (u32, u64)) -> [u8; HEADER] {
    let length = u32::try_from(length).unwrap_or(u32::MAX);
    let mut header = [0; HEADER];
    header[..4].copy_from_slice(MAGIC);
    header[4..8].copy_from_slice(&length.to_le_bytes());
    header[8..12].copy_from_slice(&flags.to_le_bytes());
    header[12..16].copy_from_slice(&process.to_le_bytes());
    header[16..].copy_from_slice(&start.to_le_bytes());
    header
}

/// The frame of `event`: its length, the event, and zeros up to the next multiple of 4. `None` for an event of no byte,
/// which no frame holds, or of more than [`BOUND`] bytes.
#[must_use]
pub fn frame(event: &[u8]) -> Option<Vec<u8>> {
    let len = u32::try_from(event.len())
        .ok()
        .filter(|&len| len > 0 && event.len() <= BOUND)?;
    let mut frame = Vec::with_capacity((event.len() + 4).next_multiple_of(4));
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(event);
    frame.resize(frame.capacity(), 0);
    Some(frame)
}

/// The name of the file beside the records of a run that names each process that the tree of the run killed at the end
/// of its linger. Its record has no end, and it can still hold each event of the process. A token never
/// starts with this name.
pub const KILLED: &str = "killed";
/// The most processes in that file.
const MOST_KILLED: usize = 1 << 16;

/// The bytes of the file [`KILLED`] for `processes`: the ID of each process and its start time, in 12 bytes each.
#[must_use]
pub fn killed(processes: &[(u32, u64)]) -> Vec<u8> {
    (processes.iter().take(MOST_KILLED))
        .flat_map(|(id, start)| id.to_le_bytes().into_iter().chain(start.to_le_bytes()))
        .collect()
}

/// The processes of the file [`KILLED`]: the ID of each process and its start time. `None` for bytes that the writer
/// does not write.
#[must_use]
pub fn processes(bytes: &[u8]) -> Option<Vec<(u32, u64)>> {
    let (processes, rest) = bytes.as_chunks::<12>();
    (rest.is_empty() && processes.len() <= MOST_KILLED).then(|| {
        (processes.iter())
            .map(|process| {
                (
                    word(process, 0),
                    u64::from(word(process, 4)) | u64::from(word(process, 8)) << 32,
                )
            })
            .collect()
    })
}

/// The little-endian word at `at` of `bytes`, or 0 past their end.
fn word(bytes: &[u8], at: usize) -> u32 {
    bytes
        .get(at..)
        .and_then(<[u8]>::first_chunk)
        .map_or(0, |word| u32::from_le_bytes(*word))
}

/// The rest of a record.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    /// The event with the tag `tag`, from its fields.
    fn event(&mut self, tag: u8) -> Option<Event<'a>> {
        Some(match tag {
            b'R' => Event::Read(None, self.next()?),
            b'i' => Event::Mapped(self.next()?),
            b'L' => Event::Listed(None, self.next()?),
            b'o' | b'l' | b'u' => {
                let held = Held {
                    index: self.number()?,
                    size: self.number()?,
                    changed: i64::from_le_bytes(self.take()?),
                    at: i64::from_le_bytes(self.take()?),
                };
                let path = self.next()?;
                match tag {
                    b'o' => Event::Read(Some(held), path),
                    b'l' => Event::Listed(Some(held), path),
                    _ => Event::Updated(held, path),
                }
            }
            b'S' => Event::Examined(self.next()?),
            b'm' | b'v' | b'b' | b'a' => {
                let (call, later, value, rest) = Call::split(self.0)?;
                self.0 = rest;
                let path = self.next()?;
                let validation = Validation::of(tag)?;
                if path.is_empty()
                    || later && matches!(validation, Validation::Before | Validation::After)
                    || call.directory_page() && validation != Validation::Repeat
                {
                    return None;
                }
                Event::Metadata(call, validation, later, value, path)
            }
            b'r' => {
                let volume = self.number()?;
                let id = self.take()?;
                let changed = i64::from_le_bytes(self.take()?);
                if id == [0; 16] || !(2..=4096).contains(&self.0.len()) {
                    return None;
                }
                let path = std::str::from_utf8(self.next()?).ok()?;
                Event::Projected {
                    volume,
                    id,
                    changed,
                    path,
                }
            }
            b'A' => Event::Absent(self.next()?),
            b'D' => Event::Denied(self.next()?),
            b'U' => Event::Refused(self.next()?),
            b'W' => Event::Written(self.next()?, None),
            b'w' => Event::Written(self.next()?, Some(Made::Directory)),
            b'y' => Event::Written(self.next()?, Some(Made::Link)),
            b'V' => Event::RefusedWrite(self.next()?),
            b'K' => Event::Linked(self.next()?),
            b'E' | b'e' => Event::Variable(self.next()?, tag == b'e'),
            b'N' => Event::Socket(self.next()?),
            b'I' => Event::Opened(self.number()?),
            b'Y' => Event::Listened(self.number()?),
            b'J' | b'T' | b'n' | b's' | b't' => Event::Joined(Joined {
                contact: match tag {
                    b'J' => Contact::Connect,
                    b'T' => Contact::Accept,
                    b'n' => Contact::Bind,
                    b's' => Contact::Send,
                    _ => Contact::Receive,
                },
                socket: self.number()?,
                time: self.number()?,
                local: self.address()?,
                remote: self.address()?,
            }),
            b'B' => Event::Closed(self.number()?, self.number()?),
            b'M' => Event::Peer(u32::from_le_bytes(self.take()?), self.number()?),
            b'Q' => Event::Searched(self.next()?),
            b'P' | b'X' => {
                let (token, dir, program) = (self.next()?, self.next()?, self.next()?);
                let count: usize = std::str::from_utf8(self.next()?).ok()?.parse().ok()?;
                let args = (0..count).map(|_| self.next()).collect::<Option<_>>()?;
                let interpreter = if self.0.is_empty() {
                    None
                } else {
                    let path = self.next()?;
                    if !path.starts_with(b"/") || path.len() > 512 || path.iter().any(u8::is_ascii_whitespace) {
                        return None;
                    }
                    Some(path)
                };
                Event::Start(Start {
                    token,
                    dir,
                    program,
                    args,
                    interpreter,
                    replaced: tag == b'X',
                })
            }
            b'F' => Event::Failed(self.next()?),
            b'C' => Event::Took(self.next()?),
            b'G' => Event::Foreign(self.next()?),
            b'O' => Event::Observed(self.next()?),
            b'j' => Event::MetadataLibrary(self.next()?),
            b'Z' => Event::End,
            _ => return None,
        })
    }

    /// The tag of the next event.
    fn tag(&mut self) -> Option<u8> {
        let (&tag, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(tag)
    }

    /// The next field, without its NUL byte.
    fn next(&mut self) -> Option<&'a [u8]> {
        let (field, rest) = self.0.split_at(self.0.iter().position(|&byte| byte == 0)?);
        self.0 = &rest[1..];
        Some(field)
    }

    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (bytes, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*bytes)
    }

    /// The next number of 8 bytes.
    fn number(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }

    /// The next address: its family, its port, its IP address, and the scope of family 6.
    fn address(&mut self) -> Option<SocketAddr> {
        let [family] = self.take()?;
        let port = u16::from_le_bytes(self.take()?);
        Some(match family {
            4 => SocketAddr::from((Ipv4Addr::from(self.take::<4>()?), port)),
            6 => {
                let ip = Ipv6Addr::from(self.take::<16>()?);
                SocketAddr::V6(SocketAddrV6::new(ip, port, 0, u32::from_le_bytes(self.take()?)))
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests;
