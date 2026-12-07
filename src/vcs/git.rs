//! System git, the one implementation of the seam: each operation as git commands through
//! `sys::process`, and the readers of their output. No worktree, index file, filter, attribute, or hook runs: a tree
//! streams from `ls-tree` and `cat-file --batch`, which give the bytes that the objects hold.

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    path::Path,
};

use super::{Format, Git, Origin, Reference, Revision, github, modules};
use crate::{
    diagnostic::Diagnostic,
    sys::{
        net::client::{Class, Method, Net},
        process::{self, Capture, ProcessResult, ProcessSpec, Status},
        rt,
    },
};

/// The overrides of each git process, after `core.hooksPath`.
const CONFIG: &[&str] = &[
    "core.fsmonitor=false",
    "protocol.version=2",
    "gc.auto=0",
    "maintenance.auto=false",
    "fetch.recurseSubmodules=false",
    "submodule.recurse=false",
    "http.sslVerify=true",
    "transfer.credentialsInUrl=die",
    "http.lowSpeedLimit=1024",
    "http.lowSpeedTime=30",
    "http.maxRetries=2",
];

/// The lines of standard error that a failure names.
const SHOWN: usize = 20;

/// The most bytes of a symbolic link or of `.gitmodules` that a tree holds.
const SMALL: u64 = 1 << 20;

impl Git {
    /// The spec of `git <args>`, run in `dir`, for the cache `cache`, which `--git-dir` names when `repository`. The
    /// process may run only the transports of `protocols`.
    pub(super) fn spec(
        &self,
        dir: &Path,
        cache: &Path,
        repository: bool,
        protocols: &str,
        args: &[&OsStr],
    ) -> ProcessSpec {
        let mut hooks = OsString::from("core.hooksPath=");
        hooks.push(cache.join("no-hooks"));
        let mut all: Vec<OsString> = vec!["-c".into(), hooks];
        for setting in CONFIG {
            all.extend(["-c".into(), OsString::from(setting)]);
        }
        if repository {
            let mut flag = OsString::from("--git-dir=");
            flag.push(cache);
            all.push(flag);
        }
        all.extend(args.iter().map(|arg| arg.to_os_string()));
        ProcessSpec {
            terminal: false,
            ..ProcessSpec::new(self.program.clone(), all, self.env(protocols), dir.to_path_buf())
        }
    }

    /// Runs `spec` to its end with a token of the pool. SR8005 when it cannot start.
    pub(super) async fn run(
        &self,
        context: &rt::Context,
        spec: &ProcessSpec,
        operation: &str,
    ) -> Result<ProcessResult, Diagnostic> {
        let ran = async {
            let token = context.tokens().acquire().await?;
            process::run(context, spec, &token, std::future::pending(), |_| {}).await
        }
        .await;
        ran.map_err(|error| {
            Diagnostic::error("SR8005", format!("`git {operation}` failed to start: {error}"))
                .note(format!("subrosa runs `{}`", self.program.display()))
        })
    }
}

/// Reads the capture of a successful Git command before interpreting its output.
pub(super) fn output(capture: &Capture) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    capture.reader()?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Reads the available diagnostic text. The process failure remains the primary diagnostic.
pub(super) fn text(capture: &Capture) -> String {
    let mut bytes = Vec::new();
    drop(capture.reader().and_then(|mut reader| reader.read_to_end(&mut bytes)));
    String::from_utf8_lossy_owned(bytes)
}

fn unread(operation: &str, error: io::Error) -> Diagnostic {
    Diagnostic::error(
        "SR8005",
        format!("cannot read the output of `git {operation}`: {error}"),
    )
}

