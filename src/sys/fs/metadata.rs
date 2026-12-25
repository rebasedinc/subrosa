//! The metadata of an entry, and the reads that take it with the bytes of a file.

use crate::{
    digest::B3,
    sys::rt::{Budget, Bytes, Filling},
};
use std::{fs, io, path::Path};

/// What an entry is, after following symlinks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// A file.
    File,
    /// A directory.
    Dir,
    /// Anything else, including a broken symlink.
    Other,
}

/// What a stat call observed.
#[derive(Clone, Copy, Debug)]
pub struct Metadata {
    /// The entry's kind.
    pub kind: EntryKind,
    /// Device, inode, size, modification and change times (ns since the Unix epoch), and mode. On Windows the device
    /// is the volume serial, the inode is the file index, the change time is `ChangeTime`, and the mode holds the
    /// attributes. A directory listing or the basic fallback for an inaccessible entry has no identity.
    /// That fallback uses the later of the creation and modification times for the change time.
    pub tuple: Tuple,
}

/// The stat tuple of an entry (see [`Metadata`]).
pub type Tuple = (u64, u64, u64, i64, i64, u32);

/// What a write through a hard link moves of a file of the store: its size, its modification time, and its rights.
/// The rights leave out the write access of the owner, which a placement for the user gives (`share`). Windows
/// keeps no rights, so they are zero there. A new link, a rename, and a new boot move none of the three.
pub type Stat = (u64, i64, u32);

/// How close (ns) a modification may come to a stat before the stat cannot show a later edit: the coarsest timestamp
/// granularity in use (FAT).
pub(crate) const RACY_NS: i64 = 2_000_000_000;

impl Metadata {
    /// The time of the last change of the entry, in ns since the Unix epoch: its change time, which each write, rename,
    /// change of times, and change of rights moves.
    #[must_use]
    pub const fn changed(&self) -> i64 {
        self.tuple.4
    }

    pub(crate) fn of(metadata: &fs::Metadata) -> Self {
        Self {
            kind: kind(metadata.file_type()),
            tuple: tuple(metadata),
        }
    }

    /// The part of the stat that a write through a hard link moves ([`Stat`]).
    #[must_use]
    pub const fn stat(&self) -> Stat {
        let (_, _, size, modified, _, mode) = self.tuple;
        (size, modified, if cfg!(unix) { mode & 0o7577 } else { 0 })
    }

    pub(crate) fn of_file(file: &fs::File) -> io::Result<Self> {
        Self::with_links(file).map(|(stat, _)| stat)
    }

    #[cfg(unix)]
    pub(crate) fn with_links(file: &fs::File) -> io::Result<(Self, u64)> {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok((Self::of(&metadata), metadata.nlink()))
    }

    /// The metadata of the open file `file`, with its volume serial, its file index, and its `ChangeTime`: one query
    /// more than the stat of std, which reads no change time.
    #[cfg(windows)]
    pub(crate) fn with_links(file: &fs::File) -> io::Result<(Self, u64)> {
        use std::os::windows::io::AsRawHandle;

        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        #[expect(
            unsafe_code,
            reason = "the native API reads the identity and attributes of the open file"
        )]
        // SAFETY: the open file owns the handle. The call initializes the specified record on success.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let basic = basic(file)?;
        let kind = match info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY {
            0 => EntryKind::File,
            _ => EntryKind::Dir,
        };
        let tuple = (
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
            from_windows(basic.LastWriteTime),
            from_windows(basic.ChangeTime),
            info.dwFileAttributes,
        );
        Ok((Self { kind, tuple }, u64::from(info.nNumberOfLinks)))
    }
}

#[cfg(windows)]
pub(super) fn basic(file: &fs::File) -> io::Result<windows_sys::Win32::Storage::FileSystem::FILE_BASIC_INFO> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx};
    let mut info = FILE_BASIC_INFO::default();
    let size = u32::try_from(size_of::<FILE_BASIC_INFO>()).map_err(io::Error::other)?;
    // SAFETY: the open file owns the handle. The output matches its class and size.
    #[expect(unsafe_code, reason = "the native API supplies the change time of the file")]
    if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo, (&raw mut info).cast(), size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

