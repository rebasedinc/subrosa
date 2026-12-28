//! Repeats a native file metadata call with the link policy and field layout of its trace.

use crate::{
    digest::{B3, B3Stream},
    format::trace::{Call, Validation, metadata::digested},
};
use std::path::Path;

/// The first reply of one lookup to a run, and how the validator can check it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Reply {
    /// The state that the reply gave ([`state`]). Two states of one run that no write of the run made are a conflict.
    pub(crate) state: B3,
    /// The state that the reply keys for a later build ([`keyed`]).
    keyed: B3,
    /// Whether the reply holds the fields of an entry, and not the error of a lookup that failed.
    pub(crate) entry: bool,
    repeat: bool,
    compare_only: bool,
}

/// Why a lookup of a run gives no input. A difference between captured states takes precedence over an unavailable
/// sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Change {
    Unavailable,
    Other,
    /// The run saw two states that no write of its own made.
    Conflicting,
}

/// The access time in the packed fields. A four-byte error has no time.
fn access_time(call: Call) -> std::ops::Range<usize> {
    match call {
        #[cfg(target_os = "macos")]
        Call::Stat | Call::Lstat => 28..44,
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        Call::Stat | Call::Lstat => 68..84,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Call::Stat | Call::Lstat => 60..76,
        #[cfg(not(any(
            target_os = "macos",
            all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))
        )))]
        Call::Stat | Call::Lstat => 0..0,
        Call::Statx | Call::Lstatx => 62..74,
        Call::File | Call::Reparse => 12..20,
        Call::Basic | Call::Network | Call::All => 8..16,
        Call::FileId | Call::Directory64 | Call::Named64 | Call::RemoteDevice => 0..0,
        call => {
            assert!(!call.timed(), "each other reply holds no time");
            0..0
        }
    }
}

/// The digest of the packed fields `bytes` of a reply to `call`, with no access time. Each read of a file moves that
/// time, the read of the run too, so it is no input.
fn state(call: Call, bytes: &[u8]) -> B3 {
    let time = access_time(call);
    if time.end > bytes.len() {
        return B3::of(bytes);
    }
    let mut hash = B3Stream::default();
    hash.update(&bytes[..time.start]);
    hash.update(&bytes[time.end..]);
    hash.digest()
}

/// The state that the packed fields `bytes` of a reply to `call` key for a later build. A directory keys the fields
/// that no change of its entries moves: its identity, its mode, and its owner. Its times, its size, and its link count
/// follow its entries, and a run that lists the directory keys them. Each other reply keys its whole state.
fn keyed(call: Call, bytes: &[u8]) -> B3 {
    let Some(fields) = directory(call, bytes) else {
        return state(call, bytes);
    };
    let mut hash = B3Stream::default();
    hash.update(b"directory");
    for field in fields {
        hash.update(&field.to_le_bytes());
    }
    hash.digest()
}

/// Whether `reply`, the answer of the host to [`Call::Executable`], lets a process run the file. Windows has no such
/// right, so each file runs there.
pub(crate) fn runs(reply: Option<B3>) -> bool {
    cfg!(windows) || reply == Some(keyed(Call::Executable, &[1]))
}

/// Whether the packed reply `bytes` holds the fields of an entry. The four bytes of a native error show none.
fn entry(bytes: &[u8]) -> bool {
    bytes.len() != 4
}

