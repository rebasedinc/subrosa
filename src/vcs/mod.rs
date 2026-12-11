//! The VCS seam (overview §14): the acquisition of git sources, and the comparison of the worktree of the
//! user with a base commit. Three operations acquire: [`resolve`] a reference to a revision, [`fetch`] a
//! revision into the cache of its origin, and stream the entries of a [`tree`]. [`compare`] reads the worktree. Its
//! one implementation is system git (`git.rs`, `worktree.rs`), through `sys::process`. Git types, commands, ref names,
//! and output formats stay inside this module. Callers hold caches as directories and revisions as [`Revision`] values.
//! [`GitDir`] and [`Tracked`] give the Cargo files that the index of the checkout holds.
//!
//! Each git process takes the same overrides. Disables hooks, fsmonitor, automatic maintenance, and submodules.
//! Uses protocol v2. The configuration of the user stays, for its credential helpers, its proxies, and its ssh. An
//! acquisition runs in a sr-owned cache, where only `https` and `ssh` run, and `file` for a path that the user wrote.
//! A comparison runs in the repository of the user, with no optional lock and no transport.

use std::{
    ffi::{OsStr, OsString},
    fmt,
    path::{Path, PathBuf},
};

use crate::{
    diagnostic::Diagnostic,
    digest::{self, Hex},
    sys::{fs, net::client::Url, rt},
};

mod git;
mod github;
pub mod modules;
mod worktree;

pub use git::{Batch, Entry, Fed, Kind, Listed, Outcome, listing};
pub use git::{Failed, Submodule, Tree, expand, fetch, resolve, tree};
pub(crate) use worktree::case_files;
pub use worktree::{Base, Change, Comparison, GitDir, Head, Tally, Tracked, Unavailable, compare, overlay};

/// The oldest git that subrosa runs: SHA-256 repositories came in 2.29.0, and 2.30.6 runs each command of `vcs`.
const MINIMUM: (u32, u32, u32) = (2, 30, 0);

/// The object format of a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Format {
    /// SHA-1, 40 hex digits.
    Sha1,
    /// SHA-256, 64 hex digits.
    Sha256,
}

impl Format {
    /// The name that git and the lock give the format.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
        }
    }

    /// The hex digits of a revision of the format.
    const fn digits(self) -> usize {
        match self {
            Self::Sha1 => 40,
            Self::Sha256 => 64,
        }
    }
}

/// One commit, by the object format of its repository and its bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Revision {
    format: Format,
    /// The bytes, then zeros for SHA-1.
    bytes: [u8; 32],
}

impl Revision {
    /// The revision of 40 (SHA-1) or 64 (SHA-256) lowercase hex digits. `None` for each other text.
    #[must_use]
    pub fn of_hex(hex: &str) -> Option<Self> {
        let format = match hex.len() {
            40 => Format::Sha1,
            64 => Format::Sha256,
            _ => return None,
        };
        Some(Self {
            format,
            bytes: digest::unhex(hex)?,
        })
    }

    /// The revision that the lock writes: `sha1:<40 hex>` or `sha256:<64 hex>`. `None` for each other text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (format, hex) = text.split_once(':')?;
        Self::of_hex(hex).filter(|revision| revision.format.name() == format)
    }

    /// The object format.
    #[must_use]
    pub const fn format(&self) -> Format {
        self.format
    }

    /// The lowercase hex digits, as git writes them.
    #[must_use]
    pub fn hex(&self) -> String {
        Hex::of(&self.bytes).digits(self.format.digits()).to_owned()
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hex = Hex::of(&self.bytes);
        write!(f, "{}:{}", self.format.name(), hex.digits(self.format.digits()))
    }
}

impl fmt::Debug for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// What names the revision of a source.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Reference {
    /// A revision, which needs no resolve.
    Revision(Revision),
    /// The default branch: the `HEAD` of the origin.
    Head,
    /// A branch.
    Branch(String),
    /// A tag, which gives its commit.
    Tag(String),
    /// A name under `refs/`, such as `refs/pull/1/head`.
    Named(String),
}

impl Reference {
    /// The name of the reference at the origin, and the name under `refs/sr/` that the cache keeps it as.
    fn names(&self) -> (String, String) {
        match self {
            Self::Revision(revision) => (revision.hex(), format!("refs/sr/{}", revision.hex())),
            Self::Head => ("HEAD".to_owned(), "refs/sr/HEAD".to_owned()),
            Self::Branch(branch) => (format!("refs/heads/{branch}"), format!("refs/sr/heads/{branch}")),
            Self::Tag(tag) => (format!("refs/tags/{tag}"), format!("refs/sr/tags/{tag}")),
            Self::Named(name) => (name.clone(), format!("refs/sr/{}", name.trim_start_matches("refs/"))),
        }
    }

