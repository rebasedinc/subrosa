//! TLS 1.3 for every subrosa connection. Uses rustls with its sole crypto provider,
//! `rscrypto-rustls`, plus host entropy and certificate verification. The provider has no TLS 1.2 suites, so an
//! origin that offers only TLS 1.2 fails its handshake.
//!
//! A [`Session`] does no I/O. The driver receives into the buffer of the session, where rustls decrypts each record in
//! place, and [`Session::transmit`] gives the bytes to send.

use std::{
    fmt, fs, io, mem,
    path::{Path, PathBuf},
    sync::Arc,
};

use rustls::{
    ClientConfig, Connection, RootCertStore, Tcp, TlsInputBuffer,
    client::{ClientSide, WebPkiServerVerifier, danger::ServerVerifier},
    crypto::{CryptoProvider, GetRandomFailed, SecureRandom, kx::NamedGroup},
    enums::ApplicationProtocol,
    pki_types::{CertificateDer, ServerName, pem::PemObject},
};

#[cfg(target_os = "macos")]
use apple::Verifier as NativeVerifier;
#[cfg(any(target_os = "macos", windows))]
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerIdentity, SignatureVerificationInput},
    crypto::{Identity, SignatureScheme, VerifiedIdentity},
    error::CertificateError,
};
#[cfg(windows)]
use windows::Verifier as NativeVerifier;

#[cfg(target_os = "macos")]
mod apple;
#[cfg(windows)]
mod windows;

/// The least free capacity of the buffer that a receive fills.
pub const RECEIVE: usize = 64 << 10;

static ENTROPY: Entropy = Entropy;

static PROVIDER: rscrypto_rustls::ClientProvider = rscrypto_rustls::ClientProvider::new(&ENTROPY);

/// The bundles of the Linux distributions, in the order that subrosa reads them.
#[cfg(target_os = "linux")]
const BUNDLES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

/// The directories of roots that subrosa reads on Linux when no bundle exists.
#[cfg(target_os = "linux")]
const DIRECTORIES: &[&str] = &["/etc/ssl/certs", "/etc/pki/tls/certs"];

/// Where a client takes the roots that it trusts.
#[derive(Clone, Copy, Debug)]
pub enum Trust<'a> {
    /// The certificate verifier of the host: Security.framework on macOS and the chain engine of `crypt32.dll` on
    /// Windows. On Linux, the files that `SSL_CERT_FILE` and `SSL_CERT_DIR` name, else the bundle of the
    /// distribution.
    Host,
    /// Only the roots of a PEM bundle, in place of the store of the host.
    Bundle(&'a Path),
}

/// Why TLS failed.
#[derive(Debug)]
pub enum Error {
    /// The host has no store of roots. Each path that subrosa searched.
    NoStore(Vec<PathBuf>),
    /// A bundle cannot be read, or holds no root.
    Bundle(PathBuf, io::Error),
    /// The certificate verifier of the host cannot be loaded.
    Verifier(String),
    /// The name of an origin is neither a DNS name nor an IP address.
    Name(String),
    /// rustls refused the configuration, the handshake, or a record.
    Tls(rustls::Error),
}

/// What a failure of TLS means for the user.
#[derive(Debug, PartialEq, Eq)]
pub enum Cause {
    /// The roots or the verifier of the host cannot be loaded.
    Roots,
    /// The origin offers no TLS 1.3, which is the one version of subrosa.
    Version,
    /// The verifier refused the certificate of the origin.
    Certificate,
    /// Another failure of the handshake or of a record.
    Other,
}

impl Error {
    /// What the failure means for the user.
    #[must_use]
    pub const fn cause(&self) -> Cause {
        use rustls::error::{AlertDescription, PeerIncompatible as Peer};
        match self {
            Self::NoStore(_) | Self::Bundle(..) | Self::Verifier(_) => Cause::Roots,
            Self::Tls(
                rustls::Error::AlertReceived(AlertDescription::ProtocolVersion)
                | rustls::Error::PeerIncompatible(
                    Peer::ServerTlsVersionIsDisabledByOurConfig
                    | Peer::ServerDoesNotSupportTls12Or13
                    | Peer::SupportedVersionsExtensionRequired,
                ),
            ) => Cause::Version,
            Self::Tls(rustls::Error::InvalidCertificate(_)) => Cause::Certificate,
            Self::Name(_) | Self::Tls(_) => Cause::Other,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoStore(_) => write!(f, "this host has no store of trusted roots"),
            Self::Bundle(path, error) => write!(f, "cannot read the roots of `{}`: {error}", path.display()),
            Self::Verifier(error) => write!(f, "cannot load the certificate verifier of the host: {error}"),
            Self::Name(name) => write!(f, "`{name}` is neither a DNS name nor an IP address"),
            Self::Tls(error) => write!(f, "{error}"),
        }
    }
}

/// The configuration of each connection of one process. A later connection to an origin resumes its TLS 1.3 session.
#[derive(Clone, Debug)]
pub struct Client {
    config: Arc<ClientConfig>,
}

