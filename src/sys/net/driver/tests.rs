use std::{
    io::{ErrorKind, Read, Write},
    net::{SocketAddr, TcpListener},
    time::{Duration, Instant},
};

use super::{Completion, Driver, Kind, Token};

/// Each backend of this host. Linux gives io_uring, which each Linux host of the gate must allow, and epoll.
fn drivers() -> Vec<Driver> {
    let best = Driver::new().unwrap();
    #[cfg(target_os = "linux")]
    {
        assert!(matches!(best.kind(), Kind::IoUring), "{:?}", best.kind());
        let readiness = Driver::readiness().unwrap();
        assert!(matches!(readiness.kind(), Kind::Epoll(None)), "{:?}", readiness.kind());
        vec![best, readiness]
    }
    #[cfg(target_os = "macos")]
    {
        assert!(matches!(best.kind(), Kind::Kqueue), "{:?}", best.kind());
        vec![best]
    }
    #[cfg(windows)]
    {
        assert!(matches!(best.kind(), Kind::Iocp), "{:?}", best.kind());
        vec![best]
    }
}

/// A driver and the completions that no test took yet.
struct Tested {
    driver: Driver,
    out: Vec<Completion>,
}

/// Waits until the driver completes an operation of `token` that `matches` takes, and returns it.
fn until(tested: &mut Tested, token: Token, matches: impl Fn(&Completion) -> bool) -> Completion {
    let deadline = Instant::now() + Duration::from_secs(10);
    let Tested { driver, out } = tested;
    loop {
        if let Some(at) = out
            .iter()
            .position(|completion| matches(completion) && owner(completion) == Some(token))
        {
            return out.remove(at);
        }
        assert!(Instant::now() < deadline, "no completion for {token}: {out:?}");
        driver.wait(Some(deadline), out).unwrap();
    }
}

fn owner(completion: &Completion) -> Option<Token> {
    match completion {
        Completion::Connected { token, .. } | Completion::Sent { token, .. } | Completion::Received { token, .. } => {
            Some(*token)
        }
        Completion::Woken => None,
    }
}

/// Each byte that `token` receives until its peer closes.
fn drain(tested: &mut Tested, token: Token) -> Vec<u8> {
    let mut all = Vec::new();
    loop {
        tested.driver.receive(token, Vec::with_capacity(16_384));
        match until(tested, token, |completion| {
            matches!(completion, Completion::Received { .. })
        }) {
            Completion::Received { result: Ok(bytes), .. } if bytes.is_empty() => return all,
            Completion::Received { result: Ok(bytes), .. } => all.extend(bytes),
            other => panic!("{other:?}"),
        }
    }
}

