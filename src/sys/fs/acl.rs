//! The access rules of Windows for the store and its directories.

use crate::{digest::B3, format::native};
use std::{
    io,
    path::{Path, PathBuf},
};
#[cfg(windows)]
use windows_sys::Win32::Foundation::HANDLE;

/// The SID by which the write rule of Windows names `name` (`sys::process`): `S-1-5-21-` and the first 16 bytes of the
/// BLAKE3 of `name`, which no account of a host has. Do not use a capability SID (`S-1-15-3-`):
/// `CreateRestrictedToken` refuses it with error 87.
#[cfg(windows)]
fn rule_sid(name: &[u8]) -> Vec<u8> {
    // The revision, the count of the sub-authorities, the authority (big-endian), then each sub-authority.
    let mut sid = vec![1, 5, 0, 0, 0, 0, 0, 5];
    sid.extend_from_slice(&21u32.to_le_bytes());
    sid.extend_from_slice(&B3::of(name).as_bytes()[..16]);
    sid
}

/// The SID that each directory of the store denies each write ([`keep`]).
#[cfg(windows)]
pub(crate) fn store_sid() -> Vec<u8> {
    rule_sid(b"subrosa store")
}

/// The SID to which the directory `dir` of the store allows each write ([`grant`]). `out/<name>` gives the SID of
/// `out\<name>`.
#[cfg(windows)]
pub(crate) fn dir_sid(dir: &Path) -> Vec<u8> {
    rule_sid(&native::bytes(dir.components().collect::<PathBuf>().as_os_str()))
}

/// A read has its own SID. A leading zero byte separates its name from an absolute Windows path.
#[cfg(windows)]
pub(crate) fn grant_read(path: &Path) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::Security::Authorization::GRANT_ACCESS;
    let mut name = vec![0];
    name.extend_from_slice(&native::bytes(path.as_os_str()));
    let sid = rule_sid(&name);
    // FILE_GENERIC_READ | FILE_GENERIC_EXECUTE.
    rights(path, &[(GRANT_ACCESS, &sid, 0x0012_00a9)])?;
    Ok(sid)
}

/// The rights of a write to a file or a directory: its data, its entries, its attributes, its removal, and its rights.
#[cfg(windows)]
const WRITES: u32 =
    0x0000_0002 | 0x0000_0004 | 0x0000_0010 | 0x0000_0040 | 0x0000_0100 | 0x0001_0000 | 0x0004_0000 | 0x0008_0000;

/// Keeps the store at `root` read-only to each process of the write rule of Windows (`sys::process`): the root takes an
/// inheritable ACE that denies each write to [`store_sid`]. An ACE of `OWNER RIGHTS` (`S-1-3-4`) limits the owner to a
/// read and a change of the rights. Else a process of the rule, as the user, takes the rights of the owner past the
/// deny ACE. A root that has the deny ACE keeps its rights.
#[cfg(windows)]
pub(crate) fn keep(root: &Path) -> io::Result<()> {
    use windows_sys::Win32::Security::Authorization::{DENY_ACCESS, GRANT_ACCESS};
    /// `READ_CONTROL` and `WRITE_DAC`.
    const RIGHTS: u32 = 0x0002_0000 | 0x0004_0000;
    let owner = [1, 1, 0, 0, 0, 0, 0, 3, 4, 0, 0, 0];
    rights(
        root,
        &[(DENY_ACCESS, &store_sid(), WRITES), (GRANT_ACCESS, &owner, RIGHTS)],
    )
}

/// Lets each process whose write rule names `dir`, a directory of the store, write below it ([`grant_as`]).
#[cfg(windows)]
pub(crate) fn grant(dir: &Path) -> io::Result<()> {
    grant_as(dir, dir)
}

