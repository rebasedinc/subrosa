//! Private action scopes and one counted implicit slot for nested commands.

use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    format::admission::{self, Message},
    sys::{
        fs,
        rt::{Acquisition, Claims, Context, Mutex},
    },
};

use super::{Client, host};

use crate::format::trace::JOBSERVER_VARIABLE as VARIABLE;

/// One action's private delegation files. Its token keeps the owner lock through tree cleanup. The file
/// `tree-<process ID>` beside the scope holds its name for each process of the action, so that a nested subrosa without the
/// variable finds the scope from its native process tree.
#[derive(Debug)]
pub(in crate::sys::rt) struct Scope {
    pub(in crate::sys::rt) dir: PathBuf,
    _owner: fs::Lock,
    trees: Mutex<Vec<PathBuf>>,
}

impl Scope {
    pub(in crate::sys::rt) fn new(client: &Client, exclusive: bool, case: bool) -> io::Result<Self> {
        let (dir, owner) = if case {
            let dir = client.scope_path().with_extension("case");
            let owner = File::options().read(true).write(true).create_new(true).open(&dir)?;
            (dir, owner)
        } else {
            let dir = client.scope()?;
            let owner = fs::open_lock(&dir.join("owner.lock"))?;
            (dir, owner)
        };
        fs::try_lock(&owner)?;
        let scope = Self {
            dir,
            _owner: owner.into(),
            trees: Mutex::default(),
        };
        let frame = admission::write(&Message::Delegation(exclusive, client.custody_endpoint()?))
            .expect("a checked delegation fits the frame");
        if case {
            // On Unix the owner lock is advisory. The nested process opens the same file to read its frame.
            (&*scope._owner).write_all(&frame)?;
        } else {
            File::options()
                .write(true)
                .create_new(true)
                .open(scope.dir.join("frame"))?
                .write_all(&frame)?;
        }
        Ok(scope)
    }

    pub(in crate::sys::rt) fn name(&self) -> &str {
        self.dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("private IDs contain ASCII")
    }

    /// Prepares the scope name that the child writes before a descendant can look for it.
    #[cfg(unix)]
    pub(in crate::sys::rt) fn name_child(dir: &Path) -> impl FnMut() -> io::Result<()> + use<> {
        use std::{fmt::NumBuffer, os::unix::ffi::OsStringExt};
        let mut path = dir.with_file_name("tree-").into_os_string().into_vec();
        let prefix = path.len();
        // Ten digits and a NUL fit, so the child appends them with no allocation.
        path.reserve_exact(11);
        let name = dir.file_name().unwrap_or_default().as_encoded_bytes().to_vec();
        // SAFETY: the hook runs between fork and exec. getpid, open, write, and close are async-signal-safe. The path
        // keeps its reserved capacity, and an error from the OS code needs no allocation.
        #[expect(unsafe_code, reason = "name the scope in the child before exec")]
        move || unsafe {
            path.truncate(prefix);
            let id = libc::getpid().cast_unsigned();
            path.extend_from_slice(id.format_into(&mut NumBuffer::new()).as_bytes());
            path.push(0);
            let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            let file = libc::open(path.as_ptr().cast(), flags, 0o600 as libc::c_uint);
            if file < 0 {
                return Err(io::Error::last_os_error());
            }
            let written = libc::write(file, name.as_ptr().cast(), name.len());
            let error = io::Error::last_os_error();
            libc::close(file);
            match usize::try_from(written) {
                Ok(written) if written == name.len() => Ok(()),
                Ok(_) => Err(io::ErrorKind::WriteZero.into()),
                Err(_) => Err(error),
            }
        }
    }

    /// Records the process `id` of a child of this scope, for removal of its name. On Windows the child waits
    /// suspended, so this names the scope before the child runs.
    pub(in crate::sys::rt) fn started(&self, id: u32) -> io::Result<()> {
        let path = self.dir.with_file_name(format!("tree-{id}"));
        #[cfg(windows)]
        std::fs::write(&path, self.name())?;
        self.trees.lock().push(path);
        Ok(())
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        // A later process can take the same ID and name another scope, so only a name of this scope goes.
        let trees = std::mem::take(self.trees.get_mut());
        for path in trees {
            if std::fs::read(&path).is_ok_and(|named| named == self.name().as_bytes()) {
                // The scope lock ends even if its pointer cannot be removed. A later claim checks the lock.
                drop(std::fs::remove_file(path));
            }
        }
        // Drop releases the scope. A directory that stays has no active delegation.
        if case_file(&self.dir) {
            drop(std::fs::remove_file(&self.dir));
            // Only a nested invocation creates the implicit gate.
            drop(std::fs::remove_file(self.dir.with_extension("gate")));
        } else {
            drop(std::fs::remove_dir_all(&self.dir));
        }
    }
}

/// One nested invocation uses its parent's counted implicit slot. Sibling invocations share the native gate.
#[derive(Debug)]
pub(in crate::sys::rt) struct Inherited {
    dir: PathBuf,
    gate: fs::Lock,
    pub(in crate::sys::rt) exclusive: bool,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the inherited CPU reservation is invalid or no longer owned",
    )
}

fn case_file(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "case")
}

fn open_owner(dir: &Path) -> io::Result<File> {
    let owner = if case_file(dir) {
        dir.to_owned()
    } else {
        dir.join("owner.lock")
    };
    File::options().read(true).write(true).open(owner)
}

/// Whether a live owner still holds the scope at `dir`.
fn owned(dir: &Path) -> bool {
    open_owner(dir).is_ok_and(fs::owned)
}

