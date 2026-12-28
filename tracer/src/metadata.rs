//! Native file metadata returned to a process. Each trace field has the byte order of the supported little-endian hosts.

/// A native file on its volume. Windows supplies all 16 bytes of FILE_ID_128.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub(crate) struct Identity {
    /// The device or volume serial.
    pub(crate) volume: u64,
    /// The native file ID. A Unix inode occupies the first eight little-endian bytes.
    pub(crate) file: [u8; 16],
}

impl core::str::FromStr for Identity {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() != 48 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(());
        }
        let (volume, file) = text.split_at_checked(16).ok_or(())?;
        let volume = u64::from_str_radix(volume, 16).map_err(|_| ())?;
        let file = u128::from_str_radix(file, 16).map_err(|_| ())?.to_le_bytes();
        (file != [0; 16]).then_some(Self { volume, file }).ok_or(())
    }
}

impl Identity {
    #[cfg(unix)]
    pub(crate) const fn unix(volume: u64, inode: u64) -> Self {
        Self {
            volume,
            file: (inode as u128).to_le_bytes(),
        }
    }
}

impl core::fmt::Display for Identity {
    fn fmt(&self, output: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(output, "{:016x}{:032x}", self.volume, u128::from_le_bytes(self.file))
    }
}

/// The distinct saved and private files that held this version of a draft input.
#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DraftFile {
    pub(crate) saved: Identity,
    pub(crate) private: Identity,
    pub(crate) changed: i64,
}

/// Native launch arguments for one stock compiler that can read an unchanged private crate root.
#[cfg(windows)]
#[repr(C)]
#[derive(Debug)]
pub(crate) struct DraftReader {
    pub(crate) source: DraftFile,
    /// The UTF-8 private path in the spelling of the trace, followed by a zero.
    pub(crate) logical: [u8; 4096],
    /// The absolute saved path for CreateFileW, followed by a zero.
    pub(crate) saved: [u16; 4096],
}

/// The native API and its one-byte tag in a metadata refusal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum FileApi {
    /// Basic attributes by path.
    NtQueryAttributesFile = b'A',
    /// Full attributes by path.
    NtQueryFullAttributesFile = b'N',
    /// The Win32 file information by handle.
    GetFileInformationByHandle = b'F',
    /// An extended Win32 information class.
    GetFileInformationByHandleEx = b'E',
    /// A native information class by handle.
    NtQueryInformationFile = b'I',
    /// Directory entries from a native query.
    NtQueryDirectoryFile = b'D',
    /// Directory entries from a query with flags.
    NtQueryDirectoryFileEx = b'X',
}

impl FileApi {
    /// Decodes one file API tag.
    pub const fn of(tag: u8) -> Option<Self> {
        Some(match tag {
            b'A' => Self::NtQueryAttributesFile,
            b'N' => Self::NtQueryFullAttributesFile,
            b'F' => Self::GetFileInformationByHandle,
            b'E' => Self::GetFileInformationByHandleEx,
            b'I' => Self::NtQueryInformationFile,
            b'D' => Self::NtQueryDirectoryFile,
            b'X' => Self::NtQueryDirectoryFileEx,
            _ => return None,
        })
    }
}

/// A Windows query whose returned metadata the validator cannot reproduce.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileQuery {
    /// The native API tag in the trace format.
    pub api: FileApi,
    /// The information class passed to that API.
    pub class: u32,
    /// The returned NT status or Win32 error.
    pub status: u32,
    /// The output buffer capacity in bytes.
    pub capacity: u32,
    /// The directory query flags or object attributes.
    pub flags: u32,
}

/// How the original lookup can be checked. Each event carries the fields of one native reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Validation {
    /// The validator can repeat the lookup at the named path.
    Repeat = b'm',
    /// Only another reply from this execution can be compared with this one.
    Compare = b'v',
    /// The tracer sampled the directory before the image changed one of its entries. The image received no reply.
    Before = b'b',
    /// The tracer sampled the directory after that change: a state that the image made.
    After = b'a',
}