/// The fields of a directory that no change of its entries moves: its volume, its file ID, its mode, its owner, and
/// its group. Windows gives its attributes for the mode, and an attribute lookup gives its creation time for the ID.
/// A field that the reply does not hold is `u64::MAX`. `None` for an error and for each other kind of file. Offsets
/// refer to the packed fields of `Call::copy`.
fn directory(call: Call, bytes: &[u8]) -> Option<[u64; 5]> {
    fn field<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
        bytes.get(at..)?.first_chunk().copied()
    }

    let word = |at| Some(u64::from(u32::from_le_bytes(field(bytes, at)?)));
    let wide = |at| Some(u64::from_le_bytes(field(bytes, at)?));
    match call {
        #[cfg(unix)]
        Call::Stat | Call::Lstat => {
            // These fields precede the first omitted alignment hole on each supported Unix ABI.
            let mode = libc::mode_t::from_le_bytes(field(bytes, std::mem::offset_of!(libc::stat, st_mode))?);
            if mode & libc::S_IFMT != libc::S_IFDIR {
                return None;
            }
            let device = if cfg!(target_os = "macos") { word(0)? } else { wide(0)? };
            let owner = word(std::mem::offset_of!(libc::stat, st_uid))?;
            let group = word(std::mem::offset_of!(libc::stat, st_gid))?;
            Some([device, wide(8)?, u64::from(mode), owner, group])
        }
        #[cfg(target_os = "linux")]
        Call::Statx | Call::Lstatx => {
            let returned = u32::from_le_bytes(field(bytes, 0)?);
            let identity = libc::STATX_TYPE | libc::STATX_INO;
            let mode = u32::from(u16::from_le_bytes(field(bytes, 28)?));
            if returned & identity != identity || mode & libc::S_IFMT != libc::S_IFDIR {
                return None;
            }
            let held = |flag, value: Option<u64>| match returned & flag != 0 {
                true => value,
                false => Some(u64::MAX),
            };
            Some([
                wide(118)?,
                wide(30)?,
                held(libc::STATX_MODE, Some(u64::from(mode)))?,
                held(libc::STATX_UID, word(std::mem::offset_of!(libc::statx, stx_uid)))?,
                held(libc::STATX_GID, word(std::mem::offset_of!(libc::statx, stx_gid)))?,
            ])
        }
        #[cfg(windows)]
        Call::File | Call::Reparse | Call::Basic | Call::Network | Call::All => {
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
            let (attributes, volume, id) = match call {
                Call::File | Call::Reparse => (word(0)?, word(28)?, wide(44)?),
                Call::Basic => (word(32)?, u64::MAX, wide(0)?),
                Call::All => (word(32)?, u64::MAX, wide(58)?),
                _ => (word(48)?, u64::MAX, wide(0)?),
            };
            (attributes & u64::from(FILE_ATTRIBUTE_DIRECTORY) != 0).then_some([
                volume,
                id,
                attributes,
                u64::MAX,
                u64::MAX,
            ])
        }
        _ => None,
    }
}

/// The state by which two replies of one run to `call` differ: each field but the access time for a path of the
/// `project` ([`state`]). For each other path it is the state that a reply keys ([`keyed`]). Another process can
/// change the entries of a directory outside the project at each moment, as in `/tmp`, and git examines each directory
/// above a workspace. So the times of such a directory show no second writer of the project.
pub(crate) fn seen(call: Call, bytes: &[u8], project: bool) -> B3 {
    match project {
        true => state(call, bytes),
        false => keyed(call, bytes),
    }
}

impl Reply {
    pub(crate) fn of(call: Call, validation: Validation, bytes: &[u8], project: bool) -> Self {
        Self {
            state: seen(call, bytes, project),
            keyed: keyed(call, bytes),
            entry: entry(bytes),
            repeat: validation == Validation::Repeat,
            compare_only: validation == Validation::Compare,
        }
    }

    /// Takes the policy of a later reply. Returns whether the policy is new, so an enclosing trace needs the reply.
    pub(crate) fn observe(&mut self, validation: Validation) -> bool {
        let policy = match validation {
            Validation::Repeat => &mut self.repeat,
            Validation::Compare => &mut self.compare_only,
            Validation::Before | Validation::After => return false,
        };
        !std::mem::replace(policy, true)
    }

