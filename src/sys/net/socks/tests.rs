use super::{Error, Socks5, Target};

fn bytes(hex: &str) -> Vec<u8> {
    (hex.as_bytes().chunks(2))
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn sent(socks: &mut Socks5) -> String {
    let mut out = Vec::new();
    socks.transmit(&mut out);
    out.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Contract (RFC 1928, Sections 3 to 6, and RFC 1929, Section 2): the greeting offers no authentication, and username
/// and password when subrosa has them. Connect requests encode names as type 3, IPv4 as type 1, and IPv6 as type 4. Ports
/// use network order. Every reply address type opens the tunnel, including bytewise reads and a reply split after its
/// first byte. Bytes after the reply become the tunnel's first bytes. Catches incorrect greetings and authentication
/// despite a no-auth selection. Catches local name resolution, incorrect address types or port order, mis-sized reply
/// reads, and lost tunnel bytes. Catches a reply byte read at the wrong offset after a split. Oracle: each message
/// derived by hand from the RFCs.
#[test]
fn a_tunnel_opens_after_each_kind_of_reply() {
    let mut socks = Socks5::new(Target::Name("crates.io"), 443, None).unwrap();
    assert_eq!(sent(&mut socks), "050100");
    assert_eq!(socks.receive(&bytes("0500")), Ok(None));
    assert_eq!(sent(&mut socks), "05010003096372617465732e696f01bb");
    // Bound to 127.0.0.1:8080, then the first two bytes of the tunnel, in two reads.
    let reply = bytes("050000017f0000011f901603");
    assert_eq!(socks.receive(&reply[..1]), Ok(None));
    assert_eq!(socks.receive(&reply[1..]), Ok(Some(9)));

    let mut socks = Socks5::new(Target::V4([10, 0, 0, 1]), 80, Some((b"u", b"pw"))).unwrap();
    assert_eq!(sent(&mut socks), "05020002");
    assert_eq!(socks.receive(&bytes("0502")), Ok(None));
    assert_eq!(sent(&mut socks), "010175027077");
    assert_eq!(socks.receive(&bytes("0100")), Ok(None));
    assert_eq!(sent(&mut socks), "050100010a0000010050");
    // A reply that names its bound address by name: `host`, port 80. Each byte comes alone.
    let reply = bytes("0500000304686f73740050");
    let opened: Vec<Option<usize>> = reply
        .iter()
        .map(|byte| socks.receive(std::slice::from_ref(byte)).unwrap())
        .collect();
    assert_eq!(opened.iter().filter(|open| open.is_some()).count(), 1);
    assert_eq!(opened.last(), Some(&Some(1)));

    let mut v6 = [0; 16];
    v6[15] = 1;
    let mut socks = Socks5::new(Target::V6(v6), 443, None).unwrap();
    sent(&mut socks);
    assert_eq!(socks.receive(&bytes("0500")), Ok(None));
    assert_eq!(sent(&mut socks), format!("05010004{}01bb", "00".repeat(15) + "01"));
    let reply = bytes(&format!("05000004{}01bb", "00".repeat(16)));
    assert_eq!(socks.receive(&reply), Ok(Some(22)));
}

/// Contract (RFC 1928, Sections 3 and 6; RFC 1929, Section 2): handshakes reject absent or unoffered methods, refused
/// credentials, and refused connects. Connect failures retain reply codes. Rejects incorrect versions and unknown
/// address types. A name or a credential longer than 255 bytes never goes out. Catches a refused tunnel taken as
/// open, a lost reply code, and a length byte that wraps. Oracle: each message derived by hand from the RFCs.
#[test]
fn each_refusal_and_broken_reply_fails_the_handshake() {
    let fail = |rule| Err(Error { rule, reply: None });
    let plain = || Socks5::new(Target::Name("a"), 1, None).unwrap();
    let mut socks = plain();
    assert_eq!(
        socks.receive(&bytes("05ff")),
        fail("the SOCKS5 proxy accepts no method that subrosa offers")
    );
    let mut socks = plain();
    assert_eq!(
        socks.receive(&bytes("0502")),
        fail("the SOCKS5 proxy chose a method that subrosa did not offer")
    );
    let mut socks = Socks5::new(Target::Name("a"), 1, Some((b"u", b"p"))).unwrap();
    assert_eq!(socks.receive(&bytes("0502")), Ok(None));
    assert_eq!(
        socks.receive(&bytes("0101")),
        fail("the SOCKS5 proxy refused the username and password")
    );
    let mut socks = plain();
    assert_eq!(socks.receive(&bytes("0500")), Ok(None));
    let refused = Err(Error {
        rule: "the SOCKS5 proxy refused the connect",
        reply: Some(5),
    });
    assert_eq!(socks.receive(&bytes("05050001000000000000")), refused);
    let mut socks = plain();
    assert_eq!(socks.receive(&bytes("0500")), Ok(None));
    let version = "a SOCKS5 message has the wrong version or a reserved byte that is not 0";
    assert_eq!(socks.receive(&bytes("04000001000000000000")), fail(version));
    let mut socks = plain();
    assert_eq!(socks.receive(&bytes("0500")), Ok(None));
    assert_eq!(
        socks.receive(&bytes("0500000500")),
        fail("the SOCKS5 reply has an unknown address type")
    );
    let long = "a".repeat(256);
    assert_eq!(
        Socks5::new(Target::Name(&long), 1, None).unwrap_err().rule,
        "a SOCKS5 host name is longer than 255 bytes"
    );
    let credentials = Some((long.as_bytes(), &b"p"[..]));
    let rule = Socks5::new(Target::Name("a"), 1, credentials).unwrap_err().rule;
    assert_eq!(rule, "a SOCKS5 username or password is longer than 255 bytes");
}
