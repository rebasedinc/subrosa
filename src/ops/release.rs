//! Verified native releases. Update authenticates the checksum of the host archive before extraction. The archive is
//! a zip on Windows and a gzip tar elsewhere. Its entry `RELEASE` states its version and its revision.
//! The installation directory retains the previous executable for rollback.

mod receipt;

pub use receipt::verified;

use std::{
    fs,
    io::{self, Read, Write},
    ops::ControlFlow,
    path::{Path, PathBuf},
};

use super::query::{Request, machine_of};
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    format::{
        gzip,
        semver::Version,
        tar::{self, Event, Kind},
        zip,
    },
    project::config,
    source::{
        Location,
        archive::{Body, Failed, Source},
    },
    sys::{fs::At, net::client::Net, rt},
};

/// The target of each release.
pub const TARGETS: [&str; 4] = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
];

/// The target of the release that this host runs. `None` on a host that has no release.
pub const HOST: Option<&str> = if cfg!(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64")) {
    Some(TARGETS[0])
} else if cfg!(all(target_os = "linux", target_env = "gnu", target_arch = "aarch64")) {
    Some(TARGETS[1])
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some(TARGETS[2])
} else if cfg!(all(windows, target_env = "msvc", target_arch = "x86_64")) {
    Some(TARGETS[3])
} else {
    None
};

/// The most bytes of an archive and of its executable.
const ARCHIVE: u64 = 256 << 20;

/// The maximum size of an armored OpenSSH signature.
const SIGNATURE: u64 = 4 << 10;

/// Whether the release for `target` is for Windows, which takes a zip archive and an `.exe`.
#[must_use]
pub fn windows(target: &str) -> bool {
    target.contains("-windows-")
}

/// The name of the archive of the release for `target`: a zip on Windows, and a gzip tar elsewhere.
#[must_use]
pub fn archive(target: &str) -> String {
    let format = if windows(target) { "zip" } else { "tar.gz" };
    format!("{}-{target}.{format}", crate::NAME)
}

/// The name of the program in the release for `target`: `sr`, or `sr.exe` on Windows.
#[must_use]
pub fn program(target: &str) -> String {
    let suffix = if windows(target) { ".exe" } else { "" };
    format!("{}{suffix}", crate::PROGRAM)
}

/// The name of the entry of an archive that states its release.
pub const STATED: &str = "RELEASE";

/// The text of the entry `RELEASE` of an archive of `version` built from `revision`: both on one line.
#[must_use]
pub fn stated(version: &str, revision: &str) -> String {
    format!("{version} {revision}\n")
}

/// The version and the revision that the entry `RELEASE` with `text` states. `None` for a text of another form.
fn release(text: &[u8]) -> Option<(&str, &str)> {
    let (version, revision) = std::str::from_utf8(text).ok()?.strip_suffix('\n')?.split_once(' ')?;
    (Version::parse(version).is_ok() && crate::vcs::Revision::of_hex(revision).is_some()).then_some((version, revision))
}

/// The path of the entry `name` in the archive of the release for `target`.
#[must_use]
fn entry(target: &str, name: &str) -> String {
    format!("{}-{target}/{name}", crate::NAME)
}

/// The line of the `.sha256` file of the archive `name` with `digest`, in the form that `sha256sum -c` reads.
#[must_use]
pub fn checksum(name: &str, digest: &Sha256) -> String {
    format!("{}  {name}\n", digest.hex().digits(64))
}

/// What an update did.
#[derive(Debug)]
pub struct Updated {
    /// The `sr` that the update replaced, or found current.
    pub path: PathBuf,
    /// The archive of the release.
    pub source: String,
    /// The SHA-256 of the archive.
    pub digest: Sha256,
    /// The version that the archive states.
    pub version: String,
    /// The Git revision that the archive states.
    pub revision: String,
    /// Where the replaced version is now, or `None` when `sr` held the release already.
    pub previous: Option<PathBuf>,
}

/// The `sr` and the `sr-previous` of the directory of the running `sr`.
#[derive(Debug)]
pub struct Installed {
    /// `sr`.
    pub path: PathBuf,
    /// `sr-previous`.
    pub previous: PathBuf,
}