#[cfg(windows)]
pub(super) fn source_times(path: &Path) -> io::Result<(super::FileId, [i64; 4])> {
    let (file, info) = super::information(path, 0)?;
    Ok((super::file_identity(&file, &info)?, times(&file)?))
}

#[cfg(windows)]
pub(super) fn times(file: &fs::File) -> io::Result<[i64; 4]> {
    let info = basic(file)?;
    Ok([
        info.CreationTime,
        info.LastAccessTime,
        info.LastWriteTime,
        info.ChangeTime,
    ])
}

/// Restores the four timestamps to the new private file. Zero attributes keep its permissions.
#[cfg(windows)]
pub(super) fn set_times(file: &fs::File, [created, accessed, written, changed]: [i64; 4]) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_BASIC_INFO, FileBasicInfo, SetFileInformationByHandle};
    let info = FILE_BASIC_INFO {
        CreationTime: created,
        LastAccessTime: accessed,
        LastWriteTime: written,
        ChangeTime: changed,
        FileAttributes: 0,
    };
    let size = u32::try_from(size_of::<FILE_BASIC_INFO>()).map_err(io::Error::other)?;
    // SAFETY: the open file owns the handle. The input matches the class and size.
    #[expect(unsafe_code, reason = "Windows sets all four native timestamps on this private file")]
    if unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileBasicInfo, (&raw const info).cast(), size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The kind of an entry of the type `file_type`. A link is `Other`.
pub(crate) fn kind(file_type: fs::FileType) -> EntryKind {
    if file_type.is_file() {
        EntryKind::File
    } else if file_type.is_dir() {
        EntryKind::Dir
    } else {
        EntryKind::Other
    }
}

#[cfg(unix)]
pub(super) fn tuple(metadata: &fs::Metadata) -> Tuple {
    use std::os::unix::fs::MetadataExt;
    let at = |seconds: i64, nanos: i64| seconds.saturating_mul(1_000_000_000).saturating_add(nanos);
    (
        metadata.dev(),
        metadata.ino(),
        metadata.size(),
        at(metadata.mtime(), metadata.mtime_nsec()),
        at(metadata.ctime(), metadata.ctime_nsec()),
        metadata.mode(),
    )
}

/// The tuple of a stat of std, which holds no identity and no change time ([`Metadata`]).
#[cfg(windows)]
pub(super) fn tuple(metadata: &fs::Metadata) -> Tuple {
    use std::os::windows::fs::MetadataExt;
    let at = |time: u64| from_windows(i64::try_from(time).unwrap_or(i64::MAX));
    let (modified, created) = (at(metadata.last_write_time()), at(metadata.creation_time()));
    (
        0,
        0,
        metadata.file_size(),
        modified,
        modified.max(created),
        metadata.file_attributes(),
    )
}

/// A time of Windows, in 100 ns since 1601, in ns since the Unix epoch.
#[cfg(windows)]
const fn from_windows(time: i64) -> i64 {
    time.saturating_sub(116_444_736_000_000_000).saturating_mul(100)
}

/// The time now in ns since the Unix epoch, by the clock that stamps a change of a file. Linux stamps a change with its
/// coarse clock. Windows also supplies the time of its last clock tick. A change after the call cannot precede that tick.
pub(crate) fn changes_from() -> i64 {
    #[cfg(target_os = "linux")]
    let now = {
        let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `now` is a valid, writable `timespec`, and the clock exists on each Linux of the `ci.yml` matrix.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            libc::clock_gettime(libc::CLOCK_REALTIME_COARSE, &raw mut now);
        }
        now.tv_sec.saturating_mul(1_000_000_000).saturating_add(now.tv_nsec)
    };
    #[cfg(windows)]
    let now = {
        use windows_sys::Win32::{Foundation::FILETIME, System::SystemInformation::GetSystemTimeAsFileTime};
        let mut time = FILETIME::default();
        // SAFETY: Windows writes the current clock tick into the supplied FILETIME.
        #[expect(unsafe_code, reason = "the native clock for Windows file timestamps")]
        unsafe {
            GetSystemTimeAsFileTime(&raw mut time)
        };
        let ticks = (i64::from(time.dwHighDateTime) << 32) | i64::from(time.dwLowDateTime);
        from_windows(ticks)
    };
    #[cfg(all(unix, not(target_os = "linux")))]
    let now = nanos(std::time::SystemTime::now());
    now
}