    /// The state that the lookup keys after the run, or `None` for a path that the run wrote, which is no input.
    /// `further` holds each other state that the run saw, by a reply or by a sample before a write. `made` tells whether
    /// a write of the run made a state, and `beside` whether another run of the build wrote an entry of the directory at
    /// `path`. The lookup at `path` gives the state now, which a reply with no repeatable lookup does not have. A write
    /// of the run can move each field of an entry that stays. An entry that came or went after the reply gives the next
    /// run another answer, so the run keeps no result.
    ///
    /// Two entries that differ, and that no write of the run made, are two revisions of one input: a conflict. Two
    /// states of a directory that key the same differ by its entries alone, so with `beside` they are no conflict. An
    /// entry that came or went while the run looked is a change that its process saw. That run keeps no result, and
    /// its build goes on.
    pub(crate) fn settle(
        self,
        path: &Path,
        call: Call,
        further: &[Self],
        made: impl Fn(B3) -> bool,
        beside: impl Fn() -> bool,
    ) -> Result<Option<B3>, Change> {
        let outside = (std::iter::once(&self).chain(further)).filter(|reply| !made(reply.state));
        let same = |a: &Self, b: &Self| a.state == b.state || a.keyed == b.keyed && beside();
        let (mut first, mut held, mut changed) = (None, None, false);
        for reply in outside {
            if reply.entry && !same(held.get_or_insert(reply), reply) {
                return Err(Change::Conflicting);
            }
            changed |= !same(first.get_or_insert(reply), reply);
        }
        if changed {
            return Err(Change::Other);
        }
        if !self.repeat {
            return Err(Change::Unavailable);
        }
        match sample(path, call, |bytes| (keyed(call, bytes), entry(bytes))) {
            Some((now, _)) if now == self.keyed => Ok(Some(now)),
            Some((now, true)) if self.entry && made(now) => Ok(None),
            Some(_) => Err(Change::Other),
            None => Err(Change::Unavailable),
        }
    }

    /// The captured state that another path can reproduce under the original lookup policy.
    pub(crate) fn repeatable(self) -> Option<B3> {
        (!self.compare_only).then_some(self.keyed)
    }

    /// Each reply about this projected file came from a handle that only this execution can compare.
    #[cfg(windows)]
    pub(crate) fn same_execution(self) -> bool {
        self.compare_only && !self.repeat
    }
}

/// Repeats the query for a retained input, and gives the state that it keys ([`keyed`]). An unsupported call or path
/// gives no value.
pub(crate) fn observed(path: &Path, call: Call) -> Option<B3> {
    sample(path, call, |bytes| keyed(call, bytes))
}

/// The digest of the reply `text` to `call` for `path`, as the tracer records it ([`digested`]).
fn told(call: Call, path: &[u8], text: &[u8]) -> [u8; 32] {
    let mut hash = B3Stream::default();
    digested(call, path, text, |part| hash.update(part));
    *hash.digest().as_bytes()
}

/// Reads the extended attribute `key` of `path` into `value`, or the names of all its attributes with no key, and gives
/// the count of the bytes as the call does.
///
/// # Safety
///
/// `path` and `key` end with a NUL byte.
#[cfg(unix)]
#[expect(unsafe_code, reason = "foreign calls")]
unsafe fn attribute(
    path: *const libc::c_char,
    follow: bool,
    key: Option<*const libc::c_char>,
    value: &mut [u8],
) -> isize {
    let (buffer, len) = (value.as_mut_ptr(), value.len());
    #[cfg(target_os = "macos")]
    let options = if follow { 0 } else { libc::XATTR_NOFOLLOW };
    // SAFETY: the caller gives the names, and the buffer holds `len` bytes.
    unsafe {
        #[cfg(target_os = "macos")]
        match key {
            Some(key) => libc::getxattr(path, key, buffer.cast(), len, 0, options),
            None => libc::listxattr(path, buffer.cast(), len, options),
        }
        #[cfg(target_os = "linux")]
        match (key, follow) {
            (Some(key), true) => libc::getxattr(path, key, buffer.cast(), len),
            (Some(key), false) => libc::lgetxattr(path, key, buffer.cast(), len),
            (None, true) => libc::listxattr(path, buffer.cast(), len),
            (None, false) => libc::llistxattr(path, buffer.cast(), len),
        }
    }
}

