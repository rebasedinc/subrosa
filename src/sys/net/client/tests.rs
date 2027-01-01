use std::{
    fmt::Write as _,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    num::NonZeroU64,
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    task::Poll,
    thread,
    time::{Duration, Instant},
};

use rsnetwork::{
    capacity::Budget,
    hpack::{self, Decoder, Flow, Limits, Sink, Text},
};
use rustls::{
    Connection, ServerConfig, VecInput,
    crypto::{CryptoProvider, GetRandomFailed, Identity, SecureRandom},
    enums::ApplicationProtocol,
    pki_types::{PrivateKeyDer, pem::PemObject},
};

use super::{AGENT, CUT, Class, Config, Error, Method, Net, Part, Proxies, Request, Response, Url, proxy::Kind};
use crate::sys::{
    net::tls::tests::{certificates, fixture},
    rt::{self, Runtime},
};

/// The configurations of each driver of the host: io_uring and epoll on Linux, kqueue on macOS.
fn configs() -> Vec<Config> {
    let bundle = Some(fixture("ca.pem"));
    let mut configs = vec![Config {
        bundle: bundle.clone(),
        readiness: false,
        ..Config::default()
    }];
    if cfg!(target_os = "linux") {
        configs.push(Config {
            bundle,
            readiness: true,
            ..Config::default()
        });
    }
    configs
}

fn get(url: String, class: Class) -> Request {
    Request {
        method: Method::Get,
        url,
        class,
        fields: Vec::new(),
        body: None,
    }
}

/// The status and the body of a response, or its error.
async fn read(mut response: Response) -> Result<(u16, Vec<u8>), Error> {
    let mut status = 0;
    let mut body = Vec::new();
    while let Some(part) = response.next().await? {
        match part {
            Part::Head { status: code, .. } => status = code,
            Part::Body(bytes) => {
                assert_eq!(bytes.capacity(), bytes.len(), "a queued body retained discarded bytes");
                body.extend(bytes);
            }
        }
    }
    Ok((status, body))
}

/// The output of `future`, or `None` when `bound` passes first, so a response that never ends fails its test.
async fn within<T>(bound: Duration, future: impl Future<Output = T>) -> Option<T> {
    let (mut future, mut timer) = (pin!(future), pin!(rt::sleep(bound)));
    std::future::poll_fn(|context| match future.as_mut().poll(context) {
        Poll::Ready(output) => Poll::Ready(Some(output)),
        Poll::Pending => timer.as_mut().poll(context).map(|()| None),
    })
    .await
}

/// The body that each path of a test origin serves: its length is the number in the path.
fn body(path: &str) -> Vec<u8> {
    let length: usize = path.trim_start_matches('/').parse().unwrap_or(0);
    (0..length).map(|at| (at % 251).to_le_bytes()[0]).collect()
}

/// An HTTP/1.1 origin on loopback, which keeps each connection open and serves each request with `content-length`,
/// or chunked for a path that ends with `c`. Its address, and the count of connections that it took.
fn origin1(held: usize) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&connections);
    let gate = (held > 0).then(|| Arc::new(std::sync::Barrier::new(held)));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let gate = if counted.fetch_add(1, Ordering::SeqCst) < held {
                gate.clone()
            } else {
                None
            };
            thread::spawn(move || serve1(stream, gate));
        }
    });
    (port, connections)
}

fn serve1(stream: TcpStream, mut gate: Option<Arc<std::sync::Barrier>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
        loop {
            let mut field = String::new();
            if reader.read_line(&mut field).unwrap_or(0) == 0 || field == "\r\n" {
                break;
            }
        }
        if let Some(gate) = gate.take() {
            gate.wait();
        }
        let chunked = path.ends_with('c');
        let bytes = body(path.trim_end_matches('c'));
        let written = if chunked {
            let mut out = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n".to_vec();
            for chunk in bytes.chunks(1000) {
                out.extend(format!("{:x}\r\n", chunk.len()).as_bytes());
                out.extend(chunk);
                out.extend(b"\r\n");
            }
            out.extend(b"0\r\n\r\n");
            writer.write_all(&out)
        } else {
            let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", bytes.len());
            writer
                .write_all(head.as_bytes())
                .and_then(|()| writer.write_all(&bytes))
        };
        if written.is_err() {
            return;
        }
    }
}

/// The head of each request that a scripted origin took, with its body, in order.
type Heads = Arc<Mutex<Vec<String>>>;

/// A loopback HTTP/1.1 origin. `answer` generates response bytes from the request head and prior request count for
/// that path. It reads the body of a request with a `content-length`. It closes the connection after an answer with
/// `connection: close`. Its port, and the head of each request with its body.
fn scripted(answer: impl Fn(&str, usize) -> Vec<u8> + Send + Sync + 'static) -> (u16, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let heads: Heads = Arc::default();
    let (answer, taken) = (Arc::new(answer), Arc::clone(&heads));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let (answer, heads) = (Arc::clone(&answer), Arc::clone(&taken));
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                loop {
                    let mut head = String::new();
                    while !head.ends_with("\r\n\r\n") {
                        if reader.read_line(&mut head).unwrap_or(0) == 0 {
                            return;
                        }
                    }
                    let length = (head.lines())
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .map_or(0, |length| length.parse().unwrap());
                    let mut body = vec![0; length];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    head.push_str(&String::from_utf8_lossy(&body));
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_owned();
                    let earlier = {
                        let mut heads = heads.lock().unwrap();
                        let earlier = (heads.iter())
                            .filter(|known| known.split_whitespace().nth(1) == Some(&path))
                            .count();
                        heads.push(head.clone());
                        earlier
                    };
                    let bytes = answer(&head, earlier);
                    if writer.write_all(&bytes).is_err() {
                        return;
                    }
                    if String::from_utf8_lossy(&bytes).contains("connection: close\r\n") {
                        drop(writer.shutdown(Shutdown::Both));
                        return;
                    }
                }
            });
        }
    });
    (port, heads)
}

/// A response of an HTTP/1.1 origin: the status, each field, and the body with its `content-length`.
fn response(status: u16, fields: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\n", body.len());
    for (name, value) in fields {
        writeln!(out, "{name}: {value}\r").unwrap();
    }
    out.push_str("\r\n");
    [out.as_bytes(), body].concat()
}

/// The count of requests of `path` in `heads`.
fn count(heads: &Heads, path: &str) -> usize {
    (heads.lock().unwrap().iter())
        .filter(|head| head.split_whitespace().nth(1) == Some(path))
        .count()
}

/// A cancelled request leaves no connection race or transport deadline on each driver.
/// Catches a race that outlives its queue and opens a connection after other requests finish.
/// Oracle: one queued request starts one real loopback attempt with a 30-second deadline. Its cancellation removes both.
#[test]
fn a_cancelled_connection_attempt_leaves_no_race_or_deadline() {
    for config in configs() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let driver = config.driver().unwrap();
        let mut service = super::Service::new(config, driver, Arc::default());
        let (parts, response) = rt::channel();
        service.queue(
            7,
            get(format!("http://127.0.0.1:{port}/held"), Class::Wait),
            None,
            parts,
        );
        let now = Instant::now();
        assert_eq!(service.progress(now), Some(now + Duration::from_secs(30)));
        let attempts: Vec<_> = service
            .sockets
            .iter()
            .filter_map(|socket| match socket {
                Some(super::Socket::Attempt(origin)) => Some(*origin),
                _ => None,
            })
            .collect();
        assert_eq!(attempts, [0]);
        assert_eq!(service.progress(now), Some(now + Duration::from_secs(30)));
        drop(response);
        service.cancel(7);
        assert_eq!(service.progress(now), None);
        assert!(service.origins[0].race.is_none());
        assert!(service.sockets.iter().all(Option::is_none));
    }
}

/// A slow system lookup permits unrelated traffic. Its deadline expires while the worker holds its slot.
/// A late error cannot fail the next request for that host. Shutdown releases the caller before a running lookup ends.
/// The numeric origin serves bytes 0 through 4. The controlled lookup reaches its deadline and the replacement
/// survives its late error.
#[test]
fn a_slow_lookup_expires_without_stopping_other_connections_or_shutdown() {
    use std::sync::mpsc;
    let config = Config::default();
    let driver = config.driver().unwrap();
    let inbox = Arc::new(super::Inbox::default());
    inbox.waker.set(driver.waker()).unwrap();
    let mut service = super::Service::new(config, driver, Arc::clone(&inbox));
    let limit = Duration::from_secs(5);
    let (send, mut slow) = rt::channel();
    service.queue(1, get("http://slow.test/".into(), Class::Wait), None, send);
    let start = Instant::now();
    let deadline = start + Duration::from_secs(30);
    let (entered, running) = mpsc::channel();
    let (release, held) = mpsc::channel();
    assert_eq!(
        service.lookup(0, start, move |host, _| {
            entered.send(host.to_owned()).unwrap();
            held.recv_timeout(Duration::from_secs(30)).unwrap();
            Err(std::io::ErrorKind::NotFound.into())
        }),
        Some(deadline)
    );
    assert_eq!(running.recv_timeout(limit).unwrap(), "slow.test");

    let (port, _) = origin1(0);
    let (send, mut fast) = rt::channel();
    service.queue(2, get(format!("http://127.0.0.1:{port}/5"), Class::Wait), None, send);
    let end = Instant::now() + limit;
    let mut events = Vec::new();
    while service.pending(2).is_some() {
        assert!(Instant::now() < end, "the numeric origin must progress during DNS");
        let until = service.progress(Instant::now()).unwrap_or(end).min(end);
        service.driver.wait(Some(until), &mut events).unwrap();
        for event in events.drain(..) {
            service.complete(event);
        }
    }
    assert!(matches!(fast.ready(), Some(Ok(Part::Head { status: 200, .. }))));
    let mut body = Vec::new();
    while let Some(part) = fast.ready() {
        let Part::Body(bytes) = part.unwrap() else {
            panic!("a second response head")
        };
        body.extend(bytes);
    }
    assert_eq!(body, [0, 1, 2, 3, 4]);
    service.progress(deadline);
    assert!(matches!(slow.ready(), Some(Err(Error::Resolve(error))) if error.kind() == std::io::ErrorKind::TimedOut));

    let (send, mut replacement) = rt::channel();
    service.queue(3, get("http://slow.test/".into(), Class::Wait), None, send);
    let (entered, running) = mpsc::channel();
    let (finish, held) = mpsc::channel();
    assert_eq!(
        service.lookup(0, deadline, move |_, _| {
            entered.send(()).unwrap();
            held.recv_timeout(Duration::from_secs(30)).unwrap();
            Ok(Vec::new())
        }),
        Some(deadline + Duration::from_secs(30))
    );
    running.recv_timeout(limit).unwrap();
    release.send(()).unwrap();
    let end = Instant::now() + limit;
    loop {
        service.progress(Instant::now());
        let commands = inbox.take();
        let late = commands
            .iter()
            .any(|c| matches!(c, super::Command::Resolved { deadline: by, .. } if *by == deadline));
        for command in commands {
            service.command(command);
        }
        if late {
            break;
        }
        assert!(Instant::now() < end, "the first lookup must return its late error");
        service.driver.wait(Some(end), &mut events).unwrap();
        for event in events.drain(..) {
            service.complete(event);
        }
    }
    assert!(replacement.ready().is_none());
    let stopped = Instant::now();
    service.command(super::Command::Stop);
    drop(service);
    assert!(stopped.elapsed() < limit, "shutdown waited for the system lookup");
    assert!(matches!(replacement.ready(), Some(Err(Error::Stopped))));
    finish.send(()).unwrap();
}