/// SR8005 for `git <operation>` that failed for `origin`, with the last lines of its standard error.
fn failed(operation: &str, origin: &str, stderr: &str) -> Diagnostic {
    let lines: Vec<&str> = stderr.lines().filter(|line| !line.trim().is_empty()).collect();
    let shown = &lines[lines.len().saturating_sub(SHOWN)..];
    let error = Diagnostic::error("SR8005", format!("`git {operation}` failed for `{origin}`"));
    (shown.iter())
        .fold(error, |error, line| error.note(format!("git: {line}")))
        .help("give git access to the origin: a credential helper for `https`, the ssh agent for `ssh` (`ssh-add`)")
        .help("a new ssh host needs its key once: `ssh <host>`")
}

/// Makes the bare cache `cache` of an origin in `format`, with no template, so it holds no hook.
async fn init(context: &rt::Context, git: &Git, cache: &Path, format: Format) -> Result<(), Diagnostic> {
    let parent = cache.parent().unwrap_or(cache);
    fs::create_dir_all(parent)
        .map_err(|error| Diagnostic::error("SR8005", format!("cannot make `{}`: {error}", parent.display())))?;
    let object = format!("--object-format={}", format.name());
    let args = ["init", "--quiet", "--bare", "--template=", &object].map(OsStr::new);
    let mut spec = git.spec(parent, cache, false, "https:ssh", &args);
    spec.args.push(cache.as_os_str().to_owned());
    let ran = git.run(context, &spec, "init").await?;
    match ran.status {
        Status::Exited(0) => Ok(()),
        _ => Err(failed("init", &cache.display().to_string(), &text(&ran.stderr))),
    }
}

/// Fetches `want`'s tree from `origin` into bare `cache` and returns its revision. Uses `want` if already a revision.
/// Otherwise, [`tree`] peels the reference's object to its commit. A cache that does not exist yet is made first. The
/// caller holds the lock of the cache.
///
/// A fetch takes depth 1 and protocol v2. Protocol-v0 servers can refuse revisions absent from ref tips, naming the
/// revision in the error. Then fetches all branches and tags without depth limits. GitHub instead supplies every
/// revision it holds. A reference of a new cache assumes SHA-1, and a SHA-256 server makes the cache again in its
/// format.
pub async fn fetch(
    context: &rt::Context,
    git: &Git,
    cache: &Path,
    origin: &Origin,
    want: &Reference,
) -> Result<Revision, Diagnostic> {
    let format = match want {
        Reference::Revision(revision) => revision.format(),
        _ => Format::Sha1,
    };
    let fresh = !cache.join("HEAD").is_file();
    if fresh {
        init(context, git, cache, format).await?;
    }
    let (name, kept) = want.names();
    let refspec = format!("+{name}:{kept}");
    let shallow = [
        "fetch",
        "--depth=1",
        "--no-tags",
        "--no-recurse-submodules",
        "--quiet",
        origin.url(),
        &refspec,
    ];
    let spec = git.spec(cache, cache, true, origin.protocols(), &shallow.map(OsStr::new));
    let ran = git.run(context, &spec, "fetch").await?;
    let stderr = text(&ran.stderr);
    match (ran.status, want) {
        (Status::Exited(0), Reference::Revision(revision)) => Ok(*revision),
        (Status::Exited(0), _) => fetched(cache, origin),
        (_, Reference::Revision(revision)) if stderr.contains(&revision.hex()) => {
            if origin.github().is_some() {
                return Err(absent(origin, want));
            }
            // The revision must be in a branch or a tag now, which `tree` checks.
            every(context, git, cache, origin).await.map(|()| *revision)
        }
        _ if fresh && format == Format::Sha1 && stderr.contains("sha256") => {
            fs::remove_dir_all(cache).map_err(|error| failed("fetch", origin.url(), &error.to_string()))?;
            init(context, git, cache, Format::Sha256).await?;
            let spec = git.spec(cache, cache, true, origin.protocols(), &shallow.map(OsStr::new));
            let ran = git.run(context, &spec, "fetch").await?;
            match ran.status {
                Status::Exited(0) => fetched(cache, origin),
                _ => Err(failed("fetch", origin.url(), &text(&ran.stderr))),
            }
        }
        _ if stderr.contains(&name) => Err(absent(origin, want)),
        _ => Err(failed("fetch", origin.url(), &stderr)),
    }
}