#[cfg(unix)]
#[expect(unsafe_code, reason = "stat writes the native result that the tracer encoded")]
pub(crate) fn sample<T>(path: &Path, call: Call, take: impl FnOnce(&mut [u8]) -> T) -> Option<T> {
    use crate::format::trace::metadata::{NAMES, RIGHTS, part};
    use std::{
        mem::MaybeUninit,
        os::unix::ffi::{OsStrExt, OsStringExt},
    };
    let bytes = path.as_os_str().as_bytes();
    // The tracer admits paths of at most 4095 bytes. One stack buffer also supplies the closing NUL.
    let mut buffer = [MaybeUninit::<u8>::uninit(); 4096];
    if bytes.contains(&0) || bytes.len() >= buffer.len() {
        return None;
    }
    buffer[..bytes.len()].write_copy_of_slice(bytes);
    buffer[bytes.len()].write(0);
    let name = buffer.as_ptr().cast::<libc::c_char>();
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let mut extended = MaybeUninit::<libc::statx>::uninit();
    let granted: &[u8; 1] = &[1];
    let (result, buffer) = match call {
        Call::Link | Call::Real => {
            let text = match call {
                Call::Link => std::fs::read_link(path),
                _ => super::real(path),
            };
            let text = match text.map_err(|error| error.raw_os_error()) {
                Ok(text) => text.into_os_string().into_vec(),
                // The path is no link.
                Err(Some(libc::EINVAL)) if call == Call::Link => Vec::new(),
                Err(error) => return Some(take(&mut error?.to_le_bytes())),
            };
            return Some(take(&mut told(call, bytes, &text)));
        }
        Call::Attribute | Call::LinkAttribute => {
            // The NUL byte ends the path of the file, and starts the name of the attribute.
            let at = bytes.iter().rposition(|&byte| byte == b'/')?;
            buffer[at].write(0);
            let key = match &bytes[at + 1..] {
                NAMES => None,
                name if part(name) => Some(buffer[at + 1..].as_ptr().cast()),
                _ => return None,
            };
            // The longest value of Linux, and the most bytes that the names of one file take there.
            let mut value = vec![0; 1 << 16];
            // SAFETY: both names end with NUL.
            let size = unsafe { attribute(name, call == Call::Attribute, key, &mut value) };
            return Some(match usize::try_from(size) {
                Ok(size) => take(&mut told(call, bytes, value.get(..size)?)),
                Err(_) => take(&mut std::io::Error::last_os_error().raw_os_error()?.to_le_bytes()),
            });
        }
        Call::Readable | Call::Writable | Call::Executable => {
            let (mode, _) = RIGHTS.into_iter().find(|(_, right)| *right == call)?;
            // SAFETY: the name ends with NUL.
            (unsafe { libc::access(name, mode) }, granted.as_ptr())
        }
        Call::Stat | Call::Lstat => {
            let query = if call == Call::Stat { libc::stat } else { libc::lstat };
            // SAFETY: the name ends with NUL. The output holds one aligned stat.
            (unsafe { query(name, stat.as_mut_ptr()) }, stat.as_ptr().cast())
        }
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        Call::Statx | Call::Lstatx => {
            let flags = if call == Call::Statx {
                0
            } else {
                libc::AT_SYMLINK_NOFOLLOW
            };
            // SAFETY: the name ends with NUL. The output holds the Linux statx ABI.
            let result = unsafe {
                libc::syscall(
                    libc::SYS_statx,
                    libc::AT_FDCWD,
                    name,
                    flags,
                    libc::STATX_BASIC_STATS | libc::STATX_BTIME,
                    extended.as_mut_ptr(),
                )
            };
            (i32::from(result != 0), extended.as_ptr().cast())
        }
        _ => return None,
    };
    if result != 0 {
        return Some(take(&mut std::io::Error::last_os_error().raw_os_error()?.to_le_bytes()));
    }
    let mut fields = [0; 188];
    // SAFETY: the selected call initialized the fields in its matching buffer.
    Some(take(unsafe { call.copy(buffer, &mut fields) }?))
}

