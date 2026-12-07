//! The certificate verifier of Windows: the chain engine of `crypt32.dll` with the SSL policy of the server name.
//! `LoadLibraryExW` loads the library at the first verifier, so a run that makes no request never loads it. rustls
//! checks the signature of the handshake with the algorithms of the provider.
//!
//! Revocation checks below the root use only the chain engine's cache. Handshakes never wait for OCSP or CRL fetches.
//! A revoked certificate fails, and an unknown state passes, as browsers do.

use std::{ffi::c_void, fmt, mem, ptr};

use rustls::{
    Error,
    client::danger::{HandshakeSignatureValid, ServerIdentity, ServerVerifier, SignatureVerificationInput},
    crypto::{CryptoProvider, Identity, SignatureScheme, VerifiedIdentity, WebPkiSupportedAlgorithms},
    error::{CertificateError, OtherError},
    pki_types::{CertificateDer, ServerName},
};
use windows_sys::{
    Win32::{
        Foundation::FILETIME,
        Security::Cryptography::{
            AUTHTYPE_SERVER, CERT_CHAIN_CONTEXT, CERT_CHAIN_PARA, CERT_CHAIN_POLICY_IGNORE_ALL_REV_UNKNOWN_FLAGS,
            CERT_CHAIN_POLICY_PARA, CERT_CHAIN_POLICY_SSL, CERT_CHAIN_POLICY_STATUS,
            CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY, CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, CERT_CONTEXT,
            CERT_STORE_ADD_ALWAYS, CERT_STORE_PROV_MEMORY, CERT_USAGE_MATCH, CTL_USAGE, HCERTCHAINENGINE, HCERTSTORE,
            HTTPSPolicyCallbackData, HTTPSPolicyCallbackData_0, PKCS_7_ASN_ENCODING, USAGE_MATCH_TYPE_AND,
            X509_ASN_ENCODING, szOID_PKIX_KP_SERVER_AUTH,
        },
        System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    },
    core::{BOOL, PCSTR},
};

/// The encoding of each certificate.
const ENCODING: u32 = X509_ASN_ENCODING | PKCS_7_ASN_ENCODING;

/// The 100 ns intervals from 1601-01-01, the epoch of `FILETIME`, to the Unix epoch.
const EPOCH: u64 = 116_444_736_000_000_000;

/// The errors of the chain engine that name a cause rustls knows.
const EXPIRED: u32 = 0x800B_0101;
const NAME_MISMATCH: u32 = 0x800B_010F;
const UNTRUSTED_ROOT: u32 = 0x800B_0109;
const REVOKED: u32 = 0x8009_2010;
const BAD_SIGNATURE: u32 = 0x8009_6004;

/// The functions of `crypt32.dll` that the verifier calls.
struct Library {
    create: unsafe extern "system" fn(u32, *const u8, u32) -> *mut CERT_CONTEXT,
    free: unsafe extern "system" fn(*const CERT_CONTEXT) -> BOOL,
    open: unsafe extern "system" fn(PCSTR, u32, usize, u32, *const c_void) -> HCERTSTORE,
    add: unsafe extern "system" fn(HCERTSTORE, u32, *const u8, u32, u32, *mut *mut CERT_CONTEXT) -> BOOL,
    close: unsafe extern "system" fn(HCERTSTORE, u32) -> BOOL,
    chain: unsafe extern "system" fn(
        HCERTCHAINENGINE,
        *const CERT_CONTEXT,
        *const FILETIME,
        HCERTSTORE,
        *const CERT_CHAIN_PARA,
        u32,
        *const c_void,
        *mut *mut CERT_CHAIN_CONTEXT,
    ) -> BOOL,
    free_chain: unsafe extern "system" fn(*const CERT_CHAIN_CONTEXT),
    policy: unsafe extern "system" fn(
        PCSTR,
        *const CERT_CHAIN_CONTEXT,
        *const CERT_CHAIN_POLICY_PARA,
        *mut CERT_CHAIN_POLICY_STATUS,
    ) -> BOOL,
}

/// The verifier of the chain engine.
pub(super) struct Verifier {
    library: Library,
    algorithms: WebPkiSupportedAlgorithms,
}

impl fmt::Debug for Verifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Verifier(crypt32)")
    }
}

/// The function `name` of `module`, as the C type `F`.
///
/// # Safety
///
/// `F` is a function pointer of the C type of `name`.
#[expect(unsafe_code, reason = "a function of a system library")]
unsafe fn function<F: Copy>(module: *mut c_void, name: &[u8]) -> Result<F, super::Error> {
    // SAFETY: `module` is loaded, and `name` ends with a NUL.
    let address = unsafe { GetProcAddress(module, name.as_ptr()) };
    let Some(address) = address else {
        return Err(super::Error::Verifier(format!(
            "crypt32.dll has no {}",
            String::from_utf8_lossy(name.strip_suffix(&[0]).unwrap_or(name))
        )));
    };
    // SAFETY: the caller states that `F` is the function pointer type of `name`, the size of `address`.
    Ok(unsafe { mem::transmute_copy(&address) })
}