impl Client {
    /// A client that trusts the roots of `trust`, and offers `h2`, then `http/1.1`.
    ///
    /// # Errors
    ///
    /// The roots or the verifier of the host cannot be loaded.
    pub fn new(trust: Trust<'_>) -> Result<Self, Error> {
        let mut provider = PROVIDER.provider();
        // In December 2026, `github.com`, `api.github.com` and `ghcr.io` take X25519, but no post-quantum group and no
        // P-384. rustls sends one share of the first classical group, so P-384 goes last. The X25519MLKEM768 share
        // already contains the share of X25519.
        provider
            .kx_groups
            .to_mut()
            .sort_by_key(|group| group.name() == NamedGroup::secp384r1);
        let provider = Arc::new(provider);
        let verifier = verifier(trust, &provider)?;
        let mut config = ClientConfig::builder(provider)
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth()
            .map_err(Error::Tls)?;
        config.alpn_protocols = vec![ApplicationProtocol::Http2, ApplicationProtocol::Http11];
        Ok(Self {
            config: Arc::new(config),
        })
    }

    /// A session with `host`, whose first bytes to send are its ClientHello.
    ///
    /// # Errors
    ///
    /// `host` is neither a DNS name nor an IP address.
    pub fn session(&self, host: &str) -> Result<Session, Error> {
        let name = ServerName::try_from(host.to_owned()).map_err(|_| Error::Name(host.to_owned()))?;
        let mut output = Vec::new();
        let connection = self.config.connect(name).build(&mut output).map_err(Error::Tls)?;
        Ok(Session {
            connection,
            input: Input::default(),
            output,
        })
    }
}

/// The TLS state of one connection.
#[derive(Debug)]
pub struct Session {
    connection: Connection<ClientSide, Tcp>,
    input: Input,
    /// The bytes for the server that no transmit took yet.
    output: Vec<u8>,
}

impl Session {
    /// Whether the handshake is in progress.
    #[must_use]
    pub fn handshaking(&self) -> bool {
        self.connection.is_handshaking()
    }

    /// Whether the server chose HTTP/2 through ALPN. Else the connection carries HTTP/1.1.
    #[must_use]
    pub fn h2(&self) -> bool {
        self.connection.alpn_protocol() == Some(&ApplicationProtocol::Http2)
    }

    /// Whether the server sent `close_notify`, so it sends nothing more.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.input.close_notify
    }

    /// Moves the bytes for the server to the end of `buffer`.
    pub fn transmit(&mut self, buffer: &mut Vec<u8>) {
        buffer.append(&mut self.output);
    }

    /// Seals `plaintext` into records for the server.
    ///
    /// # Errors
    ///
    /// The handshake is in progress, or the connection failed.
    pub fn send(&mut self, plaintext: &[u8]) -> Result<(), Error> {
        self.connection
            .write(plaintext.into(), &mut self.output)
            .map_err(Error::Tls)
    }

    /// The buffer for the next receive: the bytes of a partial record, then at least [`RECEIVE`] bytes of free
    /// capacity. [`Session::received`] takes it back.
    pub fn buffer(&mut self) -> Vec<u8> {
        self.input.lend()
    }

    /// Takes back a receive buffer with server bytes appended after its previous length. Delivers each record's
    /// plaintext to `plaintext`. A buffer with no new bytes means that the server closed the connection.
    ///
    /// # Errors
    ///
    /// A record or the handshake failed. The bytes to send hold the alert for the server.
    pub fn received(&mut self, buffer: Vec<u8>, plaintext: &mut impl FnMut(&[u8])) -> Result<(), Error> {
        self.input.take(buffer);
        let mut records = self.connection.read_tls(&mut self.input, &mut self.output);
        while let Some(payload) = records.next_payload() {
            plaintext(payload.map_err(Error::Tls)?.bytes());
        }
        Ok(())
    }
}

/// The bytes from the server, in one buffer that the driver fills and rustls decrypts in place.
#[derive(Debug, Default)]
struct Input {
    bytes: Vec<u8>,
    /// The count of bytes at the start that rustls discarded.
    start: usize,
    /// The length of the buffer when the driver took it.
    lent: usize,
    /// Whether a receive got no bytes, as at the close of the connection.
    end: bool,
    close_notify: bool,
}

impl Input {
    fn lend(&mut self) -> Vec<u8> {
        if self.bytes.capacity() - self.bytes.len() < RECEIVE {
            // Only a partial record stays, so the move is short.
            self.bytes.drain(..self.start);
            self.start = 0;
            self.bytes.reserve(RECEIVE);
        }
        self.lent = self.bytes.len();
        mem::take(&mut self.bytes)
    }

    fn take(&mut self, bytes: Vec<u8>) {
        self.end |= bytes.len() == self.lent;
        self.bytes = bytes;
    }
}

impl TlsInputBuffer for Input {
    fn slice_mut(&mut self) -> &mut [u8] {
        self.bytes.get_mut(self.start..).unwrap_or_default()
    }

    fn discard(&mut self, count: usize) {
        self.start += count;
    }

