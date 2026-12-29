//! The directory of a test fixture or a lab measure.

use std::{
    ffi::OsStr,
    fmt, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    ops::Deref,
    path::{Path, PathBuf},
};

/// The test runner starts in the package directory. A prebuilt xtask also uses the checkout in which it runs.
pub(crate) fn root() -> &'static Path {
    static ROOT: std::sync::LazyLock<PathBuf> =
        std::sync::LazyLock::new(|| std::env::current_dir().expect("the runner starts in a package directory"));
    &ROOT
}

thread_local! {
    /// The admission root of the test of this thread, when the test has a machine of its own ([`admission`]).
    static OWN: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// The variable and the admission root of the test, for each `sr` that it starts. The tests of a checkout share one
/// root, so one bounded admission, and no command of another worktree or of the user waits for them. That root is beside
/// the admission namespace of this process. So the trace of `sr test` leaves it out: it decides when a command starts,
/// and not what a test gives. A test that needs two CPU slots at one time, or that stops or holds the service, has the
/// name `own_machine_*`, and a root of its own in its first fixture.
pub(crate) fn admission() -> io::Result<(&'static str, PathBuf)> {
    let root = match OWN.with_borrow(Clone::clone) {
        Some(root) => root,
        None => subrosa::sys::rt::process_namespace()?.with_file_name(format!("{:08x}", hash(root()))),
    };
    Ok(("SUBROSA_ADMISSION", root))
}

/// Ends each `sr` below `within` that holds a root of the admission root `root`: after one second, a command that still
/// runs is killed, and its worker ends with it. Then it waits for the lock of each such root ([`ended`]), so a flush of
/// the fixture waits for none. A killed `sr` gives up its groups, which its guardian kills.
fn end(root: &Path, within: &Path) {
    // Another test can own the directory of a record. A lookup of it would be an input of this test.
    let within = [Some(within.to_path_buf()), fs::canonicalize(within).ok()];
    let mut killed = Vec::new();
    for namespace in fs::read_dir(root).into_iter().flatten().flatten() {
        for entry in fs::read_dir(namespace.path()).into_iter().flatten().flatten() {
            let name = entry.file_name().into_string().unwrap_or_default();
            let Some(row) = name.strip_prefix("root-").and_then(|row| row.strip_suffix(".holder")) else {
                continue;
            };
            let lock = namespace.path().join(format!("root-{row}.lock"));
            if !fs::File::open(&lock).is_ok_and(|lock| matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock))) {
                continue;
            }
            let record = fs::read(entry.path()).unwrap_or_default();
            let Some((process, _, dir)) = subrosa::format::admission::holder_read(&record) else {
                continue;
            };
            if process != std::process::id()
                && within.iter().flatten().any(|within| dir.starts_with(within))
                && ended(&lock, WORKER).is_err()
            {
                if !reused(process, &entry.path()) {
                    kill(process);
                }
                killed.push(lock);
            }
        }
    }
    // A drop does not panic, so a failed test keeps its own message.
    for lock in killed {
        if let Err(error) = ended(&lock, TEARDOWN) {
            eprintln!("a killed `sr` does not end: {error}");
        }
    }
}

/// Whether the command `process` of `record` ended, and its number names a process that started after the record. A
/// worker can outlive its command, and Windows gives the number of an ended process to a new one at once.
fn reused(process: u32, record: &Path) -> bool {
    let newer = "(Get-Process -Id $env:SR_PROCESS).StartTime -gt (Get-Item $env:SR_RECORD).LastWriteTime";
    cfg!(windows)
        && (std::process::Command::new("powershell").args(["-NoProfile", "-Command", newer]))
            .env("SR_PROCESS", process.to_string())
            .env("SR_RECORD", record)
            .output()
            .is_ok_and(|asked| asked.stdout.starts_with(b"True"))
}

/// Each machine admission service of this user, by its process ID and its root: the last argument of its command line,
/// after its role. The service of the root of the user has no root argument, so its root is empty.
pub(crate) fn admission_services() -> io::Result<Vec<(u32, PathBuf)>> {
    #[cfg(unix)]
    let (listed, role) = {
        let listed = std::process::Command::new("ps")
            .args(["xww", "-o", "pid=,args="])
            .output()?;
        (listed, " --sr-admission-serve")
    };
    #[cfg(windows)]
    let (listed, role) = {
        // Any image: the service runs the copy of its build, `sr-<digest>.exe`. Its command line ends with its role
        // and its root, and the command line of this query does not.
        let query = "Get-CimInstance Win32_Process -Filter \"CommandLine LIKE '%--sr-admission-start%'\" | \
                     ForEach-Object { \"$($_.ProcessId) $($_.CommandLine)\" }";
        let listed = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", query])
            .output()?;
        (listed, " \"--sr-admission-start\"")
    };
    let services = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| {
            let (process, root) = line.split_once(role)?;
            let process = process.split_whitespace().next()?.parse().ok()?;
            Some((process, PathBuf::from(root.trim().trim_matches('"'))))
        })
        .collect();
    Ok(services)
}

