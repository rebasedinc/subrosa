//! Host stores for registry tokens. Each read gives the bytes of one item, or none, and can wait for its user to unlock
//! the store. The keychain and libsecret open at their first read (`sys::dylib`), so a run that reads no token never
//! loads them.

#[cfg(target_os = "linux")]
use std::ffi::{CString, c_int};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::ffi::{c_char, c_void};

#[cfg(target_os = "macos")]
use super::dylib::{Foundation, Ref};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use super::dylib::{function, open};

/// The password of the generic item of `service` and `account` in the default keychain, as
/// `SecKeychainFindGenericPassword` reads it. `None` when the keychain holds no such item.
#[cfg(target_os = "macos")]
pub(crate) fn keychain(service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25_300;
    type Find =
        unsafe extern "C" fn(Ref, u32, *const c_char, u32, *const c_char, *mut u32, *mut *mut c_void, *mut Ref) -> i32;
    let foundation = Foundation::open()?;
    let security = open(c"/System/Library/Frameworks/Security.framework/Security")?;
    // SAFETY: each type is the C type of the function of that name.
    #[expect(unsafe_code, reason = "the functions of a system framework")]
    let (default, find, free) = unsafe {
        (
            function::<unsafe extern "C" fn(*mut Ref) -> i32>(security, c"SecKeychainCopyDefault")?,
            function::<Find>(security, c"SecKeychainFindGenericPassword")?,
            function::<unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32>(security, c"SecKeychainItemFreeContent")?,
        )
    };
    let length = |text: &str| u32::try_from(text.len()).map_err(|_| "the name of the item is too long".to_owned());
    let (service_length, account_length) = (length(service)?, length(account)?);
    let mut chain = std::ptr::null();
    // SAFETY: `chain` takes a new reference of the default keychain.
    #[expect(unsafe_code, reason = "a foreign call")]
    let status = unsafe { default(&raw mut chain) };
    if status != 0 {
        return Err(format!("the user has no default keychain (OSStatus {status})"));
    }
    let (mut size, mut data) = (0_u32, std::ptr::null_mut());
    // SAFETY: `chain` is live. Each name supports reads of its length, and the call copies it. `size` and `data`
    // receive the keychain-allocated password.
    #[expect(unsafe_code, reason = "a foreign call")]
    let status = unsafe {
        let status = find(
            chain,
            service_length,
            service.as_ptr().cast(),
            account_length,
            account.as_ptr().cast(),
            &raw mut size,
            &raw mut data,
            std::ptr::null_mut(),
        );
        (foundation.release)(chain);
        status
    };
    match status {
        0 => {
            // SAFETY: the keychain wrote `size` bytes at `data`, which `SecKeychainItemFreeContent` frees once.
            #[expect(unsafe_code, reason = "the password that a foreign call allocated")]
            let password = unsafe {
                let password = std::slice::from_raw_parts(data.cast::<u8>(), size as usize).to_vec();
                free(std::ptr::null_mut(), data);
                password
            };
            Ok(Some(password))
        }
        NOT_FOUND => Ok(None),
        status => Err(format!("the keychain refused the read (OSStatus {status})")),
    }
}

/// The secret of the generic credential `target` of the Credential Manager, as `CredReadW` reads it. `None` when it
/// holds no such credential.
#[cfg(windows)]
pub(crate) fn credential(target: &str) -> Result<Option<Vec<u8>>, String> {
    use windows_sys::Win32::{
        Foundation::ERROR_NOT_FOUND,
        Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW},
    };
    let mut name: Vec<u16> = target.encode_utf16().collect();
    if name.contains(&0) {
        return Err("the name of the credential holds a NUL".to_owned());
    }
    name.push(0);
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `name` ends with a NUL, and `credential` takes a credential that `CredFree` frees.
    #[expect(unsafe_code, reason = "a foreign call")]
    let read = unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &raw mut credential) };
    if read == 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == i32::try_from(ERROR_NOT_FOUND).ok() {
            return Ok(None);
        }
        return Err(format!("the Credential Manager refused the read: {error}"));
    }
    // SAFETY: `credential` is live, its blob holds `CredentialBlobSize` bytes, and `CredFree` frees it once.
    #[expect(unsafe_code, reason = "a credential that a foreign call allocated")]
    let secret = unsafe {
        let found = &*credential;
        let secret = match found.CredentialBlob.is_null() {
            true => Vec::new(),
            false => std::slice::from_raw_parts(found.CredentialBlob, found.CredentialBlobSize as usize).to_vec(),
        };
        CredFree(credential.cast());
        secret
    };
    Ok(Some(secret))
}

