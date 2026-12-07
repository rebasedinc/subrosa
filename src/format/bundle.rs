//! A test bundle of `sr test`: the plan of `sr test` for one target, and each file that its
//! run units need, so a host of that target that runs no compile runs its shards. It is a tar archive of
//! [`super::tar`] with no compression. Its first entry is the manifest, so a reader of the plan reads no byte of a file:
//! the records of the plan, one `bundle` record, and one `run-unit` record for each run unit, as JSON Lines. Each other
//! entry is a file of a run unit, named by the hex digits of the BLAKE3 digest of its bytes. A bundle comes from another
//! host, so its reader checks a digest of each part: the plan digest, the digest of the run units in the `bundle`
//! record, and the digest of each file. Each file that a run unit places stays below the target directory. A digest
//! shows that the bundle is intact, not who wrote it.

use std::{borrow::Cow, collections::BTreeSet};

use super::{
    ci::{self, Plan},
    json::{Event, Reader, Writer, object, record_type},
    tar,
};
use crate::digest::{B3, B3Stream};

/// The version of the bundle.
pub const VERSION: u64 = 1;
/// The directory of each entry of a bundle.
const ROOT: &str = "bundle";
/// The path of the manifest, the first entry, below [`ROOT`].
const MANIFEST: &str = "manifest.jsonl";
/// The directory of the files, below [`ROOT`]. It sorts after the manifest, as the paths of an archive of [`tar`] do.
const FILES: &str = "objects";

/// What a bundle holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    /// The plan of `sr test` whose run units it holds.
    pub plan: Plan,
    /// The target of each of its run units.
    pub target: String,
    /// The profile of each of its run units.
    pub profile: String,
    /// Each run unit, in the order of the plan.
    pub units: Vec<RunUnit>,
}

/// Where a path of a run unit starts on the host that runs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    /// The root of the project.
    Root,
    /// The target directory of the profile: `target/<profile>`, or `target/<triple>/<profile>`.
    Target,
}

impl Base {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Target => "target",
        }
    }
}

/// The value of a variable of a run unit: `before`, then the path `path` from `base` when the value holds one, then
/// `after`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    /// The text before the path, or the whole value.
    pub before: String,
    /// The path in the value, from its base, with `/` between its parts.
    pub at: Option<(Base, String)>,
    /// The text after the path.
    pub after: String,
}

/// An identity of a test: its package, its crate, its kind, and its name when it is known.
pub type Identity = ((String, String, String), Option<String>);

/// A file that a run unit needs: its place below the target directory, the digest of its bytes, and whether it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    /// Its place, from the target directory, with `/` between its parts.
    pub place: String,
    /// The BLAKE3 digest of its bytes, which names its entry.
    pub digest: B3,
    /// Whether it is a program.
    pub executable: bool,
}

/// One run unit of a bundle: a test binary of the plan, with what its run needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunUnit {
    /// The ID of the unit of its binary: that of the item of the plan that its run covers.
    pub unit: B3,
    /// The package of its binary.
    pub package: String,
    /// The crate of its binary.
    pub krate: String,
    /// The kind of the crate.
    pub kind: String,
    /// What runs its cases: `libtest` or `custom`.
    pub harness: String,
    /// Each feature of its unit, which keys its history.
    pub features: Vec<String>,
    /// Its working directory, from the root.
    pub dir: String,
    /// Its binary, from the target directory.
    pub binary: String,
    /// The runner of its target: its program as the manifest gives it, from the root unless
    /// it is absolute, and its arguments.
    pub runner: Option<(String, Vec<String>)>,
    /// Each file that goes to its place before the run unit starts.
    pub files: Vec<File>,
    /// Each variable that it takes beside those of subrosa and of the root `[env]`.
    pub env: Vec<(String, Value)>,
    /// The directories of dynamic libraries that come before those of the user, from the target directory.
    pub libraries: Vec<String>,
    /// The digest of the file of its list, for a libtest binary with no runner.
    pub inventory: Option<B3>,
    /// The result key of each action of its unit on the host that built it.
    pub results: Vec<B3>,
    /// Each test of its libtest binary that a `ui` crate replaces.
    pub replaced: Vec<String>,
    /// Its identities, by which the words and the groups of `[test]` take its cases: its package, its crate, its kind,
    /// and the name of a test when it is known.
    pub identities: Vec<Identity>,
}