/// Four blocked lookups hold four workers. Sixty more lookups can wait in the pool.
/// The next origin can reach its connection deadline while it waits for admission.
/// The fixture queues 65 origins and holds four workers. Even the origin outside the pool must time out at the
/// original deadline.
#[test]
fn resolver_admission_preserves_the_deadline_of_a_waiting_origin() {
    use std::sync::{Condvar, Mutex, mpsc};

    let config = Config::default();
    let driver = config.driver().unwrap();
    let mut service = super::Service::new(config, driver, Arc::default());
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let (entered, running) = mpsc::channel();
    let now = Instant::now();
    let deadline = now + Duration::from_secs(30);
    let mut responses = Vec::new();
    for i in 0..65 {
        let (send, response) = rt::channel();
        service.queue(i as u64, get(format!("http://host-{i}.test/"), Class::Wait), None, send);
        responses.push(response);
        let (release, entered) = (Arc::clone(&release), entered.clone());
        assert_eq!(
            service.lookup(i, now, move |_, _| {
                entered.send(i).unwrap();
                let (open, ready) = &*release;
                let (open, _) = ready
                    .wait_timeout_while(open.lock().unwrap(), Duration::from_secs(30), |open| !*open)
                    .unwrap();
                assert!(*open, "the fixture must release the worker");
                Ok(Vec::new())
            }),
            Some(deadline)
        );
    }
    let mut workers = [0; 4].map(|_| running.recv_timeout(Duration::from_secs(5)).unwrap());
    workers.sort_unstable();
    assert_eq!(workers, [0, 1, 2, 3]);
    assert_eq!(running.try_recv(), Err(mpsc::TryRecvError::Empty));
    assert!(service.origins[63].lookup.unwrap().admitted);
    assert!(!service.origins[64].lookup.unwrap().admitted);
    assert_eq!(service.progress(now + Duration::from_secs(15)), Some(deadline));
    assert_eq!(service.progress(deadline), None);
    for mut response in responses {
        assert!(
            matches!(response.ready(), Some(Err(Error::Resolve(error))) if error.kind() == std::io::ErrorKind::TimedOut)
        );
    }
    drop(service);
    let (open, ready) = &*release;
    *open.lock().unwrap() = true;
    ready.notify_all();
}

/// Contract (layers 3 and 4): each driver streams complete HTTP/1.1 responses from a named origin.
/// Concurrent bodies include 8 MiB with `content-length`, chunked data, and a small response. A bounded keep-alive pool
/// reuses connections for later requests. `localhost` names `::1` first on some hosts, where the origin refuses, so the
/// race falls back to `127.0.0.1`. A dropped response closes its connection, and the next request takes another. A
/// connection whose server answers `Connection: close` leaves the pool, also when the server keeps it open. So seven
/// such answers in a row each get a connection. Catches lost or repeated body chunks, unbounded or nonreusing pools,
/// races stopping at refused addresses, and cancellation breaking later requests. Catches spent connections that fill
/// the pool. Oracle: the bytes that the origin served, and the count of its connections. The first six responses wait
/// until each connection carries a request.
#[test]
fn http1_requests_stream_over_a_bounded_pool() {
    for config in configs() {
        let (port, connections) = origin1(6);
        // The helper closes only after the lower-case form, so this server keeps each connection open.
        let (closing, _) = scripted(|_, _| response(200, &[("Connection", "close")], b"ok"));
        let net = Net::new(config);
        Runtime::new().unwrap().run(async |_| {
            within(Duration::from_secs(10), async {
                let url = |path: &str| format!("http://localhost:{port}{path}");
                let paths = ["/8388608", "/150000c", "/5", "/70000", "/1", "/2", "/3", "/4"];
                let responses: Vec<Response> = (paths.iter())
                    .map(|path| net.fetch(get(url(path), Class::Download)))
                    .collect();
                for (path, response) in paths.iter().zip(responses) {
                    let (status, bytes) = read(response).await.unwrap();
                    assert_eq!(
                        (status, bytes.len()),
                        (200, body(path.trim_end_matches('c')).len()),
                        "{path}"
                    );
                    assert!(bytes == body(path.trim_end_matches('c')), "{path}");
                }
                let opened = connections.load(Ordering::SeqCst);
                assert_eq!(opened, 6);
                let (status, bytes) = read(net.fetch(get(url("/9"), Class::Wait))).await.unwrap();
                assert_eq!((status, bytes), (200, body("/9")));
                assert_eq!(connections.load(Ordering::SeqCst), opened);

                let mut dropped = net.fetch(get(url("/8388608"), Class::Download));
                assert!(matches!(dropped.next().await, Ok(Some(Part::Head { status: 200, .. }))));
                drop(dropped);
                let (status, bytes) = read(net.fetch(get(url("/7"), Class::Wait))).await.unwrap();
                assert_eq!((status, bytes), (200, body("/7")));
                for _ in 0..7 {
                    let answer = read(net.fetch(get(format!("http://127.0.0.1:{closing}/"), Class::Wait))).await;
                    assert_eq!(answer.unwrap(), (200, b"ok".to_vec()));
                }
            })
            .await
            .expect("the bounded pool completes each response");
        });
    }
}

/// Contract (layers 3 and 4): requests that wait for a connection go in the order of their classes, most
/// urgent first. Within a class, they go in the order of their fetches. Six held requests fill the pool of six
/// connections. One of them then ends, so each waiting request goes on that one connection in turn. Catches a queue
/// that ignores the classes, or that reads the class of another request. Oracle: the order of the classes in `Class`,
/// and the order of the heads that the origin took.
#[test]
fn waiting_requests_go_in_the_order_of_their_classes() {
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (port, heads) = scripted(move |head, _| {
        let path = head.split_whitespace().nth(1).unwrap_or_default();
        if path == "/hold" {
            let release = held.lock().unwrap().recv_timeout(Duration::from_secs(30));
            assert_ne!(release, Err(std::sync::mpsc::RecvTimeoutError::Timeout));
        }
        response(200, &[], b"ok")
    });
    let net = Net::new(Config::default());
    Runtime::new().unwrap().run(async |_| {
        let url = |path: &str| format!("http://127.0.0.1:{port}{path}");
        let holds: Vec<Response> = (0..6).map(|_| net.fetch(get(url("/hold"), Class::Download))).collect();
        let full = within(Duration::from_secs(10), async {
            while count(&heads, "/hold") < 6 {
                rt::sleep(Duration::from_millis(1)).await;
            }
        });
        assert_eq!(full.await, Some(()));
        let waiting: Vec<Response> = [
            ("/d", Class::Download),
            ("/s", Class::Soon),
            ("/w", Class::Wait),
            ("/g", Class::Guess),
            ("/v", Class::Wait),
            ("/t", Class::Soon),
        ]
        .into_iter()
        .map(|(path, class)| net.fetch(get(url(path), class)))
        .collect();
        release.send(()).unwrap();
        for response in waiting {
            let answer = within(Duration::from_secs(10), read(response)).await;
            assert_eq!(answer.map(Result::unwrap), Some((200, b"ok".to_vec())));
        }
        drop(release);
        for response in holds {
            assert_eq!(read(response).await.unwrap(), (200, b"ok".to_vec()));
        }
    });
    let order: Vec<String> = (heads.lock().unwrap().iter())
        .filter_map(|head| head.split_whitespace().nth(1).map(str::to_owned))
        .filter(|path| path != "/hold")
        .collect();
    assert_eq!(order, ["/w", "/v", "/s", "/t", "/g", "/d"]);
}

/// A child excludes a socket from either driver, even before socket creation returns. On Linux, it also excludes the
/// eventfd of each waker. Jobserver descriptors remain open. Catches a separate close-on-exec call, and an eventfd
/// with no close-on-exec flag. The oracle is the socket's inode on Linux and its bound port on macOS. The test binary
/// opens no eventfd before its inspection, so each eventfd in the child comes from its parent.
/// Both jobserver descriptors must remain FIFOs.
#[cfg(unix)]
#[test]
fn a_child_excludes_a_new_socket() {
    use std::{fs, os::unix::fs::FileTypeExt, path::PathBuf, process::Command};

    use crate::sys::process::{self, Status};

    const ROLE: &str = "SUBROSA_SOCKET_ROLE";
    const CONTROL: &str = "SUBROSA_SOCKET_CONTROL";
    const TEST: &str = "sys::net::client::tests::a_child_excludes_a_new_socket";
    if let Some(role) = std::env::var_os(ROLE) {
        let dir = PathBuf::from(std::env::var_os(CONTROL).unwrap());
        if role == "inspect" {
            #[cfg(target_os = "linux")]
            let target = PathBuf::from(fs::read_to_string(dir.join("ready")).unwrap());
            #[cfg(target_os = "linux")]
            for entry in fs::read_dir("/proc/self/fd").unwrap() {
                let link = fs::read_link(entry.unwrap().path()).ok();
                assert_ne!(link, Some(target.clone()));
                assert_ne!(link, Some(PathBuf::from("anon_inode:[eventfd]")));
            }
            #[cfg(target_os = "macos")]
            {
                let ready = fs::read_to_string(dir.join("ready")).unwrap();
                let (fd, port) = ready.split_once(' ').unwrap();
                // SAFETY: a zeroed sockaddr_in is valid. The call receives its full size.
                #[expect(unsafe_code, reason = "check a child's inherited socket")]
                unsafe {
                    let mut address: libc::sockaddr_in = std::mem::zeroed();
                    let mut len = libc::socklen_t::try_from(size_of::<libc::sockaddr_in>()).unwrap();
                    let result = libc::getsockname(fd.parse().unwrap(), (&raw mut address).cast(), &raw mut len);
                    assert!(result != 0 || u16::from_be(address.sin_port) != port.parse::<u16>().unwrap());
                }
            }
            let flags = std::env::var("CARGO_MAKEFLAGS").unwrap();
            let fds = flags
                .split_whitespace()
                .find_map(|word| word.strip_prefix("--jobserver-auth="))
                .unwrap();
            let fds: Vec<_> = fds.split(',').collect();
            assert_eq!(fds.len(), 2);
            let base = if cfg!(target_os = "linux") {
                "/proc/self/fd"
            } else {
                "/dev/fd"
            };
            for fd in fds {
                assert!(fs::metadata(format!("{base}/{fd}")).unwrap().file_type().is_fifo());
            }
            return;
        }
        let (port, _) = origin1(0);
        let net = Net::new(Config {
            readiness: role == "readiness",
            ..Config::default()
        });
        Runtime::new().unwrap().run(async |context| {
            let token = context.tokens().acquire().await.unwrap();
            let serving = context.serve(&dir, "socket", 2).unwrap();
            fs::write(dir.join("armed"), "").unwrap();
            let response = net.fetch(get(format!("http://127.0.0.1:{port}/3"), Class::Wait));
            let start = Instant::now();
            while !dir.join("ready").exists() {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "socket did not enter the hold"
                );
                rt::sleep(Duration::from_millis(5)).await;
            }
            let exe = std::env::current_exe().unwrap();
            let mut child = process::tests::spec(exe.to_str().unwrap(), &["--exact", TEST, "--nocapture"]);
            child.env.extend([
                (ROLE.into(), "inspect".into()),
                (CONTROL.into(), dir.as_os_str().to_owned()),
                ("CARGO_MAKEFLAGS".into(), serving.makeflags().into()),
            ]);
            #[cfg(target_os = "macos")]
            let release = {
                let dir = dir.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(500));
                    fs::write(dir.join("release"), "").unwrap();
                })
            };
            let result = process::run(context, &child, &token, std::future::pending(), |_| {}).await;
            fs::write(dir.join("release"), "").unwrap();
            #[cfg(target_os = "macos")]
            release.join().unwrap();
            let result = result.unwrap();
            let mut error = String::new();
            result.stderr.reader().unwrap().read_to_string(&mut error).unwrap();
            assert_eq!(result.status, Status::Exited(0), "{error}");
            assert_eq!(read(response).await.unwrap(), (200, vec![0, 1, 2]));
        });
        return;
    }
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("sr-socket-{}-{time}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let library = dir.join("hold.so");
    let source = crate::scratch::root().join("tests/fixtures/socket_hold.rs");
    let built = Command::new("rustc")
        .args(["--edition", "2024", "--crate-type", "cdylib", "-o"])
        .args([&library, &source])
        .output()
        .unwrap();
    assert!(built.status.success(), "{built:?}");
    let roles = if cfg!(target_os = "linux") {
        &["completion", "readiness"][..]
    } else {
        &["readiness"][..]
    };
    for role in roles {
        let control = dir.join(role);
        fs::create_dir(&control).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(ROLE, role)
            .env(CONTROL, &control)
            .env(
                if cfg!(target_os = "linux") {
                    "LD_PRELOAD"
                } else {
                    "DYLD_INSERT_LIBRARIES"
                },
                &library,
            )
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    fs::remove_dir_all(dir).unwrap();
}

/// The entropy of the test origin: a counter through a mixer, because a test peer needs bytes that differ, not
/// secrets.
#[derive(Debug)]
struct Counter(AtomicU64);

impl SecureRandom for Counter {
    fn fill(&self, output: &mut [u8]) -> Result<(), GetRandomFailed> {
        for byte in output {
            let mut x = self.0.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            *byte = (x ^ (x >> 27)).to_le_bytes()[7];
        }
        Ok(())
    }
}

static ENTROPY: Counter = Counter(AtomicU64::new(1));
static PROVIDER: rscrypto_rustls::ClientProvider = rscrypto_rustls::ClientProvider::new(&ENTROPY);
static SIGNER: rscrypto_rustls::sign::Provider = rscrypto_rustls::sign::Provider::new(&ENTROPY);

/// The frame types of HTTP/2 that the test origin reads and writes.
const DATA: u8 = 0x0;
const HEADERS: u8 = 0x1;
const RST_STREAM: u8 = 0x3;
const SETTINGS: u8 = 0x4;
const WINDOW_UPDATE: u8 = 0x8;

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(payload.len()).unwrap().to_be_bytes();
    let mut out = vec![length[1], length[2], length[3], kind, flags];
    out.extend(stream.to_be_bytes());
    out.extend(payload);
    out
}