impl Validation {
    pub(crate) const fn of(tag: u8) -> Option<Self> {
        Some(match tag {
            b'm' => Self::Repeat,
            b'v' => Self::Compare,
            b'b' => Self::Before,
            b'a' => Self::After,
            _ => return None,
        })
    }
}

/// The bit of the operation byte of a reply that code which the image loaded after its start received, as a proc macro
/// that rustc loads receives the replies of its own calls. A sample of the tracer never holds it.
pub const LATER: u8 = 0x80;

/// The native operation. The same tag identifies its validation in a retained path set.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum Call {
    /// POSIX stat, following the last link.
    Stat = 8,
    /// POSIX lstat, examining the last link.
    Lstat,
    /// Linux statx with STATX_BASIC_STATS | STATX_BTIME.
    Statx,
    /// The same statx with AT_SYMLINK_NOFOLLOW.
    Lstatx,
    /// Windows BY_HANDLE_FILE_INFORMATION from a handle opened through its last reparse point.
    File,
    /// The same information from a handle opened on the reparse point itself.
    Reparse,
    /// Windows FILE_BASIC_INFORMATION from NtQueryAttributesFile.
    Basic,
    /// Windows FILE_NETWORK_OPEN_INFORMATION from NtQueryFullAttributesFile.
    Network,
    /// Windows FILE_ID_INFO with its full volume serial and file ID.
    FileId,
    /// One complete, ordered Windows class 78 directory listing.
    Directory64,
    /// A Windows class 78 lookup of one exact name in its parent directory.
    Named64,
    /// The one-byte IsRemote field of Windows FILE_IS_REMOTE_DEVICE_INFORMATION.
    RemoteDevice,
    /// The BLAKE3 digest of the entries that one complete Windows directory query returned, in order (`listed_entry`).
    /// Its path is the directory, `/`, and the search name of the query, which is `*` for a query with none. A query
    /// that its program stopped early has `|` and the count of the entries that it returned after the search name,
    /// which no search name holds, and the digest of those entries.
    Listing,
    /// File fields and the returned name prefix of a Windows FILE_ALL_INFORMATION with its fixed ABI size.
    All,
    /// The BLAKE3 digest of the text of a link. A path that is no link has no text.
    Link,
    /// The BLAKE3 digest of the way from a path to its real path.
    Real,
    /// The byte 1: POSIX access gave the right to read.
    Readable,
    /// The same reply for the right to write.
    Writable,
    /// The same reply for the right to execute, and for the start of a program.
    Executable,
    /// The BLAKE3 digest of the value of an extended attribute (POSIX `getxattr`), following the last link. Its path is
    /// the file, `/`, and the name of the attribute. The name `*` stands for the names of all attributes of the
    /// file, in the order of the host.
    Attribute,
    /// The same reply about the last link itself.
    LinkAttribute,
}

impl Call {
    pub(crate) const fn of(tag: u8) -> Option<Self> {
        Some(match tag {
            8 => Self::Stat,
            9 => Self::Lstat,
            10 => Self::Statx,
            11 => Self::Lstatx,
            12 => Self::File,
            13 => Self::Reparse,
            14 => Self::Basic,
            15 => Self::Network,
            16 => Self::FileId,
            17 => Self::Directory64,
            18 => Self::Named64,
            19 => Self::RemoteDevice,
            20 => Self::Listing,
            21 => Self::All,
            22 => Self::Link,
            23 => Self::Real,
            24 => Self::Readable,
            25 => Self::Writable,
            26 => Self::Executable,
            27 => Self::Attribute,
            28 => Self::LinkAttribute,
            _ => return None,
        })
    }