/// Installs the release of this host from the machine key `releases` of `request` in place of the running `sr`: the
/// release of `version`, or the latest one. A URL names the releases of a GitHub repository, and a directory holds
/// the files of one release.
///
/// # Errors
///
/// SR7017 when this host has no release or `releases` names none, SR7001 to SR7007 for a request that fails, SR7016
/// for a version of another form, and for an archive that does not match its signed SHA-256, does not unpack, or
/// states another version, and SR5074 when `sr` cannot go in place.
pub async fn update(
    runtime: &rt::Context,
    request: &Request<'_>,
    version: Option<&str>,
) -> Result<Updated, Vec<Diagnostic>> {
    if let Some(version) = version.filter(|version| Version::parse(version).is_err()) {
        return Err(vec![refused(
            format!("`{version}` is not the version of a release"),
            "give a version such as `0.1.0`, or no version for the latest release",
        )]);
    }
    let machine = machine_of(runtime, request).await?;
    let releases = config::setting(&machine.settings, "releases")
        .map(|setting| setting.value.as_str())
        .filter(|value| !value.is_empty());
    let (Some(target), Some(releases)) = (HOST, releases) else {
        let message = match HOST {
            None => "this host has no release of subrosa, so `sr self update` has nothing to install",
            Some(_) => "the machine key `releases` names no releases, so `sr self update` has nothing to install",
        };
        let error = Diagnostic::error("SR7017", message)
            .help("build `sr` from its source, or set `releases` to the URL or the directory of the releases");
        return Err(vec![error]);
    };
    let (installed, running) = installed().map_err(|error| vec![error])?;
    let base = match (Location::parse(releases), version) {
        (Location::Url(url), Some(version)) => Location::Url(format!("{url}/download/{}-v{version}", crate::NAME)),
        (Location::Url(url), None) => Location::Url(format!("{url}/latest/download")),
        (dir, _) => dir,
    };
    let (net, name) = (Net::new(machine.net), archive(target));
    let (signature, shown) = fetch(runtime, &net, &base, &format!("{name}.sha256.sig"), SIGNATURE).await?;
    let (bytes, source) = fetch(runtime, &net, &base, &name, ARCHIVE).await?;
    let digest = Sha256::of(&bytes);
    if !receipt::verified(&signature, &checksum(&name, &digest)) {
        let message = format!("`{shown}` does not authenticate `{name}` with {digest}");
        return Err(vec![refused(message, "the installed release is intact")]);
    }
    let replaced_nothing = |message: String| vec![refused(message, "subrosa replaced nothing")];
    let [new, stated] =
        unpacked(&bytes, target).map_err(|rule| replaced_nothing(format!("`{source}` does not unpack: {rule}")))?;
    drop(bytes);
    let Some((stated, revision)) = release(&stated) else {
        let message = format!("`{source}` does not state its version and its revision");
        return Err(replaced_nothing(message));
    };
    if let Some(version) = version.filter(|version| *version != stated) {
        let message = format!("`{source}` holds version {stated}, not version {version}");
        return Err(replaced_nothing(message));
    }
    let (version, revision) = (stated.to_owned(), revision.to_owned());
    let (_lock, _) = installed.resume().map_err(|error| vec![placed(&installed, &error)])?;
    let previous = (|| {
        match matches(&installed.path, &new) {
            Ok(true) => {
                installed.recover_previous(&running)?;
                return Ok(None);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // An old fallback could move the active name before installing the verified candidate.
                if matches(&running, &new)? {
                    return Err(io::Error::other(
                        "run the displaced executable to recover the missing installation",
                    ));
                }
                installed.recover_previous(&running)?;
                if !installed.previous.try_exists()? {
                    return Err(error);
                }
            }
            result => {
                result.at(&installed.path)?;
            }
        }
        installed.place(&new)?;
        Ok(Some(installed.previous.clone()))
    })()
    .map_err(|error| vec![placed(&installed, &error)])?;
    Ok(Updated {
        path: installed.path,
        source,
        digest,
        version,
        revision,
        previous,
    })
}

/// Swaps `sr` and `sr-previous` in the directory of the running `sr`, which can be either of them.
///
/// # Errors
///
/// SR5075 when the directory holds no `sr-previous`, and SR5074 when a rename fails.
pub fn rollback() -> Result<Installed, Vec<Diagnostic>> {
    let (installed, running) = installed().map_err(|error| vec![error])?;
    let (_lock, rolled) = installed.resume().map_err(|error| vec![placed(&installed, &error)])?;
    if rolled {
        return Ok(installed);
    }
    installed
        .recover_previous(&running)
        .map_err(|error| vec![placed(&installed, &error)])?;
    if !installed
        .previous
        .try_exists()
        .map_err(|error| vec![placed(&installed, &error)])?
    {
        let dir = installed.previous.parent().unwrap_or_else(|| Path::new("."));
        let error = Diagnostic::error(
            "SR5075",
            format!("`{}` holds no previous version of `sr`", dir.display()),
        )
        .help("`sr self update` keeps the version that it replaces as `sr-previous`");
        return Err(vec![error]);
    }
    let pending = beside(&installed.path, "rollback");
    crate::sys::fs::rename_unheld(&installed.previous, &pending)
        .and_then(|()| installed.activate(&pending))
        .map_err(|error| vec![placed(&installed, &error)])?;
    Ok(installed)
}

