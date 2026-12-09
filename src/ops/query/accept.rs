//! The acceptance of an edit: the workspace lock, the check of the captured inputs, and the recovery of dead edits.

use super::{Request, machine_of};
use crate::sys::fs::WORKSPACE_WAIT;
use crate::{diagnostic::Diagnostic, engine::Engine, sys::rt};
use std::{
    io,
    path::{Path, PathBuf},
};

/// The workspace state directory for `root` in the store that the machine keys of `request` name. It holds the
/// workspace lock, which releases on crash. `None` with no store.
///
/// # Errors
///
/// The errors of the machine keys.
pub(crate) async fn state(
    runtime: &rt::Context,
    request: &Request<'_>,
    root: &Path,
) -> Result<Option<PathBuf>, Vec<Diagnostic>> {
    let machine = machine_of(runtime, request).await?;
    Ok(machine.state(root))
}

/// The workspace lock that [`accept`] holds. A publication runs while it lives.
#[derive(Debug)]
pub(crate) struct Accepted {
    _locks: Option<(crate::sys::fs::Lock, crate::sys::fs::Lock)>,
}

/// Why [`accept`] holds no workspace lock.
#[derive(Debug)]
pub(crate) enum Refused {
    /// The input at this path changed after the engine read it.
    Changed(PathBuf),
    /// The lock of the workspace does not open.
    Locked(io::Error),
}

/// The conditional acceptance of a publication: takes the crash-released lock of the workspace in `state`,
/// and waits while another process holds it ([`workspace`]). Then it checks that each input that `engine` read in this
/// revision still holds ([`Engine::drifted`]). The caller then publishes under the lock, through `sys::fs::apply`,
/// which checks the base of each file that it replaces. With no store there is no lock, and the check stays.
///
/// # Errors
///
/// The failure of an input that does not read now.
pub(crate) async fn accept(
    runtime: &rt::Context,
    engine: &mut Engine,
    state: Option<PathBuf>,
) -> Result<Result<Accepted, Refused>, Vec<Diagnostic>> {
    let held = match state.map(|dir| workspace(runtime, dir)) {
        Some(lock) => lock.await.map(Some),
        None => Ok(None),
    };
    let held = match held {
        Ok(held) => Accepted { _locks: held },
        Err(error) => return Ok(Err(Refused::Locked(error))),
    };
    Ok(match engine.drifted(runtime).await? {
        Some(path) => Err(Refused::Changed(path)),
        None => Ok(held),
    })
}

/// Rolls back the edit set of each command of the workspace at `root` that ended before its set settled,
/// under the lock of the workspace, whose state is in `state`. A settled journal goes, so the lock is due only
/// while a journal is there. Gives the diagnostic of the recovery, `None` when no set went back or stayed, or SR1033 when it cannot inspect recovery state.
pub(in crate::ops) async fn recover(runtime: &rt::Context, root: PathBuf, state: PathBuf) -> Option<Diagnostic> {
    let journals = state.join(crate::store::EDITS);
    let probe = journals.clone();
    let found = move || match std::fs::read_dir(&probe) {
        Ok(mut entries) => entries.next().transpose().map(|entry| entry.is_some()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    };
    match runtime.blocking(0, found).await {
        Ok(false) => return None,
        Ok(true) => {}
        Err(error) => return Some(crate::ops::edit::unreadable(&journals, &error)),
    }
    let held = match workspace(runtime, state.clone()).await {
        Ok(held) => held,
        Err(error) => return Some(crate::ops::edit::unreadable(&journals, &error)),
    };
    let recover = move || {
        let _held = held;
        crate::ops::edit::recover(&root, &state)
    };
    runtime.blocking(0, recover).await
}

/// The crash-released lock of the workspace whose state is in `dir` (`sys::fs::workspace_lock`). While another process
/// holds it, the wait gives SR5048 at once ([`waiting`]), and runs on a helper thread of its own, off the root, which
/// an interrupt stops.
async fn workspace(runtime: &rt::Context, dir: PathBuf) -> io::Result<(crate::sys::fs::Lock, crate::sys::fs::Lock)> {
    let state = dir.clone();
    let activity = runtime.blocking(0, move || crate::store::activity(&state)).await?;
    let notices = runtime.notices();
    let open = move || match crate::sys::fs::workspace_lock(&dir, |_, _| Err(io::ErrorKind::WouldBlock.into())) {
        Ok(lock) => Ok(rt::Acquisition::Ready(lock)),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            Ok(rt::Acquisition::Wait(move |cancel: &std::sync::atomic::AtomicBool| {
                crate::sys::fs::workspace_lock(&dir, |file, holder| {
                    notices.write(&waiting(&dir, holder));
                    crate::sys::fs::wait_lock_until(file.into(), cancel)
                })
            }))
        }
        Err(error) => Err(error),
    };
    let claims = rt::Claims::new(1);
    let held = claims.work(runtime, open, rt::sleep(WORKSPACE_WAIT));
    let lock = held
        .expect("one lock of the workspace has one native wait")
        .await
        .map_err(|error| match error.kind() {
            io::ErrorKind::Interrupted => io::Error::new(
                io::ErrorKind::TimedOut,
                format!("workspace lock wait exceeded {} seconds", WORKSPACE_WAIT.as_secs()),
            ),
            _ => error,
        })?
        .into_inner();
    Ok((lock, activity))
}

/// SR5048, a warning when work starts to wait for the lock of the workspace whose state is in `dir`. A note names the
/// process of the holder record `record`, which holds the lock.
fn waiting(dir: &Path, record: &[u8]) -> Diagnostic {
    let warning = Diagnostic::warning("SR5048", "work waits for the lock of the workspace");
    let warning = match crate::format::admission::holder_read(record) {
        Some((process, command, holder)) => warning.note(format!(
            "process {process} holds it: `{command}` in `{}`",
            holder.display()
        )),
        None => warning.note(format!(
            "another process holds `{}`",
            dir.join(crate::sys::fs::WORKSPACE_LOCK).display()
        )),
    };
    warning.help(format!(
        "subrosa waits up to {} seconds for that process to release the lock",
        WORKSPACE_WAIT.as_secs()
    ))
}
