//! The saved results of compilers that a build script starts on Linux and macOS.
//!
//! A script starts with an empty output directory, so one edit would run each of its compilers again. The tracer starts
//! subrosa in the place of each one (`compiles` in `tracer/src/unix.rs`). This process looks for the result of the same
//! command in the last run of the script, and checks each input of it. When each one is as it was, it takes the outputs
//! from the output directory of that run, says what the compiler said, and ends. Else it runs the compiler under a trace
//! of its own, which holds each input. In both cases it notes the result for the next run (`keep`).
//!
//! Each check is a call that the trace of the script sees, so the script keeps each input that decided a saved result.
//! The trace of a compiler that runs goes to the trace of the script, as that of each nested subrosa does.

use std::{
    borrow::Cow,
    collections::BTreeSet,
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Write as _},
    os::{
        fd::AsFd,
        unix::{
            ffi::{OsStrExt as _, OsStringExt as _},
            fs::{MetadataExt as _, OpenOptionsExt as _},
            process::{CommandExt as _, ExitStatusExt as _},
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    time::{Duration, Instant},
};

use super::trace::{self, Trace, Tracer};
use crate::{
    digest::B3,
    format::state::{Decoder, Persist, Writer},
    store::{Look, Observed, Purity},
    sys::{fs::changes_from, tracer::PRELOAD},
};

/// The first argument of subrosa in the place of a compiler. The settings ([`settings`]), the library of the tracer, the
/// link that loads it, the program, and the arguments of the program, from its name on, come after it.
const ROLE: &str = "--sr-program";
/// The bytes of the settings that the tracer does not take, because one buffer of it holds each setting. A run with longer
/// paths saves nothing.
const SETTINGS: usize = 4096;
/// The most bytes of the note of one result.
const BOUND: usize = 16 << 20;
/// A shorter run costs less than its result.
const LEAST: Duration = Duration::from_millis(20);
/// What stands for each name of a run ([`Compile::names`]) in a note, a key and a digest.
const TOKENS: [&str; 3] = ["\x01", "\x02", "\x03"];
/// What the C library and the loader read with no call that the trace shows. Each one is a part of the key.
const UNSEEN: &[&str] = &[
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    #[cfg(target_os = "linux")]
    "LD_LIBRARY_PATH",
    #[cfg(target_os = "macos")]
    "DYLD_LIBRARY_PATH",
    #[cfg(target_os = "macos")]
    "DYLD_FALLBACK_LIBRARY_PATH",
    "PATH",
];

/// The settings of the tracer for the script with the output directory `own`: `c` when a C compiler counts too, that
/// directory, the notes of the last run `kept`, and the place of those of this run. Then each directory of the store and
/// of a toolchain, an empty line, and the prefixes that no trace holds ([`Tracer::parts`]). `None` when a path is no line
/// of text.
pub(super) fn settings(c: bool, [own, kept, new]: [&Path; 3], (apart, outside): (&str, &str)) -> Option<OsString> {
    let line = |path: &Path| Some(path.to_str().filter(|path| !path.contains('\n'))?.to_owned());
    let (kind, own, kept, new) = (if c { "c" } else { "" }, line(own)?, line(kept)?, line(new)?);
    let text = format!("{kind}\n{own}\n{kept}\n{new}\n{apart}\n{outside}");
    (text.len() < SETTINGS).then(|| text.into())
}

/// The directory in `store` of the notes of the script of `package` with the variables `env`. Another Rust keeps it.
pub(super) fn notes(store: &Path, package: &Path, env: &[(OsString, OsString)]) -> PathBuf {
    const DECIDE: [&str; 5] = ["DEBUG", "HOST", "OPT_LEVEL", "PROFILE", "TARGET"];
    let decides =
        |name: &OsStr| name.as_bytes().starts_with(b"CARGO_FEATURE_") || DECIDE.iter().any(|one| name == *one);
    let mut env: Vec<_> = env.iter().filter(|(name, _)| decides(name)).collect();
    env.sort();
    let mut text = package.as_os_str().as_bytes().to_vec();
    for part in env.into_iter().flat_map(|(name, value)| [name, value]) {
        text.push(0);
        text.extend_from_slice(part.as_bytes());
    }
    store.join(crate::store::PROGRAMS).join(B3::of(&text).hex().digits(32))
}

/// Puts the notes `new` of a script that ended well in the place `kept` of those of its last run. A note that is lost
/// costs one compile.
pub(super) fn keep(new: &Path, kept: &Path) {
    if new.is_dir() {
        drop(fs::remove_dir_all(kept));
        drop(kept.parent().map(fs::create_dir_all));
        drop(fs::rename(new, kept));
    }
}

/// Each attempt writes its own notes. Only a restart of this action can read the private ones.
pub(super) fn pending(reports: &Path, index: usize, restart: bool) -> PathBuf {
    reports
        .join(format!("programs-{index}"))
        .join(if restart { "next" } else { "first" })
}

/// A script that lacked an input gets an empty `OUT_DIR` again. Keep its completed compiler results private until then.
/// A missing note or file costs one compile. The operation removes the private directory even on cancellation.
pub(super) fn restart(new: &Path, store: &Path, out: &Path) {
    if !new.is_dir() {
        return;
    }
    let Ok(relative) = out.strip_prefix(store) else { return };
    let previous = new.with_file_name("previous");
    let saved = previous.join(relative);
    let Some(parent) = saved.parent() else { return };
    drop(fs::remove_dir_all(&previous));
    drop(
        fs::rename(new, &previous)
            .and_then(|()| fs::create_dir_all(parent))
            .and_then(|()| fs::rename(out, saved)),
    );
}

/// Ends as the compiler that `args` name when the tracer started subrosa in its place.
pub fn serve(args: &[OsString]) -> Option<ExitCode> {
    let [role, settings, library, link, program, name, rest @ ..] = args else {
        return None;
    };
    #[cfg(target_os = "macos")]
    let selected = (role == "--sr-launch-program").then(|| super::link::launch(program, rest));
    #[cfg(not(target_os = "macos"))]
    let selected: Option<Command> = None;
    if role != ROLE && selected.is_none() {
        return None;
    }
    let command = || {
        let mut command = Command::new(program);
        command.arg0(name).args(rest);
        command
    };
    let tool = selected.as_ref().map(|command| command.get_program().to_owned());
    let compile = (|| {
        let (settings, outside) = settings.to_str()?.split_once("\n\n")?;
        let mut settings = settings.lines().skip(1);
        let [own, kept, new] = [settings.next()?, settings.next()?, settings.next()?].map(Path::new);
        let store = kept.parent()?.parent()?;
        let run: PathBuf = own.strip_prefix(store).ok()?.iter().take(2).collect();
        let unit = own.parent()?.file_name()?.to_str()?;
        Some(Compile {
            top: store.join(&run),
            names: [
                run.to_str()?.to_owned(),
                unit.to_owned(),
                object(rest).unwrap_or(unit).to_owned(),
            ],
            store,
            kept,
            new,
            apart: settings.collect(),
            outside,
            library: Path::new(library),
            link,
            program: Path::new(tool.as_deref().unwrap_or(program)),
            words: &args[5..],
        })
    })();
    if let Some(compile) = compile
        && let Some(key) = compile.key(selected.as_ref())
    {
        if let Some(said) = compile.saved(&key) {
            say(&said);
            return Some(ExitCode::SUCCESS);
        }
        // An error comes before the start of the compiler, so the compiler still starts one time.
        if let Ok(code) = compile.run(selected.unwrap_or_else(command), &key) {
            return Some(code);
        }
    }
    let error = crate::sys::process::replace(command());
    writeln!(io::stderr(), "error: cannot start `{}`: {error}", program.display()).unwrap_or_default();
    Some(ExitCode::from(127))
}

/// The hash of the directory of the source that the crate `cc` puts before the name of an object, `-o <hash>-<name>.o`.
fn object(args: &[OsString]) -> Option<&str> {
    let at = args.iter().position(|arg| arg == "-o")?;
    let (hash, _) = Path::new(args.get(at + 1)?).file_name()?.to_str()?.split_once('-')?;
    (hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(hash)
}

/// One start of a compiler.
struct Compile<'a> {
    /// The output directory of the run, which holds `OUT_DIR` and the private copy of a package of the store.
    top: PathBuf,
    /// The names that differ between two runs of one script: that of `top` below the store, that of the unit in it, and
    /// that of [`object`]. A compiler gives the names in its output without the store (`--remap-path-prefix`), so no
    /// other form of `top` shows in each output.
    names: [String; 3],
    store: &'a Path,
    /// The notes of the last run of the script, and the place of those of this run.
    kept: &'a Path,
    new: &'a Path,
    /// Each directory of the store and of a toolchain.
    apart: Vec<&'a str>,
    outside: &'a str,
    library: &'a Path,
    link: &'a OsStr,
    program: &'a Path,
    /// The name and the arguments of the program.
    words: &'a [OsString],
}

/// The result of one run.
struct Saved {
    /// The names of that run ([`Compile::names`]).
    names: [String; 3],
    /// Each input, by its name below the output directory of the run or by its absolute path.
    observed: Observed,
    /// Each file below that directory with its mode and its digest, or a directory with none.
    outputs: Vec<(OsString, Option<(u32, B3)>)>,
    /// The standard output and the standard error.
    said: [Vec<u8>; 2],
}

impl Compile<'_> {
    /// The key of the command, or `None` when it has no saved result. A script reads its environment with no call that
    /// the trace shows. An argument can name the standard input, or a file of more arguments. The directory for temporary
    /// files has another name in each run.
    fn key(&self, selected: Option<&Command>) -> Option<String> {
        let (cwd, temporary) = (env::current_dir().ok()?, env::temp_dir());
        let names = [
            b"/dev/stdin",
            b"/fd/".as_slice(),
            temporary.as_os_str().as_encoded_bytes(),
        ];
        // Each change of this file changes the version of observation, so it also names the form of a result.
        let mut text = crate::format::trace::OBSERVATION.to_le_bytes().to_vec();
        for part in [self.program.as_os_str(), cwd.as_os_str()]
            .into_iter()
            .chain(self.words.iter().map(OsString::as_os_str))
        {
            let part = part.as_encoded_bytes();
            if part == b"-" || part.starts_with(b"@") || names.iter().any(|name| find(part, name).is_some()) {
                return None;
            }
            text.extend_from_slice(&self.taken(part));
            text.push(0);
        }
        if trace::script(self.program.as_os_str().as_encoded_bytes()) {
            return None;
        }
        // This read of the whole environment is no event, so no variable of it becomes an input of the script.
        let mut unseen: Vec<_> = (env::vars_os())
            .filter(|(name, _)| UNSEEN.iter().any(|unseen| name == unseen))
            .collect();
        unseen.sort();
        // The Mac launcher selects the SDK and can add header and library search paths.
        if let Some(command) = selected {
            for (name, value) in command.get_envs() {
                unseen.push((name.to_owned(), value?.to_owned()));
            }
        }
        for (name, value) in unseen {
            text.extend_from_slice(name.as_encoded_bytes());
            text.push(b'=');
            text.extend_from_slice(self.valued(&name, value).as_bytes());
        }
        Some(B3::of(&text).hex().digits(64).to_owned())
    }

    /// `text` with a token in the place of each name of this run.
    fn taken<'t>(&self, text: &'t [u8]) -> Cow<'t, [u8]> {
        exchanged(text, self.names.each_ref().map(String::as_str), TOKENS)
    }

    /// Puts the outputs of the result of `key` in place, when each input is as it was. Gives what the compiler said.
    fn saved(&self, key: &str) -> Option<[Vec<u8>; 2]> {
        if self.new.ends_with("next") {
            let previous = self.new.with_file_name("previous");
            if let Some(note) = crate::sys::fs::fetched(&previous, key, BOUND) {
                return self.restore(key, &note, &previous);
            }
        }
        let note = crate::sys::fs::fetched(self.kept, key, BOUND)?;
        self.restore(key, &note, self.store)
    }

    /// Checks the inputs and each output of `note` below `store` before it restores a file.
    fn restore(&self, key: &str, note: &[u8], store: &Path) -> Option<[Vec<u8>; 2]> {
        let mut saved = Saved::decode(&mut Decoder::new(note))?;
        let last = std::mem::replace(&mut saved.names, self.names.clone());
        let [old, new] = [&last, &self.names].map(|names| names.each_ref().map(String::as_str));
        let place_of = |names, name: &OsStr| OsString::from_vec(exchanged(name.as_bytes(), TOKENS, names).into_owned());
        let held = (saved.observed.env.iter()).all(|(name, value)| self.variable(name) == *value)
            && (saved.observed.paths.iter())
                .all(|(name, look, value)| self.state(&place_of(new, name), *look, i64::MAX) == Some(*value));
        if !held {
            return None;
        }
        let mut outputs = Vec::with_capacity(saved.outputs.len());
        for (name, file) in &mut saved.outputs {
            let path = self.top.join(place_of(new, name));
            let Some((mode, digest)) = file else {
                outputs.push((path, None));
                continue;
            };
            // A file of the last run that is damaged or gone gives no result.
            let bytes = fs::read(store.join(old[0]).join(place_of(old, name))).ok()?;
            let bytes = Some(bytes).filter(|bytes| B3::of(bytes) == *digest)?;
            let given = exchanged(&bytes, old, new).into_owned();
            // Each place of an object is a count of bytes, so a name of another length would move the rest.
            if given.len() != bytes.len() {
                return None;
            }
            *digest = B3::of(&given);
            outputs.push((path, Some((*mode, given))));
        }
        if !outputs.iter().all(|(path, file)| place(path, file.as_ref()).is_ok()) {
            return None;
        }
        for text in &mut saved.said {
            *text = exchanged(text, old, new).into_owned();
        }
        self.note(key, &saved);
        Some(saved.said)
    }

    /// Notes the result of `key` for the next run.
    fn note(&self, key: &str, saved: &Saved) {
        let mut w = Writer::default();
        saved.encode(&mut w);
        crate::sys::fs::note_fetched(self.new, key, &w.finish());
    }

    /// Runs `command` under a trace of its own, and saves its result for `key`.
    fn run(&self, mut command: Command, key: &str) -> io::Result<ExitCode> {
        let mut prefix = self.link.to_owned();
        prefix.push("-");
        let at = |name: &str| {
            let mut path = prefix.clone();
            path.push(name);
            PathBuf::from(path)
        };
        let prefix = PathBuf::from(prefix.clone());
        let tracer = Tracer::nested(self.library, self.outside, &prefix);
        // The driver of a compiler leaves its own files there. No argument names the directory ([`Compile::key`]).
        let temporary = env::temp_dir();
        let observation = tracer.observation(&prefix, (None, Some(&temporary), None), None);
        let preload = crate::sys::process::prepare(&observation, env::var_os(PRELOAD).as_deref())?
            .ok_or_else(|| io::Error::other("the loader cannot name the tracer"))?;
        // A file keeps what the compiler says, and no process that it leaves behind can hold this one open.
        let files = [at("out"), at("err")];
        let out = File::create_new(&files[0])?;
        let same = |one: &fs::Metadata, other: &fs::Metadata| (one.dev(), one.ino()) == (other.dev(), other.ino());
        let [one, other] = [
            io::stdout().as_fd().try_clone_to_owned()?,
            io::stderr().as_fd().try_clone_to_owned()?,
        ]
        .map(|stream| File::from(stream).metadata());
        // One pipe can take both, and then holds their order.
        let error = match same(&one?, &other?) {
            true => out.try_clone()?,
            false => File::create_new(&files[1])?,
        };
        command.env(PRELOAD, preload).stdout(out).stderr(error);
        let (started, time) = (changes_from(), Instant::now());
        let status = command.status()?;
        let time = time.elapsed();
        let said = files.map(|file| fs::read(file).unwrap_or_default());
        say(&said);
        // The trace of the script takes each event here, also of a run with no saved result.
        let skip = (None, Some(temporary.as_path()), None);
        let trace = trace::read(
            &tracer,
            &prefix,
            (&self.top, None),
            &[],
            skip,
            (started, trace::Scope::Program),
        );
        // The trace of the script now holds each input of the run, so it needs no check that is for the note alone.
        // SAFETY: this process has one thread.
        #[expect(unsafe_code, reason = "the entry point of the tracer")]
        unsafe {
            crate::sys::tracer::Leave::find().leave(None);
        }
        if status.success()
            && time >= LEAST
            && let Some(saved) = self.result(&trace, started, said)
        {
            self.note(key, &saved);
        }
        Ok(ExitCode::from(status.code().map_or_else(
            || u8::try_from(128 + status.signal().unwrap_or(0)).unwrap_or(1),
            |code| u8::try_from(code).unwrap_or(1),
        )))
    }

    /// The result of the run with the trace `trace` that started at `started`. `None` when another run could give another
    /// one, or when an effect of it is no output below the output directory of the run.
    fn result(&self, trace: &Trace, started: i64, said: [Vec<u8>; 2]) -> Option<Saved> {
        if trace.purity != Purity::Tracked || trace.source || !trace.linked.is_empty() {
            return None;
        }
        let program = self.program.strip_prefix(&self.top).unwrap_or(self.program);
        let program = (program.as_os_str().to_owned(), Look::Content);
        let mut paths = Vec::with_capacity(trace.paths.len() + 1);
        for (name, look) in trace.paths.iter().chain([&program]) {
            paths.push((name.clone(), *look, self.state(name, *look, started)?));
        }
        if trace.drifted(&paths).is_some() {
            return None;
        }
        let token = |name: &OsStr| OsString::from_vec(self.taken(name.as_bytes()).into_owned());
        paths.iter_mut().for_each(|(name, ..)| *name = token(name));
        let names: BTreeSet<&str> = trace.variables.iter().map(String::as_str).collect();
        if names.contains("") || names.contains(trace::TABLE) {
            return None;
        }
        let env = names
            .into_iter()
            .map(|name| (name.to_owned(), self.variable(name)))
            .collect();
        let mut outputs = Vec::new();
        for name in &trace.written {
            let path = self.top.join(name);
            match fs::symlink_metadata(&path) {
                Ok(file) if path.starts_with(&self.top) && file.is_dir() => outputs.push((token(name), None)),
                Ok(file) if path.starts_with(&self.top) && file.is_file() => {
                    let bytes = fs::read(&path).ok().filter(|bytes| plain(bytes))?;
                    outputs.push((token(name), Some((file.mode() & 0o777, B3::of(&bytes)))));
                }
                // The compiler took its own temporary file away.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                _ => return None,
            }
        }
        outputs.sort_by(|(one, _), (other, _)| one.cmp(other));
        Some(Saved {
            names: self.names.clone(),
            observed: Observed { paths, env },
            outputs,
            said,
        })
    }

    /// What the input `name` is now as `look` takes it, or `Some(None)` when nothing is there. `None` for a file that
    /// changed after `before`, and for a look that no saved result can check.
    fn state(&self, name: &OsStr, look: Look, before: i64) -> Option<Option<B3>> {
        let path = self.top.join(name);
        let own = !Path::new(name).is_absolute();
        let changed = |file: &fs::Metadata| {
            file.ctime()
                .saturating_mul(1_000_000_000)
                .saturating_add(file.ctime_nsec())
        };
        let found = |path: &Path| match fs::metadata(path) {
            Ok(file) => Some(Some(file)),
            Err(error) if crate::engine::inputs::nameless(&error) => Some(None),
            Err(_) => None,
        };
        match look {
            // A script can write a file in the tick of the clock in which the compiler starts, which then reads it.
            Look::Content if own => {
                let bytes = fs::read(&path).ok()?;
                (changed(&found(&path)??) <= before).then(|| Some(B3::of(&self.taken(&bytes))))
            }
            Look::Content | Look::Entries if !own => {
                // The trace of the script takes the bytes of a file, or the names of a directory, only from these calls.
                match look {
                    Look::Content => drop(File::open(&path).ok()?),
                    _ => drop(fs::read_dir(&path).ok()?),
                }
                let file = found(&path)??;
                let identity = [
                    file.ino().to_le_bytes(),
                    file.size().to_le_bytes(),
                    changed(&file).to_le_bytes(),
                ];
                (changed(&file) < before).then(|| Some(B3::of(&identity.concat())))
            }
            Look::Kind => Some(found(&path)?.map(|file| B3::of(&[u8::from(file.is_dir())]))),
            Look::Search => {
                let (_, dirs) = env::vars_os().find(|(name, _)| name == "PATH")?;
                let place = env::split_paths(&dirs)
                    .map(|dir| dir.join(name))
                    .find(|path| path.is_file());
                Some(place.map(|path| B3::of(path.as_os_str().as_encoded_bytes())))
            }
            _ => None,
        }
    }

    /// The digest of the variable `name`, or `None` when it is unset. The directory for temporary files and the jobs of
    /// the build differ in each run, and no output holds them.
    fn variable(&self, name: &str) -> Option<B3> {
        let value = env::var_os(name)?;
        let own = trace::temporary(name) || matches!(name, "MAKEFLAGS" | "CARGO_MAKEFLAGS");
        (!own).then(|| self.valued(OsStr::new(name), value))
    }

    /// The digest of `value` of the variable `name`. A search path counts with no directory of a Rust toolchain, so
    /// another Rust keeps each result.
    fn valued(&self, name: &OsStr, value: OsString) -> B3 {
        let apart = |dir: &PathBuf| self.apart.iter().any(|apart| dir.starts_with(apart));
        let value = match name.to_str() {
            Some("PATH" | "LD_LIBRARY_PATH") => {
                env::join_paths(env::split_paths(&value).filter(|dir| !apart(dir))).unwrap_or(value)
            }
            _ => value,
        };
        B3::of(&self.taken(value.as_encoded_bytes()))
    }
}