/// Kills each admission service whose root is inside `scope`, as a kept trial of the lab leaves one, and waits for each
/// namespace of its root ([`ended`]). A service exits only at its next client, and Windows removes no root whose
/// service runs.
pub(crate) fn end_services(scope: &Path) -> io::Result<()> {
    for (process, root) in admission_services()? {
        if !root.starts_with(scope) {
            continue;
        }
        kill(process);
        for namespace in fs::read_dir(&root).into_iter().flatten().flatten() {
            ended(&namespace.path().join("service.lock"), TEARDOWN)?;
        }
    }
    #[cfg(windows)]
    wait_for_custody(scope)?;
    Ok(())
}

/// Waits for custody helpers of this fixture to release their mapped executable. Each helper exits after its clients end.
#[cfg(windows)]
fn wait_for_custody(scope: &Path) -> io::Result<()> {
    // The role takes the endpoint and the chosen root. A helper for the user's default root has no root argument.
    let wait = r#"
$ErrorActionPreference = 'Stop'
$scope = [IO.Path]::GetFullPath($env:SR_FIXTURE_SCOPE).TrimEnd('\') + '\'
$owners = Get-CimInstance Win32_Process -Filter "Name LIKE 'sr-%.exe'" | ForEach-Object {
    if ($_.CommandLine -match ' "--sr-custody-start" "[^"]+" "([^"]+)"$') {
        $root = [IO.Path]::GetFullPath($Matches[1]).TrimEnd('\') + '\'
        if ($root.StartsWith($scope, [StringComparison]::OrdinalIgnoreCase)) {
            Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue
        }
    }
}
# `Wait-Process` fails when a process ends during its call.
foreach ($owner in $owners) {
    if (-not $owner.WaitForExit(1000 * $env:SR_FIXTURE_TIMEOUT)) { throw "the custody helper $($owner.Id) still runs" }
}
"#;
    let result = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", wait])
        .env("SR_FIXTURE_SCOPE", scope)
        .env("SR_FIXTURE_TIMEOUT", TEARDOWN.as_secs().to_string())
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&result.stderr).into_owned()));
    }
    Ok(())
}

/// Kills `process`. The result counts for nothing: a process that ended in the meantime needs no kill.
fn kill(process: u32) {
    let process = process.to_string();
    #[cfg(unix)]
    let killed = std::process::Command::new("kill").args(["-KILL", &process]).output();
    #[cfg(windows)]
    let killed = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &process])
        .output();
    drop(killed);
}

/// The longest wait of a teardown for the background work of a fixture: a sweep, or the flushes that the one flush
/// worker of the machine queues for each test that runs at that time.
const TEARDOWN: std::time::Duration = std::time::Duration::from_secs(60);