/// Reopens the original handle path with the same reparse policy, or repeats the original NT attribute query.
#[cfg(windows)]
#[expect(unsafe_code, reason = "the native information API fills its own result structure")]
fn sample<T>(path: &Path, call: Call, take: impl FnOnce(&mut [u8]) -> T) -> Option<T> {
    use crate::format::trace::metadata::nt::{NtQueryAttributesFile, NtQueryFullAttributesFile, Object, Unicode};
    use std::{
        ffi::OsStr,
        fs::OpenOptions,
        os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
        ptr,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        GetFileInformationByHandle,
    };

    // Eight aligned words hold the largest supported NT result. Only successful calls supply fields.
    let mut buffer = [0u64; 8];
    let output = buffer.as_mut_ptr().cast::<std::ffi::c_void>();
    let error = match call {
        Call::Directory64 | Call::Named64 => return directory64(path, call, take),
        Call::Listing => return listing(path, take),
        Call::Real => {
            // A record names a file without the verbatim prefix.
            let [path, real] = [path, &super::real(path).ok()?].map(|path| {
                let bytes = super::slashed_bytes(path);
                let rest = (bytes.strip_prefix(b"//?/UNC/")).or_else(|| bytes.strip_prefix(b"//?/"));
                rest.unwrap_or(&bytes).to_vec()
            });
            return Some(take(&mut told(call, &path, &real)));
        }
        Call::File | Call::Reparse | Call::FileId | Call::RemoteDevice | Call::All | Call::Link => {
            const _: () = assert!(size_of::<BY_HANDLE_FILE_INFORMATION>() == 52);
            let flags = if matches!(call, Call::Reparse | Call::Link) {
                FILE_FLAG_OPEN_REPARSE_POINT
            } else {
                0
            };
            let file = OpenOptions::new()
                .access_mode(0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | flags)
                .open(path)
                .ok()?;
            if call == Call::Link {
                use crate::format::trace::metadata::nt::{GET_REPARSE_POINT, NOT_A_REPARSE_POINT};
                use windows_sys::{
                    Wdk::Storage::FileSystem::NtFsControlFile,
                    Win32::{Storage::FileSystem::MAXIMUM_REPARSE_DATA_BUFFER_SIZE, System::IO::IO_STATUS_BLOCK},
                };
                let mut status = IO_STATUS_BLOCK::default();
                let mut text = vec![0u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize];
                // SAFETY: the synchronous file, the status, and the buffer of this size live through the call.
                let result = unsafe {
                    NtFsControlFile(
                        file.as_raw_handle(),
                        ptr::null_mut(),
                        None,
                        ptr::null(),
                        &raw mut status,
                        GET_REPARSE_POINT,
                        ptr::null(),
                        0,
                        text.as_mut_ptr().cast(),
                        MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
                    )
                };
                let text = match result.cast_unsigned() {
                    0 => text.get(..status.Information)?,
                    NOT_A_REPARSE_POINT => &[],
                    _ => return Some(take(&mut result.to_le_bytes())),
                };
                return Some(take(&mut told(call, &[], text)));
            }
            if call == Call::All {
                use crate::format::trace::metadata::nt::{ALL_BYTES, all_fields};
                use windows_sys::{
                    Wdk::Storage::FileSystem::{FileAllInformation, NtQueryInformationFile},
                    Win32::System::IO::IO_STATUS_BLOCK,
                };
                let mut status = IO_STATUS_BLOCK::default();
                let mut buffer = [0u64; ALL_BYTES as usize / 8];
                let info = buffer.as_mut_ptr().cast();
                // SAFETY: the synchronous file and aligned output live through the native query.
                let result = unsafe {
                    NtQueryInformationFile(
                        file.as_raw_handle(),
                        &raw mut status,
                        info,
                        ALL_BYTES,
                        FileAllInformation,
                    )
                };
                if !matches!(result.cast_unsigned(), 0 | 0x8000_0005)
                    // SAFETY: the completed query filled its status block and the returned number of bytes.
                    || !unsafe { all_fields(info.cast(), result, status.Information) }
                {
                    return None;
                }
                let mut fields = [0; 188];
                // SAFETY: all_fields checked the initialized fields before the copy excludes the padding.
                return Some(take(unsafe { call.copy(info.cast(), &mut fields) }?));
            }
            if call == Call::RemoteDevice {
                use windows_sys::{
                    Wdk::Storage::FileSystem::{FileIsRemoteDeviceInformation, NtQueryInformationFile},
                    Win32::System::IO::IO_STATUS_BLOCK,
                };
                let mut status = IO_STATUS_BLOCK::default();
                let mut value = [0u8; 1];
                // SAFETY: the synchronous file and its one-byte result live through the query.
                let result = unsafe {
                    NtQueryInformationFile(
                        file.as_raw_handle(),
                        &raw mut status,
                        value.as_mut_ptr().cast(),
                        1,
                        FileIsRemoteDeviceInformation,
                    )
                };
                return (result == 0 && status.Information == 1).then(|| take(&mut value));
            }
            if call == Call::FileId {
                let id = super::full_id(&file).ok()?;
                let mut bytes = [0; 24];
                bytes[..8].copy_from_slice(&id.VolumeSerialNumber.to_le_bytes());
                bytes[8..].copy_from_slice(&id.FileId.Identifier);
                return Some(take(&mut bytes));
            }
            // SAFETY: the file owns a live handle. The aligned output holds the 52-byte result.
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), output.cast()) } == 0 {
                return None;
            }
            0
        }
        Call::Basic | Call::Network => {
            // NT expects a counted name in the DOS device directory. Preserve each native code unit. Win32 resolves
            // each `.` and each `..` by name before a lookup, and no NT name holds them. The root of a project has
            // the name `.` in an observed set, and a path above the root has a name with `..`.
            let path = &super::normal(path);
            let mut units = [std::mem::MaybeUninit::<u16>::uninit(); 4096];
            let mut len = 0;
            use std::path::{Component, Prefix};
            let Component::Prefix(prefix) = path.components().next()? else {
                return None;
            };
            let (lead, skip) = match prefix.kind() {
                Prefix::Disk(_) => (r"\??\", 0),
                Prefix::UNC(..) => (r"\??\UNC\", 2),
                Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..) => (r"\??\", 4),
                _ => return None,
            };
            for unit in OsStr::new(lead)
                .encode_wide()
                .chain(path.as_os_str().encode_wide().skip(skip))
            {
                if unit == 0 {
                    return None;
                }
                units.get_mut(len)?.write(if unit == 47 { 92 } else { unit });
                len += 1;
            }
            let length = u16::try_from(len * 2).ok()?;
            let name = Unicode {
                len: length,
                capacity: length,
                text: units.as_ptr().cast(),
            };
            let object = Object {
                len: u32::try_from(size_of::<Object>()).ok()?,
                root: ptr::null_mut(),
                name: &raw const name,
                attributes: 64,
                security: ptr::null_mut(),
                quality: ptr::null_mut(),
            };
            let query = if call == Call::Basic {
                NtQueryAttributesFile
            } else {
                NtQueryFullAttributesFile
            };
            // SAFETY: the counted name lives through the synchronous query. Both native results fit in the output.
            unsafe { query(&raw const object, output) }
        }
        _ => return None,
    };
    if error != 0 {
        return (error < 0).then(|| take(&mut error.to_le_bytes()));
    }
    let mut fields = [0; 188];
    // SAFETY: success initialized the output fields of the selected native call.
    Some(take(unsafe { call.copy(output.cast(), &mut fields) }?))
}