    /// The reference as a sentence names it.
    pub(crate) fn shown(&self) -> String {
        match self {
            Self::Revision(revision) => format!("the revision `{}`", revision.hex()),
            Self::Head => "a default branch".to_owned(),
            Self::Branch(branch) => format!("the branch `{branch}`"),
            Self::Tag(tag) => format!("the tag `{tag}`"),
            Self::Named(name) => format!("the reference `{name}`"),
        }
    }
}

/// Who wrote a URL: the user, in a manifest or a root `[patch]`, or a repository, in its `.gitmodules`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Author {
    /// The user, who can name a repository on the machine with `file://`.
    User,
    /// A repository, whose URLs never name the machine.
    Repository,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Scheme {
    Https,
    Ssh,
    File,
    /// The repository of the worktree of the user, which a read of its objects takes with no transport.
    Worktree,
}

/// Where a repository is: its URL as written, and its canonical form, which names its cache.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Origin {
    url: String,
    canonical: String,
    scheme: Scheme,
}

impl Origin {
    /// Reads `url`, which `author` wrote, by the URL policy of git sources: `https`, `ssh`, and `file` from the user.
    /// SR8003 rejects noncanonical URLs: `http`, `git`, credentials, or scp-style ssh. Supplies the accepted form.
    /// Other unsupported transports use SR8004.
    pub fn parse(url: &str, author: Author) -> Result<Self, Diagnostic> {
        let refuse = || {
            Diagnostic::error("SR8004", format!("subrosa never runs the transport of `{url}`")).note(
                "subrosa fetches a git source through `https` and `ssh`, and `file` for a path that the user wrote",
            )
        };
        let not_safe = |why: &str, form: String| {
            Diagnostic::error("SR8003", format!("`{url}` {why}")).help(format!("write `{form}`"))
        };
        if url.contains("::") || url.contains(['?', '#']) || url.chars().any(char::is_whitespace) {
            return Err(refuse());
        }
        let Some((scheme, rest)) = url.split_once("://") else {
            // The scp form `[user@]host:path` of ssh, which a repository writes and Cargo reads as `ssh://`.
            return match url.split_once(':') {
                Some((host, path)) if !host.is_empty() && !host.contains('/') && !path.is_empty() => {
                    let form = format!("ssh://{host}/{}", path.trim_start_matches('/'));
                    match author {
                        Author::User => Err(not_safe("is not a URL", form)),
                        Author::Repository => Self::parse(&form, author),
                    }
                }
                _ => Err(refuse()),
            };
        };
        let authority = rest.split('/').next().unwrap_or_default();
        match scheme.to_ascii_lowercase().as_str() {
            "http" | "git" => Err(not_safe(
                &format!("uses `{scheme}`, which subrosa never fetches"),
                format!("https://{rest}"),
            )),
            "https" if authority.contains('@') => Err(Diagnostic::error(
                "SR8003",
                format!("`{url}` holds a credential, which a lock and a source ID would keep"),
            )
            .help("remove it, and give the credential to a credential helper of git")),
            "https" => {
                let parsed = Url::parse(url).map_err(|_| refuse())?;
                let mut canonical = trimmed(&parsed.to_string()).to_owned();
                if parsed.host() == "github.com" {
                    canonical.make_ascii_lowercase();
                }
                Ok(Self {
                    url: url.to_owned(),
                    canonical,
                    scheme: Scheme::Https,
                })
            }
            "ssh" => {
                let (user, host) = authority
                    .rsplit_once('@')
                    .map_or(("", authority), |(user, host)| (user, host));
                let (host, port) = host.rsplit_once(':').unwrap_or((host, ""));
                let path = rest.strip_prefix(authority).unwrap_or_default();
                if host.is_empty() || user.starts_with('-') || host.starts_with('-') || path.len() < 2 {
                    return Err(refuse());
                }
                let host = host.to_ascii_lowercase();
                let port = match port {
                    "" | "22" => String::new(),
                    port => format!(":{port}"),
                };
                let user = match user {
                    "" => String::new(),
                    user => format!("{user}@"),
                };
                let mut path = trimmed(path).to_owned();
                if host == "github.com" {
                    path.make_ascii_lowercase();
                }
                Ok(Self {
                    url: url.to_owned(),
                    canonical: format!("ssh://{user}{host}{port}{path}"),
                    scheme: Scheme::Ssh,
                })
            }
            "file" if author == Author::User && rest.starts_with('/') => Ok(Self {
                url: url.to_owned(),
                canonical: format!("file://{}", trimmed(rest)),
                scheme: Scheme::File,
            }),
            _ => Err(refuse()),
        }
    }

