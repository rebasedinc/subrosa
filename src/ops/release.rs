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
    digest::{B3, Sha256},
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
pub const TARGETS: [&str; 6] = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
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
} else if cfg!(all(target_os = "linux", target_env = "musl", target_arch = "x86_64")) {
    Some(TARGETS[4])
} else if cfg!(all(target_os = "linux", target_env = "musl", target_arch = "aarch64")) {
    Some(TARGETS[5])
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
    let failed = |error| vec![placed(&installed, &error)];
    let (_lock, _) = installed.resume().map_err(failed)?;
    let legacy = installed.unknown(&running, Some(&new)).map_err(failed)?;
    let recovery = !legacy.is_empty();
    if recovery && version.is_none() {
        return Err(vec![installed.ambiguous(&legacy)]);
    }
    let current = match matches(&installed.path, &new) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if !recovery && !installed.previous.try_exists().map_err(failed)? {
                return Err(failed(error));
            }
            false
        }
        result => result.map_err(failed)?,
    };
    if recovery || !current {
        installed.place(&new, recovery).map_err(failed)?;
    }
    let previous = (!current).then_some(installed.previous);
    Ok(Updated {
        path: installed.path,
        source,
        digest,
        version: stated.to_owned(),
        revision: revision.to_owned(),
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
    let legacy = installed
        .unknown(&running, None)
        .map_err(|error| vec![placed(&installed, &error)])?;
    if !legacy.is_empty() {
        return Err(vec![installed.ambiguous(&legacy)]);
    }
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
        let recovery = beside(&self.path, "recovery");
        if recovery.try_exists()? {
            self.recover(&recovery)?;
        }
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
    fn numbered(&self) -> io::Result<Vec<PathBuf>> {
        let program = self.path.file_name().and_then(|name| name.to_str());
        let mut files = Vec::new();
        for entry in fs::read_dir(self.path.parent().unwrap_or(&self.path))? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| crate::sys::fs::temporary(name) && name.rsplitn(3, '.').nth(2) == program)
            {
                files.push(entry.path());
            }
        }
        files.sort_unstable();
        Ok(files)
    }

    /// A caller that runs the only displaced executable identifies it. Other unknown copies need an explicit choice.
    fn unknown(&self, running: &Path, incoming: Option<&[u8]>) -> io::Result<Vec<PathBuf>> {
        let files = self.numbered()?;
        let mut unknown = files
            .iter()
            .filter(|path| !crate::sys::fs::same(path, &self.path) && !crate::sys::fs::same(path, &self.previous));
        match (unknown.next(), unknown.next()) {
            (None, _) => {}
            (Some(only), None) if only == running => {
                // The old installer also gave the incoming download a numbered name.
                if let Some(bytes) = incoming
                    && matches(only, bytes)?
                {
                    return Ok(files);
                }
                self.backup(only)?;
            }
            _ => return Ok(files),
        }
        Ok(Vec::new())
    }

    fn ambiguous(&self, files: &[PathBuf]) -> Diagnostic {
        let mut message = Diagnostic::error(
            "SR5074",
            "the old installer did not record which executable it replaced",
        );
        for path in [&self.path, &self.previous].into_iter().chain(files) {
            let identity = fingerprint(path).map_or_else(|error| error.to_string(), |digest| digest.to_string());
            message = message.note(format!("`{}` {identity}", path.display()));
        }
        message.help("run a trusted sr in this directory with `self update VERSION` to install that signed release")
    }

    /// A complete, synced candidate acquires the pending name. Recovery ignores an incomplete staging file.
    fn place(&self, bytes: &[u8], recovery: bool) -> io::Result<()> {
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
        let pending = beside(&self.path, if recovery { "recovery" } else { "pending" });
        crate::sys::fs::rename_unheld(&staged, &pending)?;
        if recovery {
            self.recover(&pending)
        } else {
            self.activate(&pending)
        }
    }

    /// The verified recovery file commits the choice before any old name moves. A retry keeps each copy once.
    fn recover(&self, selected: &Path) -> io::Result<()> {
        self.order()?;
        let active = match fingerprint(&self.path) {
            Ok(digest) => Some(digest),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let current = active == Some(fingerprint(selected)?);
        for file in self.numbered()? {
            preserve(&file)?;
        }
        if self.previous.try_exists()? {
            if active.is_some() && !current {
                preserve(&self.previous)?;
            }
        } else if active.is_none() || current {
            self.backup(selected)?;
        }
        self.order()?;
        if current {
            fs::remove_file(selected)?;
            return self.order();
        }
        let pending = beside(&self.path, "pending");
        crate::sys::fs::rename_unheld(selected, &pending)?;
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
        self.order()?;
        if self.path.try_exists()? {
            #[cfg(unix)]
            self.backup(&self.path)?;
            #[cfg(windows)]
            crate::sys::fs::rename_unheld(&self.path, &self.previous)?;
            self.order()?;
        }
        crate::sys::fs::rename_unheld(pending, &self.path)?;
        self.order()
    }

    fn order(&self) -> io::Result<()> {
        let dir = self
            .path
            .parent()
            .expect("an installed executable has a parent")
            .to_owned();
        crate::sys::fs::order(&[], std::slice::from_ref(&dir), &dir)
    }
}

/// Keeps the original name and bytes beside the installation without replacing an earlier recovery copy.
fn preserve(path: &Path) -> io::Result<()> {
    for index in 0..=u32::MAX {
        let saved = path.with_added_extension(format!("legacy-{index}"));
        match fs::symlink_metadata(&saved) {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return crate::sys::fs::rename_unheld(path, &saved);
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("no legacy backup name is available"))
}

/// Reads a bounded regular file without following a link or waiting for a pipe.
fn fingerprint(path: &Path) -> io::Result<B3> {
    let (file, metadata) = executable(path)?;
    if metadata.len() <= ARCHIVE {
        let mut input = file.take(ARCHIVE + 1);
        let digest = B3::read(&mut input)?;
        if input.limit() != 0 {
            return Ok(digest);
        }
    }
    Err(io::Error::other("the candidate exceeds the release size limit"))
}

/// Opens the executable through the same handle that supplies its type and length.
fn executable(path: &Path) -> io::Result<(fs::File, fs::Metadata)> {
    crate::sys::fs::open_regular(path)?.ok_or_else(|| io::Error::other("the candidate is not a regular file"))
}

/// A different length rules out a match before either executable needs a digest.
fn matches(path: &Path, candidate: &[u8]) -> io::Result<bool> {
    let (file, metadata) = executable(path)?;
    let len = candidate.len() as u64;
    Ok(metadata.len() == len && B3::read(&mut file.take(len + 1))? == B3::of(candidate))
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
