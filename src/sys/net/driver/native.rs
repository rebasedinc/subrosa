//! The driver on rsasync.

use std::{
    cell::{Cell, RefCell, RefMut},
    fmt,
    future::{Future, poll_fn},
    io,
    net::SocketAddr,
    pin::Pin,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Instant,
};

use rsasync::{
    buffer::Backing,
    clock::NativeClock,
    driver::{self as native, Backend, Operation, ReadHalf, TcpOptions, TcpStream, WakeHandle, WriteHalf},
    time::{Deadline, Suspend},
};

use super::{Completion, Kind, Token};
use crate::sys::rt;

/// The most sockets of one driver. Each one has at most three operations: a receive, a send, and its close.
const SOCKETS: u32 = 512;

/// The driver of one network thread. It stays on the thread that made it, because io_uring takes the submissions of
/// one thread.
pub struct Driver {
    sockets: Vec<Option<Socket>>,
    native: Rc<Native>,
    kind: Kind,
    clock: NativeClock,
    woken: Arc<AtomicBool>,
}

/// Wakes a [`Driver`] from another thread.
#[derive(Clone, Debug)]
pub struct Waker {
    native: WakeHandle,
    woken: Arc<AtomicBool>,
}

/// The driver of rsasync, which the driver and the future of each socket share. The drop of the last one ends each
/// operation, so the kernel uses no buffer after it.
struct Native(RefCell<Option<native::Driver>>);

/// One socket. Its future owns the stream, because each operation borrows a half of it.
struct Socket {
    state: Rc<State>,
    /// None after a failed connect.
    work: Option<Pin<Box<dyn Future<Output = ()>>>>,
}

/// What a socket shares with its future.
#[derive(Default)]
struct State {
    send: Direction,
    receive: Direction,
    closed: Cell<bool>,
    /// The operations that ended, until the next wait takes them.
    ended: RefCell<Vec<Completion>>,
}

/// One direction of a socket, with one operation in flight at most.
#[derive(Default)]
struct Direction {
    busy: Cell<bool>,
    /// The buffer of the next operation, until the future of the socket starts it.
    next: Cell<Option<Vec<u8>>>,
}

impl Driver {
    /// The driver of this host: io_uring on Linux, else epoll where the setup of io_uring fails, kqueue on macOS, and
    /// IOCP on Windows.
    ///
    /// # Errors
    ///
    /// The poll set, the port, or the waker cannot be made.
    pub fn new() -> io::Result<Self> {
        cfg_select! {
            target_os = "linux" => match start(Backend::IoUring) {
                Ok(native) => Self::with(native, Kind::IoUring),
                Err(refused) => Self::with(start(Backend::Epoll)?, Kind::Epoll(Some(refused))),
            },
            target_os = "macos" => Self::with(start(Backend::Kqueue)?, Kind::Kqueue),
            windows => Self::with(start(Backend::Iocp)?, Kind::Iocp),
        }
    }

