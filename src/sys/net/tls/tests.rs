use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use rustls::{
    Connection, HandshakeKind, ServerConfig, Tcp, VecInput,
    client::danger::ServerIdentity,
    crypto::{CryptoProvider, Identity, SecureRandom},
    enums::ApplicationProtocol,
    error::CertificateError,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
    server::ServerSide,
};

use super::{Cause, Client, ENTROPY, Error, PROVIDER, RECEIVE, Session, Trust, verifier};

/// The signing keys of each test server, with the entropy of subrosa.
static SIGNER: rscrypto_rustls::sign::Provider = rscrypto_rustls::sign::Provider::new(&ENTROPY);

/// 2026-10-22T00:00:00Z, when the recorded chains were served.
const RECORDED: u64 = 1_792_627_200;

/// The path of the TLS fixture `name`.
pub(in crate::sys::net) fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tls")
        .join(name)
}

/// Each certificate of the PEM fixture `name`, in order.
pub(in crate::sys::net) fn certificates(name: &str) -> Vec<CertificateDer<'static>> {
    let bytes = fs::read(fixture(name)).unwrap();
    CertificateDer::pem_slice_iter(&bytes).map(Result::unwrap).collect()
}

/// A server for `leaf`, which takes only the key exchange groups that `groups` keeps.
fn server(leaf: &str, groups: impl Fn(&str) -> bool) -> Arc<ServerConfig> {
    let mut provider = CryptoProvider {
        key_provider: &SIGNER,
        ..PROVIDER.provider()
    };
    let kept: Vec<_> = provider
        .kx_groups
        .iter()
        .copied()
        .filter(|group| groups(&format!("{:?}", group.name())))
        .collect();
    provider.kx_groups = kept.into();
    let key = PrivateKeyDer::from_pem_slice(&fs::read(fixture("leaf.key")).unwrap()).unwrap();
    let mut config = ServerConfig::builder(Arc::new(provider))
        .with_no_client_auth()
        .with_single_cert(Arc::new(Identity::from_cert_chain(certificates(leaf)).unwrap()), key)
        .unwrap();
    config.alpn_protocols = vec![ApplicationProtocol::Http2];
    Arc::new(config)
}

/// The buffer of the next receive of `session`, which has room for [`RECEIVE`] bytes, as the driver needs.
fn lent(session: &mut Session) -> Vec<u8> {
    let buffer = session.buffer();
    assert!(buffer.capacity() - buffer.len() >= RECEIVE);
    buffer
}

/// One connection between a session and a server, in memory.
struct Pair {
    session: Session,
    server: Connection<ServerSide, Tcp>,
    input: VecInput,
    /// The plaintext that the server received.
    at_server: Vec<u8>,
    /// The plaintext that the session received.
    at_client: Vec<u8>,
}

impl Pair {
    fn new(client: &Client, config: &Arc<ServerConfig>) -> Self {
        Self {
            session: client.session("localhost").unwrap(),
            server: Connection::new(Arc::clone(config)).unwrap(),
            input: VecInput::default(),
            at_server: Vec::new(),
            at_client: Vec::new(),
        }
    }

    /// Moves the bytes of each side to the other until neither side has more. Server bytes arrive as driver receives
    /// of at most `piece` bytes. Each receive writes into the session buffer.
    fn pump(&mut self, piece: usize) -> Result<(), Error> {
        loop {
            let mut bytes = Vec::new();
            self.session.transmit(&mut bytes);
            let mut moved = !bytes.is_empty();
            let mut rest = &bytes[..];
            while !rest.is_empty() {
                self.input.read(&mut rest).unwrap();
            }
            let mut output = Vec::new();
            let handled = self
                .server
                .read_tls(&mut self.input, &mut output)
                .handle_all(&mut self.at_server);
            moved |= !output.is_empty();
            for chunk in output.chunks(piece) {
                let mut buffer = lent(&mut self.session);
                buffer.extend_from_slice(chunk);
                let at_client = &mut self.at_client;
                self.session
                    .received(buffer, &mut |plaintext| at_client.extend_from_slice(plaintext))?;
            }
            handled.map_err(Error::Tls)?;
            if !moved {
                return Ok(());
            }
        }
    }
}