impl Saved {
    fn encode(&self, w: &mut Writer<'_>) {
        self.names.iter().for_each(|name| name.encode(w));
        self.observed.encode(w);
        self.outputs.encode(w);
        self.said.iter().for_each(|text| w.bytes(text));
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            names: [Persist::decode(d)?, Persist::decode(d)?, Persist::decode(d)?],
            observed: Observed::decode(d)?,
            outputs: Persist::decode(d)?,
            said: [d.bytes()?.to_vec(), d.bytes()?.to_vec()],
        })
    }
}

/// `text` with the name of `to` in the place of each name of `from`.
fn exchanged<'t>(text: &'t [u8], from: [&str; 3], to: [&str; 3]) -> Cow<'t, [u8]> {
    let mut text = Cow::Borrowed(text);
    for (from, to) in from.into_iter().zip(to) {
        let (mut new, mut kept) = (Vec::new(), 0);
        while let Some(at) = find(&text[kept..], from.as_bytes()) {
            new.extend_from_slice(&text[kept..kept + at]);
            new.extend_from_slice(to.as_bytes());
            kept += at + from.len();
        }
        if kept != 0 {
            new.extend_from_slice(&text[kept..]);
            text = Cow::Owned(new);
        }
    }
    text
}

/// The first place of `name` in `text`. An empty name has none.
fn find(text: &[u8], name: &[u8]) -> Option<usize> {
    let first = name.first()?;
    let mut from = 0;
    while let Some(at) = text[from..].iter().position(|byte| byte == first) {
        from += at;
        if text[from..].starts_with(name) {
            return Some(from);
        }
        from += 1;
    }
    None
}