    /// The driver of readiness: epoll on Linux, as the machine key `net-driver = "epoll"` chooses, and kqueue on macOS.
    ///
    /// # Errors
    ///
    /// The poll set or the waker cannot be made. Windows has no driver of readiness.
    pub fn readiness() -> io::Result<Self> {
        cfg_select! {
            target_os = "linux" => Self::with(start(Backend::Epoll)?, Kind::Epoll(None)),
            target_os = "macos" => Self::new(),
            windows => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows has no driver of readiness",
            )),
        }
    }

    fn with(native: native::Driver, kind: Kind) -> io::Result<Self> {
        Ok(Self {
            sockets: Vec::new(),
            native: Rc::new(Native(RefCell::new(Some(native)))),
            kind,
            clock: NativeClock::new(Suspend::Pauses).map_err(io::Error::other)?,
            woken: Arc::default(),
        })
    }

    /// The backend of this driver.
    #[must_use]
    pub fn kind(&self) -> &Kind {
        &self.kind
    }

    /// A waker of this driver.
    #[must_use]
    pub fn waker(&self) -> Waker {
        Waker {
            native: self.native.get().wake_handle(),
            woken: Arc::clone(&self.woken),
        }
    }

    /// Starts a connect to `address`, with `TCP_NODELAY`. It ends with [`Completion::Connected`], also when it fails
    /// at once. The token names the socket until [`Driver::close`].
    ///
    /// # Errors
    ///
    /// The driver has no room for the connect.
    pub fn connect(&mut self, address: SocketAddr) -> io::Result<Token> {
        let options = TcpOptions {
            no_delay: Some(true),
            ..TcpOptions::default()
        };
        let connect = {
            #[cfg(target_os = "macos")]
            let _guard = crate::sys::process::exclude_start();
            self.native.get().connect(address, options).map_err(refused)?
        };
        let token = self
            .sockets
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.sockets.len());
        if token == self.sockets.len() {
            self.sockets.push(None);
        }
        let state = Rc::<State>::default();
        let work = serve(Rc::clone(&self.native), connect, token, Rc::clone(&state));
        self.sockets[token] = Some(Socket {
            state,
            work: Some(Box::pin(work)),
        });
        Ok(token)
    }

    /// Starts a send of each byte of `buffer`. It ends with [`Completion::Sent`]. One send is in flight on a socket: a
    /// second one ends at once with `ResourceBusy`.
    pub fn send(&mut self, token: Token, buffer: Vec<u8>) {
        self.start(
            token,
            buffer,
            |state| &state.send,
            |result| Completion::Sent { token, result },
        );
    }

    /// Starts a receive into the free capacity of `buffer`, which has some. It ends with [`Completion::Received`]. One
    /// receive is in flight on a socket: a second one ends at once with `ResourceBusy`.
    pub fn receive(&mut self, token: Token, buffer: Vec<u8>) {
        let ended = |result| Completion::Received { token, result };
        self.start(token, buffer, |state| &state.receive, ended);
    }

    fn start(
        &mut self,
        token: Token,
        buffer: Vec<u8>,
        direction: impl Fn(&State) -> &Direction,
        ended: impl Fn(io::Result<Vec<u8>>) -> Completion,
    ) {
        let Some(Some(socket)) = self.sockets.get_mut(token) else {
            return;
        };
        let direction = direction(&socket.state);
        if direction.busy.replace(true) {
            let busy = Err(io::ErrorKind::ResourceBusy.into());
            socket.state.ended.borrow_mut().push(ended(busy));
        } else {
            direction.next.set(Some(buffer));
            socket.poll();
        }
    }

    /// Closes a socket. Its operations in flight end with no completion.
    pub fn close(&mut self, token: Token) {
        if let Some(mut socket) = self.sockets.get_mut(token).and_then(Option::take) {
            // The future closes its stream. The drop cancels a connect in flight.
            socket.state.closed.set(true);
            socket.poll();
        }
    }

    /// Waits until an operation ends, a waker wakes the driver, or `until` passes, and moves each completion to `out`.
    /// A signal or an event with no completion does not end the wait. A wait whose deadline passed takes each
    /// completion that is ready, with no block.
    ///
    /// # Errors
    ///
    /// The wait of the poll set or the port fails.
    pub fn wait(&mut self, until: Option<Instant>, out: &mut Vec<Completion>) -> io::Result<()> {
        let start = out.len();
        loop {
            let left = until.map(|until| until.saturating_duration_since(Instant::now()));
            let passed = left.is_some_and(|left| left.is_zero());
            // The wait below also submits, so a turn that comes before it costs no system call.
            let turn = match passed {
                true => self.native.get().turn()?,
                false => self.native.get().turn_before_wait()?,
            };
            for socket in self.sockets.iter_mut().flatten() {
                socket.poll();
                out.append(&mut socket.state.ended.borrow_mut());
            }
            if self.woken.swap(false, Ordering::AcqRel) {
                out.push(Completion::Woken);
            }
            if out.len() > start || passed {
                return Ok(());
            }
            if turn.more() {
                continue;
            }
            match left {
                Some(left) => {
                    let until = self.clock.now().checked_add(left).map_err(io::Error::other)?;
                    self.native.get().wait_until(Deadline::at(until), self.clock)?;
                }
                None => self.native.get().wait()?,
            }
        }
    }
}