/// Contract: trusted TLS 1.3 handshakes select `h2` through ALPN and carry bytes both ways. A
/// session is in its handshake until the flight of the server ends it. The server's 300 KiB arrives whole through
/// 1000-byte and 64 KiB receives. Split records decrypt when their remaining bytes arrive. A second session of the same
/// client resumes. Its first ClientHello carries a key share that a server of X25519 alone, or of X25519MLKEM768 alone,
/// takes with no HelloRetryRequest. A server that chooses `http/1.1` gets no `h2`. Catches lost partial-record
/// prefixes, overfilled borrowed buffers, missing ALPN, single key shares, and missing session caches. Catches a
/// handshake that reports its end before the server answers, so the engine starts before ALPN. Catches `h2` from a
/// server that chose HTTP/1.1. Oracle: the server of rustls, its handshake kind, and its ALPN protocols, and the bytes
/// each side sent.
#[test]
fn a_session_shakes_hands_resumes_and_carries_bytes() {
    let client = Client::new(Trust::Bundle(&fixture("ca.pem"))).unwrap();
    let config = server("localhost.pem", |_| true);
    let body: Vec<u8> = (0..300 << 10).map(|at: u32| at.to_le_bytes()[1]).collect();
    for piece in [1000, RECEIVE] {
        let mut pair = Pair::new(&client, &config);
        assert!(pair.session.handshaking());
        pair.pump(piece).unwrap();
        assert!(!pair.session.handshaking() && !pair.server.is_handshaking());
        assert!(pair.session.h2());
        pair.session.send(b"GET").unwrap();
        let mut sealed = Vec::new();
        pair.server.write(body.as_slice().into(), &mut sealed).unwrap();
        for chunk in sealed.chunks(piece) {
            let mut buffer = lent(&mut pair.session);
            buffer.extend_from_slice(chunk);
            let at_client = &mut pair.at_client;
            pair.session
                .received(buffer, &mut |plaintext| at_client.extend_from_slice(plaintext))
                .unwrap();
        }
        pair.pump(piece).unwrap();
        assert_eq!(pair.at_server, b"GET");
        assert_eq!(pair.at_client, body);
    }
    let mut again = Pair::new(&client, &config);
    again.pump(RECEIVE).unwrap();
    assert_eq!(again.server.handshake_kind(), Some(HandshakeKind::Resumed));

    for group in ["X25519", "X25519MLKEM768"] {
        let fresh = Client::new(Trust::Bundle(&fixture("ca.pem"))).unwrap();
        let mut pair = Pair::new(&fresh, &server("localhost.pem", |name| name == group));
        pair.pump(RECEIVE).unwrap();
        assert_eq!(pair.server.handshake_kind(), Some(HandshakeKind::Full), "{group}");
    }
    let mut eleven = (*config).clone();
    eleven.alpn_protocols = vec![ApplicationProtocol::Http11];
    let mut pair = Pair::new(&client, &Arc::new(eleven));
    pair.pump(RECEIVE).unwrap();
    assert!(!pair.session.h2());
}

/// Contract: hostname, validity, and signature checks are always on. Expired, differently named,
/// untrusted-root, and invalid-signature leaf certificates each fail the handshake. Each failure retains its cause.
/// Catches a verifier that skips a check. Oracle: `openssl verify` refuses each one (`tests/fixtures/tls/SOURCE.md`).
#[test]
fn a_session_refuses_each_broken_certificate() {
    let client = Client::new(Trust::Bundle(&fixture("ca.pem"))).unwrap();
    for leaf in ["expired.pem", "other-host.pem", "stranger.pem", "tampered.pem"] {
        let mut pair = Pair::new(&client, &server(leaf, |_| true));
        let Err(Error::Tls(rustls::Error::InvalidCertificate(cause))) = pair.pump(RECEIVE) else {
            panic!("{leaf}: the handshake did not fail on the certificate");
        };
        let expected = match leaf {
            "expired.pem" => matches!(cause, CertificateError::ExpiredContext { .. }),
            "other-host.pem" => matches!(cause, CertificateError::NotValidForNameContext { .. }),
            "stranger.pem" => matches!(cause, CertificateError::UnknownIssuer),
            _ => matches!(cause, CertificateError::BadSignature),
        };
        assert!(expected, "{leaf}: {cause:?}");
    }
}

/// Contract: an origin that offers only TLS 1.2 fails the handshake on its version, which is
/// SR7002. TLS-1.2-only OpenSSL answers subrosa ClientHello with `protocol_version`. It answers TLS-1.2-capable clients
/// with a TLS 1.2 ServerHello. Catches a cause that gives either answer as another failure, so as SR7004. Oracle: the
/// bytes of `openssl s_server -tls1_2` (`SOURCE.md`).
#[test]
fn an_origin_of_tls_1_2_alone_fails_on_its_version() {
    let client = Client::new(Trust::Bundle(&fixture("ca.pem"))).unwrap();
    for answer in ["tls12-alert.bin", "tls12-hello.bin"] {
        let mut session = client.session("localhost").unwrap();
        let mut buffer = lent(&mut session);
        buffer.extend_from_slice(&fs::read(fixture(answer)).unwrap());
        let error = session.received(buffer, &mut |_| {}).unwrap_err();
        assert_eq!(error.cause(), Cause::Version, "{answer}: {error}");
    }
}

