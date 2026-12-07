//! Interrupts: Ctrl-C, and on Unix a request to end (`SIGTERM`, and `SIGHUP` when the terminal closes). The first one
//! stops the operation, and subrosa then ends as that signal ends a process ([`ended`]). The second one ends subrosa at
//! once.
//!
//! The second interrupt ends subrosa from the handler itself, so it works while the root thread blocks.

use std::{
    future::{Future, poll_fn},
    io,
    sync::atomic::{AtomicUsize, Ordering},
    task::Poll,
};

use super::Context;

/// The exit code of an interrupted process with no signal to end it (Windows).
const INTERRUPTED: u8 = 130;

/// Interrupts since the first listener started.
static INTERRUPTS: AtomicUsize = AtomicUsize::new(0);

/// The signal of the first interrupt, or 0.
#[cfg(unix)]
static FIRST: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// The final program handles interrupts while subrosa streams its output.
#[cfg(unix)]
static RELAYING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Context {
    /// Runs `operation` until it completes or the first interrupt arrives. `None` means interrupted.
    ///
    /// An interrupt drops `operation` before it is polled again. Its jobs still finish before `run` returns.
    /// A second interrupt ends subrosa at once, as its signal ends a process. Without a listener, interrupts keep the
    /// host default.
    pub async fn interruptible<T>(&self, operation: impl Future<Output = T>) -> Option<T> {
        let Ok(mut heard) = listen() else {
            return Some(operation.await);
        };
        let interrupt = poll_fn(|cx| if heard(cx) { Poll::Ready(()) } else { Poll::Pending });
        super::until(interrupt, operation).await.ok()
    }
}

/// Whether an interrupt has arrived. Work that would start after one first lets the listener stop its operation, and a
/// long computation on a worker stops.
pub(crate) fn arrived() -> bool {
    INTERRUPTS.load(Ordering::Relaxed) > 0
}

#[cfg(unix)]
const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

/// Starts the second-interrupt exit, then the listener for the first interrupt. Gives a poll that is true when an
/// interrupt arrived. A signal that the parent of subrosa ignores stays ignored ([`ignored`]).
#[cfg(unix)]
fn listen() -> io::Result<impl FnMut(&mut std::task::Context<'_>) -> bool> {
    let mut signals = signals()?;
    Ok(move |cx: &mut std::task::Context<'_>| signals.iter_mut().any(|(_, signal)| signal.poll_recv(cx).is_ready()))
}

/// Subscribes to each interrupt that the caller of subrosa accepts.
#[cfg(unix)]
fn signals() -> io::Result<Vec<(i32, tokio::signal::unix::Signal)>> {
    static HEARD: std::sync::OnceLock<Vec<libc::c_int>> = std::sync::OnceLock::new();
    let mut registered = Ok(());
    let heard = HEARD.get_or_init(|| {
        let heard: Vec<_> = SIGNALS.into_iter().filter(|&signal| !ignored(signal)).collect();
        registered = heard.iter().try_for_each(|&signal| {
            // SAFETY: the action only changes atomic values and calls `signal` and `raise`. Each is async-signal-safe.
            #[expect(unsafe_code, reason = "a signal action is unsafe to register")]
            let action = unsafe { signal_hook_registry::register(signal, move || count(signal)) };
            action.map(drop)
        });
        heard
    });
    registered?;
    heard
        .iter()
        .map(|&number| {
            let signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::from_raw(number))?;
            Ok((number, signal))
        })
        .collect()
}

/// Interrupts to deliver to the final program, including one that arrived during the handoff from the build.
#[cfg(unix)]
pub(crate) struct ProgramSignals {
    signals: Vec<(i32, tokio::signal::unix::Signal)>,
    pending: i32,
}

#[cfg(unix)]
impl ProgramSignals {
    pub(crate) fn listen() -> io::Result<Self> {
        let signals = signals()?;
        RELAYING.store(true, Ordering::Relaxed);
        Ok(Self {
            signals,
            pending: FIRST.swap(0, Ordering::Relaxed),
        })
    }

    pub(crate) async fn next(&mut self) -> i32 {
        if self.pending != 0 {
            return std::mem::take(&mut self.pending);
        }
        poll_fn(|cx| {
            for (number, signal) in &mut self.signals {
                if signal.poll_recv(cx).is_ready() {
                    return Poll::Ready(*number);
                }
            }
            Poll::Pending
        })
        .await
    }
}