/// The DATA frames of `bytes` on `stream`, 16 KiB each. With `end`, the last one ends the stream.
fn data(stream: u32, bytes: &[u8], end: bool) -> Vec<u8> {
    let mut frames = Vec::new();
    let mut chunks = bytes.chunks(16_384).peekable();
    while let Some(chunk) = chunks.next() {
        let flags = if chunks.peek().is_none() && end { 0x1 } else { 0 };
        frames.extend(frame(DATA, flags, stream, chunk));
    }
    if bytes.is_empty() && end {
        frames.extend(frame(DATA, 0x1, stream, &[]));
    }
    frames
}

/// The TLS configuration of a test origin for `localhost`, which `ca.pem` signs, that offers only `protocol`.
fn server_config(protocol: ApplicationProtocol<'static>) -> ServerConfig {
    let provider = CryptoProvider {
        key_provider: &SIGNER,
        ..PROVIDER.provider()
    };
    let chain = certificates("localhost.pem");
    let key = PrivateKeyDer::from_pem_slice(&std::fs::read(fixture("leaf.key")).unwrap()).unwrap();
    let mut config = ServerConfig::builder(Arc::new(provider))
        .with_no_client_auth()
        .with_single_cert(Arc::new(Identity::from_cert_chain(chain).unwrap()), key)
        .unwrap();
    config.alpn_protocols = vec![protocol];
    config
}

/// An HTTP/1.1 origin over TLS on loopback, for the test root, with ALPN `http/1.1`. Each response has no length, so
/// its body ends with the connection. With `notify` the origin sends `close_notify` before it closes TCP. Its port.
fn origin11(notify: bool) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(server_config(ApplicationProtocol::Http11));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut tls = Connection::new(Arc::clone(&config)).unwrap();
            let (mut input, mut plain, mut out) = (VecInput::default(), Vec::new(), Vec::new());
            let mut buffer = vec![0; 16 << 10];
            while !plain.windows(4).any(|window| window == b"\r\n\r\n") {
                stream.write_all(&out).unwrap();
                out.clear();
                let count = stream.read(&mut buffer).unwrap_or_default();
                if count == 0 {
                    break;
                }
                let mut bytes = &buffer[..count];
                while !bytes.is_empty() {
                    input.read(&mut bytes).unwrap();
                }
                tls.read_tls(&mut input, &mut out).handle_all(&mut plain).unwrap();
            }
            let response = b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\nwhole";
            tls.write(response.as_slice().into(), &mut out).unwrap();
            if notify {
                tls.send_close_notify(&mut out).unwrap();
            }
            drop(stream.write_all(&out));
        }
    });
    port
}

/// Sends the response and its TLS close alert. The unread request makes the socket reset when the test drops it.
fn origin11_reset() -> (u16, thread::JoinHandle<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(server_config(ApplicationProtocol::Http11));
    let origin = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut tls = Connection::new(config).unwrap();
        let (mut input, mut plain, mut out) = (VecInput::default(), Vec::new(), Vec::new());
        while tls.is_handshaking() {
            stream.write_all(&out).unwrap();
            out.clear();
            // A record header holds the length of its body in its last two bytes.
            let mut record = vec![0; 5];
            stream.read_exact(&mut record).unwrap();
            let length = usize::from(u16::from_be_bytes([record[3], record[4]]));
            record.resize(5 + length, 0);
            stream.read_exact(&mut record[5..]).unwrap();
            let mut bytes = record.as_slice();
            while !bytes.is_empty() {
                input.read(&mut bytes).unwrap();
            }
            tls.read_tls(&mut input, &mut out).handle_all(&mut plain).unwrap();
        }
        // The request has arrived and stays unread.
        assert_eq!(stream.peek(&mut [0]).unwrap(), 1);
        let response = b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\nwhole";
        tls.write(response.as_slice().into(), &mut out).unwrap();
        tls.send_close_notify(&mut out).unwrap();
        stream.write_all(&out).unwrap();
        stream
    });
    (port, origin)
}

/// Contract (RFC 8446, Section 6.1; RFC 9112, Section 9.8): over TLS, the `close_notify` of the server ends an HTTP/1.1
/// body that ends with the connection, also when a reset ends the TCP connection after it. Catches a client that waits
/// for the TCP close after `close_notify`, and fails the whole response on the reset. Oracle: RFC 8446, Section 6.1 (no
/// data follows `close_notify`), and the bytes that the origin sent.
#[test]
fn a_tls_body_ends_at_close_notify_when_a_reset_follows() {
    let (port, origin) = origin11_reset();
    let net = Net::new(configs().remove(0));
    let answer = Runtime::new().unwrap().run(async |_| {
        let url = format!("https://localhost:{port}/index");
        within(Duration::from_secs(20), read(net.fetch(get(url, Class::Wait)))).await
    });
    assert_eq!(answer.map(Result::unwrap), Some((200, b"whole".to_vec())));
    // Keep TCP open until the client accepts the TLS alert. An earlier reset can discard unread bytes on Windows.
    drop(origin.join().unwrap());
}

/// Contract (layer 3; RFC 9112, Section 9.8): over TLS, an HTTP/1.1 body that ends with the connection
/// is complete only after the `close_notify` of the server. A TCP close without it cuts the response, so the read
/// fails, and the cut body never counts as whole. Catches a TCP close, which an attacker can forge, taken as the end of
/// a body. Oracle: RFC 9112, Section 9.8, and the bytes that the origin sent.
#[test]
fn a_tls_body_that_ends_with_its_connection_needs_close_notify() {
    for notify in [true, false] {
        let port = origin11(notify);
        let net = Net::new(configs().remove(0));
        let answer = Runtime::new().unwrap().run(async |_| {
            let url = format!("https://localhost:{port}/index");
            within(Duration::from_secs(20), read(net.fetch(get(url, Class::Wait)))).await
        });
        match notify {
            true => assert_eq!(answer.map(Result::unwrap), Some((200, b"whole".to_vec()))),
            false => assert!(
                matches!(&answer, Some(Err(Error::Http1(error))) if error.rule == CUT),
                "{answer:?}"
            ),
        }
    }
}

/// An HTTP/2 origin over TLS on loopback, for the test root, with ALPN `h2`. Serves each GET path's body in 16 KiB
/// DATA frames, except `/late` on its first connection. `/priority` serves the `priority` field of its request.
/// `/w/<sent>/<length>` sends `sent` bytes of a body of `length`, and the rest after the next WINDOW_UPDATE of the
/// client. Records client-reset streams. Its port, its count of connections, and the reset streams.
fn origin2() -> (u16, Arc<AtomicUsize>, Arc<std::sync::Mutex<Vec<u32>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let resets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (counted, reset) = (Arc::clone(&connections), Arc::clone(&resets));
    let mut config = server_config(ApplicationProtocol::Http2);
    config.send_half_rtt_data = true;
    let config = Arc::new(config);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
            let (config, reset) = (Arc::clone(&config), Arc::clone(&reset));
            thread::spawn(move || drop(serve2(stream, &config, &reset, first)));
        }
    });
    (port, connections, resets)
}

/// The fields of a request head, as an origin decodes them: each name, then its value.
#[derive(Default)]
struct Fields2 {
    texts: Vec<Vec<u8>>,
    room: Vec<u8>,
}

impl Fields2 {
    fn take(&mut self, text: Text<'_>) -> Flow {
        self.texts.push(match text {
            Text::Bytes(bytes) => bytes.to_vec(),
            Text::Room(length) => self.room[..length].to_vec(),
        });
        Flow::Next
    }

    fn get(&self, name: &[u8]) -> Vec<u8> {
        let mut fields = self.texts.chunks(2);
        fields
            .find(|field| field[0] == name)
            .map_or(Vec::new(), |field| field[1].clone())
    }
}

impl Sink for Fields2 {
    fn room(&mut self, length: usize) -> Option<&mut [u8]> {
        self.room = vec![0; length];
        Some(&mut self.room)
    }

    fn name(&mut self, _: hpack::Class, name: Text<'_>) -> Flow {
        self.take(name)
    }

    fn value(&mut self, _: hpack::Class, value: Text<'_>, _: bool) -> Flow {
        self.take(value)
    }
}

fn serve2(
    mut stream: TcpStream,
    config: &Arc<ServerConfig>,
    resets: &std::sync::Mutex<Vec<u32>>,
    first: bool,
) -> std::io::Result<()> {
    let mut tls = Connection::new(Arc::clone(config)).map_err(std::io::Error::other)?;
    let (mut input, mut plain, mut out) = (VecInput::default(), Vec::new(), Vec::new());
    let limits = Limits {
        table_bytes: 4 << 10,
        list_bytes: 64 << 10,
        work: 64 << 10,
    };
    let mut decoder = Decoder::new(limits, &Budget::new(NonZeroU64::MAX)).map_err(std::io::Error::other)?;
    let (mut said, mut pool) = (false, false);
    // The stream and the rest of the body of each `/w/` request.
    let mut waiting: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut upload = None::<(u32, Vec<u8>)>;
    let mut buffer = vec![0; 64 << 10];
    loop {
        if !out.is_empty() {
            stream.write_all(&out)?;
            out.clear();
        }
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        let mut bytes = &buffer[..count];
        while !bytes.is_empty() {
            if input.read(&mut bytes)? == 0 {
                return Ok(());
            }
            tls.read_tls(&mut input, &mut out)
                .handle_all(&mut plain)
                .map_err(std::io::Error::other)?;
        }
        // The SETTINGS of the origin follow its Finished in its first flight (half-RTT data), so they reach the client
        // before its handshake ends.
        if !said {
            let mut settings = frame(SETTINGS, 0, 0, &[]);
            settings.extend(frame(SETTINGS, 1, 0, &[]));
            said = tls.write(settings.as_slice().into(), &mut out).is_ok();
        }
        if tls.is_handshaking() {
            continue;
        }
        // The preface of the client, then its frames.
        let mut at = if plain.starts_with(b"PRI * HTTP/2.0") { 24 } else { 0 };
        while plain.len() >= at + 9 {
            let length = usize::from(plain[at]) << 16 | usize::from(plain[at + 1]) << 8 | usize::from(plain[at + 2]);
            if plain.len() < at + 9 + length {
                break;
            }
            let (kind, stream_id) = (
                plain[at + 3],
                u32::from_be_bytes(plain[at + 5..at + 9].try_into().unwrap()),
            );
            let end = plain[at + 4] & 1 != 0;
            let payload = plain[at + 9..at + 9 + length].to_vec();
            at += 9 + length;
            match kind {
                HEADERS => {
                    let mut fields = Fields2::default();
                    decoder
                        .decode(&payload, &mut fields)
                        .map_err(|_| std::io::Error::other("hpack"))?;
                    let path = String::from_utf8_lossy(&fields.get(b":path")).into_owned();
                    if path == "/upload" {
                        upload = Some((stream_id, Vec::new()));
                        continue;
                    }
                    if path == "/late" && first {
                        continue;
                    }
                    if path.starts_with("/pool/") && !pool {
                        let settings = frame(SETTINGS, 0, 0, &[0, 3, 0, 0, 0, 4]);
                        tls.write(settings.as_slice().into(), &mut out)
                            .map_err(std::io::Error::other)?;
                        pool = true;
                    }
                    // `/down` redirects to `http`.
                    if path == "/down" {
                        // `:status` 302 and `location`, whose names have the indexes 8 and 46 of the static table.
                        let block = b"\x08\x03302\x0f\x1f\x18http://127.0.0.1:9/plain";
                        let head = frame(HEADERS, 0x5, stream_id, block);
                        tls.write(head.as_slice().into(), &mut out)
                            .map_err(std::io::Error::other)?;
                        continue;
                    }
                    // `/hold` sends its head and one DATA frame of a longer body, and then waits for a reset.
                    let split = path.strip_prefix("/w/").and_then(|rest| rest.split_once('/'));
                    let hold = split.is_some() || matches!(path.as_str(), "/hold" | "/pool/hold");
                    let mut bytes = match (path.as_str(), split) {
                        (_, Some((_, length))) => body(&format!("/{length}")),
                        ("/pool/which", _) if first => b"first".to_vec(),
                        ("/pool/which", _) => b"second".to_vec(),
                        ("/priority", _) => fields.get(b"priority"),
                        _ if hold => vec![7; 16_384],
                        _ => body(&path),
                    };
                    let length = match split {
                        Some(_) => bytes.len().to_string(),
                        None if hold => "1000000".to_owned(),
                        None => bytes.len().to_string(),
                    };
                    if let Some((sent, _)) = split {
                        let rest = bytes.split_off(sent.parse().unwrap());
                        waiting.push((stream_id, rest));
                    }
                    // `:status` 200, and `content-length`, whose name has the index 28 of the static table.
                    let mut block = vec![0x88, 0x0f, 0x0d, u8::try_from(length.len()).unwrap()];
                    block.extend_from_slice(length.as_bytes());
                    let mut response = frame(HEADERS, 0x4, stream_id, &block);
                    response.extend(data(stream_id, &bytes, !hold));
                    tls.write(response.as_slice().into(), &mut out)
                        .map_err(std::io::Error::other)?;
                }
                WINDOW_UPDATE => {
                    for (stream, rest) in waiting.drain(..) {
                        tls.write(data(stream, &rest, true).as_slice().into(), &mut out)
                            .map_err(std::io::Error::other)?;
                    }
                }
                DATA if upload.as_ref().is_some_and(|(id, _)| *id == stream_id) => {
                    let bytes = &mut upload.as_mut().unwrap().1;
                    bytes.extend_from_slice(&payload);
                    let mut reply = Vec::new();
                    if length > 0 {
                        let credit = u32::try_from(length).unwrap().to_be_bytes();
                        reply.extend(frame(WINDOW_UPDATE, 0, 0, &credit));
                        reply.extend(frame(WINDOW_UPDATE, 0, stream_id, &credit));
                    }
                    if end {
                        if first && stream_id == 1 {
                            reply.extend(frame(RST_STREAM, 0, stream_id, &7u32.to_be_bytes()));
                        } else {
                            reply.extend(frame(HEADERS, 4, stream_id, &[0x88]));
                            reply.extend(data(stream_id, bytes, true));
                        }
                        upload = None;
                    }
                    tls.write(reply.as_slice().into(), &mut out)
                        .map_err(std::io::Error::other)?;
                }
                RST_STREAM => resets.lock().unwrap().push(stream_id),
                _ => {}
            }
        }
        plain.drain(..at);
    }
}