/// Repeats the directory query of `path`: its parent with its last part as the search name. Gives the digest of the
/// names and the kinds of the entries that the query returns, in order, as the tracer takes it ([`Call::Listing`]).
/// A last part that ends with `|` and a count names a query that its program stopped after that many entries: the
/// digest takes that many, and no later one. No search name holds `|`.
/// `None` when the parent does not open, the query fails, or it returns more than [`LISTING_ENTRIES`] entries.
///
/// [`LISTING_ENTRIES`]: crate::format::trace::metadata::LISTING_ENTRIES
#[cfg(windows)]
#[expect(unsafe_code, reason = "the native directory query fills its own entries")]
fn listing<T>(path: &Path, take: impl FnOnce(&mut [u8]) -> T) -> Option<T> {
    use crate::format::trace::metadata::{DIRECTORY_BYTES, LISTING_ENTRIES, listed_entry};
    use std::{
        fs::OpenOptions,
        os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
        ptr,
    };
    use windows_sys::{
        Wdk::Storage::FileSystem::NtQueryDirectoryFile,
        Win32::{
            Foundation::{STATUS_NO_MORE_FILES, STATUS_NO_SUCH_FILE, UNICODE_STRING},
            Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY},
            System::IO::IO_STATUS_BLOCK,
        },
    };

    let mut search = path.file_name()?.encode_wide().collect::<Vec<_>>();
    let most = match search.iter().rposition(|&unit| unit == u16::from(b'|')) {
        Some(at) => {
            let count = String::from_utf16(&search[at + 1..]).ok()?.parse::<u32>().ok()?;
            search.truncate(at);
            Some(count)
        }
        None => None,
    };
    let len = u16::try_from(search.len().checked_mul(2)?).ok()?;
    let name = UNICODE_STRING {
        Length: len,
        MaximumLength: len,
        Buffer: search.as_mut_ptr(),
    };
    let directory = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path.parent()?)
        .ok()?;
    // FileDirectoryInformation (1): the attributes at offset 56, the bytes of the name at 60, and the name at 64. A
    // search name selects the same entries in each class, and this one reads no short name. Keep the 64 KiB of aligned
    // entries off the stack of the thread.
    let mut words = vec![0u64; DIRECTORY_BYTES / 8];
    let (mut hash, mut out, mut entries, mut first) = (B3Stream::default(), [0; 513], 0, true);
    'query: loop {
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: the directory is synchronous. The aligned entries, the status, and the counted name live through the
        // call. Only the first call takes the search name.
        let result = unsafe {
            NtQueryDirectoryFile(
                directory.as_raw_handle(),
                ptr::null_mut(),
                None,
                ptr::null(),
                &raw mut status,
                words.as_mut_ptr().cast(),
                u32::try_from(DIRECTORY_BYTES).ok()?,
                1,
                false,
                if first { &raw const name } else { ptr::null() },
                first,
            )
        };
        match result {
            0 => {}
            STATUS_NO_MORE_FILES => break,
            STATUS_NO_SUCH_FILE if first => break,
            _ => return None,
        }
        first = false;
        // SAFETY: the call filled the bytes that its status counts, which fit in the entries.
        let reply =
            unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), status.Information.min(DIRECTORY_BYTES)) };
        let mut at = 0;
        loop {
            let entry = reply.get(at..).filter(|entry| entry.len() >= 64)?;
            let word = |at: usize| Some(u32::from_le_bytes(*entry.get(at..)?.first_chunk()?));
            let (next, attributes, size) = (word(0)? as usize, word(56)?, word(60)? as usize);
            hash.update(listed_entry(entry.get(64..64 + size)?, attributes, &mut out)?);
            entries += 1;
            if entries > LISTING_ENTRIES {
                return None;
            }
            if most == Some(entries) {
                break 'query;
            }
            if next == 0 {
                break;
            }
            at += next;
        }
    }
    let mut digest = *hash.digest().as_bytes();
    Some(take(&mut digest))
}