#[cfg(unix)]
impl Drop for ProgramSignals {
    fn drop(&mut self) {
        RELAYING.store(false, Ordering::Relaxed);
    }
}

/// Whether the parent of subrosa made `signal` ignored, as `nohup` does for `SIGHUP`, and a shell does for `SIGINT` of
/// a job in its background.
#[cfg(unix)]
fn ignored(signal: libc::c_int) -> bool {
    // SAFETY: a zeroed `sigaction` is valid, and a null new action only reads the action of `signal`.
    #[expect(unsafe_code, reason = "a foreign call")]
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &raw mut action) == 0 && action.sa_sigaction == libc::SIG_IGN
    }
}

/// Gives each signal of an interrupt its default action, in a child of subrosa before it executes its program. subrosa
/// keeps a signal that its parent ignores ([`ignored`]), and an ignored signal stays ignored through exec. The child
/// leads a process group of its own, so no signal of the terminal reaches it. So a test that ends its own child with
/// such a signal works as under Nextest, also when a shell started subrosa in its background.
#[cfg(unix)]
pub(crate) fn defaults() {
    for signal in SIGNALS {
        // SAFETY: the call takes plain values and is safe between fork and exec, as in a signal handler.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
        }
    }
}

/// Counts an interrupt of `signal` in the signal handler, and keeps the signal of the first one. The second one ends
/// subrosa with the default action of its signal, with no destructor.
#[cfg(unix)]
fn count(signal: libc::c_int) {
    if RELAYING.load(Ordering::Relaxed) {
        return;
    }
    match INTERRUPTS.fetch_add(1, Ordering::Relaxed) {
        0 => FIRST.store(signal, Ordering::Relaxed),
        _ => drop(crate::sys::process::end_by(signal)),
    }
}

/// Ends subrosa after the first interrupt stopped its operation, and the operation ended its processes and rolled back
/// its edits. On Unix the signal of that interrupt takes its default action again and ends subrosa, so its parent sees
/// the signal: a shell gives 130 for `SIGINT`, 143 for `SIGTERM`, and 129 for `SIGHUP`, a loop of a shell stops, and a
/// service manager counts a clean stop. Windows has no such signal, and exits with 130.
pub(crate) fn ended() -> std::process::ExitCode {
    #[cfg(unix)]
    if let signal @ 1.. = FIRST.load(Ordering::Relaxed) {
        return crate::sys::process::end_by(signal);
    }
    std::process::ExitCode::from(INTERRUPTED)
}

/// Starts the listener for the first interrupt, then the second-interrupt exit. Gives a poll that is true when an
/// interrupt arrived. Windows calls the last handler first, so this one sees each interrupt before Tokio does.
#[cfg(windows)]
fn listen() -> io::Result<impl FnMut(&mut std::task::Context<'_>) -> bool> {
    static SECOND: std::sync::Once = std::sync::Once::new();
    let mut interrupt = tokio::signal::windows::ctrl_c()?;
    SECOND.call_once(|| {
        // SAFETY: `count` matches the handler signature and lives for the whole process.
        #[expect(unsafe_code, reason = "a console handler is unsafe to register")]
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(count), 1);
        }
    });
    Ok(move |cx: &mut std::task::Context<'_>| interrupt.poll_recv(cx).is_ready())
}

/// Counts an interrupt on the handler thread. The second one exits. Returns false so Tokio sees the first.
#[cfg(windows)]
extern "system" fn count(kind: u32) -> windows_sys::core::BOOL {
    if kind == windows_sys::Win32::System::Console::CTRL_C_EVENT && INTERRUPTS.fetch_add(1, Ordering::Relaxed) > 0 {
        // SAFETY: the handler runs on its own thread, where process exit is allowed.
        #[expect(unsafe_code, reason = "process exit from a console handler")]
        unsafe {
            windows_sys::Win32::System::Threading::ExitProcess(u32::from(INTERRUPTED));
        }
    }
    0
}

/// Makes subrosa ignore each later interrupt: the console gives it to the program that subrosa waits for (`sr run`).
/// Windows calls the last handler first, and this one stops the others.
#[cfg(windows)]
pub(crate) fn pass() {
    /// Takes each event of the console, so no other handler of subrosa sees it.
    extern "system" fn taken(_: u32) -> windows_sys::core::BOOL {
        1
    }
    // SAFETY: `taken` matches the handler signature and lives for the whole process.
    #[expect(unsafe_code, reason = "a console handler is unsafe to register")]
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(taken), 1);
    }
}