    /// The origin that the URL `url` of a submodule names, which this origin wrote in its `.gitmodules`. URLs
    /// starting with `./` or `../` resolve against this origin with an appended `/`. Inherits its transport, as git
    /// and Cargo do. Each other URL is a URL that a repository wrote.
    pub fn submodule(&self, url: &str) -> Result<Self, Diagnostic> {
        if !url.starts_with("./") && !url.starts_with("../") {
            return Self::parse(url, Author::Repository);
        }
        let base = format!("{}/", self.url.trim_end_matches('/'));
        let joined = match self.scheme {
            Scheme::Https => Url::parse(&base)
                .and_then(|base| base.join(url))
                .map(|url| url.to_string()),
            Scheme::Ssh | Scheme::File | Scheme::Worktree => {
                let (start, path) = base.split_at(base.find("://").map_or(0, |at| at + 3));
                let at = path.find('/').unwrap_or(path.len());
                let (authority, path) = path.split_at(at);
                Ok(format!(
                    "{start}{authority}{}",
                    crate::sys::net::client::dots(&format!("{path}{url}"))
                ))
            }
        };
        let joined = joined.map_err(|_| {
            Diagnostic::error("SR8004", format!("subrosa never runs the transport of `{url}`"))
                .note(format!("it is relative to `{}`", self.url))
        })?;
        // The joined URL keeps the transport of this origin, which the user wrote for a `file` origin.
        let author = match self.scheme {
            Scheme::File | Scheme::Worktree => Author::User,
            Scheme::Https | Scheme::Ssh => Author::Repository,
        };
        Self::parse(&joined, author)
    }

    /// The repository of the worktree at `root`, whose objects subrosa reads with no transport.
    #[must_use]
    pub fn worktree(root: &Path) -> Self {
        let path = crate::sys::fs::slashed_bytes(root);
        let path = String::from_utf8_lossy(&path);
        Self {
            url: root.display().to_string(),
            canonical: format!("file://{}", trimmed(&path)),
            scheme: Scheme::Worktree,
        }
    }

    /// The URL as written, which git fetches.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The canonical form, which names the cache of the origin.
    pub fn canonical(&self) -> &str {
        &self.canonical
    }

    /// The owner and the repository of a GitHub origin, for the commits API.
    fn github(&self) -> Option<(&str, &str)> {
        let path = (self.canonical.strip_prefix("https://github.com/"))
            .or_else(|| self.canonical.strip_prefix("ssh://git@github.com/"))?;
        path.split_once('/').filter(|(_, repository)| !repository.contains('/'))
    }

    /// The protocols that a git process for this origin may run.
    fn protocols(&self) -> &'static str {
        match self.scheme {
            Scheme::File => "https:ssh:file",
            Scheme::Https | Scheme::Ssh => "https:ssh",
            Scheme::Worktree => "",
        }
    }
}

fn trimmed(url: &str) -> &str {
    let url = url.trim_end_matches('/');
    url.strip_suffix(".git").unwrap_or(url)
}

/// The variables of git that a git process of subrosa keeps: they choose the transport, the credentials, and the
/// configuration files of the user. Each other variable whose name starts with `GIT_` goes.
const KEPT: &[&str] = &[
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_ASKPASS",
    "GIT_HTTP_PROXY_AUTHMETHOD",
    "GIT_SSL_CAINFO",
    "GIT_SSL_CAPATH",
    "GIT_SSL_CERT",
    "GIT_SSL_KEY",
    "GIT_SSL_CERT_PASSWORD_PROTECTED",
    "GIT_PROXY_SSL_CAINFO",
    "GIT_PROXY_SSL_CERT",
    "GIT_PROXY_SSL_KEY",
    "GIT_PROXY_SSL_CERT_PASSWORD_PROTECTED",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
];

/// The git of the machine: its program, and the environment of each git process.
#[derive(Debug)]
pub struct Git {
    program: PathBuf,
    env: Vec<(OsString, OsString)>,
}