/// The `sr` and the `sr-previous` of the directory of the running program. SR5074 when the host does not give its path.
fn installed() -> Result<(Installed, PathBuf), Diagnostic> {
    let running = std::env::current_exe().and_then(|path| crate::sys::fs::real(&path));
    let running =
        running.map_err(|error| Diagnostic::error("SR5074", format!("subrosa cannot find its own path: {error}")))?;
    let dir = running.parent().unwrap_or_else(|| Path::new("."));
    let (name, suffix) = (crate::PROGRAM, std::env::consts::EXE_SUFFIX);
    let installed = Installed {
        path: dir.join(format!("{name}{suffix}")),
        previous: dir.join(format!("{name}-previous{suffix}")),
    };
    Ok((installed, running))
}

/// The bytes of the file `name` of `base`, at most `bound`, and how a diagnostic names it.
async fn fetch(
    runtime: &rt::Context,
    net: &Net,
    base: &Location,
    name: &str,
    bound: u64,
) -> Result<(Vec<u8>, String), Vec<Diagnostic>> {
    let (source, shown) = match base {
        Location::Url(base) => (Source::Url(format!("{base}/{name}")), format!("{base}/{name}")),
        Location::Dir(dir) => (Source::File(dir.join(name)), dir.join(name).display().to_string()),
    };
    let failed = |failed: Failed| {
        let cause = failed.diagnostic(&shown, |why| {
            Diagnostic::error("SR7016", format!("cannot read `{shown}`: {why}"))
        });
        vec![cause.note("subrosa replaced nothing")]
    };
    let mut body = Body::open(net, &source, None).await.map_err(failed)?;
    let mut bytes = Vec::new();
    while let Some(part) = body.next(runtime).await.map_err(failed)? {
        if part.len() as u64 > bound - bytes.len() as u64 {
            let message = format!("`{shown}` holds more than {bound} bytes, the bound of a release");
            return Err(vec![refused(message, "subrosa replaced nothing")]);
        }
        bytes.extend_from_slice(&part);
    }
    Ok((bytes, shown))
}

/// The bytes of the program and of the entry `RELEASE` of the release for `target` in its archive `bytes`, or the
/// rule that the archive breaks.
fn unpacked(bytes: &[u8], target: &str) -> Result<[Vec<u8>; 2], &'static str> {
    let wanted = [entry(target, &program(target)), entry(target, STATED)];
    if windows(target) {
        let file = |path: &str| zip::file(bytes, path, ARCHIVE).map_err(|error| error.rule);
        return Ok([file(&wanted[0])?, file(&wanted[1])?]);
    }
    let (mut inflate, mut entries) = (gzip::Reader::default(), tar::Reader::default());
    let (mut found, mut current, mut broken) = ([None::<Vec<u8>>, None], None, None);
    let read = inflate.read(bytes, &mut |inflated| {
        let read = entries.read(inflated, &mut |event| match event {
            Event::Entry(entry) => {
                current = wanted.iter().position(|path| entry.path == path.as_bytes());
                if let Some(index) = current {
                    if found[index].is_some() || entry.kind != Kind::File {
                        broken = Some("the archive holds a file of the release twice, or not as a file");
                    }
                    found[index] = Some(Vec::new());
                }
            }
            Event::Data(data) => {
                if let Some(body) = current.and_then(|index| found[index].as_mut()) {
                    if (body.len() + data.len()) as u64 > ARCHIVE {
                        broken = Some("a file of the release holds more bytes than its bound");
                    } else {
                        body.extend_from_slice(data);
                    }
                }
            }
            Event::End => {}
        });
        match (read, broken) {
            (Err(error), _) => {
                broken = Some(error.rule);
                ControlFlow::Break(())
            }
            (Ok(()), Some(_)) => ControlFlow::Break(()),
            (Ok(()), None) => ControlFlow::Continue(()),
        }
    });
    if let Some(rule) = broken {
        return Err(rule);
    }
    read.and_then(|()| inflate.finish()).map_err(|error| error.rule)?;
    entries.finish().map_err(|error| error.rule)?;
    match found {
        [Some(program), Some(stated)] => Ok([program, stated]),
        [None, _] => Err("the archive holds no program"),
        [_, None] => Err("the archive does not state its release"),
    }
}