/// Contract: native verification accepts index.crates.io, static.crates.io, and github.com
/// certificate chains at their service times. Uses macOS Security.framework, Linux distribution bundles, or Windows
/// crypt32. It refuses a chain for another name, a chain after its leaf expired, and a chain of a root that only a
/// test trusts. Catches unread host stores, chains without server intermediates, missing evaluation names or times,
/// and errors losing their causes. Oracle: the chains of the origins, recorded with OpenSSL (`SOURCE.md`).
#[test]
fn the_verifier_of_the_host_checks_recorded_chains() {
    let provider = PROVIDER.provider();
    let verifier = verifier(Trust::Host, &provider).unwrap();
    let at = |seconds: u64| UnixTime::since_unix_epoch(Duration::from_secs(seconds));
    let verify = |chain: &str, name: &str, now: UnixTime| {
        let identity = Identity::from_cert_chain(certificates(chain)).unwrap();
        let name = ServerName::try_from(name.to_owned()).unwrap();
        verifier
            .verify_identity(&ServerIdentity::new(&identity, &name, now))
            .map(drop)
    };
    for host in ["index.crates.io", "static.crates.io", "github.com"] {
        verify(&format!("chains/{host}.pem"), host, at(RECORDED)).unwrap();
    }
    let refused = |result: Result<(), rustls::Error>| match result {
        Err(rustls::Error::InvalidCertificate(cause)) => cause,
        other => panic!("{other:?}"),
    };
    let wrong = refused(verify("chains/static.crates.io.pem", "index.crates.io", at(RECORDED)));
    assert!(
        matches!(
            wrong,
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }
        ),
        "{wrong:?}"
    );
    // The leaf of github.com expires on 2026-11-29.
    let late = refused(verify(
        "chains/github.com.pem",
        "github.com",
        at(RECORDED + 60 * 86_400),
    ));
    assert!(
        matches!(
            late,
            CertificateError::Expired | CertificateError::ExpiredContext { .. }
        ),
        "{late:?}"
    );
    let stranger = refused(verify("brief.pem", "localhost", at(RECORDED)));
    assert!(matches!(stranger, CertificateError::UnknownIssuer), "{stranger:?}");
}

/// Contract: on Linux, `SSL_CERT_DIR` alone takes the place of the bundle of the distribution.
/// With `SSL_CERT_FILE` too, the roots of the file and of the directory both count. A child test process runs with
/// each environment. Catches a variable that counts only with the other, and a file whose roots hide the roots of the
/// directory. Oracle: `localhost.pem` comes from `ca.pem`, and `stranger.pem` from `stranger-ca.pem` (`SOURCE.md`).
#[cfg(target_os = "linux")]
#[test]
fn the_variables_of_openssl_name_the_roots_on_linux() {
    const TEST: &str = "sys::net::tls::tests::the_variables_of_openssl_name_the_roots_on_linux";
    // The leaves that the child must trust, from its parent.
    const TRUSTED: &str = "SUBROSA_TRUSTED_LEAVES";
    if let Some(expected) = std::env::var_os(TRUSTED) {
        let provider = PROVIDER.provider();
        let verifier = verifier(Trust::Host, &provider).unwrap();
        let trusted: Vec<&str> = ["localhost.pem", "stranger.pem"]
            .into_iter()
            .filter(|leaf| {
                let identity = Identity::from_cert_chain(certificates(leaf)).unwrap();
                let name = ServerName::try_from("localhost").unwrap();
                verifier
                    .verify_identity(&ServerIdentity::new(&identity, &name, UnixTime::now()))
                    .is_ok()
            })
            .collect();
        assert_eq!(trusted.join(" "), expected.to_str().unwrap());
        return;
    }
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!("sr-roots-{}-{time}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    fs::copy(fixture("ca.pem"), directory.join("ca.pem")).unwrap();
    for (file, expected) in [
        (None, "localhost.pem"),
        (Some(fixture("stranger-ca.pem")), "localhost.pem stranger.pem"),
    ] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", TEST, "--nocapture"]);
        child.env(TRUSTED, expected).env("SSL_CERT_DIR", &directory);
        match file {
            Some(file) => child.env("SSL_CERT_FILE", file),
            None => child.env_remove("SSL_CERT_FILE"),
        };
        let output = child.output().unwrap();
        assert!(output.status.success(), "{expected}: {output:?}");
    }
    fs::remove_dir_all(directory).unwrap();
}