/// Contract (layer 2): each backend completes connects once and sends only after writing every byte.
/// Includes an 8 MiB buffer that fills the socket and waits for its peer. Returns the buffer empty. A receive
/// completes with the bytes that came, and with no bytes once the peer closed. A second receive in flight ends at
/// once with `ResourceBusy`, and the first one goes on. On Unix, a send that its peer resets ends with the reset. 64
/// connections complete together, more than one wait takes at a time. Catches early send completion and writes
/// waiting for past edges. Catches a short send that completes as whole, and a reset send that never ends. Catches
/// lost or repeated receive bytes and subsequent receives taking earlier buffers. Catches closed peers treated as open
/// and readiness lost beyond one wait's events. Oracle: the bytes that each peer sent and counted, and the reset of
/// a peer that closes with bytes unread.
#[test]
fn connections_send_and_receive_through_the_driver() {
    for driver in drivers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let peers = std::thread::spawn(move || {
            for _ in 0..65 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut length = [0; 8];
                stream.read_exact(&mut length).unwrap();
                request.resize(usize::try_from(u64::from_be_bytes(length)).unwrap(), 0);
                stream.read_exact(&mut request).unwrap();
                let sum: u64 = request.iter().map(|&byte| u64::from(byte)).sum();
                stream.write_all(format!("{} {sum}", request.len()).as_bytes()).unwrap();
            }
        });
        let mut tested = Tested {
            driver,
            out: Vec::new(),
        };
        let message = |body: &[u8]| [&(body.len() as u64).to_be_bytes()[..], body].concat();
        let big: Vec<u8> = (0..8 << 20).map(|at: u32| at.to_le_bytes()[0] ^ 0x5a).collect();
        let sum: u64 = big.iter().map(|&byte| u64::from(byte)).sum();
        let token = tested.driver.connect(address).unwrap();
        let connected = until(&mut tested, token, |completion| {
            matches!(completion, Completion::Connected { .. })
        });
        assert!(matches!(connected, Completion::Connected { result: Ok(()), .. }));
        tested.driver.receive(token, Vec::with_capacity(16_384));
        tested.driver.receive(token, Vec::with_capacity(16_384));
        match until(&mut tested, token, |completion| {
            matches!(completion, Completion::Received { .. })
        }) {
            Completion::Received { result: Err(error), .. } => {
                assert_eq!(error.kind(), std::io::ErrorKind::ResourceBusy)
            }
            other => panic!("{other:?}"),
        }
        tested.driver.send(token, message(&big));
        match until(&mut tested, token, |completion| {
            matches!(completion, Completion::Sent { .. })
        }) {
            Completion::Sent { result: Ok(buffer), .. } => assert!(buffer.is_empty() && buffer.capacity() >= 8 << 20),
            other => panic!("{other:?}"),
        }
        let first = match until(&mut tested, token, |completion| {
            matches!(completion, Completion::Received { .. })
        }) {
            Completion::Received { result: Ok(bytes), .. } => bytes,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            [first, drain(&mut tested, token)].concat(),
            format!("{} {sum}", 8 << 20).into_bytes()
        );
        tested.driver.close(token);

        // A peer that closes with bytes unread resets its connection. 32 MiB is more than the sockets hold. Windows
        // completes an overlapped send once its stack takes the buffer, so there the reset shows only later.
        #[cfg(unix)]
        {
            let resetting = TcpListener::bind("127.0.0.1:0").unwrap();
            let reset = tested.driver.connect(resetting.local_addr().unwrap()).unwrap();
            until(&mut tested, reset, |completion| {
                matches!(completion, Completion::Connected { result: Ok(()), .. })
            });
            let (mut peer, _) = resetting.accept().unwrap();
            let closing = std::thread::spawn(move || peer.read_exact(&mut [0; 1]).unwrap());
            tested.driver.send(reset, vec![0; 32 << 20]);
            match until(&mut tested, reset, |completion| {
                matches!(completion, Completion::Sent { .. })
            }) {
                Completion::Sent { result: Err(error), .. } => assert!(
                    matches!(
                        error.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::ConnectionAborted
                    ),
                    "{error:?}"
                ),
                other => panic!("{other:?}"),
            }
            closing.join().unwrap();
            tested.driver.close(reset);
        }

        let tokens: Vec<Token> = (0..64).map(|_| tested.driver.connect(address).unwrap()).collect();
        for (index, &token) in tokens.iter().enumerate() {
            until(&mut tested, token, |completion| {
                matches!(completion, Completion::Connected { result: Ok(()), .. })
            });
            tested.driver.send(token, message(&[u8::try_from(index).unwrap(); 3]));
        }
        for (index, &token) in tokens.iter().enumerate() {
            assert_eq!(drain(&mut tested, token), format!("3 {}", 3 * index).into_bytes());
        }
        peers.join().unwrap();
    }
}