/// Repeats one complete Windows class 78 lookup on a separate synchronous directory handle.
/// A second page means the captured page cannot prove the complete enumeration.
#[cfg(windows)]
fn directory64<T>(path: &Path, call: Call, take: impl FnOnce(&mut [u8]) -> T) -> Option<T> {
    use crate::format::trace::metadata::{DIRECTORY_BYTES, directory_fields};
    use std::{
        fs::OpenOptions,
        os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
        ptr,
    };
    use windows_sys::{
        Wdk::Storage::FileSystem::NtQueryDirectoryFile,
        Win32::{
            Foundation::{STATUS_NO_MORE_FILES, UNICODE_STRING},
            Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY},
            System::IO::IO_STATUS_BLOCK,
        },
    };

    let (parent, mut filter) = match call {
        Call::Named64 => (path.parent()?, path.file_name()?.encode_wide().collect::<Vec<_>>()),
        Call::Directory64 => (path, Vec::new()),
        _ => return None,
    };
    let len = u16::try_from(filter.len().checked_mul(2)?).ok()?;
    let name = UNICODE_STRING {
        Length: len,
        MaximumLength: len,
        Buffer: filter.as_mut_ptr(),
    };
    let directory = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(parent)
        .ok()?;
    // The native structure requires eight-byte alignment. Keep the 64 KiB buffer off the thread's stack.
    // One exact name holds at most 255 UTF-16 units after its 80-byte header.
    const ONE_ENTRY: usize = (80_usize + 2 * 255).div_ceil(8);
    let capacity = if len == 0 { DIRECTORY_BYTES / 8 } else { ONE_ENTRY };
    let mut words = vec![0u64; capacity];
    let mut status = IO_STATUS_BLOCK::default();
    let query = |out: &mut [u64], status: &mut IO_STATUS_BLOCK, first: bool| {
        let pattern = if first && len != 0 {
            &raw const name
        } else {
            ptr::null()
        };
        #[expect(
            unsafe_code,
            reason = "the native query reproduces the compiler's exact directory information class"
        )]
        // SAFETY: the directory is synchronous. The aligned result, status, and counted name live through the call.
        unsafe {
            NtQueryDirectoryFile(
                directory.as_raw_handle(),
                ptr::null_mut(),
                None,
                ptr::null(),
                status,
                out.as_mut_ptr().cast(),
                u32::try_from(size_of_val(out)).expect("a directory query holds at most 64 KiB"),
                78,
                false,
                pattern,
                first,
            )
        }
    };
    if query(&mut words, &mut status, true) != 0 || !(82..=size_of_val(words.as_slice())).contains(&status.Information)
    {
        return None;
    }
    let bytes = status.Information;
    let mut end = [0u64; ONE_ENTRY];
    if query(&mut end, &mut status, false) != STATUS_NO_MORE_FILES {
        return None;
    }
    let data = words.as_mut_ptr().cast::<u8>();
    let (mut end, mut exact) = (0, true);
    // SAFETY: the first query filled each field and counted name. Each write touches only padding outside those fields.
    #[expect(unsafe_code, reason = "native directory entries contain alignment padding")]
    unsafe {
        let valid = directory_fields(data, bytes, |at, entry| {
            data.add(end).write_bytes(0, at - end);
            end = at + entry.len();
            if call == Call::Named64 {
                exact &= at == 0
                    && entry[80..]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .copied()
                        .map(u16::from_le_bytes)
                        .eq(filter.iter().copied());
            }
        });
        if !valid || !exact {
            return None;
        }
        data.add(end).write_bytes(0, bytes - end);
        Some(take(std::slice::from_raw_parts_mut(data, bytes)))
    }
}