    /// The initialized fields of the native result, in ABI order. Exclude alignment holes and reserved fields.
    const fn fields(self) -> &'static [(u8, u8)] {
        match self {
            #[cfg(target_os = "macos")]
            Self::Stat | Self::Lstat => &[(0, 28), (32, 124)],
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Stat | Self::Lstat => &[(0, 36), (40, 120)],
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Self::Stat | Self::Lstat => &[(0, 40), (48, 60), (64, 120)],
            Self::Statx | Self::Lstatx => &[(0, 30), (32, 76), (80, 92), (96, 108), (112, 124), (128, 188)],
            Self::File | Self::Reparse => &[(0, 52)],
            Self::Basic => &[(0, 36)],
            Self::FileId => &[(0, 24)],
            Self::RemoteDevice | Self::Readable | Self::Writable | Self::Executable => &[(0, 1)],
            Self::Listing | Self::Link | Self::Real | Self::Attribute | Self::LinkAttribute => &[(0, 32)],
            Self::Directory64 | Self::Named64 => &[],
            Self::Network => &[(0, 52)],
            Self::All => &[(0, 36), (40, 62), (64, 76), (92, 104)],
            #[cfg(not(any(
                target_os = "macos",
                all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))
            )))]
            Self::Stat | Self::Lstat => &[],
        }
    }

    /// Copies only the named fields. A statx result with an unknown mask cannot prove which fields its caller received.
    ///
    /// # Safety
    ///
    /// `buffer` points to the successful result of this operation on the current host.
    pub(crate) unsafe fn copy(self, buffer: *const u8, into: &mut [u8; 188]) -> Option<&mut [u8]> {
        if matches!(self, Self::Statx | Self::Lstatx) {
            // SAFETY: the first four bytes of a successful statx hold its result mask.
            let mask = u32::from_le_bytes(unsafe { *buffer.cast::<[u8; 4]>() });
            if mask & !0x3ffff != 0 {
                return None;
            }
        }
        let mut len = 0;
        for &(start, end) in self.fields() {
            let n = usize::from(end - start);
            // SAFETY: the ABI supplies these named fields on success. No range includes padding.
            let bytes = unsafe { core::slice::from_raw_parts(buffer.add(usize::from(start)), n) };
            into[len..len + n].copy_from_slice(bytes);
            len += n;
        }
        (len != 0).then_some(&mut into[..len])
    }

    /// Whether this operation has a four-byte length and ordered directory entries.
    pub(crate) const fn directory_page(self) -> bool {
        matches!(self, Self::Directory64 | Self::Named64)
    }

    /// Takes the operation, whether later code received the reply ([`LATER`]), the byte count, and the result before the
    /// NUL-terminated path. A failure holds the native i32 error.
    pub(crate) fn split(bytes: &[u8]) -> Option<(Self, bool, &[u8], &[u8])> {
        let (&tag, bytes) = bytes.split_first()?;
        let call = Self::of(tag & !LATER)?;
        if call.directory_page() {
            let (length, bytes) = bytes.split_first_chunk()?;
            let (page, rest) = bytes.split_at_checked(u32::from_le_bytes(*length) as usize)?;
            let (mut end, mut canonical) = (0, true);
            // SAFETY: every byte of this persisted frame is initialized.
            let valid = unsafe {
                directory_fields(page.as_ptr(), page.len(), |at, fields| {
                    canonical &= page[end..at].iter().all(|&byte| byte == 0);
                    end = at + fields.len();
                })
            };
            return (valid && canonical && page[end..].iter().all(|&byte| byte == 0)).then_some((
                call,
                tag & LATER != 0,
                page,
                rest,
            ));
        }
        let (&len, bytes) = bytes.split_first()?;
        let (value, rest) = bytes.split_at_checked(usize::from(len))?;
        let valid = match value {
            [a, b, c, d] => a | b | c | d != 0,
            _ => len != 0 && call.fields().iter().map(|(a, b)| b - a).sum::<u8>() == len,
        };
        valid.then_some((call, tag & LATER != 0, value, rest))
    }
}

/// Each right that POSIX access checks: its bit in the mode, and the call of its reply.
#[cfg(unix)]
pub(crate) const RIGHTS: [(core::ffi::c_int, Call); 3] =
    [(4, Call::Readable), (2, Call::Writable), (1, Call::Executable)];