    fn received_close_notify(&mut self) {
        self.close_notify = true;
    }

    fn has_seen_eof(&self) -> bool {
        self.end
    }
}

/// The verifier of the certificates of each server.
fn verifier(trust: Trust<'_>, provider: &CryptoProvider) -> Result<Arc<dyn ServerVerifier>, Error> {
    let roots = match trust {
        Trust::Bundle(path) => bundle(path)?,
        #[cfg(target_os = "linux")]
        Trust::Host => linux()?,
        #[cfg(any(target_os = "macos", windows))]
        Trust::Host => return Ok(Arc::new(NativeVerifier::new(provider)?)),
    };
    let verifier = WebPkiServerVerifier::builder(Arc::new(roots), provider)
        .build()
        .map_err(|error| Error::Verifier(error.to_string()))?;
    Ok(Arc::new(verifier))
}

#[cfg(any(target_os = "macos", windows))]
impl ServerVerifier for NativeVerifier {
    fn verify_identity<'a>(&self, identity: &ServerIdentity<'a, '_>) -> Result<VerifiedIdentity<'a>, rustls::Error> {
        let Identity::X509(certificates) = identity.identity else {
            return Err(rustls::Error::InvalidCertificate(CertificateError::BadEncoding));
        };
        let name = match identity.server_name {
            ServerName::DnsName(name) => std::borrow::Cow::Borrowed(name.as_ref()),
            ServerName::IpAddress(address) => std::borrow::Cow::Owned(std::net::IpAddr::from(*address).to_string()),
            _ => return Err(rustls::Error::InvalidCertificate(CertificateError::NotValidForName)),
        };
        self.evaluate(certificates, &name, identity.now.as_secs(), identity.ocsp_response)?;
        // Without an expiry, the lifetime of each ticket limits a resumed session.
        Ok(VerifiedIdentity::assertion(identity.identity.clone(), None))
    }

    fn verify_tls12_signature(
        &self,
        input: &SignatureVerificationInput<'_>,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(input, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        input: &SignatureVerificationInput<'_>,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(input, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }

    fn request_ocsp_response(&self) -> bool {
        Self::REQUEST_OCSP
    }

    fn hash_config(&self, hasher: &mut dyn std::hash::Hasher) {
        hasher.write(Self::ENGINE);
    }
}

/// The roots of a PEM bundle.
fn bundle(path: &Path) -> Result<RootCertStore, Error> {
    let mut roots = RootCertStore::empty();
    add(&mut roots, path).map_err(|error| Error::Bundle(path.to_owned(), error))?;
    if roots.is_empty() {
        return Err(Error::Bundle(
            path.to_owned(),
            io::Error::new(io::ErrorKind::InvalidData, "the file holds no certificate"),
        ));
    }
    Ok(roots)
}

/// Adds each certificate of a PEM file to `roots`. A certificate that webpki cannot read is skipped, as a store of a
/// host can hold one.
fn add(roots: &mut RootCertStore, path: &Path) -> io::Result<()> {
    let bytes = fs::read(path)?;
    let certificates: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(&bytes).collect();
    let certificates = certificates.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    roots.add_parsable_certificates(certificates);
    Ok(())
}

/// Linux trust store. Uses `SSL_CERT_FILE` and `SSL_CERT_DIR`, otherwise the first distribution bundle containing
/// roots. Otherwise, reads all files from root directories.
#[cfg(target_os = "linux")]
fn linux() -> Result<RootCertStore, Error> {
    let file = std::env::var_os("SSL_CERT_FILE").map(PathBuf::from);
    let directories = std::env::var_os("SSL_CERT_DIR").map(|value| std::env::split_paths(&value).collect::<Vec<_>>());
    let named = file.is_some() || directories.is_some();
    let mut roots = RootCertStore::empty();
    let mut searched = Vec::new();
    let files: Vec<PathBuf> = if named {
        file.into_iter().collect()
    } else {
        BUNDLES.iter().map(PathBuf::from).collect()
    };
    for file in files {
        // A missing or unreadable file of the store is the same as an empty one: the search goes on.
        drop(add(&mut roots, &file));
        searched.push(file);
        if !named && !roots.is_empty() {
            return Ok(roots);
        }
    }
    let directories = directories.unwrap_or_else(|| DIRECTORIES.iter().map(PathBuf::from).collect());
    for directory in directories {
        for entry in fs::read_dir(&directory).into_iter().flatten().flatten() {
            drop(add(&mut roots, &entry.path()));
        }
        searched.push(directory);
    }
    if roots.is_empty() {
        return Err(Error::NoStore(searched));
    }
    Ok(roots)
}

/// The entropy of the host (`sys::entropy`). A failure fails the handshake, with no other source.
#[derive(Debug)]
struct Entropy;

impl SecureRandom for Entropy {
    fn fill(&self, output: &mut [u8]) -> Result<(), GetRandomFailed> {
        if crate::sys::entropy::fill(output) {
            return Ok(());
        }
        output.fill(0);
        Err(GetRandomFailed)
    }
}

#[cfg(test)]
pub(super) mod tests;
