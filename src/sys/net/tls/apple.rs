//! The certificate verifier of macOS: the trust evaluation of Security.framework, with the SSL policy of the server
//! name. `dlopen` opens the framework at the first verifier, so a run that makes no request never loads it. rustls
//! checks the signature of the handshake with the algorithms of the provider.

use std::{
    ffi::{CStr, c_char},
    fmt, ptr,
};

use rustls::{
    Error,
    client::danger::{HandshakeSignatureValid, ServerIdentity, ServerVerifier, SignatureVerificationInput},
    crypto::{CryptoProvider, Identity, SignatureScheme, VerifiedIdentity, WebPkiSupportedAlgorithms},
    error::{CertificateError, OtherError},
    pki_types::{CertificateDer, ServerName},
};

use crate::sys::dylib::{Foundation, Owned, Ref, UTF8, function, open};

/// The seconds from the Unix epoch to the epoch of CoreFoundation, 2001-01-01.
const EPOCH: f64 = 978_307_200.0;

/// The codes of Security that name a cause rustls knows.
const EXPIRED: isize = -67_818;
const NOT_YET_VALID: isize = -67_819;
const REVOKED: isize = -67_820;
const NAME_MISMATCH: isize = -67_602;
const NOT_TRUSTED: isize = -25_318;

/// The functions of CoreFoundation and Security that the verifier calls.
struct Library {
    foundation: Foundation,
    data_create: unsafe extern "C" fn(Ref, *const u8, isize) -> Ref,
    string_bytes: unsafe extern "C" fn(Ref, *mut c_char, isize, u32) -> u8,
    date_create: unsafe extern "C" fn(Ref, f64) -> Ref,
    error_code: unsafe extern "C" fn(Ref) -> isize,
    error_description: unsafe extern "C" fn(Ref) -> Ref,
    certificate_create: unsafe extern "C" fn(Ref, Ref) -> Ref,
    policy_ssl: unsafe extern "C" fn(u8, Ref) -> Ref,
    trust_create: unsafe extern "C" fn(Ref, Ref, *mut Ref) -> i32,
    trust_date: unsafe extern "C" fn(Ref, Ref) -> i32,
    trust_ocsp: unsafe extern "C" fn(Ref, Ref) -> i32,
    trust_evaluate: unsafe extern "C" fn(Ref, *mut Ref) -> bool,
}

// SAFETY: the functions of CoreFoundation and Security take calls from each thread.
#[expect(unsafe_code, reason = "the functions of a system framework")]
unsafe impl Send for Library {}

// SAFETY: as for `Send`.
#[expect(unsafe_code, reason = "the functions of a system framework")]
unsafe impl Sync for Library {}

/// The verifier of Security.framework.
pub(super) struct Verifier {
    library: Library,
    algorithms: WebPkiSupportedAlgorithms,
}

impl fmt::Debug for Verifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Verifier(Security.framework)")
    }
}

impl Verifier {
    pub(super) fn new(provider: &CryptoProvider) -> Result<Self, super::Error> {
        Ok(Self {
            library: Self::library().map_err(super::Error::Verifier)?,
            algorithms: provider.signature_verification_algorithms,
        })
    }

    /// The functions of the frameworks, which the first verifier opens.
    fn library() -> Result<Library, String> {
        let shared = Foundation::open()?;
        let foundation = shared.library;
        let security = open(c"/System/Library/Frameworks/Security.framework/Security")?;
        // SAFETY: each field type is the C type of the function of that name.
        #[expect(unsafe_code, reason = "the functions of a system framework")]
        unsafe {
            Ok(Library {
                foundation: shared,
                data_create: function(foundation, c"CFDataCreate")?,
                string_bytes: function(foundation, c"CFStringGetCString")?,
                date_create: function(foundation, c"CFDateCreate")?,
                error_code: function(foundation, c"CFErrorGetCode")?,
                error_description: function(foundation, c"CFErrorCopyDescription")?,
                certificate_create: function(security, c"SecCertificateCreateWithData")?,
                policy_ssl: function(security, c"SecPolicyCreateSSL")?,
                trust_create: function(security, c"SecTrustCreateWithCertificates")?,
                trust_date: function(security, c"SecTrustSetVerifyDate")?,
                trust_ocsp: function(security, c"SecTrustSetOCSPResponse")?,
                trust_evaluate: function(security, c"SecTrustEvaluateWithError")?,
            })
        }
    }