/// The last part of the path of a reply that gave the names of the attributes of a file ([`Call::Attribute`]).
pub(crate) const NAMES: &[u8] = b"*";
/// The attribute that names the application that wrote a file. macOS sets it, and a user can neither change nor remove
/// it. Two checkouts of two applications differ in it, so it is no input.
pub(crate) const PROVENANCE: &[u8] = b"com.apple.provenance";

/// Whether the path of a reply can end with the attribute `name`, as one part that names no other place.
#[cfg(unix)]
pub(crate) fn part(name: &[u8]) -> bool {
    !matches!(name, b"" | b"." | b".." | NAMES) && !name.contains(&b'/')
}

/// Gives `take` the input of the digest of a reply to `call` for `path`. For [`Call::Link`], it is the text of the link:
/// on Windows, its whole reparse data. For an attribute, it is the value. For the names of attributes, it is each name
/// other than [`PROVENANCE`].
/// For [`Call::Real`], `text` is the real path. Its input is the way there from `path`: `../` for each part of `path`
/// after the last directory that both share, then the other parts of `text`. So each checkout gives an equal digest for
/// a link into the checkout.
pub(crate) fn digested(call: Call, path: &[u8], text: &[u8], mut take: impl FnMut(&[u8])) {
    match call {
        Call::Real => {}
        Call::Attribute | Call::LinkAttribute if path.ends_with(NAMES) => {
            let names = text.split_inclusive(|&byte| byte == 0);
            return names
                .filter(|name| name.strip_suffix(b"\0") != Some(PROVENANCE))
                .for_each(take);
        }
        _ => return take(text),
    }
    let parts = |path| <[u8]>::split(path, |&byte| byte == b'/').filter(|part| !matches!(*part, b"" | b"."));
    let (mut path, mut real) = (parts(path).peekable(), parts(text).peekable());
    while path.peek().is_some_and(|part| real.next_if_eq(part).is_some()) {
        path.next();
    }
    path.for_each(|_| take(b"../"));
    real.for_each(|part| {
        take(part);
        take(b"/");
    });
}

/// The largest single directory reply that can prove a whole lookup, in bytes.
pub(crate) const DIRECTORY_BYTES: usize = 64 * 1024;

/// The most entries of one directory query that a listing digest takes ([`Call::Listing`]).
#[cfg(windows)]
pub(crate) const LISTING_ENTRIES: u32 = 1 << 20;

/// The bytes that a listing digest takes for one entry of a directory query ([`Call::Listing`]): the bytes of its
/// UTF-16 name as a little-endian `u16`, the name, and its kind in one byte. Bit 0 marks a directory, and bit 1 a
/// reparse point. Each information class of a directory entry holds the attributes at offset 56, after the times and
/// the sizes. `None` for a name of more than 255 units, or of an odd byte count.
#[cfg(windows)]
pub(crate) fn listed_entry<'o>(name: &[u8], attributes: u32, out: &'o mut [u8; 513]) -> Option<&'o [u8]> {
    let len = u16::try_from(name.len())
        .ok()
        .filter(|&len| len <= 510 && len % 2 == 0)?;
    let end = 2 + name.len();
    out[..2].copy_from_slice(&len.to_le_bytes());
    out[2..end].copy_from_slice(name);
    out[end] = u8::from(attributes & 0x10 != 0) | u8::from(attributes & 0x400 != 0) << 1;
    Some(&out[..=end])
}