/// Fetches each branch and tag of `origin` into the cache `cache`, with no depth.
async fn every(context: &rt::Context, git: &Git, cache: &Path, origin: &Origin) -> Result<(), Diagnostic> {
    let all = [
        "fetch",
        "--no-tags",
        "--no-recurse-submodules",
        "--quiet",
        origin.url(),
        "+refs/heads/*:refs/sr/heads/*",
        "+refs/tags/*:refs/sr/tags/*",
    ];
    let spec = git.spec(cache, cache, true, origin.protocols(), &all.map(OsStr::new));
    let ran = git.run(context, &spec, "fetch").await?;
    match ran.status {
        Status::Exited(0) => Ok(()),
        _ => Err(failed("fetch", origin.url(), &text(&ran.stderr))),
    }
}

/// The object that the last fetch into `cache` named: the first field of `FETCH_HEAD`.
fn fetched(cache: &Path, origin: &Origin) -> Result<Revision, Diagnostic> {
    let head = fs::read_to_string(cache.join("FETCH_HEAD")).unwrap_or_default();
    let first = head.split(['\t', ' ', '\n']).next().unwrap_or_default();
    Revision::of_hex(first).ok_or_else(|| failed("fetch", origin.url(), "FETCH_HEAD names no revision"))
}

/// SR8006: `origin` has no `reference`.
fn absent(origin: &Origin, reference: &Reference) -> Diagnostic {
    Diagnostic::error("SR8006", format!("`{}` has no {}", origin.url(), reference.shown()))
        .help("a force push can remove a revision: name another one, or a branch or a tag")
}

/// The revision that `reference` names now at `origin`, with a tag peeled to its commit. A revision needs no resolve.
/// GitHub origins first use the commits API through `net`. Other answers and origins use `git ls-remote` in `cache`,
/// creating it if absent.
pub async fn resolve(
    context: &rt::Context,
    (git, net): (&Git, &Net),
    cache: &Path,
    origin: &Origin,
    reference: &Reference,
) -> Result<Revision, Diagnostic> {
    if let Reference::Revision(revision) = reference {
        return Ok(*revision);
    }
    if let Some(url) = github::url(origin, reference) {
        let fields = vec![("accept".to_owned(), github::ACCEPT.to_owned())];
        if let Ok((status, _, body)) = crate::source::send(net, (Method::Get, &url, None), Class::Wait, fields).await
            && let Some(revision) = github::answer(status, &body)
        {
            return Ok(revision);
        }
    }
    if !cache.join("HEAD").is_file() {
        init(context, git, cache, Format::Sha1).await?;
    }
    let (name, _) = reference.names();
    // A pattern matches the end of each name, so the line of the peeled tag needs a pattern of its own.
    let peeled = format!("{name}^{{}}");
    let args = ["ls-remote", origin.url(), &name, &peeled].map(OsStr::new);
    let spec = git.spec(cache, cache, true, origin.protocols(), &args);
    let ran = git.run(context, &spec, "ls-remote").await?;
    if ran.status != Status::Exited(0) {
        return Err(failed("ls-remote", origin.url(), &text(&ran.stderr)));
    }
    let bytes = output(&ran.stdout).map_err(|error| unread("ls-remote", error))?;
    let listed = String::from_utf8_lossy(&bytes);
    let line = |wanted: &str| {
        (listed.lines())
            .filter_map(|line| line.split_once('\t'))
            .find(|(_, named)| *named == wanted)
            .and_then(|(hex, _)| Revision::of_hex(hex))
    };
    (line(&peeled).or_else(|| line(&name))).ok_or_else(|| absent(origin, reference))
}