/// Lets each process whose write rule (`ProcessSpec::writes`) names `name` write below `dir`, a directory of the store.
/// `dir` takes an inheritable ACE that allows the [`dir_sid`] of `name` each write but a change of the rights or the
/// owner. This explicit ACE comes before the deny ACE that `dir` inherits ([`keep`]). A directory that has the ACE
/// keeps its rights.
#[cfg(windows)]
pub(crate) fn grant_as(dir: &Path, name: &Path) -> io::Result<()> {
    use windows_sys::Win32::Security::Authorization::GRANT_ACCESS;
    /// `FILE_ALL_ACCESS` with no `WRITE_DAC` and no `WRITE_OWNER`.
    const MODIFY: u32 = 0x001F_01FF & !(0x0004_0000 | 0x0008_0000);
    rights(dir, &[(GRANT_ACCESS, &dir_sid(name), MODIFY)])
}

/// Files pass their grants down to their children. Session objects have no descendants.
#[cfg(windows)]
fn rights(path: &Path, entries: &[(i32, &[u8], u32)]) -> io::Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::{
        Security::Authorization::SE_FILE_OBJECT, Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS,
    };
    // READ_CONTROL and WRITE_DAC. A directory needs backup semantics.
    let file = std::fs::OpenOptions::new()
        .access_mode(0x0006_0000)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    access(file.as_raw_handle(), SE_FILE_OBJECT, entries)
}

/// The restricting SID for synchronization objects of a team compiler.
#[cfg(windows)]
pub(crate) fn compiler_sid() -> Vec<u8> {
    rule_sid(b"subrosa team compiler")
}