impl fmt::Debug for Driver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Driver")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Waker {
    /// Wakes the driver: its next wait, or the wait in progress, ends with [`Completion::Woken`].
    pub fn wake(&self) {
        self.woken.store(true, Ordering::Release);
        self.native.wake();
    }
}

impl Native {
    fn get(&self) -> RefMut<'_, native::Driver> {
        RefMut::map(self.0.borrow_mut(), |native| {
            native.as_mut().expect("the driver lives until its last share drops")
        })
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        // Drop has no caller for the error of a teardown. The kernel frees what stays at the end of the process.
        drop(self.0.get_mut().take().map(native::Driver::teardown));
    }
}

impl Socket {
    /// Moves each operation as far as it goes. Each wait polls each socket, so no operation wakes a task.
    fn poll(&mut self) {
        let mut context = Context::from_waker(std::task::Waker::noop());
        if (self.work.as_mut()).is_some_and(|work| work.as_mut().poll(&mut context).is_ready()) {
            self.work = None;
        }
    }
}

impl Direction {
    /// The buffer of the next operation.
    async fn buffer(&self) -> Vec<u8> {
        poll_fn(|_| self.next.take().map_or(Poll::Pending, Poll::Ready)).await
    }
}

/// Starts the driver of rsasync on `backend`.
fn start(backend: Backend) -> io::Result<native::Driver> {
    #[cfg(target_os = "macos")]
    let _guard = crate::sys::process::exclude_start();
    let config = native::Config::new()
        .backend(backend)
        .resources(SOCKETS)
        .operations(3 * SOCKETS);
    native::Driver::new(config).map_err(|error| match error {
        native::Error::Refused(error) | native::Error::System(error) => error,
        other => io::Error::other(other),
    })
}

/// The error of an operation for which the driver has no room.
fn refused<T>(refused: native::Refused<T>) -> io::Error {
    io::Error::other(refused.reason())
}

/// Runs the operations of one socket, from its connect to its close.
async fn serve(native: Rc<Native>, connect: Operation<'static, io::Result<TcpStream>>, token: Token, state: Rc<State>) {
    let end = |completion| state.ended.borrow_mut().push(completion);
    let connected = connect.await.map_err(io::Error::other).flatten();
    let mut stream = match connected {
        Ok(stream) => stream,
        Err(error) => {
            return end(Completion::Connected {
                token,
                result: Err(error),
            });
        }
    };
    end(Completion::Connected { token, result: Ok(()) });
    let (reader, writer) = stream.split();
    let receives = async {
        loop {
            let buffer = state.receive.buffer().await;
            let result = receive(&native, reader, buffer).await;
            state.receive.busy.set(false);
            end(Completion::Received { token, result });
        }
    };
    let sends = async {
        loop {
            let buffer = state.send.buffer().await;
            let result = send(&native, writer, buffer).await;
            state.send.busy.set(false);
            end(Completion::Sent { token, result });
        }
    };
    let closed = poll_fn(|_| match state.closed.get() {
        true => Poll::Ready(()),
        false => Poll::Pending,
    });
    let Err(()) = rt::until(closed, rt::both(receives, sends)).await;
    // The driver ends the close alone. A refused close leaves the socket to the teardown.
    drop(native.get().close(stream));
}

/// Receives into the free capacity of `buffer`.
async fn receive(native: &Native, reader: &mut ReadHalf, buffer: Vec<u8>) -> io::Result<Vec<u8>> {
    let receive = native.get().recv(reader, Backing::from(buffer)).map_err(refused)?;
    let (count, buffer) = receive.await.map_err(io::Error::other)?;
    count?;
    Ok(Vec::try_from(buffer).expect("the backing of a vector gives it back"))
}

/// Sends each byte of `buffer`, and gives an empty buffer of its capacity.
async fn send(native: &Native, writer: &mut WriteHalf, buffer: Vec<u8>) -> io::Result<Vec<u8>> {
    let capacity = buffer.capacity();
    let send = native.get().send_all(writer, buffer.into()).map_err(refused)?;
    send.await.map_err(io::Error::other)?.0?;
    Ok(Vec::with_capacity(capacity))
}