/// The commit for `origin`'s `short` revision. Uses GitHub's commits API through `net`.
/// Otherwise, fetches all branches and tags into `cache`, then uses `rev-parse`. The caller holds the lock of the
/// cache. SR8006 when no commit there starts with it, or more than one does.
pub async fn expand(
    context: &rt::Context,
    (git, net): (&Git, &Net),
    cache: &Path,
    origin: &Origin,
    short: &str,
) -> Result<Revision, Diagnostic> {
    let starts = |revision: &Revision| !short.is_empty() && revision.hex().starts_with(short);
    if let Some(url) = github::commit(origin, short) {
        let fields = vec![("accept".to_owned(), github::ACCEPT.to_owned())];
        if let Ok((status, _, body)) = crate::source::send(net, (Method::Get, &url, None), Class::Wait, fields).await
            && let Some(revision) = github::answer(status, &body).filter(starts)
        {
            return Ok(revision);
        }
    }
    if !cache.join("HEAD").is_file() {
        init(context, git, cache, Format::Sha1).await?;
    }
    every(context, git, cache, origin).await?;
    let wanted = format!("{short}^{{commit}}");
    let args = ["rev-parse", "--verify", "--quiet", "--end-of-options", &wanted].map(OsStr::new);
    let spec = git.spec(cache, cache, true, origin.protocols(), &args);
    let ran = git.run(context, &spec, "rev-parse").await?;
    let named = if ran.status == Status::Exited(0) {
        let bytes = output(&ran.stdout).map_err(|error| unread("rev-parse", error))?;
        Revision::of_hex(String::from_utf8_lossy(&bytes).trim()).filter(starts)
    } else {
        None
    };
    named.ok_or_else(|| {
        let message = format!(
            "`{}` has no commit that starts with `{short}`, or more than one",
            origin.url()
        );
        Diagnostic::error("SR8006", message).help("write the 40 hex digits of the commit")
    })
}

/// One entry of a tree, as [`tree`] streams it, in the order of the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry<'a> {
    /// A file, whose bytes the next [`Entry::Data`] give.
    File {
        /// Its path in the tree, as the tree holds it.
        path: &'a [u8],
        /// Whether its mode is `100755`.
        executable: bool,
        /// Its bytes.
        size: u64,
    },
    /// The next bytes of the file of the last entry.
    Data(&'a [u8]),
    /// A symbolic link.
    Symlink {
        /// Its path in the tree.
        path: &'a [u8],
        /// The path that it names, as its blob holds it.
        target: &'a [u8],
    },
    /// A submodule.
    Gitlink {
        /// Its path in the tree.
        path: &'a [u8],
        /// The revision that the tree names for it.
        revision: Revision,
    },
}

/// A submodule that a tree names: a gitlink whose `.gitmodules` entry gives its URL, with no `update = none`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submodule {
    /// The path of its gitlink.
    pub path: String,
    /// Its URL, as `.gitmodules` writes it.
    pub url: String,
    /// The revision of its gitlink.
    pub revision: Revision,
}

/// What [`tree`] gives: the commit, the writer, and the submodules of the tree.
#[derive(Debug)]
pub struct Tree<W> {
    /// The commit that the revision of the call names: itself, or the commit of a tag.
    pub revision: Revision,
    /// The writer, after the last entry.
    pub writer: W,
    /// Each submodule of the tree, in the order of the tree.
    pub submodules: Vec<Submodule>,
}

/// Why a tree did not stream.
#[derive(Debug)]
pub enum Failed<E> {
    /// git failed, or broke a rule of its output.
    Git(Diagnostic),
    /// The writer refused an entry.
    Write(E),
}