/// Contract (layers 3 and 4): each driver shares one HTTP/2 connection for HTTPS requests when the
/// origin offers `h2`. One TLS handshake trusts the configured bundle. Bodies arrive whole. A dropped response resets
/// its stream, and the connection carries the next request. Each class sends its urgency as `priority` (RFC 9218,
/// Section 4), in the order of the classes. Catches per-request connections, protocols absent from ALPN selection,
/// and lost post-handshake bytes. Catches bodies delivered to incorrect streams, cancellation without resets, and a
/// wrong or missing urgency. Oracle: the bytes that the origin served, its count of connections, and the resets that
/// it read. The urgencies `u=0` to `u=3` follow the order of the classes, most urgent first.
#[test]
fn http2_requests_share_one_connection() {
    for config in configs() {
        let (port, connections, resets) = origin2();
        let net = Net::new(config);
        Runtime::new().unwrap().run(async |_| {
            let url = |path: &str| format!("https://localhost:{port}{path}");
            let paths = ["/1000000", "/5", "/70000", "/0", "/300000"];
            let responses: Vec<Response> = (paths.iter())
                .map(|path| net.fetch(get(url(path), Class::Soon)))
                .collect();
            for (path, response) in paths.iter().zip(responses) {
                let (status, bytes) = read(response).await.unwrap();
                assert_eq!(status, 200, "{path}");
                assert!(bytes == body(path), "{path}");
            }
            let mut dropped = net.fetch(get(url("/hold"), Class::Download));
            assert!(matches!(dropped.next().await, Ok(Some(Part::Head { status: 200, .. }))));
            drop(dropped);
            let (status, bytes) = read(net.fetch(get(url("/3"), Class::Wait))).await.unwrap();
            assert_eq!((status, bytes), (200, body("/3")));
            for (class, urgency) in [
                (Class::Wait, "u=0"),
                (Class::Soon, "u=1"),
                (Class::Guess, "u=2"),
                (Class::Download, "u=3"),
            ] {
                let response = read(net.fetch(get(url("/priority"), class))).await;
                assert_eq!(response.unwrap(), (200, urgency.as_bytes().to_vec()));
            }
        });
        assert_eq!(net.opened(), 1);
        drop(net);
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        assert_eq!(resets.lock().unwrap().as_slice(), &[11]);
    }
}

/// Contract: each assignment pass visits ready connections from the least load to the most.
/// Two connections each hold four streams. Cancels leave two streams on the first and none on the second.
/// The next response must come from the second connection. Catches a policy that takes the first ready connection.
/// Oracle: the literal stream limits, reset identifiers, and connection labels of the scripted origin.
#[test]
fn http2_requests_use_the_less_loaded_connection() {
    for config in configs() {
        let (port, connections, resets) = origin2();
        let net = Net::new(config);
        Runtime::new().unwrap().run(async |_| {
            let url = |path: &str| format!("https://localhost:{port}{path}");
            let mut held = Vec::new();
            for _ in 0..8 {
                let mut response = net.fetch(get(url("/pool/hold"), Class::Soon));
                let Some(Part::Head { status, fields }) = response.next().await.unwrap() else {
                    panic!("the held response has no head");
                };
                assert_eq!(
                    (status, fields.get(b"content-length")),
                    (200, Some(b"1000000".as_slice()))
                );
                held.push(response);
            }
            let kept: Vec<Response> = held.into_iter().take(2).collect();
            let reset = within(Duration::from_secs(5), async {
                loop {
                    let mut got = resets.lock().unwrap().clone();
                    got.sort_unstable();
                    if got == [1, 3, 5, 5, 7, 7] {
                        return got;
                    }
                    rt::sleep(Duration::from_millis(1)).await;
                }
            })
            .await;
            assert_eq!(reset, Some(vec![1, 3, 5, 5, 7, 7]));
            let response = read(net.fetch(get(url("/pool/which"), Class::Wait))).await.unwrap();
            assert_eq!(response, (200, b"second".to_vec()));
            assert_eq!(net.opened(), 2);
            drop(kept);
        });
        assert_eq!(connections.load(Ordering::SeqCst), 2);
    }
}

/// Contract (and RFC 9113, Section 5.1.2): requests above the streams that a connection takes wait for
/// free streams. Each request then gets its body. A gate holds the first connection until all 101 requests wait. Its
/// first pass then fills the 100 streams that subrosa opens at most, and one request stays queued. Catches a pass that never
/// ends on a full connection. Oracle: the bytes that the origin served.
#[test]
fn a_wave_above_the_stream_limit_waits_for_free_streams() {
    let (origin, _, _) = origin2();
    let gate = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = gate.local_addr().unwrap().port();
    let (release, released) = std::sync::mpsc::channel::<()>();
    thread::spawn(move || {
        for (at, stream) in gate.incoming().enumerate() {
            let Ok(stream) = stream else { return };
            if at == 0 {
                released.recv_timeout(Duration::from_secs(30)).unwrap();
            }
            let reader = stream.try_clone().unwrap();
            thread::spawn(move || pipe(reader, stream, origin));
        }
    });
    let net = Net::new(Config {
        bundle: Some(fixture("ca.pem")),
        ..Config::default()
    });
    Runtime::new().unwrap().run(async |_| {
        let responses: Vec<Response> = (0..101)
            .map(|_| net.fetch(get(format!("https://localhost:{port}/5"), Class::Soon)))
            .collect();
        release.send(()).unwrap();
        for response in responses {
            let answer = within(Duration::from_secs(10), read(response)).await;
            assert_eq!(answer.map(Result::unwrap), Some((200, body("/5"))));
        }
    });
}

/// Contract (layer 4): a request fails with its cause. A URL with another scheme or with credentials, a
/// port with no listener, and an origin whose certificate the configured bundle does not trust. A request of a client
/// that stops fails with `Stopped`. Catches a failure that hangs, that loses its cause, or that retries a refused
/// handshake for ever. Catches a client whose drop leaves its thread and its requests running. Oracle: the refusal of
/// the host, the certificate of a root that the bundle lacks, and a listener that never answers.
#[test]
fn requests_fail_with_their_cause() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let stopped = Net::new(Config::default());
    let unanswered = stopped.fetch(get(format!("http://{}/", silent.local_addr().unwrap()), Class::Wait));
    drop(stopped);
    let (port, _, _) = origin2();
    let untrusted = Net::new(Config {
        bundle: Some(fixture("stranger-ca.pem")),
        readiness: false,
        ..Config::default()
    });
    let net = Net::new(Config::default());
    let offline = Net::new(Config {
        offline: true,
        ..Config::default()
    });
    Runtime::new().unwrap().run(async |_| {
        assert!(matches!(
            read(offline.fetch(get("https://offline.test/".into(), Class::Wait))).await,
            Err(Error::Offline)
        ));
        assert!(offline.thread.get().is_none());
        for url in ["ftp://localhost/", "https://user:secret@localhost/", "http://[::1/"] {
            assert!(
                matches!(read(net.fetch(get(url.to_owned(), Class::Wait))).await, Err(Error::Url(text)) if text == url)
            );
        }
        match read(net.fetch(get(format!("http://{}/", crate::refusing::REFUSING), Class::Wait))).await {
            Err(Error::Connect(error)) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionRefused),
            other => panic!("{other:?}"),
        }
        match read(untrusted.fetch(get(format!("https://localhost:{port}/5"), Class::Wait))).await {
            Err(Error::Tls(error)) => assert!(
                matches!(
                    *error,
                    crate::sys::net::tls::Error::Tls(rustls::Error::InvalidCertificate(
                        rustls::error::CertificateError::UnknownIssuer
                    ))
                ),
                "{error:?}"
            ),
            other => panic!("{other:?}"),
        }
        let unanswered = within(Duration::from_secs(5), read(unanswered)).await;
        assert!(matches!(unanswered, Some(Err(Error::Stopped))), "{unanswered:?}");
    });
}

/// Contract: a host that refuses io_uring, as the default seccomp profile of Docker does, gets
/// epoll. The driver keeps the error of the refusal for `sr config`. A host that refuses epoll too fails each request
/// at once with that error. Catches a refusal that `sr config` cannot name, and a network thread that ends with no
/// answer, so that its requests hang. Oracle: a kernel filter of this thread, and of each thread that it starts, makes
/// `io_uring_setup` and then `epoll_create1` fail with EPERM.
#[cfg(target_os = "linux")]
#[test]
fn a_host_that_refuses_io_uring_gets_epoll_and_its_error() {
    use crate::sys::tests::deny;
    let runtime = Runtime::new().unwrap();
    deny(libc::SYS_io_uring_setup, None);
    let driver = Config::default().driver().unwrap();
    let refused = (driver.kind().refused()).and_then(std::io::Error::raw_os_error);
    assert_eq!((driver.kind().name(), refused), ("epoll", Some(libc::EPERM)));
    drop(driver);
    deny(libc::SYS_epoll_create1, None);
    let net = Net::new(Config::default());
    let response = net.fetch(get("http://127.0.0.1:1/".to_owned(), Class::Wait));
    let result = runtime.run(async |_| within(Duration::from_secs(10), read(response)).await);
    assert!(
        matches!(&result, Some(Err(Error::Closed(Some(error)))) if error.raw_os_error() == Some(libc::EPERM)),
        "{result:?}"
    );
}