impl Git {
    /// The git of the machine: the first `git` on `PATH`. On macOS, `/usr/bin/git` is a
    /// shim that runs `xcrun`, so subrosa runs the git of the selected developer directory in its place. On Windows, subrosa runs
    /// the git of the exec path that the first one names, in place of the launcher of Git for Windows. Its version
    /// comes from a probe that `probes-v1/` of `store` notes, so a machine runs `git --version` once for each install
    /// of git. The environment is `environment`, as [`Git::new`] takes it. SR8001 with no git, and SR8002 for one older
    /// than 2.30.
    pub async fn find(
        runtime: &rt::Context,
        store: &Path,
        environment: Vec<(OsString, OsString)>,
    ) -> Result<Self, Diagnostic> {
        let located = runtime.blocking(0, located).await;
        let Some((program, tuple)) = located else {
            return Err(Diagnostic::error(
                "SR8001",
                "subrosa needs git 2.30 or newer to fetch a git source, and finds no `git` on `PATH`",
            )
            .help("install git, and put it on `PATH`"));
        };
        // `cmd\git.exe` of Git for Windows is a launcher. The git that it runs sets its own environment up.
        #[cfg(windows)]
        let (program, tuple) = {
            let noted = tuple.map(|tuple| (store.to_path_buf(), tuple));
            let exec = crate::engine::inputs::probe(runtime, &program, &["--exec-path".into()], noted).await;
            let real = exec.ok().map(|exec| PathBuf::from(exec.trim()).join("git.exe"));
            match real.and_then(|real| Some((fs::metadata(&real).ok()?.tuple, real))) {
                Some((tuple, real)) => (real, Some(tuple)),
                None => (program, tuple),
            }
        };
        let noted = tuple.map(|tuple| (store.to_path_buf(), tuple));
        let version = crate::engine::inputs::probe(runtime, &program, &["--version".into()], noted).await;
        let version = version.map_err(|errors| {
            errors.into_iter().next().unwrap_or_else(|| {
                Diagnostic::error(
                    "SR8001",
                    format!("`{} --version` printed no version", program.display()),
                )
            })
        })?;
        Self::new(program, &version, environment)
    }

    /// The git at `program`, whose `git --version` printed `version`, with the environment `environment` of subrosa. Each
    /// `GIT_` variable but those of `KEPT` goes, and prompts are off. SR8002 for a git older than 2.30.
    pub fn new(
        program: PathBuf,
        version: &str,
        environment: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Result<Self, Diagnostic> {
        let found = (version.trim().strip_prefix("git version ")).unwrap_or_else(|| version.trim());
        let release = found
            .split(|c: char| !c.is_ascii_digit() && c != '.')
            .next()
            .unwrap_or_default();
        let mut parts = release.split('.').map(|part| part.parse::<u32>().ok());
        let parsed = (
            parts.next().flatten(),
            parts.next().flatten(),
            parts.next().flatten().unwrap_or(0),
        );
        let old = match parsed {
            (Some(major), Some(minor), patch) => (major, minor, patch) < MINIMUM,
            _ => true,
        };
        if old {
            let (major, minor, _) = MINIMUM;
            return Err(Diagnostic::error(
                "SR8002",
                format!(
                    "git `{}` at `{}` is older than {major}.{minor}, the oldest that subrosa runs",
                    found.trim(),
                    program.display()
                ),
            )
            .help(format!("install git {major}.{minor} or newer")));
        }
        let mut env: Vec<(OsString, OsString)> = (environment.into_iter())
            .filter(|(name, _)| {
                let name = name.to_string_lossy().to_ascii_uppercase();
                !name.starts_with("GIT_") || KEPT.contains(&name.as_str())
            })
            .collect();
        env.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
        Ok(Self { program, env })
    }

    /// The environment of a process that may run only the transports of `protocols`.
    fn env(&self, protocols: &str) -> Vec<(OsString, OsString)> {
        let mut env = self.env.clone();
        env.push((OsString::from("GIT_ALLOW_PROTOCOL"), OsStr::new(protocols).to_owned()));
        env
    }
}

/// The git program, with the stat tuple that names its probe note.
fn located() -> Option<(PathBuf, Option<fs::Tuple>)> {
    let found = crate::sys::process::found("git")?;
    #[cfg(target_os = "macos")]
    let found = match found == Path::new("/usr/bin/git") {
        true => developer().unwrap_or(found),
        false => found,
    };
    let tuple = fs::metadata(&found).ok().map(|metadata| metadata.tuple);
    Some((found, tuple))
}

/// Git from the selected developer directory, as `xcrun` finds it. Checks `DEVELOPER_DIR`, the `xcode-select
/// --switch` link, Xcode, then command line tools.
#[cfg(target_os = "macos")]
fn developer() -> Option<PathBuf> {
    let selected = (std::env::var_os("DEVELOPER_DIR").map(PathBuf::from))
        .or_else(|| std::fs::read_link("/var/db/xcode_select_link").ok());
    let defaults = [
        "/Applications/Xcode.app/Contents/Developer",
        "/Library/Developer/CommandLineTools",
    ]
    .map(PathBuf::from);
    (selected
        .into_iter()
        .flat_map(|dir| [dir.join("Contents/Developer"), dir]))
    .chain(defaults)
    .map(|dir| dir.join("usr/bin/git"))
    .find(|git| git.is_file())
}

#[cfg(test)]
pub(crate) mod tests;