/// Streams `revision`'s cached tree from `origin` into `writer` through `write`. Uses one `ls-tree` listing and one
/// `cat-file --batch` for file and link bytes, regardless of count. Each chunk of the output of git goes to a
/// blocking worker with the writer, so no write blocks the root. SR8006 for a revision that the cache lacks, and
/// SR8008 for a `.gitmodules` that does not read.
pub async fn tree<W: Send + 'static, E: Send + 'static>(
    context: &rt::Context,
    git: &Git,
    cache: &Path,
    origin: &Origin,
    revision: &Revision,
    writer: W,
    write: fn(&mut W, Entry<'_>) -> Result<(), E>,
) -> Result<Tree<W>, Failed<E>> {
    let hex = revision.hex();
    // `^{tree}` makes git name the revision when the cache lacks it.
    let tree_ish = format!("{hex}^{{tree}}");
    let args = ["ls-tree", "-r", "-z", "--full-tree", &tree_ish].map(OsStr::new);
    let spec = git.spec(cache, cache, true, origin.protocols(), &args);
    let ran = git.run(context, &spec, "ls-tree").await.map_err(Failed::Git)?;
    if ran.status != Status::Exited(0) {
        let stderr = text(&ran.stderr);
        return Err(Failed::Git(match stderr.contains(&hex) {
            true => absent(origin, &Reference::Revision(*revision)),
            false => failed("ls-tree", origin.url(), &stderr),
        }));
    }
    let out = output(&ran.stdout).map_err(|error| Failed::Git(unread("ls-tree", error)))?;
    let listed = listing(&out).map_err(|rule| Failed::Git(failed("ls-tree", origin.url(), rule)))?;
    let mut input = format!("{hex}^{{commit}}\n").into_bytes();
    for entry in listed.iter().filter(|entry| entry.kind != Kind::Gitlink) {
        input.extend_from_slice(entry.object.as_bytes());
        input.push(b'\n');
    }
    let mut spec = git.spec(
        cache,
        cache,
        true,
        origin.protocols(),
        &["cat-file", "--batch", "--buffer"].map(OsStr::new),
    );
    spec.stdin = Some(input);
    let unstarted = |error| {
        Failed::Git(Diagnostic::error(
            "SR8005",
            format!("`git cat-file` failed to start: {error}"),
        ))
    };
    let token = context.tokens().acquire().await.map_err(unstarted)?;
    let started = process::start(context, &spec, &token, std::future::pending(), |_| {}).await;
    let mut child = started.map_err(unstarted)?;
    let mut state = (Batch::new(listed), writer);
    let cat = |rule: &str| Failed::Git(failed("cat-file", origin.url(), rule));
    while let Some(chunk) = child.stdout().await.map_err(|error| cat(&error.to_string()))? {
        let (mut batch, mut writer) = state;
        let (fed, batch, writer) = context
            .blocking(chunk.len(), move || {
                let fed = batch.feed(&chunk, &mut |entry| write(&mut writer, entry));
                (fed, batch, writer)
            })
            .await;
        match fed {
            Ok(()) => state = (batch, writer),
            Err(Fed::Write(error)) => return Err(Failed::Write(error)),
            Err(Fed::Rule(rule)) => return Err(cat(rule)),
        }
    }
    let ended = child.end().await.map_err(|error| cat(&error.to_string()))?;
    if ended.status != Status::Exited(0) {
        return Err(cat(&text(&ended.stderr)));
    }
    let (batch, mut writer) = state;
    let read = (batch.finish(&mut |entry| write(&mut writer, entry))).map_err(|fed| match fed {
        Fed::Write(error) => Failed::Write(error),
        Fed::Rule(rule) => cat(rule),
    })?;
    let Some(commit) = read.revision else {
        return Err(Failed::Git(absent(origin, &Reference::Revision(*revision))));
    };
    let shown = |rule: &str| {
        Failed::Git(Diagnostic::error(
            "SR8008",
            format!(
                "the tree of `{}` at `{}` is refused: its `.gitmodules` {rule}",
                origin.url(),
                commit.hex()
            ),
        ))
    };
    let modules = modules::read(&read.modules).map_err(shown)?;
    let submodules = (read.gitlinks.into_iter())
        .filter_map(|(path, revision)| {
            let module = modules
                .iter()
                .rev()
                .find(|module| module.path.as_deref() == Some(path.as_str()))?;
            let url = module
                .url
                .clone()
                .filter(|_| module.update.as_deref() != Some("none"))?;
            Some(Submodule { path, url, revision })
        })
        .collect();
    Ok(Tree {
        revision: commit,
        writer,
        submodules,
    })
}

/// The kind of an entry of a listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A file, executable or not.
    File(bool),
    /// A symbolic link, whose blob holds its target.
    Symlink,
    /// A submodule.
    Gitlink,
}