/// Visits the defined bytes of each FILE_ID_64_EXTD_DIR_INFORMATION entry in returned order.
/// Windows aligns the next entry to eight bytes. It can leave the padding uninitialized.
///
/// # Safety
///
/// `data` points to `len` readable bytes. Every complete native header and its counted name must be initialized.
pub(crate) unsafe fn directory_fields(data: *const u8, len: usize, mut visit: impl FnMut(usize, &[u8])) -> bool {
    if !(82..=DIRECTORY_BYTES).contains(&len) {
        return false;
    }
    let mut at = 0;
    while len - at >= 80 {
        // SAFETY: the remaining bytes contain a complete 80-byte header. It has no alignment holes.
        let header = unsafe { &*data.add(at).cast::<[u8; 80]>() };
        let word = |at| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]) as usize;
        let (next, name) = (word(0), word(60));
        if !(2..=510).contains(&name) || !name.is_multiple_of(2) || 80 + name > len - at {
            return false;
        }
        let used = 80 + name;
        // SAFETY: the counted UTF-16 name follows this initialized header and fits within the reply.
        visit(at, unsafe { core::slice::from_raw_parts(data.add(at), used) });
        let stride = used.next_multiple_of(8);
        if next == 0 {
            return len - at <= stride;
        }
        if next != stride || next > len - at {
            return false;
        }
        at += next;
    }
    false
}

/// The NT path lookup ABI shared by the tracer and its validator.
#[cfg(windows)]
pub(crate) mod nt {
    use core::ffi::c_void;

    type Handle = *mut c_void;
    #[repr(C)]
    pub(crate) struct Unicode {
        pub(crate) len: u16,
        pub(crate) capacity: u16,
        pub(crate) text: *const u16,
    }

    #[repr(C)]
    pub(crate) struct Object {
        pub(crate) len: u32,
        pub(crate) root: Handle,
        pub(crate) name: *const Unicode,
        pub(crate) attributes: u32,
        pub(crate) security: Handle,
        pub(crate) quality: Handle,
    }

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        pub(crate) fn NtQueryAttributesFile(object: *const Object, info: Handle) -> i32;
        pub(crate) fn NtQueryFullAttributesFile(object: *const Object, info: Handle) -> i32;
    }

    /// The fixed Windows ABI size of FILE_ALL_INFORMATION, including two UTF-16 name units.
    pub(crate) const ALL_BYTES: u32 = 104;

    /// A reply that filled the fixed structure and its four name bytes. Windows sets BUFFER_OVERFLOW
    /// when the remaining name did not fit. Each status must agree with the returned full name length.
    ///
    /// # Safety
    ///
    /// `info` points to `written` initialized output bytes from the native call, apart from ABI padding.
    pub(crate) unsafe fn all_fields(info: *const u8, status: i32, written: usize) -> bool {
        if written != ALL_BYTES as usize || info.is_null() {
            return false;
        }
        // SAFETY: the returned header contains the four-byte length of its UTF-16 file name at offset 96.
        let name = unsafe { info.add(96).cast::<u32>().read_unaligned() };
        matches!((status.cast_unsigned(), name), (0, 4) | (0x8000_0005, 6..)) && name.is_multiple_of(2)
    }

    /// `STATUS_ACCESS_DENIED`.
    pub(crate) const ACCESS_DENIED: u32 = 0xc000_0022;
    /// `FSCTL_GET_REPARSE_POINT`, which gives the text of a link.
    pub(crate) const GET_REPARSE_POINT: u32 = 0x0009_00a8;
    /// `STATUS_NOT_A_REPARSE_POINT`: the file is no link.
    pub(crate) const NOT_A_REPARSE_POINT: u32 = 0xc000_0275;

    /// The tag of a lookup of the attributes of a path that gave `status`, by the class that the stat of subrosa gives
    /// again at the next build: `S` for a path that exists, also a directory where the lookup asked for a file, `A` for
    /// no such file, path, share, or host, and for a name that Windows refuses as invalid, which the stat of std takes
    /// as no entry too, and `D` for a path that Windows denies the process. `?` for each other status: a sharing
    /// violation, a delete in progress, or an unknown status. Each is transient, so the tracer takes it as a gap for a
    /// file, and as nothing for a pipe or a device.
    pub(crate) const fn looked(status: i32) -> u8 {
        match status.cast_unsigned() {
            _ if status >= 0 => b'S',
            0xc000_00ba => b'S',
            0xc000_000f | 0xc000_0033 | 0xc000_0034 | 0xc000_003a | 0xc000_00cc | 0xc000_00be => b'A',
            ACCESS_DENIED => b'D',
            _ => b'?',
        }
    }
}