/// Contract (layer 3): busy or failed responses (429, 500, 502, 503, 504) retry at most twice. Consumers
/// see no retried response head. A retry waits at least as long as the `retry-after` of the server, and the second
/// retry waits twice as long as the first. A response that asks for more than 10 s, for a date, or for seconds with a
/// sign, goes to its consumer at once. Catches unbounded retries, premature retries, and retries of ineligible
/// statuses. Catches retried heads delivered to consumers and minute-long waits. Catches a backoff that does not
/// double, and a `retry-after` of `+1` taken as seconds. Oracle: the requests that the origin counted, the clock, and
/// the backoff of 0.5 s, then 1 s. A `retry-after` of seconds is `delay-seconds = 1*DIGIT` (RFC 9110, Section 10.2.3).
#[test]
fn a_busy_server_gets_its_retries() {
    let (port, heads) = scripted(|head, earlier| {
        let path = head.split_whitespace().nth(1).unwrap_or_default();
        match (path, earlier) {
            ("/once", 0) => response(503, &[("retry-after", "1")], b"busy"),
            ("/always", _) => response(500, &[("retry-after", "0")], b"failed"),
            ("/minute", _) => response(429, &[("retry-after", "60")], b"later"),
            ("/date", _) => response(503, &[("retry-after", "Fri, 23 Oct 2026 07:28:00 GMT")], b"later"),
            ("/signed", _) => response(503, &[("retry-after", "+1")], b"later"),
            ("/gone", _) => response(404, &[], b"gone"),
            _ => response(200, &[], b"ok"),
        }
    });
    let net = Net::new(Config::default());
    Runtime::new().unwrap().run(async |_| {
        let url = |path: &str| format!("http://127.0.0.1:{port}{path}");
        for (path, status, body, requests) in [
            ("/minute", 429, &b"later"[..], 1),
            ("/date", 503, b"later", 1),
            ("/signed", 503, b"later", 1),
            ("/gone", 404, b"gone", 1),
            ("/always", 500, b"failed", 3),
        ] {
            let started = Instant::now();
            let (got, bytes) = read(net.fetch(get(url(path), Class::Wait))).await.unwrap();
            assert_eq!((got, bytes.as_slice()), (status, body), "{path}");
            assert_eq!(count(&heads, path), requests, "{path}");
            let elapsed = started.elapsed();
            match requests {
                1 => assert!(elapsed < Duration::from_secs(1), "{path}: {elapsed:?}"),
                _ => assert!(elapsed >= Duration::from_millis(1500), "{path}: {elapsed:?}"),
            }
        }
        let started = Instant::now();
        let (status, bytes) = read(net.fetch(get(url("/once"), Class::Wait))).await.unwrap();
        assert_eq!((status, bytes), (200, b"ok".to_vec()));
        assert!(started.elapsed() >= Duration::from_secs(1), "{:?}", started.elapsed());
        assert_eq!(count(&heads, "/once"), 2);
    });
}

/// A refused HTTP/2 upload restarts at byte zero after the server consumes the last window.
/// The server echoes the second upload. Its bytes must match the prefix and the vendored archive exactly.
#[test]
fn a_refused_staged_upload_rewinds_after_its_last_window() {
    let (port, _, _) = origin2();
    let net = Net::new(Config {
        bundle: Some(fixture("ca.pem")),
        ..Config::default()
    });
    let path = crate::scratch::root().join("tests/fixtures/gzip/process-wrap-9.1.0.crate");
    let file = std::fs::File::open(&path).unwrap();
    let archive = std::fs::read(path).unwrap();
    let prefix = b"registry header";
    let request = Request {
        method: Method::Put,
        body: Some(Arc::from(&prefix[..])),
        ..get(format!("https://localhost:{port}/upload"), Class::Wait)
    };
    Runtime::new().unwrap().run(async |runtime| {
        let (response, reader) = net.upload(request, runtime, (file, archive.len()));
        let answer = within(Duration::from_secs(10), rt::until(read(response), reader)).await;
        let Some(Err(Ok((200, received)))) = answer else {
            panic!("upload failed: {answer:?}")
        };
        assert_eq!(&received[..prefix.len()], prefix);
        assert!(received[prefix.len()..] == archive, "the retried archive differs");
    });
}

/// Contract (RFC 9112, Section 6): on each driver, a request with a body goes out once,
/// with its `content-length` and each byte of its body. A 503 that asks for no wait, a 307, and a connection that closes
/// inside the head go to the consumer, and the origin takes one request of each. Catches a busy server, a redirect, or
/// a close that sends a body again, and a body cut between the parts of its sends. Oracle: the requests that the origin
/// took, and the bytes of the body.
#[test]
fn a_request_with_a_body_goes_out_once() {
    let body: Vec<u8> = (b'a'..=b'z').cycle().take(200 << 10).collect();
    for config in configs() {
        let (port, heads) = scripted(|head, _| match head.split_whitespace().nth(1).unwrap_or_default() {
            "/busy" => response(503, &[("retry-after", "0")], b"busy"),
            "/moved" => response(307, &[("location", "/new")], b""),
            "/closed" => b"HTTP/1.1 200 OK\r\nconnection: close\r\n".to_vec(),
            _ => response(200, &[], b"ok"),
        });
        let net = Net::new(config);
        Runtime::new().unwrap().run(async |_| {
            for (path, status) in [
                ("/new", Some(200)),
                ("/busy", Some(503)),
                ("/moved", Some(307)),
                ("/closed", None),
            ] {
                let request = Request {
                    method: Method::Put,
                    url: format!("http://127.0.0.1:{port}{path}"),
                    class: Class::Wait,
                    fields: Vec::new(),
                    body: Some(Arc::from(body.as_slice())),
                };
                let answer = read(net.fetch(request)).await;
                assert_eq!(
                    answer.as_ref().ok().map(|&(status, _)| status),
                    status,
                    "{path}: {answer:?}"
                );
                assert_eq!(count(&heads, path), 1, "{path}");
            }
        });
        let heads = heads.lock().unwrap();
        let sent = format!("content-length: 204800\r\n\r\n{}", String::from_utf8_lossy(&body));
        assert!(heads[0].starts_with("PUT /new HTTP/1.1\r\n") && heads[0].ends_with(&sent));
    }
}

/// Contract (RFC 3986, Sections 3.1 to 3.5): HTTP URL parsing gives scheme, lowercase host, explicit or default port,
/// and path with query. Omits fragments. Rejects unsupported schemes, credentials, missing hosts, and ports outside
/// 1 to 65535. Rejects non-RFC-3986 characters and `%` without two following hex digits. Each URL that it reads prints
/// as one that reads back the same, with the default port left out. Catches retained host case, lost queries,
/// transmitted fragments, and URL credentials. Catches spaces or backslashes in request lines and default ports
/// creating second origins. Oracle: the grammar of RFC 3986, by hand.
#[test]
fn the_url_reader_follows_rfc_3986() {
    type Parts<'a> = (bool, &'a str, u16, &'a str, &'a str);
    let read: &[(&str, Parts<'_>)] = &[
        (
            "https://index.crates.io/",
            (true, "index.crates.io", 443, "/", "https://index.crates.io/"),
        ),
        (
            "HTTPS://Index.Crates.IO",
            (true, "index.crates.io", 443, "/", "https://index.crates.io/"),
        ),
        (
            "http://example.com:8080/a/b?c=d#frag",
            (
                false,
                "example.com",
                8080,
                "/a/b?c=d",
                "http://example.com:8080/a/b?c=d",
            ),
        ),
        (
            "https://static.crates.io:443/crates/a/a-1.0.0.crate",
            (
                true,
                "static.crates.io",
                443,
                "/crates/a/a-1.0.0.crate",
                "https://static.crates.io/crates/a/a-1.0.0.crate",
            ),
        ),
        ("http://[::1]:3000/x", (false, "::1", 3000, "/x", "http://[::1]:3000/x")),
        (
            "http://[2001:DB8::1]",
            (false, "2001:db8::1", 80, "/", "http://[2001:db8::1]/"),
        ),
        ("http://127.0.0.1:/", (false, "127.0.0.1", 80, "/", "http://127.0.0.1/")),
        (
            "http://example.com:080/",
            (false, "example.com", 80, "/", "http://example.com/"),
        ),
        (
            "http://example.com?q=1",
            (false, "example.com", 80, "/?q=1", "http://example.com/?q=1"),
        ),
        (
            "https://x.test/%E2%9C%93?a=%2F",
            (
                true,
                "x.test",
                443,
                "/%E2%9C%93?a=%2F",
                "https://x.test/%E2%9C%93?a=%2F",
            ),
        ),
        (
            "https://x.test/a:b@c;d=e,f+g!$&'()*~_.-/?/?",
            (
                true,
                "x.test",
                443,
                "/a:b@c;d=e,f+g!$&'()*~_.-/?/?",
                "https://x.test/a:b@c;d=e,f+g!$&'()*~_.-/?/?",
            ),
        ),
    ];
    for &(text, (https, host, port, path, printed)) in read {
        let url = Url::parse(text).unwrap();
        assert_eq!(
            (url.https(), url.host(), url.port(), url.path()),
            (https, host, port, path),
            "{text}"
        );
        assert_eq!(url.to_string(), printed, "{text}");
        assert_eq!(Url::parse(printed).unwrap(), url, "{text}");
    }
    let refused = [
        "ftp://example.com/",
        "https://user:secret@example.com/",
        "https://@example.com/",
        "http://",
        "http:///path",
        "http://example.com:0/",
        "http://example.com:65536/",
        "http://example.com:8a/",
        "http://example.com:+80/",
        "http://[::1/",
        "http://[v1.fe]/",
        "http://[::1]x/",
        "http://exa mple.com/",
        "http://ex%41mple.com/",
        "http://examplé.com/",
        "http://example.com/a b",
        "http://example.com/a%2",
        "http://example.com/a%zz",
        "http://example.com/a%2z",
        "http://example.com\\path",
        "http://example.com/#a#b",
        "http:example.com",
        " http://example.com/",
    ];
    for text in refused {
        assert!(
            matches!(Url::parse(text), Err(Error::Url(url)) if url == text),
            "{text}"
        );
    }
}

/// Contract (RFC 3986, Section 5.4): locations resolve against request URLs without fragments. Matches RFC examples
/// resolving against `http://a/b/c/d;p?q`. Catches retained dot segments, `..` above the root, incorrect query
/// retention, and other-host locations treated as paths. Oracle: the examples of RFC 3986, Sections 5.4.1 and 5.4.2.
#[test]
fn a_location_reads_against_its_request_as_rfc_3986_reads_it() {
    let base = Url::parse("http://a/b/c/d;p?q").unwrap();
    for (reference, target) in [
        ("g", "http://a/b/c/g"),
        ("./g", "http://a/b/c/g"),
        ("g/", "http://a/b/c/g/"),
        ("/g", "http://a/g"),
        ("//g", "http://g/"),
        ("?y", "http://a/b/c/d;p?y"),
        ("g?y", "http://a/b/c/g?y"),
        ("#s", "http://a/b/c/d;p?q"),
        ("g#s", "http://a/b/c/g"),
        ("g?y#s", "http://a/b/c/g?y"),
        (";x", "http://a/b/c/;x"),
        ("g;x", "http://a/b/c/g;x"),
        ("g;x?y#s", "http://a/b/c/g;x?y"),
        ("", "http://a/b/c/d;p?q"),
        (".", "http://a/b/c/"),
        ("./", "http://a/b/c/"),
        ("..", "http://a/b/"),
        ("../", "http://a/b/"),
        ("../g", "http://a/b/g"),
        ("../..", "http://a/"),
        ("../../", "http://a/"),
        ("../../g", "http://a/g"),
        ("../../../g", "http://a/g"),
        ("../../../../g", "http://a/g"),
        ("/./g", "http://a/g"),
        ("/../g", "http://a/g"),
        ("g.", "http://a/b/c/g."),
        (".g", "http://a/b/c/.g"),
        ("g..", "http://a/b/c/g.."),
        ("..g", "http://a/b/c/..g"),
        ("./../g", "http://a/b/g"),
        ("./g/.", "http://a/b/c/g/"),
        ("g/./h", "http://a/b/c/g/h"),
        ("g/../h", "http://a/b/c/h"),
        ("g;x=1/./y", "http://a/b/c/g;x=1/y"),
        ("g;x=1/../y", "http://a/b/c/y"),
        ("g?y/./x", "http://a/b/c/g?y/./x"),
        ("g?y/../x", "http://a/b/c/g?y/../x"),
        ("g#s/./x", "http://a/b/c/g"),
        ("g#s/../x", "http://a/b/c/g"),
        ("HTTPS://Other.test:8443/z", "https://other.test:8443/z"),
    ] {
        assert_eq!(base.join(reference).unwrap().to_string(), target, "{reference}");
    }
    // A scheme that a request does not take, and a scheme with no host.
    assert!(matches!(base.join("g:h"), Err(Error::Url(url)) if url == "g:h"));
    assert!(matches!(base.join("http:g"), Err(Error::Url(url)) if url == "http:g"));
}