impl Kind {
    /// The kind of the mode `mode` of a tree entry, in octal. `None` for each other mode.
    pub(crate) fn of(mode: &[u8]) -> Option<Self> {
        match mode {
            b"100644" => Some(Self::File(false)),
            b"100755" => Some(Self::File(true)),
            b"120000" => Some(Self::Symlink),
            b"160000" => Some(Self::Gitlink),
            _ => None,
        }
    }
}

/// One entry of the listing of `ls-tree -r -z`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// The kind, from the mode.
    pub kind: Kind,
    /// The object, in hex.
    pub object: String,
    /// The path in the tree, as the tree holds it.
    pub path: Vec<u8>,
}

/// The entries of the output of `ls-tree -r -z`: `<mode> <type> <object>\t<path>`, each one ended by a zero byte.
///
/// # Errors
///
/// The rule that the output breaks.
pub fn listing(output: &[u8]) -> Result<Vec<Listed>, &'static str> {
    let mut listed = Vec::new();
    for entry in output.split(|&byte| byte == 0) {
        if entry.is_empty() {
            continue;
        }
        let tab = entry
            .iter()
            .position(|&byte| byte == b'\t')
            .ok_or("an entry has no tab")?;
        let (meta, path) = (&entry[..tab], &entry[tab + 1..]);
        let meta = std::str::from_utf8(meta).map_err(|_| "an entry has a mode that is not text")?;
        let mut fields = meta.split(' ');
        let (mode, kind, object) = match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(mode), Some(kind), Some(object), None) => (mode, kind, object),
            _ => return Err("an entry has no mode, type, and object"),
        };
        let kind = match (Kind::of(mode.as_bytes()), kind) {
            (Some(Kind::Gitlink), "commit") => Kind::Gitlink,
            (Some(kind @ (Kind::File(_) | Kind::Symlink)), "blob") => kind,
            _ => return Err("an entry has a mode that a tree does not hold"),
        };
        if Revision::of_hex(object).is_none() || path.is_empty() {
            return Err("an entry has no object or no path");
        }
        listed.push(Listed {
            kind,
            object: object.to_owned(),
            path: path.to_vec(),
        });
    }
    Ok(listed)
}

/// Why a feed of the output of `cat-file --batch` stopped: a rule of the output, or a refusal of the writer.
#[derive(Debug, PartialEq, Eq)]
pub enum Fed<E> {
    /// The rule that the output breaks.
    Rule(&'static str),
    /// The refusal of the writer.
    Write(E),
}

/// What a whole output of `cat-file --batch` gave beside its entries.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The commit of the first line of the input, `None` when git lacks it.
    pub revision: Option<Revision>,
    /// The bytes of `.gitmodules` at the top of the tree, else none.
    pub modules: Vec<u8>,
    /// Each gitlink, with its path and its revision.
    pub gitlinks: Vec<(String, Revision)>,
}

/// Where the reader of `cat-file --batch` is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// In the header of the next object.
    Header,
    /// In the bytes of the commit, with this count left.
    Commit(u64),
    /// In the bytes of the entry at this index of the listing, with this count left.
    Body(usize, u64),
    /// At the newline after the bytes of an object.
    Newline,
}