/// Whether each name of a run in `bytes` shows ([`exchanged`]): a text, or an object with no part that a
/// compiler compressed. A precompiled header is neither. It holds the times of its inputs, so no copy of it serves.
fn plain(bytes: &[u8]) -> bool {
    #[cfg(target_os = "linux")]
    if let Ok(compressed) = crate::format::log::elf::compressed(&mut io::Cursor::new(bytes)) {
        return !compressed && find(bytes, b".gnu.lto_").is_none();
    }
    // A 64-bit little-endian Mach-O object (MH_OBJECT) can hold compressed debug information or embedded bitcode.
    #[cfg(target_os = "macos")]
    if matches!(
        bytes,
        [0xcf, 0xfa, 0xed, 0xfe, 7 | 12, 0, 0, 1, _, _, _, _, 1, 0, 0, 0, ..]
    ) {
        return find(bytes, b"__zdebug_").is_none() && find(bytes, b"__LLVM").is_none();
    }
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

/// Makes the file `path` with its mode and its bytes, or a directory with none.
fn place(path: &Path, file: Option<&(u32, Vec<u8>)>) -> io::Result<()> {
    let Some((mode, bytes)) = file else {
        return fs::create_dir_all(path);
    };
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    File::options()
        .write(true)
        .create_new(true)
        .mode(*mode)
        .open(path)?
        .write_all(bytes)
}

/// Says the text of a compiler. A script that closed a stream needs none of it.
fn say([out, error]: &[Vec<u8>; 2]) {
    let mut stream = io::stdout();
    stream.write_all(out).and_then(|()| stream.flush()).unwrap_or_default();
    io::stderr().write_all(error).unwrap_or_default();
}