/// Contract (layer 3; RFC 9110, Section 15.4): redirects (301, 302, 303, 307, 308) follow
/// request-relative locations. Allows at most ten redirects. Consumers see only the final response. The credentials
/// of a request (`authorization` and `cookie`) go only to its own origin, and its other fields go on. A redirect from
/// `https` to `http`, and the eleventh, go to the consumer as they are. Catches consumer-visible redirects, unbounded
/// loops, credentials forwarded to other origins, lost fields, and plaintext downgrades. Oracle: the requests that
/// each origin took.
#[test]
fn redirects_go_at_most_ten_times_and_keep_credentials_home() {
    let (other, elsewhere) = scripted(|_, _| response(200, &[], b"there"));
    let (port, heads) = scripted(
        move |head, _| match head.split_whitespace().nth(1).unwrap_or_default() {
            "/a/b" => response(302, &[("location", "../c?x=1")], b""),
            "/c?x=1" => response(308, &[("location", &format!("http://127.0.0.1:{other}/d"))], b""),
            "/loop" => response(307, &[("location", "/loop")], b""),
            _ => response(404, &[], b""),
        },
    );
    let (secure, _, _) = origin2();
    let net = Net::new(Config {
        bundle: Some(fixture("ca.pem")),
        readiness: false,
        ..Config::default()
    });
    Runtime::new().unwrap().run(async |_| {
        let mut request = get(format!("http://127.0.0.1:{port}/a/b"), Class::Wait);
        request.fields = [("authorization", "Bearer secret"), ("cookie", "a=1"), ("accept", "*/*")]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .to_vec();
        assert_eq!(read(net.fetch(request)).await.unwrap(), (200, b"there".to_vec()));
        let (status, _) = read(net.fetch(get(format!("http://127.0.0.1:{port}/loop"), Class::Wait)))
            .await
            .unwrap();
        assert_eq!((status, count(&heads, "/loop")), (307, 11));
        let (status, _) = read(net.fetch(get(format!("https://localhost:{secure}/down"), Class::Wait)))
            .await
            .unwrap();
        assert_eq!(status, 302);
    });
    for path in ["/a/b", "/c?x=1"] {
        let heads = heads.lock().unwrap();
        let head = heads
            .iter()
            .find(|head| head.split_whitespace().nth(1) == Some(path))
            .unwrap();
        assert!(
            head.contains("authorization: Bearer secret\r\n") && head.contains("cookie: a=1\r\n"),
            "{head}"
        );
    }
    let elsewhere = elsewhere.lock().unwrap();
    assert_eq!(elsewhere.len(), 1, "{elsewhere:?}");
    assert!(elsewhere[0].starts_with("GET /d HTTP/1.1\r\n"), "{}", elsewhere[0]);
    assert!(
        !elsewhere[0].contains("authorization") && !elsewhere[0].contains("cookie"),
        "{}",
        elsewhere[0]
    );
    assert!(elsewhere[0].contains("accept: */*\r\n"), "{}", elsewhere[0]);
}

/// Whether a network service is at the checkpoint of a test.
type Checkpoint<'a> = &'a dyn Fn(&super::Service) -> bool;

/// A client whose network thread is its test, which gives the clock of each pass.
fn driven() -> (Net, super::Service) {
    let config = Config {
        bundle: Some(fixture("ca.pem")),
        ..Config::default()
    };
    let driver = config.driver().unwrap();
    let inbox = Arc::new(super::Inbox::default());
    inbox.waker.set(driver.waker()).unwrap();
    let service = super::Service::new(config.clone(), driver, Arc::clone(&inbox));
    let thread = super::Started { inbox, handle: None }.into();
    (Net { config, thread }, service)
}

/// Moves the production driver at the instant `now` until the socket or the consumer reaches the next checkpoint.
fn drive(service: &mut super::Service, now: Instant, mut ready: impl FnMut(&super::Service) -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    loop {
        for command in service.inbox.take() {
            service.command(command);
        }
        service.progress(now);
        if ready(service) {
            return;
        }
        assert!(Instant::now() < end, "the transfer did not reach its checkpoint");
        service.driver.wait(Some(end), &mut events).unwrap();
        for event in events.drain(..) {
            service.complete(event);
        }
    }
}

/// A connection below 10 bytes per second stalls after 30 seconds. Flow control suspends that clock.
/// Real sockets deliver the bodies. The network service sees a controlled monotonic time after each delivery.
/// An HTTP/2 stream holds half its credit, or several streams hold half their shared credit. Each must survive two windows.
/// A stream holding five MiB still owes bytes. It must stall, as must the HTTP/1 trickle.
#[test]
fn a_trickle_stalls_and_a_slow_link_and_a_slow_consumer_do_not() {
    // Write the next bytes only when the test advances the transfer.
    fn paced(length: usize) -> (u16, std::sync::mpsc::Sender<usize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (send, receive) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = String::new();
            BufReader::new(&stream).read_line(&mut head).unwrap();
            write!(stream, "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\n\r\n").unwrap();
            while let Ok(count) = receive.recv_timeout(Duration::from_secs(20)) {
                if stream.write_all(&vec![b'x'; count]).is_err() {
                    return;
                }
            }
        });
        (port, send)
    }

    let (net, mut service) = driven();
    let fetch = |url: String| net.fetch(get(url, Class::Download));
    let (trickle, drops) = paced(100_000);
    let (slow, chunks) = paced(3000);
    let trickle = fetch(format!("http://127.0.0.1:{trickle}/"));
    let link = fetch(format!("http://127.0.0.1:{slow}/"));
    let held = fetch(format!("http://127.0.0.1:{}/8388608", origin1(0).0));
    let hold = |port: u16, sent: usize, length: usize| {
        fetch(format!("https://localhost:{port}/w/{}/{}", sent << 20, length << 20))
    };
    let sum = origin2().0;
    let whole = [
        (hold(origin2().0, 8, 9), 8, 9),
        (hold(sum, 16, 17), 16, 17),
        (hold(sum, 9, 10), 9, 10),
        (hold(sum, 7, 8), 7, 8),
    ];
    let five = hold(origin2().0, 5, 6);
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    drive(&mut service, start, |service| {
        let held_bytes = |response: &Response| service.requests.get(&response.id).map_or(0, |request| request.held);
        held_bytes(&held) >= 4 << 20
            && held_bytes(&five) == 5 << 20
            && whole
                .iter()
                .all(|(response, sent, _)| held_bytes(response) == sent << 20)
            && [&trickle, &link]
                .iter()
                .all(|response| service.requests.get(&response.id).is_some_and(|request| request.head))
    });

    // The live link sends 500 bytes per ten seconds. The trickle sends 20 in the same time.
    for step in 1..=6 {
        let bytes = step * 500;
        chunks.send(500).unwrap();
        if step <= 3 {
            drops.send(20).unwrap();
        }
        drive(&mut service, at((step - 1) * 10), |service| {
            let received = |id| service.requests.get(&id).map(|request| request.received);
            (received(link.id) == Some(bytes) || (step == 6 && received(link.id).is_none()))
                && (step > 3 || received(trickle.id) == Some(step * 20))
        });
        if step == 3 {
            service.progress(at(30).checked_sub(Duration::from_nanos(1)).unwrap());
            assert!(service.requests.contains_key(&trickle.id), "the trickle stalled early");
        }
        service.progress(at(step * 10));
        if step == 3 {
            assert!(
                !service.requests.contains_key(&trickle.id),
                "the trickle survived its window"
            );
        }
    }
    let mut checked = pin!(async {
        assert!(matches!(read(trickle).await, Err(Error::Stalled)));
        assert!(matches!(read(five).await, Err(Error::Stalled)));
        assert_eq!(read(link).await.unwrap(), (200, vec![b'x'; 3000]));
        for (response, length) in
            std::iter::once((held, 8)).chain(whole.map(|(response, _, length)| (response, length)))
        {
            let (status, bytes) = read(response).await.unwrap();
            assert_eq!(status, 200);
            assert!(bytes == body(&format!("/{}", length << 20)), "{length} MiB");
        }
    });
    let waker = std::task::Waker::from(Arc::clone(&service.inbox));
    let mut cx = std::task::Context::from_waker(&waker);
    drive(&mut service, at(65), |_| checked.as_mut().poll(&mut cx).is_ready());
}