/// The writer of the archive of one bundle into its output: its manifest, then each file, in the order of their
/// digests.
#[derive(Debug)]
pub struct Archive<W>(tar::Writer<W>);

impl<W: std::io::Write> Archive<W> {
    /// The archive of `bundle` into `out`, with its manifest.
    pub fn new(bundle: &Bundle, out: W) -> std::io::Result<Self> {
        let mut writer = tar::Writer::to(ROOT, out);
        let manifest = manifest(bundle);
        writer.copy(MANIFEST, false, (manifest.len() as u64, &mut manifest.as_bytes()))?;
        Ok(Self(writer))
    }

    /// Adds the file of `size` bytes named by its digest `digest`, whose body it copies from `body`.
    ///
    /// # Errors
    ///
    /// A digest that does not follow the one before it, an error of `body` or of the output, or a body of another size
    /// ([`tar::Writer::copy`]).
    pub fn file(&mut self, digest: B3, (size, body): (u64, &mut impl std::io::Read)) -> std::io::Result<()> {
        let path = format!("{FILES}/{}", digest.hex().digits(64));
        self.0.copy(&path, false, (size, body))
    }

    /// The output, after the end of the archive.
    pub fn finish(self) -> std::io::Result<W> {
        self.0.end()
    }
}

/// What a bundle gives, in order: its manifest, then each file and its bytes.
#[derive(Debug, PartialEq, Eq)]
pub enum Part<'a> {
    /// The manifest, whole.
    Manifest(Box<Bundle>),
    /// A file starts: the digest that names it.
    File(B3),
    /// Bytes of the file.
    Data(&'a [u8]),
}

/// Where the reader of a bundle is.
#[derive(Debug, Default)]
enum At {
    #[default]
    Start,
    /// In the manifest, with its bytes so far.
    Manifest(Vec<u8>),
    /// In a file: its digest, and the digest of its bytes so far.
    File(B3, Box<B3Stream>),
    /// Between files, or after the last one.
    Between,
}

/// The reader of one bundle: the manifest first, at most [`ci::BYTES`], then each file, whose bytes must give the
/// digest that names it. With `only`, it gives only the files of those digests, and checks no other: their bytes reach
/// no reader.
#[derive(Debug, Default)]
pub struct Unbundle {
    tar: tar::Reader,
    at: At,
    only: Option<BTreeSet<B3>>,
    /// Why the bundle is not intact, once a read found it.
    failed: Option<String>,
}

impl Unbundle {
    /// A reader that gives only the files of the digests `wanted`, after the manifest.
    #[must_use]
    pub fn only(wanted: BTreeSet<B3>) -> Self {
        Self {
            only: Some(wanted),
            ..Self::default()
        }
    }

