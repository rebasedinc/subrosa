//! The sockets of the internet of an image, which the tracer hosts share: the sockets whose close has an event, and the
//! events of a socket (`src/format/trace.rs`). A socket is a descriptor on Unix and a handle on Windows, in the 8 bytes
//! of an event.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::record::push;

#[cfg(unix)]
use super::unix::now;
#[cfg(windows)]
use super::windows::now;

/// The sockets of the internet that have the event `I`, `J`, or `T` in the record of the image: one bit for each socket
/// below [`SOCKETS`]. The close of such a socket gets the event `B`, and so does each one that is open at the end of the
/// image ([`close_each`]). The child of a fork on Unix drops them (`forget`): the record of its parent holds their
/// events.
static TRACKED: [AtomicU64; SOCKETS / 64] = [const { AtomicU64::new(0) }; SOCKETS / 64];
/// The bound of [`TRACKED`]: 65,536 descriptors on Unix, and as many handles on Windows, where each handle is a multiple
/// of 4.
const SOCKETS: usize = 1 << 16;
/// The bits of a handle of Windows that are always 0.
const LOW: u32 = if cfg!(windows) { 2 } else { 0 };

/// The pairs of a socket and a peer whose datagrams have an event, each as its hash ([`fresh`]). So a peer costs one
/// event, and not one for each datagram. A pair can leave the table for another one, and its next datagram then has an
/// event again.
#[cfg(unix)]
static MET: [AtomicU64; 512] = [const { AtomicU64::new(0) }; 512];
/// The count of the closes of [`TRACKED`]. A descriptor names another socket after a close, so each pair is new again.
static CLOSES: AtomicU64 = AtomicU64::new(0);

fn bit(socket: u64) -> Option<(&'static AtomicU64, u64)> {
    let at = usize::try_from(socket >> LOW).ok().filter(|&at| at < SOCKETS)?;
    Some((&TRACKED[at / 64], 1 << (at % 64)))
}

/// Whether a socket of the internet of the type `kind` and the protocol `protocol` is one of TCP or of UDP, whose
/// connection has a pair of addresses: a stream or a datagram socket of the protocol 0, 6 (TCP), or 17 (UDP). Each
/// host gives the types 1 (stream) and 2 (datagram) in the low 4 bits.
pub(crate) fn transport(kind: i32, protocol: i32) -> bool {
    matches!(kind & 0xf, 1 | 2) && matches!(protocol, 0 | 6 | 17)
}

/// Adds the socket `socket` to [`TRACKED`]. Returns `false` for a socket past its bound.
pub(crate) fn track(socket: u64) -> bool {
    bit(socket).map(|(word, bit)| word.fetch_or(bit, Relaxed)).is_some()
}

pub(crate) fn tracked(socket: u64) -> bool {
    bit(socket).is_some_and(|(word, bit)| word.load(Relaxed) & bit != 0)
}