/// Contract (layer 3): unanswered requests retry on new connections at most twice. Downloads interrupted
/// after their heads resume. A body that ends with the close of its connection is whole, and takes one request. An
/// HTTP/1.1 connection that closes inside a head takes three requests, and its consumer gets the error of the last
/// one. A head that does not come in 30 s stalls its connection, over HTTP/1.1 and over HTTP/2, and so does a body
/// that stops. The pass that ends the connection starts the retry or the resume, which gets the rest. A TLS handshake
/// that does not end in 30 s fails its request with `TimedOut`. Each stalled request has a client of its own, whose
/// network thread is the test, so no other event wakes it. Catches a retry with no bound and a stall check that waits
/// for a head. Also catches a retry or a resume after a stall that waits for a wake that never comes, so that its
/// consumer hangs. Catches a body that ends with its connection taken as a closed one, and a handshake with no
/// deadline. Oracle: the requests and the connections that the origins counted, the bytes that they served, a listener
/// that never answers, and the controlled clock.
#[test]
fn a_request_tries_again_after_a_close_or_a_stall() {
    let whole = body("/1000");
    let served = whole.clone();
    let (port, heads) = scripted(move |head, earlier| {
        let path = head.split_whitespace().nth(1).unwrap_or_default();
        match (path, earlier) {
            // A body with no length, which the close ends.
            ("/eof", _) => b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\nwhole".to_vec(),
            // A head that stops inside, and then the close.
            ("/closed", _) => b"HTTP/1.1 200 OK\r\nconnection: close\r\n".to_vec(),
            // A head that stops inside on an open connection.
            ("/late", 0) => b"HTTP/1.1 200 OK\r\n".to_vec(),
            ("/late", _) => response(200, &[], b"late"),
            // 100 bytes of the body, and then none on an open connection.
            ("/stopped", 0) => {
                let head = "HTTP/1.1 200 OK\r\ncontent-length: 1000\r\netag: \"s\"\r\n\r\n";
                [head.as_bytes(), &served[..100]].concat()
            }
            _ => response(
                206,
                &[("etag", "\"s\""), ("content-range", "bytes 100-999/1000")],
                &served[100..],
            ),
        }
    });
    let url = |path: &str| format!("http://127.0.0.1:{port}{path}");
    let net = Net::new(Config::default());
    Runtime::new().unwrap().run(async |_| {
        let bound = Duration::from_secs(20);
        let eof = within(bound, read(net.fetch(get(url("/eof"), Class::Wait)))).await;
        assert!(matches!(&eof, Some(Ok((200, bytes))) if bytes == b"whole"), "{eof:?}");
        let closed = within(bound, read(net.fetch(get(url("/closed"), Class::Wait)))).await;
        let rule = "the connection closed in the response head";
        assert!(
            matches!(&closed, Some(Err(Error::Http1(error))) if error.rule == rule),
            "{closed:?}"
        );
    });

    let (secure, connections, _) = origin2();
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let connection = |service: &super::Service, waits: fn(&super::Connection) -> bool| {
        (service.sockets.iter().flatten())
            .any(|socket| matches!(socket, super::Socket::Connection(connection) if waits(connection)))
    };
    // Each request, the state in which it waits for the bytes that its origin keeps, and its body.
    let received = |service: &super::Service, bytes| service.requests.values().all(|request| request.received == bytes);
    let late = |service: &super::Service| count(&heads, "/late") == 1 && connection(service, |it| it.window.is_some());
    let stopped = |service: &super::Service| received(service, 100);
    let late2 = |service: &super::Service| connection(service, |it| it.window.is_some());
    let handshake = |service: &super::Service| connection(service, |it| it.deadline.is_some());
    let cases: [(String, Checkpoint<'_>, Option<Vec<u8>>); 4] = [
        (url("/late"), &late, Some(b"late".to_vec())),
        (url("/stopped"), &stopped, Some(whole)),
        (format!("https://localhost:{secure}/late"), &late2, Some(Vec::new())),
        (format!("https://{}/", silent.local_addr().unwrap()), &handshake, None),
    ];
    for (url, waits, expected) in cases {
        let (net, mut service) = driven();
        let mut response = pin!(read(net.fetch(get(url.clone(), Class::Download))));
        let start = Instant::now();
        drive(&mut service, start, waits);
        let end = start + Duration::from_secs(30);
        service.progress(end.checked_sub(Duration::from_nanos(1)).unwrap());
        assert!(waits(&service), "{url} stalled early");
        service.progress(end);
        assert_eq!(service.origins[0].race.is_some(), expected.is_some(), "{url}");
        let waker = std::task::Waker::from(Arc::clone(&service.inbox));
        let (mut cx, mut result) = (std::task::Context::from_waker(&waker), Poll::Pending);
        drive(&mut service, end, |_| {
            result = response.as_mut().poll(&mut cx);
            result.is_ready()
        });
        match (result, expected) {
            (Poll::Ready(Ok((200, bytes))), Some(expected)) => assert_eq!(bytes, expected, "{url}"),
            (Poll::Ready(Err(Error::Closed(Some(error)))), None) => {
                assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
            }
            (result, _) => panic!("{url}: {result:?}"),
        }
    }
    for (path, requests) in [("/eof", 1), ("/closed", 3), ("/late", 2), ("/stopped", 2)] {
        assert_eq!(count(&heads, path), requests, "{path}");
    }
    assert_eq!(connections.load(Ordering::SeqCst), 2);
}

/// Contract (layer 3; RFC 9110, Sections 13.1.5 and 14): interrupted bodies resume from their offsets.
/// Uses `range` and the head's strong `etag` in `if-range`. Consumers receive one head and the complete body. A
/// server that answers the range with the whole entity of the same `etag` goes on past the bytes that the consumer
/// has, also past more bytes than a consumer holds. A 206 from another offset ends the download. Changed entities,
/// missing validators, or three consecutive stops less than 1 MiB apart end downloads. Stops 1.1 MB apart resume
/// with no end. Each resume waits twice as long as the resume before it. Returns the error that stopped a download.
/// Catches incorrect resume offsets, duplicate heads or bytes, resumed mismatching entities, and unbounded resumes.
/// Catches retained space for a skipped prefix, stale flow credit, a resume count that progress does not reset and
/// a backoff that does not double. Oracle: the bytes and the requests of the origins, and the resume waits of 0.5 s, 1 s, and 2 s.
#[test]
fn a_download_that_stops_resumes_from_its_offset() {
    // An origin of an entity of `length` bytes, whose first response stops after `cut` of them.
    let origin = |length: usize, cut: usize| {
        let served = body(&format!("/{length}"));
        scripted(move |head, _| {
            let path = head.split_whitespace().nth(1).unwrap_or_default();
            let from = (head.lines())
                .find_map(|line| line.strip_prefix("range: bytes="))
                .and_then(|range| range.trim_end_matches('-').parse::<usize>().ok());
            // A response of `length` bytes from `start` that stops after `bytes` of them, and closes.
            let stopped = |status: &str, etag: Option<&str>, start: usize, bytes: usize| {
                let mut out = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n",
                    length - start
                );
                if let Some(etag) = etag {
                    writeln!(out, "etag: {etag}\r").unwrap();
                }
                if start > 0 {
                    writeln!(out, "content-range: bytes {start}-{}/{length}\r", length - 1).unwrap();
                }
                out.push_str("\r\n");
                [out.as_bytes(), &served[start..start + bytes]].concat()
            };
            let range = |start: usize| format!("bytes {start}-{}/{length}", length - 1);
            match (path, from) {
                ("/plain", _) => stopped("200 OK", None, 0, cut),
                (_, None) => stopped("200 OK", Some("\"a\""), 0, cut),
                ("/cut", Some(start)) => response(
                    206,
                    &[("etag", "\"a\""), ("content-range", &range(start))],
                    &served[start..],
                ),
                ("/shifted", Some(_)) => response(206, &[("etag", "\"a\""), ("content-range", &range(0))], &served),
                ("/whole", Some(_)) => response(200, &[("etag", "\"a\"")], &served),
                ("/changed", Some(_)) => response(200, &[("etag", "\"b\"")], &served),
                ("/steady", Some(start)) => {
                    let bytes = (length - start).min(1_100_000);
                    stopped("206 Partial Content", Some("\"a\""), start, bytes)
                }
                (_, Some(start)) => stopped("206 Partial Content", Some("\"a\""), start, 1000),
            }
        })
    };
    let (small, small_heads) = origin(300_000, 100_000);
    // Its first responses stop past the 4 MiB that a consumer holds.
    let (large, large_heads) = origin(8 << 20, 4_500_000);
    let net = Net::new(Config::default());
    Runtime::new().unwrap().run(async |_| {
        let started = Instant::now();
        let paths = [
            (small, "/cut"),
            (small, "/whole"),
            (small, "/changed"),
            (small, "/plain"),
            (small, "/shifted"),
            (small, "/flaky"),
            (large, "/whole"),
            (large, "/steady"),
        ];
        let responses: Vec<Response> = (paths.iter())
            .map(|(port, path)| net.fetch(get(format!("http://127.0.0.1:{port}{path}"), Class::Download)))
            .collect();
        for (&(port, path), response) in paths.iter().zip(responses) {
            let result = within(Duration::from_secs(30), read(response)).await;
            let whole = body(&format!("/{}", if port == small { 300_000 } else { 8 << 20 }));
            match path {
                "/cut" | "/whole" | "/steady" => {
                    assert!(
                        matches!(&result, Some(Ok((200, bytes))) if *bytes == whole),
                        "{port}{path}"
                    );
                }
                _ => assert!(matches!(result, Some(Err(Error::Http1(_)))), "{path}: {result:?}"),
            }
            if path == "/flaky" {
                assert!(
                    started.elapsed() >= Duration::from_millis(3500),
                    "{:?}",
                    started.elapsed()
                );
            }
        }
    });
    for (heads, path, requests) in [
        (&small_heads, "/cut", 2),
        (&small_heads, "/whole", 2),
        (&small_heads, "/changed", 2),
        (&small_heads, "/plain", 1),
        (&small_heads, "/shifted", 2),
        (&small_heads, "/flaky", 4),
        (&large_heads, "/whole", 2),
        (&large_heads, "/steady", 5),
    ] {
        assert_eq!(count(heads, path), requests, "{path}");
    }
    let heads = small_heads.lock().unwrap();
    let resumed = (heads.iter())
        .filter(|head| head.starts_with("GET /cut "))
        .nth(1)
        .unwrap();
    assert!(
        resumed.contains("range: bytes=100000-\r\n") && resumed.contains("if-range: \"a\"\r\n"),
        "{resumed}"
    );
}

/// The proxies that `variables` give, by name.
fn proxies(variables: &[(&str, &str)]) -> Result<Proxies, &'static str> {
    Proxies::read(|name| {
        (variables.iter())
            .find(|(known, _)| *known == name)
            .map(|(_, value)| (*value).to_owned())
    })
}

/// The cases of `no_proxy` of curl unit test 1614 (`tests/unit/unit1614.c`, 2026-10-22): a host, a list, and whether
/// the host goes around the proxy. The cases of `cidr4_match` and `cidr6_match` come as tokens with their bits, and
/// `-1`, no bits, as a token with none. The last cases are by hand: `*`, four bounds of a prefix, a signed prefix
/// length, and an empty list. The number reader of curl refuses a sign, and an empty token takes no host.
const NO_PROXY: &[(&str, &str, bool)] = &[
    ("192.160.0.1", "192.160.0.1/33", false),
    ("192.160.0.1", "192.160.0.1/32", true),
    ("192.160.0.1", "192.160.0.1/0", true),
    ("192.160.0.1", "192.160.0.1/24", true),
    ("192.160.0.1", "192.160.0.1/26", true),
    ("192.160.0.1", "192.160.0.1/20", true),
    ("192.160.0.1", "192.160.0.1/18", true),
    ("192.160.0.1", "192.160.0.1/12", true),
    ("192.160.0.1", "192.160.0.1/8", true),
    ("192.160.0.1", "10.0.0.1/8", false),
    ("192.160.0.1", "10.0.0.1/32", false),
    ("192.160.0.1", "10.0.0.1/0", false),
    ("192.160.0.1", "0.0.0.0/0", true),
    ("0.0.0.1", "0.0.0.0/0", true),
    ("127.0.0.1", "0.0.0.0/0", true),
    ("0.0.0.1", "0.0.0.0", false),
    ("127.0.0.1", "0.0.0.0", false),
    ("::1", "::1/0", true),
    ("::1", "::1/128", true),
    ("::1", "0:0::1/128", true),
    ("::1", "0:0::1/129", false),
    ("fe80::ab47:4396:55c9:8474", "fe80::ab47:4396:55c9:8474/64", true),
    ("fe80::ab47:4396:55c9:8474", "::/0", true),
    ("::1", "::/0", true),
    ("::1", "::", false),
    ("www.example.com", "localhost .example.com .example.de", false),
    ("www.example.com", "localhost,.example.com,.example.de", true),
    ("www.example.com.", "localhost,.example.com,.example.de", true),
    ("example.com", "localhost,.example.com,.example.de", true),
    ("example.com.", "localhost,.example.com,.example.de", true),
    ("www.example.com", "localhost,.example.com.,.example.de", true),
    ("www.example.com", "localhost,www.example.com.,.example.de", true),
    ("example.com", "localhost,example.com,.example.de", true),
    ("example.com.", "localhost,example.com,.example.de", true),
    ("nexample.com", "localhost,example.com,.example.de", false),
    ("www.example.com", "localhost,example.com,.example.de", true),
    ("127.0.0.1", "127.0.0.1,localhost", true),
    ("127.0.0.1", "127.0.0.1,localhost,", true),
    ("127.0.0.1", "127.0.0.1/8,localhost,", true),
    ("127.0.0.1", "127.0.0.1/28,localhost,", true),
    ("127.0.0.1", "127.0.0.1/31,localhost,", true),
    ("127.0.0.1", "localhost,127.0.0.1", true),
    (
        "127.0.0.1",
        "localhost,127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.\
         127.0.0.1.127.0.0.1.127.0.0.",
        false,
    ),
    (
        "127.0.0.1",
        "localhost,127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.127.0.0.1.\
         127.0.0.1.127.0.0.1.127.0.0",
        false,
    ),
    ("localhost", "localhost,127.0.0.1", true),
    ("localhost", "127.0.0.1,localhost", true),
    ("foobar", "barfoo", false),
    ("foobar", "foobar", true),
    ("192.168.0.1", "foobar", false),
    ("192.168.0.1", "192.168.0.0/16", true),
    ("192.168.0.1", "192.168.0.0/16a", false),
    ("192.168.0.1", "192.168.0.0/16 ", true),
    ("192.168.0.1", "192.168.0.0/a16", false),
    ("192.168.0.1", "192.168.0.0/ 16", false),
    ("192.168.0.1", "192.168.0.0/24", true),
    ("192.168.0.1", "192.168.0.0/32", false),
    ("192.168.0.1", "192.168.0.1/32", true),
    ("192.168.0.1", "192.168.0.1/33", false),
    ("192.168.0.1", "192.168.0.0", false),
    ("192.168.1.1", "192.168.0.0/24", false),
    ("192.168.1.1", "192.168.0.0/33", false),
    ("192.168.1.1", "foo, bar, 192.168.0.0/24", false),
    ("192.168.1.1", "foo, bar, 192.168.0.0/16", true),
    ("192.168.1.1", "0.0.0.0/0", true),
    ("192.168.1.1", "0.0.0.0", false),
    ("::1", "::/0", true),
    ("::1", "::", false),
    ("::1", "::/128", false),
    ("::1", "foo, bar, 192.168.0.0/16", false),
    ("::1", "foo, bar, ::1/64", true),
    ("::1", "::1/64", true),
    ("::1", "::1/96", true),
    ("::1", "::1/129", false),
    ("::1", "::1/128", true),
    ("::1", "::1/127", true),
    ("::1", "::1/a127", false),
    ("::1", "::1/127a", false),
    ("::1", "::1/ 127", false),
    ("::1", "::1/127 ", true),
    ("::1", "::1/126", true),
    ("::1", "::1/125", true),
    ("::1", "::1/124", true),
    ("::1", "::1/123", true),
    ("::1", "::1/122", true),
    ("2001:db8:8000::1", "2001:db8::/65", false),
    ("2001:db8:8000::1", "2001:db8::/66", false),
    ("2001:db8:8000::1", "2001:db8::/67", false),
    ("2001:db8:8000::1", "2001:db8::/68", false),
    ("2001:db8:8000::1", "2001:db8::/69", false),
    ("2001:db8:8000::1", "2001:db8::/70", false),
    ("2001:db8:8000::1", "2001:db8::/71", false),
    ("2001:db8:8000::1", "2001:db8::/72", false),
    ("2001:db8::1", "2001:db8::/65", true),
    ("2001:db8::1", "2001:db8::/66", true),
    ("2001:db8::1", "2001:db8::/67", true),
    ("2001:db8::1", "2001:db8::/68", true),
    ("2001:db8::1", "2001:db8::/69", true),
    ("2001:db8::1", "2001:db8::/70", true),
    ("2001:db8::1", "2001:db8::/71", true),
    ("2001:db8::1", "2001:db8::/72", true),
    ("::1", "::1/129", false),
    ("bar", "foo, bar, ::1/64", true),
    ("BAr", "foo, bar, ::1/64", true),
    ("BAr", "foo,,,,,              bar, ::1/64", true),
    ("www.example.com", "foo, .example.com", true),
    ("www.example.com", "www2.example.com, .example.net", false),
    ("example.com", ".example.com, .example.net", true),
    ("nonexample.com", ".example.com, .example.net", false),
    ("example.com", "*", true),
    ("example.com", "*,other.com", false),
    // By hand, at the bit after a prefix (RFC 4632): the last bit of a /31 or a /127 is outside the prefix.
    ("10.0.0.1", "10.0.0.0/31", true),
    ("10.0.0.2", "10.0.0.0/31", false),
    ("::1", "::/127", true),
    ("::2", "::/127", false),
    ("192.168.0.1", "192.168.0.0/+16", false),
    ("example.com..", "", false),
];