impl Installed {
    /// Finishes a verified pending installation under the same lock as a new update or rollback.
    fn resume(&self) -> io::Result<(crate::sys::fs::Lock, bool)> {
        let lock = crate::sys::fs::lock_file(&beside(&self.path, "install.lock"))?;
        let pending = beside(&self.path, "pending");
        if pending.try_exists()? {
            self.activate(&pending)?;
        }
        let rollback = beside(&self.path, "rollback");
        let rolled = rollback.try_exists()?;
        if rolled {
            self.activate(&rollback)?;
        }
        Ok((lock, rolled))
    }

    /// Old installers used the same numbered names for incomplete downloads and displaced executables.
    fn recover_previous(&self, running: &Path) -> io::Result<()> {
        let program = self.path.file_name().and_then(|name| name.to_str());
        let numbered = |path: &Path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| crate::sys::fs::temporary(name) && name.rsplitn(3, '.').nth(2) == program)
        };
        if numbered(running) {
            return self.backup(running);
        }
        if running == self.previous {
            return Ok(());
        }
        for entry in fs::read_dir(self.path.parent().unwrap_or(&self.path))? {
            let entry = entry?;
            let path = entry.path();
            if numbered(&path)
                && entry.file_type()?.is_file()
                && !crate::sys::fs::same(&path, &self.path)
                && !crate::sys::fs::same(&path, &self.previous)
            {
                return Err(io::Error::other(format!(
                    "the old installer left `{}` without a transaction record. Run the known previous executable with `self rollback`",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    /// A complete, synced candidate acquires the pending name. Recovery ignores an incomplete staging file.
    fn place(&self, bytes: &[u8]) -> io::Result<()> {
        let staged = beside(&self.path, "staging");
        match fs::remove_file(&staged) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            removed => removed.at(&staged)?,
        }
        let mut options = fs::File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o755);
        let mut file = options.open(&staged).at(&staged)?;
        file.write_all(bytes).and_then(|()| file.sync_all()).at(&staged)?;
        drop(file);
        let pending = beside(&self.path, "pending");
        crate::sys::fs::rename_unheld(&staged, &pending)?;
        self.activate(&pending)
    }

    /// Publishes a second name for the executable. A filesystem without hard links gets a synced copy.
    fn backup(&self, source: &Path) -> io::Result<()> {
        if crate::sys::fs::same(source, &self.previous) {
            return Ok(());
        }
        let backup = beside(&self.path, "backup");
        if backup.try_exists()? {
            fs::remove_file(&backup).at(&backup)?;
        }
        if fs::hard_link(source, &backup).is_err() {
            fs::copy(source, &backup).at(&backup)?;
            fs::File::options().write(true).open(&backup)?.sync_all().at(&backup)?;
        }
        crate::sys::fs::rename_unheld(&backup, &self.previous)
    }

    /// The pending name commits the operation. The backup reaches disk before activation.
    fn activate(&self, pending: &Path) -> io::Result<()> {
        let dir = self
            .path
            .parent()
            .expect("an installed executable has a parent")
            .to_path_buf();
        let ordered = || crate::sys::fs::order(&[], std::slice::from_ref(&dir), &dir);
        ordered()?;
        if self.path.try_exists()? {
            #[cfg(unix)]
            self.backup(&self.path)?;
            #[cfg(windows)]
            crate::sys::fs::rename_unheld(&self.path, &self.previous)?;
            ordered()?;
        }
        crate::sys::fs::rename_unheld(pending, &self.path)?;
        ordered()
    }
}

/// Compares the file at this path with the verified release using one buffer.
fn matches(path: &Path, candidate: &[u8]) -> io::Result<bool> {
    let mut file = fs::File::open(path)?;
    if file.metadata()?.len() != candidate.len() as u64 {
        return Ok(false);
    }
    let mut buffer = [0; 8192];
    for bytes in candidate.chunks(buffer.len()) {
        let block = &mut buffer[..bytes.len()];
        file.read_exact(block)?;
        if block != bytes {
            return Ok(false);
        }
    }
    Ok(file.read(&mut buffer[..1])? == 0)
}

/// A path beside `path` that the step `step` of an update or a rollback takes for a moment.
fn beside(path: &Path, step: &str) -> PathBuf {
    path.with_file_name(format!(".{}-{step}", crate::PROGRAM))
}

/// SR7016: the archive of a release, or its signed receipt, failed verification.
fn refused(message: String, note: &str) -> Diagnostic {
    Diagnostic::error("SR7016", message).note(note.to_owned())
}

/// SR5074: a file effect of the update or the rollback of `installed` failed.
fn placed(installed: &Installed, error: &io::Error) -> Diagnostic {
    let dir = installed.path.parent().unwrap_or_else(|| Path::new("."));
    Diagnostic::error("SR5074", format!("cannot update `sr` in `{}`: {error}", dir.display()))
        .help("give your user write access to the directory, and stop each process of `sr-previous`")
}