    /// Owns a reference that a create function returned, or names the failure of the function.
    fn own(&self, at: Ref, what: &str) -> Result<Owned<'_>, Error> {
        (self.library.foundation.own(at)).ok_or_else(|| other(format!("Security.framework cannot make the {what}")))
    }

    fn data(&self, bytes: &[u8]) -> Result<Owned<'_>, Error> {
        let length = isize::try_from(bytes.len()).unwrap_or(isize::MAX);
        // SAFETY: `bytes` is valid for reads of `length` bytes, which the call copies.
        #[expect(unsafe_code, reason = "a foreign call")]
        let at = unsafe { (self.library.data_create)(ptr::null(), bytes.as_ptr(), length) };
        self.own(at, "data of a certificate")
    }

    /// Evaluates the trust of `chain`, leaf first, for the server `name` at `now`, in seconds after the Unix epoch.
    fn evaluate(&self, chain: &[&CertificateDer<'_>], name: &str, now: u64, ocsp: &[u8]) -> Result<(), Error> {
        let library = &self.library;
        let mut certificates = Vec::with_capacity(chain.len());
        for certificate in chain {
            let data = self.data(certificate)?;
            // SAFETY: `data` is a live CFData. A certificate that does not parse gives null.
            #[expect(unsafe_code, reason = "a foreign call")]
            let at = unsafe { (library.certificate_create)(ptr::null(), data.at) };
            certificates.push(
                self.own(at, "certificate")
                    .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?,
            );
        }
        let references: Vec<Ref> = certificates.iter().map(|certificate| certificate.at).collect();
        let count = isize::try_from(references.len()).unwrap_or(isize::MAX);
        // SAFETY: `references` holds `count` live certificates, and the array retains each one.
        #[expect(unsafe_code, reason = "a foreign call")]
        let array = self.own(
            unsafe {
                let foundation = &library.foundation;
                (foundation.array_create)(ptr::null(), references.as_ptr(), count, foundation.array_callbacks)
            },
            "array of the chain",
        )?;
        let length = isize::try_from(name.len()).unwrap_or(isize::MAX);
        // SAFETY: `name` is valid for reads of `length` bytes of UTF-8, which the call copies.
        #[expect(unsafe_code, reason = "a foreign call")]
        let host = self.own(
            unsafe { (library.foundation.string_create)(ptr::null(), name.as_ptr(), length, UTF8, 0) },
            "server name",
        )?;
        // SAFETY: `host` is a live CFString.
        #[expect(unsafe_code, reason = "a foreign call")]
        let policy = self.own(unsafe { (library.policy_ssl)(1, host.at) }, "SSL policy")?;
        let mut trust = ptr::null();
        // SAFETY: `array` and `policy` are live, and `trust` takes the new reference.
        #[expect(unsafe_code, reason = "a foreign call")]
        let status = unsafe { (library.trust_create)(array.at, policy.at, &raw mut trust) };
        let trust = self.own(if status == 0 { trust } else { ptr::null() }, "trust")?;
        let seconds = now as f64 - EPOCH;
        // SAFETY: a call with plain arguments.
        #[expect(unsafe_code, reason = "a foreign call")]
        let date = self.own(unsafe { (library.date_create)(ptr::null(), seconds) }, "date")?;
        // SAFETY: `trust` and `date` are live.
        #[expect(unsafe_code, reason = "a foreign call")]
        let status = unsafe { (library.trust_date)(trust.at, date.at) };
        if status != 0 {
            return Err(other(format!("Security.framework cannot set the date: {status}")));
        }
        if !ocsp.is_empty() {
            let response = self.data(ocsp)?;
            // A response that Security refuses leaves the evaluation without it.
            // SAFETY: `trust` and `response` are live.
            #[expect(unsafe_code, reason = "a foreign call")]
            unsafe {
                (library.trust_ocsp)(trust.at, response.at);
            }
        }
        let mut error = ptr::null();
        // SAFETY: `trust` is live, and `error` takes a new reference when the evaluation fails.
        #[expect(unsafe_code, reason = "a foreign call")]
        if unsafe { (library.trust_evaluate)(trust.at, &raw mut error) } {
            return Ok(());
        }
        let error = self.own(error, "error")?;
        // SAFETY: `error` is a live CFError.
        #[expect(unsafe_code, reason = "a foreign call")]
        let code = unsafe { (library.error_code)(error.at) };
        Err(match code {
            EXPIRED => Error::InvalidCertificate(CertificateError::Expired),
            NOT_YET_VALID => Error::InvalidCertificate(CertificateError::NotValidYet),
            REVOKED => Error::InvalidCertificate(CertificateError::Revoked),
            NAME_MISMATCH => Error::InvalidCertificate(CertificateError::NotValidForName),
            NOT_TRUSTED => Error::InvalidCertificate(CertificateError::UnknownIssuer),
            _ => other(format!("{} (OSStatus {code})", self.describe(&error))),
        })
    }

    /// The text of a CFError.
    fn describe(&self, error: &Owned<'_>) -> String {
        // SAFETY: `error` is a live CFError.
        #[expect(unsafe_code, reason = "a foreign call")]
        let Ok(description) = self.own(unsafe { (self.library.error_description)(error.at) }, "text") else {
            return "Security.framework refused the chain".to_owned();
        };
        let mut text: [c_char; 512] = [0; 512];
        // SAFETY: `text` is valid for writes of 512 bytes, and the call ends the text with a NUL there.
        #[expect(unsafe_code, reason = "a foreign call")]
        let copied = unsafe { (self.library.string_bytes)(description.at, text.as_mut_ptr(), 512, UTF8) };
        if copied == 0 {
            return "Security.framework refused the chain".to_owned();
        }
        // SAFETY: the call wrote a NUL-terminated string into `text`.
        #[expect(unsafe_code, reason = "a C string from a foreign call")]
        let text = unsafe { CStr::from_ptr(text.as_ptr()) };
        text.to_string_lossy().into_owned()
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
        self.evaluate(&chain, &name, identity.now.as_secs(), identity.ocsp_response)?;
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
        true
    }

    fn hash_config(&self, hasher: &mut dyn std::hash::Hasher) {
        hasher.write(b"Security.framework");
    }
}