impl Verifier {
    pub(super) fn new(provider: &CryptoProvider) -> Result<Self, super::Error> {
        let name: Vec<u16> = "crypt32.dll\0".encode_utf16().collect();
        // SAFETY: `name` ends with a NUL, and the search takes only the system directory.
        #[expect(unsafe_code, reason = "a foreign call")]
        let module = unsafe { LoadLibraryExW(name.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return Err(super::Error::Verifier("cannot load crypt32.dll".to_owned()));
        }
        // SAFETY: each field type is the C type of the function of that name.
        #[expect(unsafe_code, reason = "the functions of a system library")]
        let library = unsafe {
            Library {
                create: function(module, b"CertCreateCertificateContext\0")?,
                free: function(module, b"CertFreeCertificateContext\0")?,
                open: function(module, b"CertOpenStore\0")?,
                add: function(module, b"CertAddEncodedCertificateToStore\0")?,
                close: function(module, b"CertCloseStore\0")?,
                chain: function(module, b"CertGetCertificateChain\0")?,
                free_chain: function(module, b"CertFreeCertificateChain\0")?,
                policy: function(module, b"CertVerifyCertificateChainPolicy\0")?,
            }
        };
        Ok(Self {
            library,
            algorithms: provider.signature_verification_algorithms,
        })
    }

    /// Evaluates `chain`, leaf first, for the server `name` at `now`, in seconds after the Unix epoch.
    fn evaluate(&self, chain: &[&CertificateDer<'_>], name: &str, now: u64) -> Result<(), Error> {
        let library = &self.library;
        let Some((leaf, intermediates)) = chain.split_first() else {
            return Err(Error::InvalidCertificate(CertificateError::BadEncoding));
        };
        let length = |der: &CertificateDer<'_>| u32::try_from(der.len()).unwrap_or(u32::MAX);
        // SAFETY: `leaf` is valid for reads of its length, which the call copies.
        #[expect(unsafe_code, reason = "a foreign call")]
        let context = unsafe { (library.create)(ENCODING, leaf.as_ptr(), length(leaf)) };
        if context.is_null() {
            return Err(Error::InvalidCertificate(CertificateError::BadEncoding));
        }
        let context = Context { at: context, library };
        // SAFETY: a call with constant arguments, which opens a store in memory.
        #[expect(unsafe_code, reason = "a foreign call")]
        let store = unsafe { (library.open)(CERT_STORE_PROV_MEMORY, 0, 0, 0, ptr::null()) };
        if store.is_null() {
            return Err(other("crypt32 cannot open a store".to_owned()));
        }
        let store = Store { at: store, library };
        for certificate in intermediates {
            // SAFETY: `store` is open, and `certificate` is valid for reads of its length, which the call copies.
            #[expect(unsafe_code, reason = "a foreign call")]
            unsafe {
                (library.add)(
                    store.at,
                    ENCODING,
                    certificate.as_ptr(),
                    length(certificate),
                    CERT_STORE_ADD_ALWAYS,
                    ptr::null_mut(),
                );
            }
        }
        let mut usage = szOID_PKIX_KP_SERVER_AUTH.cast_mut();
        let parameters = CERT_CHAIN_PARA {
            cbSize: u32::try_from(mem::size_of::<CERT_CHAIN_PARA>()).unwrap_or(0),
            RequestedUsage: CERT_USAGE_MATCH {
                dwType: USAGE_MATCH_TYPE_AND,
                Usage: CTL_USAGE {
                    cUsageIdentifier: 1,
                    rgpszUsageIdentifier: &raw mut usage,
                },
            },
            ..CERT_CHAIN_PARA::default()
        };
        let ticks = now.saturating_mul(10_000_000).saturating_add(EPOCH);
        let time = FILETIME {
            dwLowDateTime: u32::try_from(ticks & 0xffff_ffff).unwrap_or(0),
            dwHighDateTime: u32::try_from(ticks >> 32).unwrap_or(0),
        };
        let mut chain = ptr::null_mut();
        // SAFETY: `context`, `store`, `time`, and `parameters` are live across the call, and `chain` takes the new
        // chain.
        #[expect(unsafe_code, reason = "a foreign call")]
        let built = unsafe {
            (library.chain)(
                ptr::null_mut(),
                context.at,
                &raw const time,
                store.at,
                &raw const parameters,
                CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY,
                ptr::null(),
                &raw mut chain,
            )
        };
        if built == 0 || chain.is_null() {
            return Err(other("crypt32 cannot build the chain".to_owned()));
        }
        let chain = Chain { at: chain, library };
        let mut server: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut ssl = HTTPSPolicyCallbackData {
            Anonymous: HTTPSPolicyCallbackData_0 {
                cbStruct: u32::try_from(mem::size_of::<HTTPSPolicyCallbackData>()).unwrap_or(0),
            },
            dwAuthType: AUTHTYPE_SERVER,
            fdwChecks: 0,
            pwszServerName: server.as_mut_ptr(),
        };
        let policy = CERT_CHAIN_POLICY_PARA {
            cbSize: u32::try_from(mem::size_of::<CERT_CHAIN_POLICY_PARA>()).unwrap_or(0),
            dwFlags: CERT_CHAIN_POLICY_IGNORE_ALL_REV_UNKNOWN_FLAGS,
            pvExtraPolicyPara: (&raw mut ssl).cast(),
        };
        let mut status = CERT_CHAIN_POLICY_STATUS {
            cbSize: u32::try_from(mem::size_of::<CERT_CHAIN_POLICY_STATUS>()).unwrap_or(0),
            ..CERT_CHAIN_POLICY_STATUS::default()
        };
        // SAFETY: `chain`, `policy`, the `ssl` and `server` that it names, and `status` are live across the call.
        #[expect(unsafe_code, reason = "a foreign call")]
        let checked = unsafe { (library.policy)(CERT_CHAIN_POLICY_SSL, chain.at, &raw const policy, &raw mut status) };
        if checked == 0 {
            return Err(other("crypt32 cannot check the policy".to_owned()));
        }
        Err(match status.dwError {
            0 => return Ok(()),
            EXPIRED => Error::InvalidCertificate(CertificateError::Expired),
            NAME_MISMATCH => Error::InvalidCertificate(CertificateError::NotValidForName),
            UNTRUSTED_ROOT => Error::InvalidCertificate(CertificateError::UnknownIssuer),
            REVOKED => Error::InvalidCertificate(CertificateError::Revoked),
            BAD_SIGNATURE => Error::InvalidCertificate(CertificateError::BadSignature),
            code => other(format!("crypt32 refused the chain: 0x{code:08X}")),
        })
    }
}

/// A certificate context, freed at its drop.
struct Context<'a> {
    at: *mut CERT_CONTEXT,
    library: &'a Library,
}

impl Drop for Context<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns the context.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            (self.library.free)(self.at);
        }
    }
}