/// Whether [`MET`] has no datagram that the socket `socket` sent to the address `peer`, or that it `took` from there.
/// It has it then.
#[cfg(unix)]
pub(crate) fn fresh(socket: u64, took: bool, peer: &[u8]) -> bool {
    let words = peer.chunks(8).map(|part| {
        let mut word = [0; 8];
        word[..part.len()].copy_from_slice(part);
        u64::from_ne_bytes(word)
    });
    let pair = [CLOSES.load(Relaxed), socket << 1 | u64::from(took)]
        .into_iter()
        .chain(words);
    let pair = pair.fold(0, |hash: u64, word| {
        let hash = (hash ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        hash ^ hash >> 32
    });
    let at = (pair % 512) as usize;
    let (first, second) = (&MET[at], &MET[at ^ 1]);
    let new = first.load(Relaxed) != pair && second.load(Relaxed) != pair;
    if new {
        second.store(first.swap(pair, Relaxed), Relaxed);
    }
    new
}

/// The socket `socket` closes: a socket of [`TRACKED`] gets the event `B` before the call.
pub(crate) fn closing(socket: u64) {
    if let Some((word, bit)) = bit(socket)
        && word.load(Relaxed) & bit != 0
        && word.fetch_and(!bit, Relaxed) & bit != 0
    {
        CLOSES.fetch_add(1, Relaxed);
        push([b"B", &socket.to_le_bytes(), &now().to_le_bytes()]);
    }
}

/// The image ends, so each socket of [`TRACKED`] closes: each gets the event `B` now.
pub(crate) fn close_each() {
    let time = now().to_le_bytes();
    for (at, word) in TRACKED.iter().enumerate() {
        let mut bits = match word.load(Relaxed) {
            0 => continue,
            _ => word.swap(0, Relaxed),
        };
        while bits != 0 {
            let socket = ((at * 64) as u64 + u64::from(bits.trailing_zeros())) << LOW;
            bits &= bits - 1;
            push([b"B", &socket.to_le_bytes(), &time]);
        }
    }
}

/// The child of a fork drops each socket of [`TRACKED`], and each pair is new to it.
#[cfg(unix)]
pub(crate) fn forget() {
    CLOSES.fetch_add(1, Relaxed);
    for word in &TRACKED {
        if word.load(Relaxed) != 0 {
            word.store(0, Relaxed);
        }
    }
}

/// The families of the sockets of the internet on the host.
pub(crate) const AF_INET: u16 = 2;
pub(crate) const AF_INET6: u16 = if cfg!(target_os = "linux") {
    10
} else if cfg!(target_os = "macos") {
    30
} else {
    23
};

/// The bytes of a `sockaddr_storage`, which holds each socket address of the host.
pub(crate) const ADDRESS: usize = 128;

/// The family of the socket address `bytes`, or `None` for an address with no family. The family comes after the
/// length byte on macOS, and first on the other hosts.
pub(crate) fn family(bytes: &[u8]) -> Option<u16> {
    let &[first, second, ..] = bytes else {
        return None;
    };
    Some(match cfg!(target_os = "macos") {
        true => u16::from(second),
        false => u16::from_ne_bytes([first, second]),
    })
}

/// Writes the event `tag` (`J`, `T`, `n`, `s`, or `t`) of the socket `socket` of the internet: the time, the address of
/// the socket, and `remote`, the address of its call, or with none the address of the peer. `name` writes the address
/// of the socket, or of its peer (`true`), into its buffer and gives its length, which is 0 when the call fails. Its
/// close then gets the event `B`. Returns `false`, and writes nothing, when an address does not read or is of another
/// family.
pub(crate) fn joined(
    tag: u8,
    socket: u64,
    remote: Option<&[u8]>,
    name: impl Fn(bool, &mut [u8; ADDRESS]) -> usize,
) -> bool {
    let time = now();
    let (mut local, mut peer) = ([0u8; ADDRESS], [0u8; ADDRESS]);
    let local_len = name(false, &mut local);
    let remote = match remote {
        Some(remote) => remote,
        None => {
            let len = name(true, &mut peer);
            &peer[..len]
        }
    };
    let (mut ours, mut theirs) = ([0u8; ENCODED], [0u8; ENCODED]);
    let (Some(ours), Some(theirs)) = (address(&local[..local_len], &mut ours), address(remote, &mut theirs)) else {
        return false;
    };
    track(socket);
    push([&[tag], &socket.to_le_bytes(), &time.to_le_bytes(), ours, theirs]);
    true
}

/// The most bytes of an address of a socket event: an address of family 6.
pub(crate) const ENCODED: usize = 23;

/// Writes into `out` the address of a socket event for the bytes `bytes` of a socket address of the family 6 or 4: its
/// family, its port, its IP address in the order of the network, and the scope of family 6. Each host holds the port at
/// bytes 2 to 4 in the order of the network, and the IP address at 4 (`sockaddr_in`) or at 8, with the scope at 24
/// (`sockaddr_in6`). Gives the bytes, or `None` for an address of another family or that its bytes cut.
fn address<'o>(bytes: &[u8], out: &'o mut [u8; ENCODED]) -> Option<&'o [u8]> {
    let v6 = match family(bytes)? {
        AF_INET => false,
        AF_INET6 => true,
        _ => return None,
    };
    let (ip, end) = if v6 { (8..24, 28) } else { (4..8, 8) };
    let bytes = bytes.get(..end)?;
    let len = 3 + ip.len();
    out[0] = if v6 { 6 } else { 4 };
    out[1..3].copy_from_slice(&u16::from_be_bytes([bytes[2], bytes[3]]).to_le_bytes());
    out[3..len].copy_from_slice(&bytes[ip]);
    if !v6 {
        return Some(&out[..len]);
    }
    // The scope is a number of the host, which is little-endian.
    out[len..len + 4].copy_from_slice(&bytes[24..28]);
    Some(&out[..len + 4])
}