// Check the trace field boundaries against the native headers compiled for each target.
#[cfg(target_os = "macos")]
const _: () = {
    use std::mem::offset_of;
    assert!(
        size_of::<libc::dev_t>() == 4 && offset_of!(libc::stat, st_dev) == 0 && offset_of!(libc::stat, st_ino) == 8
    );
    assert!(offset_of!(libc::stat, st_rdev) == 24 && offset_of!(libc::stat, st_atime) == 32);
    assert!(offset_of!(libc::stat, st_gen) == 120);
};

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
const _: () = {
    use std::mem::offset_of;
    assert!(
        size_of::<libc::dev_t>() == 8 && offset_of!(libc::stat, st_dev) == 0 && offset_of!(libc::stat, st_ino) == 8
    );
    assert!(offset_of!(libc::stat, st_atime) == 72 && offset_of!(libc::stat, st_ctime_nsec) == 112);
    #[cfg(target_arch = "x86_64")]
    assert!(offset_of!(libc::stat, st_gid) == 32 && offset_of!(libc::stat, st_rdev) == 40);
    #[cfg(target_arch = "aarch64")]
    assert!(
        offset_of!(libc::stat, st_rdev) == 32
            && offset_of!(libc::stat, st_size) == 48
            && offset_of!(libc::stat, st_blksize) == 56
            && offset_of!(libc::stat, st_blocks) == 64
    );
    assert!(offset_of!(libc::statx, stx_mode) == 28 && offset_of!(libc::statx, stx_ino) == 32);
    assert!(offset_of!(libc::statx, stx_dev_major) == 136 && offset_of!(libc::statx, stx_dev_minor) == 140);
    assert!(
        offset_of!(libc::statx, stx_atime) == 64
            && offset_of!(libc::statx, stx_btime) == 80
            && offset_of!(libc::statx, stx_ctime) == 96
            && offset_of!(libc::statx, stx_mtime) == 112
    );
    assert!(
        offset_of!(libc::statx, stx_rdev_major) == 128 && offset_of!(libc::statx, stx_atomic_write_unit_max_opt) == 184
    );
};