/// The live scope of the innermost action whose native process tree holds this process. So a nested subrosa whose caller
/// removed the variable still takes the counted slot of that action. A process looks once, so its CPU
/// reservation and its custody use one scope.
fn enclosing() -> io::Result<Option<PathBuf>> {
    static FOUND: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    if let Some(found) = FOUND.get() {
        return Ok(found.clone());
    }
    let found = lookup()?;
    Ok(FOUND.get_or_init(|| found).clone())
}

/// A process with no tree root opens no namespace.
fn lookup() -> io::Result<Option<PathBuf>> {
    let roots = crate::sys::process::trees().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("cannot read the process tree of subrosa: {error}"),
        )
    })?;
    if roots.is_empty() {
        return Ok(None);
    }
    let namespace = host::Namespace::open()?;
    for root in roots {
        let (path, mut name) = (namespace.dir.join(format!("tree-{root}")), Vec::new());
        match File::open(&path) {
            Ok(file) => file.take(256).read_to_end(&mut name)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let name = std::str::from_utf8(&name).unwrap_or_default();
        let dir = namespace.dir.join(name);
        if admission::scope_name(name) && owned(&dir) {
            return Ok(Some(dir));
        }
        // A name outlives its scope only after a crash. A tree gets its name before its first program starts, so no live
        // scope takes this name while this process runs. A failed removal costs the next command this lookup.
        drop(std::fs::remove_file(path));
    }
    Ok(None)
}

/// Reads one checked delegation frame: the frame that the variable names, or else that of the enclosing scope.
fn frame() -> io::Result<Option<(PathBuf, bool, String)>> {
    let dir = match std::env::var_os(VARIABLE) {
        Some(dir) => PathBuf::from(dir),
        None => match enclosing()? {
            Some(dir) => dir,
            None => return Ok(None),
        },
    };
    let namespace = host::Namespace::open()?;
    if dir.parent() != Some(&namespace.dir)
        || !dir
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(admission::scope_name)
    {
        return Err(invalid());
    }
    let mut frame = Vec::new();
    File::open(if case_file(&dir) {
        dir.clone()
    } else {
        dir.join("frame")
    })?
    .take(admission::MAX_BYTES as u64 + 1)
    .read_to_end(&mut frame)?;
    let Some(Message::Delegation(exclusive, endpoint)) = admission::read(&frame) else {
        return Err(invalid());
    };
    Ok(Some((dir, exclusive, endpoint)))
}

pub(super) fn endpoint() -> io::Result<Option<String>> {
    Ok(frame()?.map(|(_, _, endpoint)| endpoint))
}

impl Inherited {
    fn prepare() -> io::Result<Option<Self>> {
        let Some((dir, exclusive, _)) = frame()? else {
            return Ok(None);
        };
        let compact = case_file(&dir);
        let path = if compact {
            dir.with_extension("gate")
        } else {
            dir.join("implicit.lock")
        };
        let gate = fs::open_lock(&path)?;
        let inherited = Self {
            dir,
            gate: gate.into(),
            exclusive,
        };
        if !inherited.alive() {
            if compact {
                // The owner can exit between reading the frame and creating the gate.
                drop(std::fs::remove_file(path));
            }
            return Err(invalid());
        }
        Ok(Some(inherited))
    }

    pub(in crate::sys::rt) fn load() -> io::Result<Option<Arc<Self>>> {
        let Some(parent) = Self::prepare()? else {
            return Ok(None);
        };
        fs::wait_lock(&parent.gate)?;
        if !parent.alive() {
            return Err(invalid());
        }
        Ok(Some(Arc::new(parent)))
    }

    pub(in crate::sys::rt) async fn enter(runtime: &Context, client: &Client) -> io::Result<Option<Arc<Self>>> {
        let Some(parent) = runtime.blocking(usize::MAX, Self::prepare).await? else {
            return Ok(None);
        };
        let waits = Claims::new(1);
        let work = waits
            .work(
                runtime,
                move || match fs::try_lock(&parent.gate) {
                    Ok(()) => Ok(Acquisition::Ready(parent)),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        Ok(Acquisition::Wait(move |cancel: &std::sync::atomic::AtomicBool| {
                            let Self { dir, gate, exclusive } = parent;
                            Ok(Self {
                                dir,
                                gate: fs::wait_lock_until(gate, cancel)?,
                                exclusive,
                            })
                        }))
                    }
                    Err(error) => Err(error),
                },
                client.lost(),
            )
            .expect("one inherited root has one native gate wait");
        let parent = Arc::new(work.await?.into_inner());
        if !parent.alive() {
            return Err(invalid());
        }
        client.quiesce().await?;
        Ok(Some(parent))
    }

    pub(in crate::sys::rt) fn alive(&self) -> bool {
        owned(&self.dir)
    }

    pub(in crate::sys::rt) async fn lost(&self, runtime: &Context, client: &Client) {
        let dir = self.dir.clone();
        let waits = Claims::new(1);
        let wait = waits
            .take(runtime, move || open_owner(&dir).map(fs::LockFile::from), client.lost())
            .expect("one parent has one native wait");
        drop(wait.await);
    }

    /// Keeps the native gate across a final Unix exec. No further child starts occur in this root.
    pub(in crate::sys::rt) fn for_exec(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: the descriptor stays owned by this guard. Only its close-on-exec bit changes.
            #[expect(unsafe_code, reason = "retain the delegated native gate across exec")]
            unsafe {
                let fd = self.gate.as_raw_fd();
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        Ok(())
    }
}