/// The root and the CRL of `tests/fixtures/tls/revocation/` in the stores of the machine, which its drop removes.
#[cfg(windows)]
struct Stores;

#[cfg(windows)]
impl Stores {
    /// The name of the root, and of the issuer of its CRL, as `certutil -delstore` takes it.
    const ROOT: &str = "sr test revocation root";

    fn add() -> Self {
        for (store, file) in [("Root", "root.pem"), ("CA", "root.crl")] {
            let path = fixture("revocation").join(file);
            let added = std::process::Command::new("certutil")
                .args(["-f", "-addstore", store])
                .arg(&path)
                .output()
                .unwrap();
            assert!(added.status.success(), "{}", String::from_utf8_lossy(&added.stdout));
        }
        Self
    }
}

#[cfg(windows)]
impl Drop for Stores {
    fn drop(&mut self) {
        for store in ["CA", "Root"] {
            drop(
                std::process::Command::new("certutil")
                    .args(["-delstore", store, Self::ROOT])
                    .output(),
            );
        }
    }
}

/// Contract: crypt32 checks revocation from its cache only, so no handshake waits for a fetch. A leaf that a CRL of the
/// store revokes fails as revoked, which is SR7003. A leaf that the CRL does not list passes, and so does a leaf whose
/// CRL no cache holds, with no fetch of it. Catches a chain with no check of revocation, a check that fetches a CRL,
/// and an unknown state that fails. Oracle: `openssl verify -crl_check` accepts `good.pem`, finds `revoked.pem`
/// revoked, and finds no CRL for `unknown.pem` (`revocation/make.sh`).
#[cfg(windows)]
#[test]
#[ignore = "it changes the stores of the machine, so only an ephemeral Windows host runs it"]
fn crypt32_checks_revocation_from_its_cache_only() {
    // Each CRL distribution point of the fixtures names this port, so a fetch is a connection here.
    let listener = std::net::TcpListener::bind("127.0.0.1:47913").unwrap();
    listener.set_nonblocking(true).unwrap();
    let stores = Stores::add();
    let provider = PROVIDER.provider();
    let verifier = verifier(Trust::Host, &provider).unwrap();
    let verify = |chain: &str| {
        let identity = Identity::from_cert_chain(certificates(&format!("revocation/{chain}"))).unwrap();
        let name = ServerName::try_from("localhost".to_owned()).unwrap();
        verifier
            .verify_identity(&ServerIdentity::new(&identity, &name, UnixTime::now()))
            .map(drop)
    };
    verify("good.pem").unwrap();
    verify("unknown.pem").unwrap();
    let revoked = verify("revoked.pem");
    assert!(
        matches!(
            revoked,
            Err(rustls::Error::InvalidCertificate(CertificateError::Revoked))
        ),
        "{revoked:?}"
    );
    let fetched = listener.accept();
    assert!(
        fetched
            .as_ref()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock),
        "{fetched:?}"
    );
    drop(stores);
}

/// Contract: TLS entropy fills every buffer byte beyond `getentropy`'s 256-byte call limit. Two
/// fills differ. Catches a fill that writes only its first call, or nothing. Oracle: 1000 bytes that a source of
/// entropy repeats or leaves zero with probability below 2^-1000.
#[test]
fn the_entropy_fills_each_byte() {
    let (mut first, mut second) = ([0u8; 1000], [0u8; 1000]);
    ENTROPY.fill(&mut first).unwrap();
    ENTROPY.fill(&mut second).unwrap();
    assert_ne!(first, second);
    assert!(first[256..].iter().any(|&byte| byte != 0) && second[744..].iter().any(|&byte| byte != 0));
}

/// Contract: a failure of `getrandom` fails the fill at once and leaves each byte 0, with no other
/// source. A seccomp profile that refuses the call makes such a failure. Catches a fill that retries each error for
/// ever, so that each handshake hangs. Oracle: a kernel filter of the thread of the fill makes `getrandom` fail with
/// EPERM. The fill of 32 bytes of 1 must come back within 5 s.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_getrandom_fails_the_fill() {
    let (sender, filled) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        crate::sys::tests::deny(libc::SYS_getrandom, None);
        let mut output = [1u8; 32];
        let failed = ENTROPY.fill(&mut output).is_err();
        sender.send((failed, output)).unwrap();
    });
    assert_eq!(filled.recv_timeout(Duration::from_secs(5)), Ok((true, [0; 32])));
}