/// Contract (curl `lib/proxy.c` used by Cargo): HTTPS uses `https_proxy`, then
/// `HTTPS_PROXY`. HTTP uses only `http_proxy`. Both fall back to `all_proxy`, then `ALL_PROXY`. An empty value counts
/// as none. A proxy URL is `http://`, `socks5://`, or `socks5h://`, or none, with port 1080 when it writes none, and
/// percent-encoded credentials. Another scheme is an error that names its variable. `no_proxy`, then `NO_PROXY`,
/// takes hosts as curl does. Catches `HTTP_PROXY` reads (httpoxy), empty values hiding later variables, and lost
/// default ports or credentials. Catches unsupported schemes and violations of each `no_proxy` rule. Oracle: the code
/// of curl, the table of its unit test 1614, and the base64 of the credentials from `base64` of macOS.
#[test]
fn the_proxy_variables_read_as_curl_reads_them() {
    let route = |proxies: &Proxies, url: &str| {
        (proxies.route(&Url::parse(url).unwrap())).map(|proxy| (proxy.kind, proxy.host.clone(), proxy.port))
    };
    let both = proxies(&[
        ("HTTPS_PROXY", "http://127.0.0.1:3128"),
        ("HTTP_PROXY", "http://evil.test:1"),
    ])
    .unwrap();
    assert_eq!(
        route(&both, "https://a.test/"),
        Some((Kind::Http, "127.0.0.1".to_owned(), 3128))
    );
    assert_eq!(route(&both, "http://a.test/"), None);
    let empty = proxies(&[
        ("https_proxy", ""),
        ("HTTPS_PROXY", "a.test:1"),
        ("ALL_PROXY", "socks5h://[::1]"),
    ])
    .unwrap();
    assert_eq!(
        route(&empty, "https://b.test/"),
        Some((Kind::Http, "a.test".to_owned(), 1))
    );
    assert_eq!(
        route(&empty, "http://b.test/"),
        Some((Kind::Socks5, "::1".to_owned(), 1080))
    );
    let secret = proxies(&[("all_proxy", "socks5://us%20er:pa%3Ass@h.test:8080/")]).unwrap();
    let proxy = secret.route(&Url::parse("https://c.test/").unwrap()).unwrap();
    assert_eq!(proxy.credentials, Some((b"us er".to_vec(), b"pa:ss".to_vec())));
    assert_eq!(proxy.authorization().as_deref(), Some("Basic dXMgZXI6cGE6c3M="));
    assert_eq!(proxies(&[("https_proxy", "https://h.test:443")]), Err("https_proxy"));
    assert_eq!(proxies(&[("ALL_PROXY", "socks4://h.test")]), Err("ALL_PROXY"));
    for &(host, list, around) in NO_PROXY {
        let named = proxies(&[("https_proxy", "http://127.0.0.1:1"), ("NO_PROXY", list)]).unwrap();
        let url = match host.contains(':') {
            true => format!("https://[{host}]/"),
            false => format!("https://{host}/"),
        };
        assert_eq!(route(&named, &url).is_none(), around, "{host} in {list}");
    }
}

/// An HTTP proxy on loopback: it records the head of each request, and answers each CONNECT with `status`. A 200 opens
/// the tunnel to the port of `127.0.0.1` that the CONNECT names, and carries its bytes both ways. A status of 0 closes
/// the connection with no answer. A request in absolute form gets the body of its path from the proxy. Its port and
/// the heads.
fn http_proxy(status: u16) -> (u16, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let heads: Heads = Arc::default();
    let taken = Arc::clone(&heads);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let taken = Arc::clone(&taken);
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                taken.lock().unwrap().push(head.clone());
                let mut writer = stream;
                let target = head.split_whitespace().nth(1).unwrap_or_default().to_owned();
                if !head.starts_with("CONNECT ") {
                    let path = target.splitn(4, '/').nth(3).unwrap_or_default();
                    let bytes = body(path);
                    let answer = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", bytes.len());
                    drop(writer.write_all(&[answer.as_bytes(), &bytes].concat()));
                } else if status == 0 {
                    drop(writer.shutdown(Shutdown::Both));
                } else if status == 200 {
                    drop(writer.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n"));
                    let port: u16 = target.rsplit(':').next().unwrap().parse().unwrap();
                    pipe(reader, writer, port);
                } else {
                    drop(writer.write_all(format!("HTTP/1.1 {status} No\r\ncontent-length: 0\r\n\r\n").as_bytes()));
                }
            });
        }
    });
    (port, heads)
}

/// Carries the bytes of a tunnel both ways: from the client, through `reader`, to `127.0.0.1` at `port`, and back to the
/// client through `writer`.
fn pipe(mut reader: impl Read, mut writer: TcpStream, port: u16) {
    let mut upstream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut back = upstream.try_clone().unwrap();
    thread::spawn(move || {
        drop(std::io::copy(&mut back, &mut writer));
        drop(writer.shutdown(Shutdown::Write));
    });
    drop(std::io::copy(&mut reader, &mut upstream));
    drop(upstream.shutdown(Shutdown::Write));
}

/// A SOCKS5 proxy on loopback that takes a username and a password (RFC 1929) alone. Records offered methods,
/// credentials, and connect target. Then relays tunnel bytes in both directions to the target port on `127.0.0.1`.
/// Its port and what it recorded.
fn socks_proxy() -> (u16, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let heads: Heads = Arc::default();
    let taken = Arc::clone(&heads);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let taken = Arc::clone(&taken);
            thread::spawn(move || {
                let mut read = |count: usize| {
                    let mut bytes = vec![0; count];
                    stream.read_exact(&mut bytes).map(|()| bytes)
                };
                let Ok(greeting) = read(2) else { return };
                let methods = read(usize::from(greeting[1])).unwrap();
                let mut writer = stream.try_clone().unwrap();
                writer.write_all(&[5, 2]).unwrap();
                let mut read = |count: usize| {
                    let mut bytes = vec![0; count];
                    stream.read_exact(&mut bytes).map(|()| bytes).unwrap()
                };
                let user = read(2)[1];
                let user = String::from_utf8(read(usize::from(user))).unwrap();
                let password = read(1)[0];
                let password = String::from_utf8(read(usize::from(password))).unwrap();
                writer.write_all(&[1, 0]).unwrap();
                let request = read(4);
                let target = match request[3] {
                    3 => {
                        let length = read(1)[0];
                        String::from_utf8(read(usize::from(length))).unwrap()
                    }
                    kind => format!("address of type {kind}"),
                };
                let port = u16::from_be_bytes(read(2).try_into().unwrap());
                taken
                    .lock()
                    .unwrap()
                    .push(format!("{methods:?} {user}:{password} {target}:{port}"));
                writer.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
                pipe(stream, writer, port);
            });
        }
    });
    (port, heads)
}

/// Contract, on each driver: a request reaches its origin through each kind of proxy, with
/// the credentials of the proxy URL. HTTPS uses CONNECT tunnels with internal TLS and ALPN, demonstrated by HTTP/2.
/// HTTP proxy requests use absolute form without origin-host lookup. A SOCKS5 proxy gets the name of the host, also for
/// `socks5://`. A refused CONNECT fails with its status and its proxy. A proxy that closes before it answers fails at
/// once with its proxy. A host of `no_proxy` goes around the proxy. Catches missing or unused tunnels, TLS to proxies
/// instead of origins, and origin-form requests. Catches lost proxy credentials, local host lookup, and refusals that
/// hang or lose causes. Oracle: the heads and the handshakes that the proxies recorded, the bodies that the origin
/// served, and the base64 of `user:p@ss` from `base64` of macOS.
#[test]
fn requests_reach_their_origin_through_each_kind_of_proxy() {
    for config in configs() {
        let (origin, connections, _) = origin2();
        let (http, heads) = http_proxy(200);
        let (refusing, _) = http_proxy(407);
        let (closing, _) = http_proxy(0);
        let (socks, handshakes) = socks_proxy();
        let with = |variables: &[(&str, &str)]| Config {
            proxies: proxies(variables).unwrap(),
            ..config.clone()
        };
        let proxy = format!("http://us%65r:p%40ss@127.0.0.1:{http}");
        let net = Net::new(with(&[("https_proxy", &proxy), ("http_proxy", &proxy)]));
        let refused = Net::new(with(&[("https_proxy", &format!("127.0.0.1:{refusing}"))]));
        let closed = Net::new(with(&[("https_proxy", &format!("127.0.0.1:{closing}"))]));
        let around = Net::new(with(&[
            ("https_proxy", &format!("127.0.0.1:{refusing}")),
            ("no_proxy", "localhost"),
        ]));
        let tunneled = Net::new(with(&[(
            "all_proxy",
            &format!("socks5://user:p%40ss@127.0.0.1:{socks}"),
        )]));
        Runtime::new().unwrap().run(async |_| {
            let url = |path: &str| format!("https://localhost:{origin}{path}");
            for net in [&net, &around, &tunneled] {
                let (status, bytes) = read(net.fetch(get(url("/70000"), Class::Soon))).await.unwrap();
                assert_eq!((status, bytes.len()), (200, 70_000));
                assert!(bytes == body("/70000"));
            }
            let plain = read(net.fetch(get("http://origin.test/5".to_owned(), Class::Soon))).await;
            assert_eq!(plain.unwrap(), (200, body("/5")));
            let Err(Error::Connect(error)) = read(refused.fetch(get(url("/5"), Class::Soon))).await else {
                panic!("the CONNECT was not refused");
            };
            assert_eq!(
                error.to_string(),
                format!("the proxy 127.0.0.1:{refusing} refused the tunnel: it answered 407 to CONNECT")
            );
            let unanswered = within(Duration::from_secs(10), read(closed.fetch(get(url("/5"), Class::Soon)))).await;
            let Some(Err(Error::Connect(error))) = unanswered else {
                panic!("{unanswered:?}");
            };
            assert_eq!(
                error.to_string(),
                format!("the proxy 127.0.0.1:{closing} refused the tunnel: it closed the connection")
            );
        });
        let authorization = "proxy-authorization: Basic dXNlcjpwQHNz\r\n";
        assert_eq!(
            heads.lock().unwrap().as_slice(),
            [
                format!("CONNECT localhost:{origin} HTTP/1.1\r\nhost: localhost:{origin}\r\n{authorization}"),
                format!(
                    "GET http://origin.test/5 HTTP/1.1\r\nhost: origin.test\r\nuser-agent: {AGENT}\r\n{authorization}"
                ),
            ]
        );
        assert_eq!(
            handshakes.lock().unwrap().as_slice(),
            [format!("[0, 2] user:p@ss localhost:{origin}")]
        );
        assert_eq!((net.opened(), around.opened()), (2, 1));
        assert_eq!(connections.load(Ordering::SeqCst), 3);
    }
}