/// A store in memory, closed at its drop.
struct Store<'a> {
    at: HCERTSTORE,
    library: &'a Library,
}

impl Drop for Store<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns the store, and each context of it is freed.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            (self.library.close)(self.at, 0);
        }
    }
}

/// A chain context, freed at its drop.
struct Chain<'a> {
    at: *mut CERT_CHAIN_CONTEXT,
    library: &'a Library,
}

impl Drop for Chain<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns the chain.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            (self.library.free_chain)(self.at);
        }
    }
}

fn other(text: String) -> Error {
    Error::InvalidCertificate(CertificateError::Other(OtherError::new(std::io::Error::other(text))))
}

impl ServerVerifier for Verifier {
    fn verify_identity<'a>(&self, identity: &ServerIdentity<'a, '_>) -> Result<VerifiedIdentity<'a>, Error> {
        let Identity::X509(certificates) = identity.identity else {
            return Err(Error::InvalidCertificate(CertificateError::BadEncoding));
        };
        let chain: Vec<&CertificateDer<'_>> = std::iter::once(&certificates.end_entity)
            .chain(&certificates.intermediates)
            .collect();
        let name = match identity.server_name {
            ServerName::DnsName(name) => name.as_ref().to_owned(),
            ServerName::IpAddress(address) => std::net::IpAddr::from(*address).to_string(),
            _ => return Err(Error::InvalidCertificate(CertificateError::NotValidForName)),
        };
        self.evaluate(&chain, &name, identity.now.as_secs())?;
        Ok(VerifiedIdentity::assertion(identity.identity.clone()))
    }

    fn verify_tls12_signature(&self, input: &SignatureVerificationInput<'_>) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(input, &self.algorithms)
    }

    fn verify_tls13_signature(&self, input: &SignatureVerificationInput<'_>) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(input, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }

    fn request_ocsp_response(&self) -> bool {
        false
    }

    fn hash_config(&self, hasher: &mut dyn std::hash::Hasher) {
        hasher.write(b"crypt32");
    }
}