/// Waits up to [`TEARDOWN`] for active flush marks to disappear. Teardown can remove abandoned marks itself.
pub(crate) fn wait_for_flushes(store: &Path, all: bool) -> io::Result<()> {
    let dir = store.join("tmp");
    let entries = || match fs::read_dir(&dir) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) if !all && error.kind() == io::ErrorKind::NotADirectory => Ok(None),
        Err(error) => Err(error),
    };
    // Windows can deny a metadata read on a mark during deletion. Its name remains visible in the parent.
    let listed = |name: &OsStr| -> io::Result<bool> {
        for entry in entries()?.into_iter().flatten() {
            if entry?.file_name() == name {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let deadline = std::time::Instant::now() + TEARDOWN;
    for entry in entries()?.into_iter().flatten() {
        let entry = entry?;
        let mark = entry.path();
        if !all
            && !fs::File::open(mark.join("operation.lock"))
                .is_ok_and(|lock| matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)))
        {
            continue;
        }
        let name = entry.file_name();
        while listed(&name)? {
            if std::time::Instant::now() >= deadline {
                // A held lock is a flush that still runs. A free one is a mark that a failed flush left.
                let held = fs::File::open(mark.join("operation.lock"))
                    .is_ok_and(|lock| matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
                let state = if held {
                    "a flush holds it"
                } else {
                    "no process holds it"
                };
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{}: {state}", mark.display()),
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    Ok(())
}

/// The longest life of the worker of a command after that command.
const WORKER: std::time::Duration = std::time::Duration::from_secs(1);

/// Waits until no process holds the lock file `lock`, at most `limit`.
fn ended(lock: &Path, limit: std::time::Duration) -> io::Result<()> {
    let Ok(file) = fs::File::open(lock) else {
        return Ok(());
    };
    let start = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < limit => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(io::Error::other(format!("a process holds `{}`", lock.display())));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// The 32 low bits of the hash of `value`: a short name for a path.
fn hash(value: &(impl Hash + ?Sized)) -> u64 {
    let mut hash = DefaultHasher::new();
    value.hash(&mut hash);
    hash.finish() & u64::from(u32::MAX)
}

/// Removes a fixture whose commands ended. Some tools leave read-only directories.
fn clear(path: &Path) -> io::Result<()> {
    let removed = subrosa::sys::fs::remove_protected(path);
    #[cfg(unix)]
    if removed
        .as_ref()
        .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        // The holder alone owns this tree. Visit its directories once. A symlink and a hard-linked file keep their mode.
        let mut pending = vec![path.to_owned()];
        while let Some(dir) = pending.pop() {
            let metadata = fs::symlink_metadata(&dir)?;
            if !metadata.is_dir() {
                continue;
            }
            let mode = metadata.permissions().mode();
            if mode & 0o200 == 0 {
                let opened = fs::File::open(&dir)?;
                let found = opened.metadata()?;
                if (found.dev(), found.ino()) != (metadata.dev(), metadata.ino()) {
                    return Err(io::Error::other("the directory of the fixture changed during cleanup"));
                }
                opened.set_permissions(fs::Permissions::from_mode(mode | 0o200))?;
            }
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    pending.push(entry.path());
                }
            }
        }
        return subrosa::sys::fs::remove_protected(path);
    }
    removed
}

/// A leased fixture directory. A failed operation keeps its files.
pub(crate) struct Scratch {
    path: PathBuf,
    scope: PathBuf,
    _lease: subrosa::sys::fs::Lock,
    pub(crate) keep: bool,
}

impl Scratch {
    /// Waits for the sweep and the flushes of each store directly below the fixture or its scope. A flush process can
    /// outlive the `sr` that started it. On Windows it lets its lock go before it removes its mark, so the wait lasts
    /// until the mark is gone, at most [`TEARDOWN`]. A mark with no holder is one that a failure left.
    fn flushed(&self) {
        let dirs = [&self.path, &self.scope].map(|dir| fs::read_dir(dir).into_iter().flatten().flatten());
        for entry in dirs.into_iter().flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            ended(&entry.path().join("gc-v2/run.lock"), TEARDOWN).expect("cannot wait for a fixture sweep");
            wait_for_flushes(&entry.path(), false).expect("cannot wait for a fixture flush");
        }
    }

    /// Clears the first free slot for this checkout, test, and fixture name.
    pub(crate) fn new(name: &str) -> io::Result<Self> {
        let (_, root) = admission()?;
        let thread = std::thread::current();
        let name = format!("{}-{}-{name}", env!("CARGO_CRATE_NAME"), thread.name().unwrap_or("lab"));
        // Short names leave room for Unix socket paths inside a fixture.
        #[cfg(target_os = "macos")]
        let temporary = subrosa::sys::rt::short_temporary()
            .map_err(|(_, error)| error)?
            .unwrap_or_else(std::env::temp_dir);
        #[cfg(not(target_os = "macos"))]
        let temporary = std::env::temp_dir();
        let base = temporary
            .join("sr-tests")
            .join(format!("{:08x}", hash(self::root())))
            .join(format!("{:08x}", hash(&name)));
        fs::create_dir_all(&base)?;
        fs::write(base.join("name"), &name)?;
        for slot in 0u64.. {
            let scope = base.join(slot.to_string());
            let lease = match subrosa::sys::fs::lock_file(&scope.with_extension("lock")) {
                Ok(lease) => lease,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => return Err(error),
            };
            // A run of this test that a stop ended left the commands of its fixture. A kept trial of the lab left the
            // admission service of its own root.
            let own = scope.join("m");
            if scope.try_exists()? {
                for root in [&root, &own] {
                    end(root, &scope);
                }
                end_services(&scope)?;
            }
            match clear(&scope) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let path = scope.join("r");
            fs::create_dir_all(&path)?;
            if thread.name().is_some_and(|name| name.contains("::own_machine_")) {
                OWN.with_borrow_mut(|root| {
                    root.get_or_insert(own);
                });
            }
            return Ok(Self {
                path,
                scope,
                _lease: lease,
                keep: false,
            });
        }
        Err(io::Error::other("no free scratch slot"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Each command of the fixture ends first, because a flush of its store waits for it.
        if let Ok((_, root)) = admission() {
            end(&root, &self.path);
        }
        if self.keep || std::thread::panicking() {
            eprintln!("kept fixture: {}", self.scope.display());
        } else {
            self.flushed();
            let own = self.scope.join("m");
            if own.exists() {
                end_services(&own).expect("cannot end the admission service of a fixture");
            }
            OWN.with_borrow_mut(|root| root.take_if(|root| *root == own));
            if let Err(error) = clear(&self.scope) {
                assert_eq!(
                    error.kind(),
                    io::ErrorKind::NotFound,
                    "{}: {error}",
                    self.scope.display()
                );
            }
        }
    }
}

impl Deref for Scratch {
    type Target = PathBuf;

    fn deref(&self) -> &PathBuf {
        &self.path
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<OsStr> for Scratch {
    fn as_ref(&self) -> &OsStr {
        self.path.as_os_str()
    }
}

impl fmt::Debug for Scratch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.path.fmt(formatter)
    }
}