/// A detached rustc still loads USER32. Let the restricting SID use the existing session and jobserver.
/// The ordinary user must pass the same checks. No account has this SID.
#[cfg(windows)]
#[expect(unsafe_code, reason = "Windows calls")]
pub(crate) fn grant_compiler(
    sid: &[u8],
    token: &std::os::windows::io::OwnedHandle,
    flags: Option<&str>,
) -> io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Security::{
            Authorization::{GRANT_ACCESS, SE_KERNEL_OBJECT, SE_WINDOW_OBJECT},
            TOKEN_QUERY,
        },
        System::{
            StationsAndDesktops::{GetProcessWindowStation, GetThreadDesktop},
            Threading::{GetCurrentThreadId, OpenSemaphoreW},
        },
    };
    // Windows queries the process token to open named objects. A shell such as Git Bash can omit this grant.
    access(
        token.as_raw_handle(),
        SE_KERNEL_OBJECT,
        &[(GRANT_ACCESS, sid, TOKEN_QUERY)],
    )?;
    // SAFETY: the current process and thread own these borrowed handles.
    let (station, desktop) = unsafe { (GetProcessWindowStation(), GetThreadDesktop(GetCurrentThreadId())) };
    // WINSTA_READATTRIBUTES | WINSTA_ACCESSGLOBALATOMS and DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS.
    access(station, SE_WINDOW_OBJECT, &[(GRANT_ACCESS, sid, 0x22)])?;
    access(desktop, SE_WINDOW_OBJECT, &[(GRANT_ACCESS, sid, 0x81)])?;
    if let Some(name) = flags
        .and_then(|flags| flags.strip_prefix("-j --jobserver-auth="))
        .filter(|name| name.starts_with(r"Global\sr-jobserver-"))
    {
        let name: Vec<_> = name.encode_utf16().chain([0]).collect();
        // SAFETY: the name is NUL-terminated and the function borrows it only during the call.
        let handle = unsafe { OpenSemaphoreW(0x0006_0000, 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: only this call owns the new handle. The jobserver needs SYNCHRONIZE and SEMAPHORE_MODIFY_STATE.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        access(
            handle.as_raw_handle(),
            SE_KERNEL_OBJECT,
            &[(GRANT_ACCESS, sid, 0x0010_0002)],
        )?;
    }
    Ok(())
}

/// Runs [`add`] again while the list grows under it. Windows reads the size of the list, and then the list, also in a
/// write. This error says only that the list grew between the two, because another compile added its entry. Each writer
/// of one object adds the same entry, so no write loses an entry of another one. The bound is 16 calls.
#[cfg(windows)]
fn access(handle: HANDLE, kind: i32, entries: &[(i32, &[u8], u32)]) -> io::Result<()> {
    let grew = Some(windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER.cast_signed());
    for _ in 1..16 {
        match add(handle, kind, entries) {
            Err(error) if error.raw_os_error() == grew => {}
            added => return added,
        }
    }
    add(handle, kind, entries)
}

/// Adds each access rule unless the first SID already has its entry.
#[cfg(windows)]
#[expect(unsafe_code, reason = "Windows calls")]
fn add(handle: HANDLE, kind: i32, entries: &[(i32, &[u8], u32)]) -> io::Result<()> {
    use windows_sys::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::{
            ACE_HEADER, ACL,
            Authorization::{
                DENY_ACCESS, EXPLICIT_ACCESS_W, GetSecurityInfo, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, SetEntriesInAclW,
                SetSecurityInfo, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
            },
            DACL_SECURITY_INFORMATION, EqualSid, GetAce, PSECURITY_DESCRIPTOR, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        },
    };
    let Some(&(mode, sid, _)) = entries.first() else {
        return Ok(());
    };
    let failed = |code: u32| io::Error::from_raw_os_error(code.cast_signed());
    let (mut dacl, mut descriptor): (*mut ACL, PSECURITY_DESCRIPTOR) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: the caller keeps the handle open. The call allocates the descriptor, which owns the DACL. A failed call
    // gives no descriptor to free.
    let code = unsafe {
        GetSecurityInfo(
            handle,
            kind,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut dacl,
            std::ptr::null_mut(),
            &raw mut descriptor,
        )
    };
    if code != 0 {
        return Err(failed(code));
    }
    // The type of the ACE of the mode: 0 allows, 1 denies. An ACE holds its header, its rights, then its SID.
    let ace_type = u8::from(mode == DENY_ACCESS);
    let count = match dacl.is_null() {
        true => 0,
        // SAFETY: the DACL lives in the descriptor until its free below.
        false => unsafe { (*dacl).AceCount },
    };
    let has = (0..u32::from(count)).any(|index| {
        let mut ace = std::ptr::null_mut();
        // SAFETY: the index is below the count of the DACL, so `GetAce` gives an ACE of it, whose SID starts at byte 8.
        unsafe {
            GetAce(dacl, index, &raw mut ace) != 0
                && (*ace.cast::<ACE_HEADER>()).AceType == ace_type
                && EqualSid(ace.cast::<u8>().add(8).cast(), sid.as_ptr().cast_mut().cast()) != 0
        }
    });
    let mut code = 0;
    if !has {
        let explicit: Vec<EXPLICIT_ACCESS_W> = (entries.iter())
            .map(|&(mode, sid, mask)| EXPLICIT_ACCESS_W {
                grfAccessPermissions: mask,
                grfAccessMode: mode,
                grfInheritance: if kind == SE_FILE_OBJECT {
                    SUB_CONTAINERS_AND_OBJECTS_INHERIT
                } else {
                    0
                },
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: std::ptr::null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_UNKNOWN,
                    ptstrName: sid.as_ptr().cast_mut().cast(),
                },
            })
            .collect();
        let mut merged = std::ptr::null_mut();
        let entries = u32::try_from(explicit.len()).map_err(io::Error::other)?;
        // SAFETY: each entry points to a SID that lives through the call. The call allocates the new DACL.
        code = unsafe { SetEntriesInAclW(entries, explicit.as_ptr(), dacl, &raw mut merged) };
        if code == 0 {
            // SAFETY: the handle and the new DACL live through the call.
            code = unsafe {
                SetSecurityInfo(
                    handle,
                    kind,
                    DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    merged,
                    std::ptr::null(),
                )
            };
            // SAFETY: `SetEntriesInAclW` allocated the new DACL, which nothing uses after this.
            unsafe { LocalFree(merged as HLOCAL) };
        }
    }
    // SAFETY: `GetSecurityInfo` allocated the descriptor, which nothing uses after this.
    unsafe { LocalFree(descriptor as HLOCAL) };
    match code {
        0 => Ok(()),
        code => Err(failed(code)),
    }
}