/// Contract (layer 2): each backend reports connection refusal for ports without listeners. On Linux,
/// 300 connects queue before one wait, more than the 256 entries of the submission ring of io_uring. On Unix, a
/// connect to the broadcast address fails in the connect call, and its completion holds that error. Tokens remain
/// reserved until close. Closing suppresses completion of in-flight receives, and its cancel completes no other
/// socket. Cancellation completion frees the socket, including through waits past deadlines. Later connects can reuse
/// its token. A dropped driver closes each socket, and on Linux no mapping of an io_uring ring stays. A waker wakes a
/// wait in progress from another thread, and a wake before a wait ends the next wait at once. A wait with a deadline
/// and nothing to do returns at the deadline, never before. On Unix, signals interrupt that wait each millisecond.
/// Catches host differences between connect errors and refusal completions, and socket tokens reused before reading
/// completions. Catches entries that a full submission ring loses or refuses, and immediate failures that never
/// complete. Catches receives retaining buffers after socket closure, and a cancel that completes another socket.
/// Catches a drop that leaks sockets or ring mappings. Also catches waits missing completions after deadlines, lost
/// wakes, waits that a signal ends, and early or endless waits. Oracle: the refusal of the host, its error for a
/// broadcast connect (`ENETUNREACH` from `tcp_v4_connect` on Linux, `EAFNOSUPPORT` on macOS), the end of file at a
/// peer, the mapping table of the process, and the clock. On Linux the test runs again alone in a process of its own,
/// because the rings of the other tests of this binary map into the same process under libtest.
#[test]
fn refusals_closes_wakes_and_deadlines_complete() {
    #[cfg(target_os = "linux")]
    if !crate::alone::alone("sys::net::driver::tests::refusals_closes_wakes_and_deadlines_complete") {
        return;
    }
    for driver in drivers() {
        let free: SocketAddr = crate::refusing::REFUSING.parse().unwrap();
        let mut tested = Tested {
            driver,
            out: Vec::new(),
        };
        let count = if cfg!(target_os = "linux") { 300 } else { 1 };
        let refused: Vec<Token> = (0..count).map(|_| tested.driver.connect(free).unwrap()).collect();
        for &token in &refused {
            match until(&mut tested, token, |completion| {
                matches!(completion, Completion::Connected { .. })
            }) {
                Completion::Connected { result: Err(error), .. } => {
                    assert_eq!(error.kind(), ErrorKind::ConnectionRefused)
                }
                other => panic!("{other:?}"),
            }
        }
        let other = tested.driver.connect(free).unwrap();
        assert!(!refused.contains(&other), "{other} {refused:?}");
        until(&mut tested, other, |completion| {
            matches!(completion, Completion::Connected { .. })
        });
        tested.driver.close(other);
        #[cfg(unix)]
        {
            let broadcast = tested
                .driver
                .connect(SocketAddr::from(([255, 255, 255, 255], 9)))
                .unwrap();
            let error = if cfg!(target_os = "linux") {
                libc::ENETUNREACH
            } else {
                libc::EAFNOSUPPORT
            };
            match until(&mut tested, broadcast, |completion| {
                matches!(completion, Completion::Connected { .. })
            }) {
                Completion::Connected {
                    result: Err(failed), ..
                } => assert_eq!(failed.raw_os_error(), Some(error)),
                other => panic!("{other:?}"),
            }
            tested.driver.close(broadcast);
        }
        for token in refused {
            tested.driver.close(token);
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let kept = tested.driver.connect(address).unwrap();
        until(&mut tested, kept, |completion| {
            matches!(completion, Completion::Connected { result: Ok(()), .. })
        });
        let (mut peer, _) = listener.accept().unwrap();
        let token = tested.driver.connect(address).unwrap();
        until(&mut tested, token, |completion| {
            matches!(completion, Completion::Connected { result: Ok(()), .. })
        });
        tested.driver.receive(token, Vec::with_capacity(64));
        tested.driver.close(token);
        let deadline = Instant::now() + Duration::from_secs(10);
        let reused = loop {
            tested.driver.wait(Some(Instant::now()), &mut tested.out).unwrap();
            let next = tested.driver.connect(address).unwrap();
            if next == token || Instant::now() > deadline {
                break next;
            }
            tested.driver.close(next);
        };
        assert_eq!(reused, token);
        assert!(
            !tested.out.iter().any(|completion| {
                matches!(completion, Completion::Received { .. }) || owner(completion) == Some(kept)
            }),
            "{:?}",
            tested.out
        );
        drop(tested);
        peer.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
    }

    for mut driver in drivers() {
        let waker = driver.waker();
        let waking = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            waker.wake();
        });
        let (start, mut out) = (Instant::now(), Vec::new());
        while !out.iter().any(|completion| matches!(completion, Completion::Woken)) {
            assert!(start.elapsed() < Duration::from_secs(10), "no wake");
            driver.wait(Some(start + Duration::from_secs(10)), &mut out).unwrap();
        }
        waking.join().unwrap();
        driver.waker().wake();
        let mut woken = Vec::new();
        driver
            .wait(Some(Instant::now() + Duration::from_secs(10)), &mut woken)
            .unwrap();
        assert!(
            woken.iter().any(|completion| matches!(completion, Completion::Woken)),
            "{woken:?}"
        );
    }

    let waiting = std::thread::spawn(|| {
        for mut idle in drivers() {
            let deadline = Instant::now() + Duration::from_millis(100);
            let mut nothing = Vec::new();
            idle.wait(Some(deadline), &mut nothing).unwrap();
            assert!(nothing.is_empty() && Instant::now() >= deadline);
        }
    });
    #[cfg(unix)]
    interrupt(&waiting);
    waiting.join().unwrap();
    #[cfg(target_os = "linux")]
    assert!(
        !std::fs::read_to_string("/proc/self/maps")
            .unwrap()
            .contains("[io_uring]")
    );
}

/// Sends `SIGUSR1`, with a handler that does nothing, to `thread` each millisecond until it ends. With no
/// `SA_RESTART`, each signal ends a blocking call of the thread with `EINTR`.
#[cfg(unix)]
fn interrupt(thread: &std::thread::JoinHandle<()>) {
    use std::os::unix::thread::JoinHandleExt;
    extern "C" fn ignore(_: libc::c_int) {}
    // SAFETY: a zeroed `sigaction` is valid: an empty mask and no flags. The handler does nothing, so it is safe in
    // each context of a signal.
    #[expect(unsafe_code, reason = "a signal handler for the test")]
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = (ignore as extern "C" fn(libc::c_int) as *const ()).expose_provenance();
        assert_eq!(
            libc::sigaction(libc::SIGUSR1, &raw const action, std::ptr::null_mut()),
            0
        );
    }
    let id = thread.as_pthread_t();
    // std gives the thread of musl as an integer, and the crate `libc` gives it as the pointer that musl uses.
    #[cfg(target_env = "musl")]
    let id = std::ptr::with_exposed_provenance_mut(usize::try_from(id).unwrap_or_default());
    while !thread.is_finished() {
        // SAFETY: the thread is not joined yet, so its ID stays valid.
        #[expect(unsafe_code, reason = "a signal to one thread")]
        unsafe {
            libc::pthread_kill(id, libc::SIGUSR1);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