/// Reads `cat-file --batch` output for `<revision>^{commit}`, then each listed file and link object in listing order.
/// It gives each entry of the listing, with the bytes of each file as they come, and each gitlink at its place.
#[derive(Debug)]
pub struct Batch {
    listed: Vec<Listed>,
    /// The next entry of the listing to give.
    next: usize,
    state: State,
    header: Vec<u8>,
    /// The target of the symbolic link in progress.
    target: Vec<u8>,
    read: Outcome,
}

impl Batch {
    /// The reader for the objects of `listed`.
    #[must_use]
    pub fn new(listed: Vec<Listed>) -> Self {
        Self {
            listed,
            next: 0,
            state: State::Header,
            header: Vec::new(),
            target: Vec::new(),
            read: Outcome {
                revision: None,
                modules: Vec::new(),
                gitlinks: Vec::new(),
            },
        }
    }

    /// Takes the next bytes of the output, and gives each entry that they complete to `sink`.
    ///
    /// # Errors
    ///
    /// The output breaks a rule, or `sink` refuses an entry.
    pub fn feed<E>(
        &mut self,
        mut bytes: &[u8],
        sink: &mut impl FnMut(Entry<'_>) -> Result<(), E>,
    ) -> Result<(), Fed<E>> {
        while !bytes.is_empty() {
            match self.state {
                State::Header => {
                    let end = bytes.iter().position(|&byte| byte == b'\n');
                    self.header.extend_from_slice(&bytes[..end.unwrap_or(bytes.len())]);
                    if self.header.len() > 256 {
                        return Err(Fed::Rule("a header of cat-file is longer than 256 bytes"));
                    }
                    let Some(end) = end else {
                        return Ok(());
                    };
                    bytes = &bytes[end + 1..];
                    let header = std::mem::take(&mut self.header);
                    self.header(&header, sink)?;
                }
                State::Commit(left) | State::Body(_, left) => {
                    let taken = bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                    let (now, rest) = bytes.split_at(taken);
                    bytes = rest;
                    let left = left - taken as u64;
                    if let State::Body(at, _) = self.state {
                        self.body(at, now, sink)?;
                        self.state = State::Body(at, left);
                        if left == 0 {
                            self.ended(at, sink)?;
                        }
                    } else {
                        self.state = State::Commit(left);
                    }
                    if left == 0 {
                        self.state = State::Newline;
                    }
                }
                State::Newline => {
                    if bytes[0] != b'\n' {
                        return Err(Fed::Rule("an object of cat-file has no newline after its bytes"));
                    }
                    bytes = &bytes[1..];
                    self.state = State::Header;
                }
            }
        }
        Ok(())
    }

    /// Ends the output: each gitlink after the last file goes to `sink`, and gives what the output held.
    ///
    /// # Errors
    ///
    /// The output ended before its last object, or `sink` refuses an entry.
    pub fn finish<E>(mut self, sink: &mut impl FnMut(Entry<'_>) -> Result<(), E>) -> Result<Outcome, Fed<E>> {
        if self.state != State::Header || !self.header.is_empty() {
            return Err(Fed::Rule("the output of cat-file ends inside an object"));
        }
        if self.read.revision.is_some() {
            let end = (self.next..self.listed.len())
                .find(|&at| self.listed[at].kind != Kind::Gitlink)
                .unwrap_or(self.listed.len());
            self.gitlinks(end, sink)?;
            if self.next < self.listed.len() {
                return Err(Fed::Rule("the output of cat-file ends before its last object"));
            }
        }
        Ok(self.read)
    }

    /// Reads the header of the next object: the commit first, then the object of the next file or link.
    fn header<E>(&mut self, header: &[u8], sink: &mut impl FnMut(Entry<'_>) -> Result<(), E>) -> Result<(), Fed<E>> {
        let header = std::str::from_utf8(header).map_err(|_| Fed::Rule("a header of cat-file is not text"))?;
        let mut fields = header.split(' ');
        let (object, kind, size) = (fields.next(), fields.next(), fields.next());
        if self.read.revision.is_none() {
            return match (object.and_then(Revision::of_hex), kind, size.map(str::parse::<u64>)) {
                (Some(commit), Some("commit"), Some(Ok(size))) if fields.next().is_none() => {
                    self.read.revision = Some(commit);
                    self.state = if size == 0 { State::Newline } else { State::Commit(size) };
                    Ok(())
                }
                // `ls-tree` read the revision, so it is a tree-ish of the cache, and only a tree names no commit.
                _ => Err(Fed::Rule("the revision names no commit")),
            };
        }
        let at = (self.next..self.listed.len())
            .find(|&at| self.listed[at].kind != Kind::Gitlink)
            .ok_or(Fed::Rule("cat-file gives more objects than the listing"))?;
        self.gitlinks(at, sink)?;
        let size = match (object, kind, size.map(str::parse::<u64>), fields.next()) {
            (Some(object), Some("blob"), Some(Ok(size)), None) if object == self.listed[at].object => size,
            _ => return Err(Fed::Rule("a header of cat-file names another object than the listing")),
        };
        let path = &self.listed[at].path;
        match self.listed[at].kind {
            Kind::File(executable) => sink(Entry::File { path, executable, size }).map_err(Fed::Write)?,
            Kind::Symlink if size > SMALL => return Err(Fed::Rule("a symbolic link has a target of more than 1 MiB")),
            Kind::Symlink | Kind::Gitlink => {}
        }
        if path == b".gitmodules" && size > SMALL {
            return Err(Fed::Rule("`.gitmodules` holds more than 1 MiB"));
        }
        self.next = at + 1;
        self.state = State::Body(at, size);
        if size == 0 {
            self.ended(at, sink)?;
            self.state = State::Newline;
        }
        Ok(())
    }

    /// Takes the bytes `now` of the entry at `at`.
    fn body<E>(
        &mut self,
        at: usize,
        now: &[u8],
        sink: &mut impl FnMut(Entry<'_>) -> Result<(), E>,
    ) -> Result<(), Fed<E>> {
        let listed = &self.listed[at];
        if listed.path == b".gitmodules" {
            self.read.modules.extend_from_slice(now);
        }
        match listed.kind {
            Kind::File(_) if !now.is_empty() => sink(Entry::Data(now)).map_err(Fed::Write),
            Kind::Symlink => {
                self.target.extend_from_slice(now);
                Ok(())
            }
            Kind::File(_) | Kind::Gitlink => Ok(()),
        }
    }

    /// Ends the entry at `at`: a symbolic link goes to `sink` with its whole target.
    fn ended<E>(&mut self, at: usize, sink: &mut impl FnMut(Entry<'_>) -> Result<(), E>) -> Result<(), Fed<E>> {
        if self.listed[at].kind == Kind::Symlink {
            let target = std::mem::take(&mut self.target);
            sink(Entry::Symlink {
                path: &self.listed[at].path,
                target: &target,
            })
            .map_err(Fed::Write)?;
        }
        Ok(())
    }

    /// Gives each gitlink of the listing from the next entry to `until`.
    fn gitlinks<E>(&mut self, until: usize, sink: &mut impl FnMut(Entry<'_>) -> Result<(), E>) -> Result<(), Fed<E>> {
        while self.next < until {
            let listed = &self.listed[self.next];
            if listed.kind == Kind::Gitlink {
                let revision = Revision::of_hex(&listed.object).ok_or(Fed::Rule("a gitlink names no revision"))?;
                sink(Entry::Gitlink {
                    path: &listed.path,
                    revision,
                })
                .map_err(Fed::Write)?;
                let path = String::from_utf8_lossy(&listed.path).into_owned();
                self.read.gitlinks.push((path, revision));
            }
            self.next += 1;
        }
        Ok(())
    }
}