/// An attribute of a schema of libsecret: its name, and its type, of which 0 is a string.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
#[repr(C)]
struct Attribute {
    name: *const c_char,
    kind: c_int,
}

/// `SecretSchema` of libsecret: the name of the schema, its flags, and at most 32 attributes.
#[cfg(target_os = "linux")]
#[repr(C)]
struct Schema {
    name: *const c_char,
    flags: c_int,
    attributes: [Attribute; 32],
    reserved: c_int,
    pointers: [*mut c_void; 7],
}

/// `GError` of GLib.
#[cfg(target_os = "linux")]
#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *const c_char,
}

/// The password of the item of the schema `schema` whose string attribute `attribute` is `value`, as
/// `secret_password_lookup_sync` reads it from the Secret Service. `None` when the service holds no such item.
#[cfg(target_os = "linux")]
pub(crate) fn secret(
    schema: &std::ffi::CStr,
    attribute: &std::ffi::CStr,
    value: &str,
) -> Result<Option<Vec<u8>>, String> {
    type Lookup = unsafe extern "C" fn(*const Schema, *mut c_void, *mut *mut GError, ...) -> *mut c_char;
    let library = open(c"libsecret-1.so.0")
        .map_err(|error| format!("{error}: install the `libsecret-1-0` or `libsecret` package of the system"))?;
    // SAFETY: each type is the C type of the function of that name. `g_error_free` is of GLib, which libsecret links.
    #[expect(unsafe_code, reason = "the functions of a system library")]
    let (lookup, free, error_free) = unsafe {
        (
            function::<Lookup>(library, c"secret_password_lookup_sync")?,
            function::<unsafe extern "C" fn(*mut c_char)>(library, c"secret_password_free")?,
            function::<unsafe extern "C" fn(*mut GError)>(library, c"g_error_free")?,
        )
    };
    let value = CString::new(value).map_err(|_| "the value of the attribute holds a NUL".to_owned())?;
    let mut attributes = [Attribute {
        name: std::ptr::null(),
        kind: 0,
    }; 32];
    attributes[0] = Attribute {
        name: attribute.as_ptr(),
        kind: 0,
    };
    let schema = Schema {
        name: schema.as_ptr(),
        flags: 0,
        attributes,
        reserved: 0,
        pointers: [std::ptr::null_mut(); 7],
    };
    let mut error = std::ptr::null_mut();
    // SAFETY: `schema` outlives the call. The attribute list contains name, value, and terminating NULL. `error`
    // receives a new error.
    #[expect(unsafe_code, reason = "a foreign call")]
    let found = unsafe {
        lookup(
            &raw const schema,
            std::ptr::null_mut(),
            &raw mut error,
            attribute.as_ptr(),
            value.as_ptr(),
            std::ptr::null::<c_char>(),
        )
    };
    if !error.is_null() {
        // SAFETY: `error` is a live `GError` with a C string, which `g_error_free` frees once.
        #[expect(unsafe_code, reason = "an error that a foreign call allocated")]
        let message = unsafe {
            let message = std::ffi::CStr::from_ptr((*error).message)
                .to_string_lossy()
                .into_owned();
            error_free(error);
            message
        };
        return Err(format!("the Secret Service failed the read: {message}"));
    }
    if found.is_null() {
        return Ok(None);
    }
    // SAFETY: `found` is a C string that `secret_password_free` frees once.
    #[expect(unsafe_code, reason = "a password that a foreign call allocated")]
    let password = unsafe {
        let password = std::ffi::CStr::from_ptr(found).to_bytes().to_vec();
        free(found);
        password
    };
    Ok(Some(password))
}