/// The change time that the volume of `file` gives a change of `file` now, in ns since the Unix epoch. The call sets
/// the modification time of `file` to now, which is that change. The volume gives each later change of each of its
/// files this time or a later one. So a stat whose change time is earlier shows each change after this call. The time
/// holds the clock and the granularity of the volume, which [`changes_from`] takes from the host.
///
/// The call changes the file twice, with a stat after each change. Linux stamps a change with its coarse clock, and
/// gives a finer time only to a change of a file whose last stamp a stat read and whose tick is the same (multigrain
/// timestamps, Linux 6.13). So the second change gets a time after the stamp of each earlier change of that tick.
pub(crate) fn change_now(file: &fs::File) -> io::Result<i64> {
    let mut changed = 0;
    for _ in 0..2 {
        file.set_modified(std::time::SystemTime::now())?;
        changed = Metadata::of_file(file)?.changed();
    }
    Ok(changed)
}

/// `time` in ns since the Unix epoch.
pub(crate) fn nanos(time: std::time::SystemTime) -> i64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_nanos()).unwrap_or(i64::MAX))
}

/// The metadata of an ordinary Windows disk entry in one name lookup, or `None` for an older system, a reparse point,
/// or an ambiguous result.
#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "this optional Windows API returns the complete stat without an open handle"
)]
fn named_metadata(path: &Path) -> Option<io::Result<Metadata>> {
    use std::{os::windows::ffi::OsStrExt, path::Prefix, ptr, sync::OnceLock};
    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, FreeLibrary},
        Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DEVICE_DISK},
        System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    };

    // FILE_STAT_BASIC_INFORMATION from the Windows SDK.
    #[repr(C)]
    #[derive(Default)]
    struct StatBasic {
        id: u64,
        _created: i64,
        _accessed: i64,
        written: i64,
        changed: i64,
        _allocated: i64,
        size: u64,
        attributes: u32,
        _tag: u32,
        _links: u32,
        device: u32,
        _characteristics: u32,
        _reserved: u32,
        volume: u64,
        _file_id_128: [u8; 16],
    }
    const _: () = assert!(size_of::<StatBasic>() == 104);
    type Query = unsafe extern "system" fn(*const u16, i32, *mut StatBasic, u32) -> i32;
    static QUERY: OnceLock<Option<Query>> = OnceLock::new();
    let query = (*QUERY.get_or_init(|| {
        // SAFETY: only the system directory supplies this Windows API set. A resolved function lives for the process.
        unsafe {
            let module = LoadLibraryExW(
                windows_sys::w!("api-ms-win-core-file-l2-1-4.dll"),
                ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if module.is_null() {
                return None;
            }
            match GetProcAddress(module, c"GetFileInformationByName".as_ptr().cast()) {
                Some(address) => Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, Query>(
                    address,
                )),
                None => {
                    // Release our one reference. The handle came from the successful load above.
                    FreeLibrary(module);
                    None
                }
            }
        }
    }))?;
    let std::path::Component::Prefix(prefix) = path.components().next()? else {
        return None;
    };
    let raw = path.as_os_str().as_encoded_bytes();
    // A long DOS path needs Win32 normalization. An alternate stream needs the handle's stream size.
    let prefix_len = match prefix.kind() {
        Prefix::Disk(_) if path.is_absolute() && raw.len() < 248 => 2,
        Prefix::VerbatimDisk(_) => 6,
        _ => return None,
    };
    if raw.contains(&0) || raw[prefix_len..].contains(&b':') {
        return None;
    }
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut info = StatBasic::default();
    // SAFETY: the path ends in NUL. Class 3 (FileStatBasicByNameInfo) writes the 104-byte record above.
    if unsafe { query(wide.as_ptr(), 3, &raw mut info, 104) } == 0 {
        let error = io::Error::last_os_error();
        let code = error.raw_os_error()?.cast_unsigned();
        return matches!(code, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND).then_some(Err(error));
    }
    // Windows reports either a disk device (7) or a disk file system (8) for local files.
    if !matches!(info.device, FILE_DEVICE_DISK | 8)
        || info.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || info.id == 0
        || info.volume == 0
    {
        return None;
    }
    let kind = if info.attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        EntryKind::File
    } else {
        EntryKind::Dir
    };
    // The tuple of `with_links` holds the low 32 bits of the volume serial, as `BY_HANDLE_FILE_INFORMATION` gives it.
    Some(Ok(Metadata {
        kind,
        tuple: (
            info.volume & u64::from(u32::MAX),
            info.id,
            info.size,
            from_windows(info.written),
            from_windows(info.changed),
            info.attributes,
        ),
    }))
}