    /// Reads `bytes` of the archive and gives each part to `sink`, in order.
    ///
    /// # Errors
    ///
    /// Why the bundle is not intact: an archive that breaks the format of [`tar`], a first entry that is no manifest, a
    /// manifest that is not intact ([`read_manifest`]), another entry, or a file whose bytes do not give its digest. The
    /// reader then takes no more bytes.
    pub fn read(&mut self, bytes: &[u8], sink: &mut impl FnMut(Part<'_>)) -> Result<(), String> {
        if let Some(why) = &self.failed {
            return Err(why.clone());
        }
        let (at, only) = (&mut self.at, self.only.as_ref());
        let mut failed = None;
        let read = self.tar.read(bytes, &mut |event| {
            if failed.is_none()
                && let Err(why) = step((at, only), event, sink)
            {
                failed = Some(why);
            }
        });
        let failed = match read {
            Err(error) => Some(format!("its archive does not read: {}", error.rule)),
            Ok(()) => failed,
        };
        match failed {
            Some(why) => Err(self.failed.insert(why).clone()),
            None => Ok(()),
        }
    }

    /// The input ended: the archive must end after the manifest, or after the last file.
    ///
    /// # Errors
    ///
    /// Why the bundle is not intact: an archive that ends inside an entry, or a bundle with no manifest.
    pub fn finish(&mut self, sink: &mut impl FnMut(Part<'_>)) -> Result<(), String> {
        if let Some(why) = &self.failed {
            return Err(why.clone());
        }
        self.tar
            .finish()
            .map_err(|error| format!("its archive does not read: {}", error.rule))?;
        match std::mem::take(&mut self.at) {
            At::Start => Err("it holds no manifest".to_owned()),
            At::Manifest(bytes) => {
                sink(Part::Manifest(Box::new(read_manifest(&bytes)?)));
                Ok(())
            }
            At::File(digest, stream) => ended(digest, &stream),
            At::Between => Ok(()),
        }
    }
}

/// Takes the `event` of the archive at `at`, and gives each part to `sink`: each file of `only`, or each file.
fn step(
    (at, only): (&mut At, Option<&BTreeSet<B3>>),
    event: tar::Event<'_>,
    sink: &mut impl FnMut(Part<'_>),
) -> Result<(), String> {
    match (std::mem::take(at), event) {
        (At::Start, tar::Event::Entry(entry)) if is(&entry, MANIFEST) => *at = At::Manifest(Vec::new()),
        (At::Start, tar::Event::Entry(_)) => return Err("its first entry is no manifest".to_owned()),
        (At::Manifest(mut bytes), tar::Event::Data(data)) => {
            if bytes.len() + data.len() > ci::BYTES {
                return Err(format!("its manifest holds more than {} bytes", ci::BYTES));
            }
            bytes.extend_from_slice(data);
            *at = At::Manifest(bytes);
        }
        (At::File(digest, mut stream), tar::Event::Data(data)) => {
            stream.update(data);
            sink(Part::Data(data));
            *at = At::File(digest, stream);
        }
        (held, tar::Event::Entry(entry)) => {
            match held {
                At::Manifest(bytes) => sink(Part::Manifest(Box::new(read_manifest(&bytes)?))),
                At::File(digest, stream) => ended(digest, &stream)?,
                At::Start | At::Between => {}
            }
            let named = (entry.kind == tar::Kind::File).then_some(entry.path).and_then(|path| {
                let path = std::str::from_utf8(path).ok()?;
                let hex = path
                    .strip_prefix(ROOT)?
                    .strip_prefix('/')?
                    .strip_prefix(FILES)?
                    .strip_prefix('/')?;
                format!("b3:{hex}").parse::<B3>().ok()
            });
            let Some(digest) = named else {
                return Err(format!(
                    "it holds an entry that is no file of a bundle: `{}`",
                    String::from_utf8_lossy(entry.path)
                ));
            };
            if only.is_none_or(|only| only.contains(&digest)) {
                sink(Part::File(digest));
                *at = At::File(digest, Box::default());
            } else {
                *at = At::Between;
            }
        }
        (held, tar::Event::End) => {
            match held {
                At::Manifest(bytes) => sink(Part::Manifest(Box::new(read_manifest(&bytes)?))),
                At::File(digest, stream) => ended(digest, &stream)?,
                At::Start => return Err("it holds no manifest".to_owned()),
                At::Between => {}
            }
            *at = At::Between;
        }
        (held, tar::Event::Data(_)) => *at = held,
    }
    Ok(())
}

/// Whether `entry` is the file `name` of the bundle.
fn is(entry: &tar::Entry<'_>, name: &str) -> bool {
    entry.kind == tar::Kind::File && entry.path == format!("{ROOT}/{name}").as_bytes()
}

/// `Err` when the bytes of the file `digest`, which gave `stream`, give another digest.
fn ended(digest: B3, stream: &B3Stream) -> Result<(), String> {
    match stream.digest() == digest {
        true => Ok(()),
        false => Err(format!("the bytes of its file `{digest}` give another digest")),
    }
}

/// The manifest of `bundle`: the records of its plan, its `bundle` record, and the `run-unit` record of each run unit.
#[must_use]
pub fn manifest(bundle: &Bundle) -> String {
    let units: String = bundle.units.iter().map(RunUnit::line).collect();
    let mut w = Writer::new();
    w.object_start();
    w.key("type");
    w.string("bundle");
    w.key("version");
    w.u64(VERSION);
    w.key("plan");
    w.b3(&bundle.plan.digest());
    w.key("target");
    w.string(&bundle.target);
    w.key("profile");
    w.string(&bundle.profile);
    w.key("units");
    w.b3(&sealed((&bundle.target, &bundle.profile), units.as_bytes()));
    w.object_end();
    bundle.plan.lines() + &w.finish() + "\n" + &units
}

/// The digest of the run units of a bundle of the target and the profile `of`, whose `run-unit` records are `units`,
/// each with its line end: the BLAKE3 digest of a JSON array of the target and the profile, a line end, and `units`.
fn sealed((target, profile): (&str, &str), units: &[u8]) -> B3 {
    let mut w = Writer::new();
    w.array_start();
    w.string(target);
    w.string(profile);
    w.array_end();
    let mut stream = B3Stream::default();
    for part in [w.finish().as_bytes(), b"\n", units] {
        stream.update(part);
    }
    stream.digest()
}

impl RunUnit {
    /// Its `run-unit` record, with its line end.
    fn line(&self) -> String {
        let mut w = Writer::new();
        w.object_start();
        w.key("type");
        w.string("run-unit");
        w.key("unit");
        w.b3(&self.unit);
        for (key, text) in [
            ("package", &self.package),
            ("crate", &self.krate),
            ("kind", &self.kind),
            ("harness", &self.harness),
        ] {
            w.key(key);
            w.string(text);
        }
        w.key("features");
        w.strings(&self.features);
        for (key, text) in [("dir", &self.dir), ("binary", &self.binary)] {
            w.key(key);
            w.string(text);
        }
        w.key("runner");
        match &self.runner {
            None => w.null(),
            Some((program, args)) => {
                w.object_start();
                w.key("program");
                w.string(program);
                w.key("args");
                w.strings(args);
                w.object_end();
            }
        }
        w.key("files");
        w.array_start();
        for file in &self.files {
            w.object_start();
            w.key("place");
            w.string(&file.place);
            w.key("file");
            w.b3(&file.digest);
            w.key("executable");
            w.bool(file.executable);
            w.object_end();
        }
        w.array_end();
        w.key("env");
        w.array_start();
        for (name, value) in &self.env {
            w.object_start();
            w.key("name");
            w.string(name);
            w.key("before");
            w.string(&value.before);
            if let Some((base, path)) = &value.at {
                w.key(base.as_str());
                w.string(path);
            }
            w.key("after");
            w.string(&value.after);
            w.object_end();
        }
        w.array_end();
        w.key("libraries");
        w.strings(&self.libraries);
        w.key("inventory");
        match self.inventory {
            Some(digest) => w.b3(&digest),
            None => w.null(),
        }
        w.key("results");
        ci::digests(&mut w, &self.results);
        w.key("replaced");
        w.strings(&self.replaced);
        w.key("identities");
        w.array_start();
        for ((package, krate, kind), name) in &self.identities {
            w.array_start();
            for text in [package, krate, kind] {
                w.string(text);
            }
            match name {
                Some(name) => w.string(name),
                None => w.null(),
            }
            w.array_end();
        }
        w.array_end();
        w.object_end();
        w.finish() + "\n"
    }
}

/// Whether `head`, the first bytes of a file, start a bundle: an archive whose first entry is its manifest.
#[must_use]
pub fn starts(head: &[u8]) -> bool {
    head.starts_with(format!("{ROOT}/{MANIFEST}\0").as_bytes())
}

/// The bundle of the manifest `bytes`: the plan that its records give ([`ci::read`]), its one `bundle` record, and each
/// `run-unit` record. `Err` names why it is not intact: a plan that is not intact, no `bundle` record or two, another
/// version, a `bundle` record of another plan, run units that do not give its digest, a record of another shape, a run
/// unit of no test item of the plan or of the unit of another one, a file that leaves the target directory, a place of
/// two files, or a binary that its run unit does not place.
pub fn read_manifest(bytes: &[u8]) -> Result<Bundle, String> {
    let plan = ci::read(bytes)?;
    let (mut header, mut units, mut lines) = (None, Vec::new(), Vec::new());
    for (at, line) in bytes.split(|&byte| byte == b'\n').enumerate() {
        let shape = || format!("line {} is no record of a bundle", at + 1);
        match record_type(line).as_deref() {
            Some("bundle") if header.is_none() => header = Some(bundled(line).ok_or_else(shape)?),
            Some("bundle") => return Err(format!("line {} is a second `bundle` record", at + 1)),
            Some("run-unit") => {
                units.push(run_unit(line).ok_or_else(shape)?);
                lines.extend_from_slice(line);
                lines.push(b'\n');
            }
            _ => {}
        }
    }
    let Some((version, digest, (target, profile), sealed_as)) = header else {
        return Err("it holds no `bundle` record".to_owned());
    };
    if version != VERSION {
        return Err(format!(
            "it is of version {version}, and this subrosa reads version {VERSION}"
        ));
    }
    if digest != plan.digest() {
        return Err("its `bundle` record names another plan".to_owned());
    }
    if sealed((&target, &profile), &lines) != sealed_as {
        return Err("its run units do not give the digest of its `bundle` record".to_owned());
    }
    let mut places: std::collections::BTreeMap<&str, B3> = std::collections::BTreeMap::new();
    for (at, unit) in units.iter().enumerate() {
        let tested =
            |item: &ci::Item| item.obligation == "test" && item.unit.as_ref().is_some_and(|of| of.id == unit.unit);
        if !plan.items.iter().any(tested) {
            return Err(format!("run unit {} covers no test item of the plan", at + 1));
        }
        if units[..at].iter().any(|before| before.unit == unit.unit) {
            return Err(format!("run unit {} is of the unit of an earlier one", at + 1));
        }
        if !unit.files.iter().all(|file| relative(&file.place)) {
            return Err(format!(
                "run unit {} places a file outside its target directory",
                at + 1
            ));
        }
        if !unit.files.iter().any(|file| file.place == unit.binary) {
            return Err(format!("run unit {} does not place its binary", at + 1));
        }
        for file in &unit.files {
            if *places.entry(&file.place).or_insert(file.digest) != file.digest {
                return Err(format!("two files take the place `{}`", file.place));
            }
        }
    }
    Ok(Bundle {
        plan,
        target,
        profile,
        units,
    })
}

/// Whether `path` is a relative path of one or more parts, each a name: no empty part, no `.`, and no `..`. So a file
/// that a bundle places stays below its base on each host.
fn relative(path: &str) -> bool {
    path.split('/')
        .all(|part| !matches!(part, "" | "." | "..") && !part.contains(['\\', ':']))
}

/// The version, the plan digest, the target and the profile, and the digest of the run units of the `bundle` record
/// on `line`.
fn bundled(line: &[u8]) -> Option<(u64, B3, (String, String), B3)> {
    let mut reader = object(line)?;
    let (mut version, mut plan, mut target, mut profile, mut units) = (None, None, None, None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "type" => drop(reader.next_string::<Cow<'_, str>>()?),
            "version" => version = Some(reader.next_u64()?),
            "plan" => plan = Some(reader.next_parsed()?),
            "target" => target = Some(reader.next_string()?),
            "profile" => profile = Some(reader.next_string()?),
            "units" => units = Some(reader.next_parsed()?),
            _ => return None,
        }
    }
    matches!(reader.next_event(), Ok(None)).then_some((version?, plan?, (target?, profile?), units?))
}

fn run_unit(line: &[u8]) -> Option<RunUnit> {
    let mut reader = object(line)?;
    let (mut unit, mut package, mut krate, mut kind, mut harness) = (None, None, None, None, None);
    let (mut features, mut dir, mut binary, mut runner, mut files) = (None, None, None, None, None);
    let (mut env, mut libraries, mut inventory, mut results) = (None, None, None, None);
    let (mut replaced, mut identities) = (None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "type" => drop(reader.next_string::<Cow<'_, str>>()?),
            "unit" => unit = Some(reader.next_parsed()?),
            "package" => package = Some(reader.next_string()?),
            "crate" => krate = Some(reader.next_string()?),
            "kind" => kind = Some(reader.next_string()?),
            "harness" => harness = Some(reader.next_string()?),
            "features" => features = Some(reader.next_strings()?),
            "dir" => dir = Some(reader.next_string()?),
            "binary" => binary = Some(reader.next_string()?),
            "runner" => runner = Some(read_runner(&mut reader)?),
            "files" => files = Some(read_files(&mut reader)?),
            "env" => env = Some(read_env(&mut reader)?),
            "libraries" => libraries = Some(reader.next_strings()?),
            "inventory" => {
                inventory = Some(match reader.next_nullable::<Cow<'_, str>>()? {
                    Some(text) => Some(text.parse().ok()?),
                    None => None,
                });
            }
            "results" => results = Some(ci::read_digests(&reader.next_strings()?)?),
            "replaced" => replaced = Some(reader.next_strings()?),
            "identities" => identities = Some(read_identities(&mut reader)?),
            _ => return None,
        }
    }
    matches!(reader.next_event(), Ok(None)).then_some(())?;
    Some(RunUnit {
        unit: unit?,
        package: package?,
        krate: krate?,
        kind: kind?,
        harness: harness?,
        features: features?,
        dir: dir?,
        binary: binary?,
        runner: runner?,
        files: files?,
        env: env?,
        libraries: libraries?,
        inventory: inventory?,
        results: results?,
        replaced: replaced?,
        identities: identities?,
    })
}

/// The runner of a `run-unit` record: `null`, or its program and its arguments.
fn read_runner(reader: &mut Reader<'_>) -> Option<Option<(String, Vec<String>)>> {
    match reader.next_event().ok()?? {
        Event::Null => return Some(None),
        Event::ObjectStart => {}
        _ => return None,
    }
    let (mut program, mut args) = (None, None);
    while let Some(key) = reader.next_key()? {
        match &*key {
            "program" => program = Some(reader.next_string()?),
            "args" => args = Some(reader.next_strings()?),
            _ => return None,
        }
    }
    Some(Some((program?, args?)))
}

fn read_files(reader: &mut Reader<'_>) -> Option<Vec<File>> {
    (reader.next_event().ok()?? == Event::ArrayStart).then_some(())?;
    reader.array(|reader, event| {
        (event == Event::ObjectStart).then_some(())?;
        let (mut place, mut digest, mut executable) = (None, None, None);
        while let Some(key) = reader.next_key()? {
            match &*key {
                "place" => place = Some(reader.next_string()?),
                "file" => digest = Some(reader.next_parsed()?),
                "executable" => executable = Some(reader.next_bool()?),
                _ => return None,
            }
        }
        Some(File {
            place: place?,
            digest: digest?,
            executable: executable?,
        })
    })
}

fn read_env(reader: &mut Reader<'_>) -> Option<Vec<(String, Value)>> {
    (reader.next_event().ok()?? == Event::ArrayStart).then_some(())?;
    reader.array(|reader, event| {
        (event == Event::ObjectStart).then_some(())?;
        let (mut name, mut before, mut at, mut after) = (None, None, None, None);
        while let Some(key) = reader.next_key()? {
            match &*key {
                "name" => name = Some(reader.next_string()?),
                "before" => before = Some(reader.next_string()?),
                "after" => after = Some(reader.next_string()?),
                "root" | "target" if at.is_none() => {
                    let base = if key == "root" { Base::Root } else { Base::Target };
                    at = Some((base, reader.next_string()?));
                }
                _ => return None,
            }
        }
        let value = Value {
            before: before?,
            at,
            after: after?,
        };
        Some((name?, value))
    })
}

fn read_identities(reader: &mut Reader<'_>) -> Option<Vec<Identity>> {
    (reader.next_event().ok()?? == Event::ArrayStart).then_some(())?;
    reader.array(|reader, event| {
        (event == Event::ArrayStart).then_some(())?;
        let (package, krate, kind) = (reader.next_string()?, reader.next_string()?, reader.next_string()?);
        let name = reader.next_nullable()?;
        (reader.next_event().ok()?? == Event::ArrayEnd).then_some(((package, krate, kind), name))
    })
}

#[cfg(test)]
mod tests;