/// The metadata of the entry at `path`, after following links. On Windows, a sharing or access restriction can leave
/// only the metadata of std.
pub(crate) fn metadata(path: &Path) -> io::Result<Metadata> {
    #[cfg(unix)]
    let metadata = fs::metadata(path).map(|metadata| Metadata::of(&metadata));
    #[cfg(windows)]
    let metadata = {
        use std::os::windows::fs::OpenOptionsExt;

        use windows_sys::Win32::{
            Foundation::{ERROR_ACCESS_DENIED, ERROR_CANT_ACCESS_FILE, ERROR_SHARING_VIOLATION},
            Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS,
        };
        if let Some(metadata) = named_metadata(path) {
            return metadata;
        }
        let opened = (fs::File::options().access_mode(0))
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path);
        let unreached = [ERROR_SHARING_VIOLATION, ERROR_ACCESS_DENIED, ERROR_CANT_ACCESS_FILE];
        match opened {
            Ok(file) => Metadata::of_file(&file),
            Err(error)
                if unreached
                    .map(|code| Some(code.cast_signed()))
                    .contains(&error.raw_os_error()) =>
            {
                fs::metadata(path).map(|metadata| Metadata::of(&metadata))
            }
            Err(error) => Err(error),
        }
    };
    metadata
}

/// Opens `path`, then reads its contents when it is a file.
/// The metadata describes the open file, so it always matches the contents.
pub(crate) fn read(path: &Path, budget: &Budget) -> io::Result<(Metadata, Option<Bytes>)> {
    match start_read(path, budget, usize::MAX)? {
        Started::Read(metadata, contents) => Ok((metadata, contents)),
        Started::Partial(partial) => partial.finish(),
    }
}

#[derive(Debug)]
pub(crate) enum Started {
    /// The metadata, and the contents when it is a file.
    Read(Metadata, Option<Bytes>),
    /// A file of more than the bound.
    Partial(Partial),
}

#[derive(Debug)]
pub(crate) struct Partial {
    file: fs::File,
    metadata: Metadata,
    budget: Budget,
    /// The bytes so far, or none for a file whose stat gave more than the bound.
    filling: Option<Filling>,
}

/// Opens `path`, then reads it as [`read`] does, until it ends or holds more than `bound` bytes. A file whose stat gives
/// more than `bound` bytes reads nothing here, and holds no buffer yet.
pub(crate) fn start_read(path: &Path, budget: &Budget, bound: usize) -> io::Result<Started> {
    let mut file = fs::File::open(path)?;
    let metadata = Metadata::of_file(&file)?;
    if metadata.kind != EntryKind::File {
        return Ok(Started::Read(metadata, None));
    }
    let filling = match usize::try_from(metadata.tuple.2).is_ok_and(|size| size <= bound) {
        true => {
            let mut filling = budget.filling(metadata.tuple.2)?;
            if filling.fill(&mut file, bound)? {
                return Ok(Started::Read(metadata, Some(filling.bytes())));
            }
            Some(filling)
        }
        false => None,
    };
    let budget = budget.clone();
    Ok(Started::Partial(Partial {
        file,
        metadata,
        budget,
        filling,
    }))
}

impl Partial {
    /// Reads the rest of the file from the same open file into the same buffer.
    pub(crate) fn finish(mut self) -> io::Result<(Metadata, Option<Bytes>)> {
        let mut filling = match self.filling {
            Some(filling) => filling,
            None => self.budget.filling(self.metadata.tuple.2)?,
        };
        filling.fill(&mut self.file, usize::MAX)?;
        Ok((self.metadata, Some(filling.bytes())))
    }
}

pub(crate) fn digest(path: &Path) -> io::Result<B3> {
    B3::read(&mut fs::File::open(path)?)
}
