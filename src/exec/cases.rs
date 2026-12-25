//! Compile-fail cases: the run unit of each crate of kind `ui`. It starts no process. It renders the
//! diagnostics of the compile of its case, normalizes them as trybuild writes its expected files, and compares them with
//! `<case>.stderr`.

mod trybuild;

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{Blob, Case, Tested, action::Exec, recorded, store_error};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder},
    format::{rustc::Reported, toml::quote},
    model::Interner,
    plan::{Input, Place},
    store::{Operation, Store},
    sys::rt,
};

/// The crate name of each compile-fail case: that of the first case of a project of trybuild, which its normalization
/// takes for `$CRATE`. So rustc names the crate of a case as it names it for trybuild.
pub(crate) const CASE_CRATE: &str = "trybuild000";

/// The directory of the project of trybuild below the root: a case of the package `<package>` builds in
/// `<root>/target/tests/trybuild/<package>`, as the package `<package>-tests` of version 0.0.0. So
/// `CARGO_MANIFEST_DIR` of a case names it, as trybuild gives it, and a macro can name a file from there.
pub(crate) const PROJECT: &str = "target/tests/trybuild";

/// Creates the project of trybuild of [`Exec::project`]: its directory and its `Cargo.toml`. Each case of a package has
/// the same project, and a macro of another case can read the manifest now, so an equal manifest stays.
pub(super) fn create((dir, manifest): &(PathBuf, String)) -> io::Result<()> {
    if std::fs::read(dir.join("Cargo.toml")).is_ok_and(|held| held == manifest.as_bytes()) {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    crate::sys::fs::write_whole(dir, "Cargo.toml", manifest.as_bytes())
}

/// The name of the root in the compile of a compile-fail case: rustc compiles the absolute path of the case, as Cargo
/// gives it to trybuild, with `--remap-path-prefix=<root>=<sr-root>`. So rustc names each file of the
/// case after the marker, also in a message, and its run replaces the marker with the root. A line of source holds no
/// marker, so it stays as written.
pub(crate) const CASE_ROOT: &str = "<sr-root>";

/// The expected file of a compile-fail case that `sr test --bless` writes: its path, the digest of the
/// bytes that the run read there, or `None` where it found no file, and its new text.
#[derive(Debug)]
pub struct Blessed {
    /// The file.
    pub path: PathBuf,
    /// The digest of the bytes that the run read, or `None` for a new file.
    pub base: Option<B3>,
    /// The normalized diagnostics of the compile.
    pub text: String,
}

/// The run of a compile-fail case, with what it reads: the diagnostics of its compile, else where the store keeps them,
/// and its expected file.
#[derive(Debug)]
pub(super) struct CaseRun {
    /// The diagnostics of the compile, when this build took its result.
    diagnostics: Option<Vec<Reported>>,
    /// The store, the workspace, and the invocation and observed digests of the result of the compile.
    record: (Store, Arc<str>, Option<(B3, B3)>),
    /// The directory of the package from the root, and the file of the case from the package, each with `/`.
    package: String,
    path: String,
    /// The root, absolute with `/` at its end.
    root: String,
    /// Each path dependency of the case outside the workspace: its name, and its directory, absolute with `/` at its end.
    dependencies: Vec<(String, String, trybuild::Normalization)>,
    /// Each directory of the store that rustc can name, with `/`, and the directory that Cargo gives in its place.
    places: Vec<(String, String)>,
    /// The host of the compiler and comparison.
    host: String,
    /// `<case>.stderr`.
    expected: PathBuf,
}

impl Exec<'_> {
    /// The project of trybuild where the case of `unit` builds: its directory, and its `Cargo.toml` with
    /// what trybuild writes there for a macro to read. Its package is `<package>-tests` of version 0.0.0, with the
    /// edition of the case. Each library that the case links is a dependency, in the order of their names: that of the
    /// package by the name of the package and its path, as trybuild names it, and each other one by its crate name, its
    /// package, and its path or version. So uniffi finds the name of the package, and a lookup of a dependency, as that
    /// of proc-macro-crate, finds its name.
    pub(super) fn project(&self, names: &Interner, unit: usize) -> (PathBuf, String) {
        let u = &self.units.units[unit];
        let package = names.text(u.package);
        let mut text = format!(
            "[package]\nname = {}\nversion = \"0.0.0\"\nedition = \"{}\"\npublish = false\n\n[dependencies]\n",
            quote(&format!("{package}-tests")),
            u.edition.as_str()
        );
        let mut dependencies = Vec::new();
        for input in &u.inputs {
            let Input::Link { name, unit: library } = *input else {
                continue;
            };
            let l = &self.units.units[library.index()];
            let path = || quote(&self.package_dir(library.index(), names).to_string_lossy());
            let (name, place) = match l.place {
                _ if l.package == u.package => (package, format!("path = {}", path())),
                Place::Member | Place::Path => (names.text(name), format!("path = {}", path())),
                Place::Store { .. } | Place::Git { .. } => {
                    let version = format!("={}", self.lowering.version(library.index()));
                    (names.text(name), format!("version = {}", quote(&version)))
                }
            };
            let dependency = quote(names.text(l.package));
            dependencies.push(format!("{name} = {{ package = {dependency}, {place} }}\n"));
        }
        // trybuild writes its dependencies in the order of their names.
        dependencies.sort_unstable();
        text.extend(dependencies);
        (self.root.join(PROJECT).join(package), text)
    }

    /// The run of the compile-fail case that the unit `unit` compiles.
    pub(super) fn case(&self, names: &Interner, unit: usize) -> CaseRun {
        let u = &self.units.units[unit];
        let path = names.text(u.path).to_owned();
        let done = self.done[unit].as_ref().map(|done| (done.invocation, done.observed));
        let dir = |path: PathBuf| format!("{}/", path.to_string_lossy().trim_end_matches(['/', '\\']));
        let dependencies = (u.inputs.iter())
            .filter_map(|input| match *input {
                Input::Link { name, unit } => Some((name, unit.index())),
                _ => None,
            })
            .filter(|&(_, library)| self.units.units[library].place == Place::Path)
            .map(|(name, library)| {
                let dir = dir(self.package_dir(library, names));
                (
                    names.text(name).to_owned(),
                    dir,
                    trybuild::Normalization::PathDependencies,
                )
            })
            .collect();
        let root = dir(self.root.clone());
        // A source of a registry is in the registry of Cargo, and the output of a build script in `target/` of the root.
        let registry = (self.units.units.iter().enumerate())
            .filter(|(_, unit)| matches!(unit.place, Place::Store { .. }))
            .map(|(at, unit)| {
                let cargo = format!("{}-{}", names.text(unit.package), self.lowering.version(at));
                (self.package_dir(at, names), format!("{CARGO}{cargo}/"))
            });
        let outputs = (self.lowering.package.len()..self.lowering.len()).filter_map(|run| {
            let script = &self.units.units[self.lowering.unit(run).0];
            let out = format!("{root}target/debug/build/{}-{HASH}/out/", names.text(script.package));
            Some((self.out_dir(names, run, &self.store.path(self.dir(run)?)), out))
        });
        let store_out = self.store.path("out");
        let outputs = outputs.flat_map(|(physical, cargo)| {
            let versioned = physical
                .strip_prefix(&store_out)
                .ok()
                .map(|below| self.root.join(crate::toolchain::lower::GENERATED_PREFIX).join(below));
            std::iter::once((physical, cargo.clone())).chain(versioned.map(|path| (path, cargo)))
        });
        let mut places: Vec<(String, String)> = (registry.chain(outputs))
            .map(|(place, cargo)| (dir(place).replace('\\', "/"), cargo))
            .collect();
        places.sort_unstable();
        places.dedup();
        CaseRun {
            diagnostics: self.cases.get(&unit).cloned(),
            record: (self.store.clone(), self.workspace.clone(), done),
            host: self.compiler(unit).host.clone(),
            package: names.text(u.dir).to_owned(),
            expected: self.package_dir(unit, names).join(&path).with_extension("stderr"),
            path,
            root,
            dependencies,
            places,
        }
    }
}

/// Why a compile-fail case failed: the reason of its status SR5052, whether `--bless` writes the file that fixes it, the
/// output that shows it, and that output as a blob of the store once the run keeps it.
struct Mismatch {
    reason: String,
    bless: bool,
    output: String,
    blob: Option<Blob>,
}

impl CaseRun {
    /// Gives `tested` its one case, by the file of the case: `passed` when the compile failed and the expected file
    /// holds its normalized diagnostics. With `bless`, a file that is missing or differs takes them, and the case
    /// passes. Else it fails with the status SR5052, which gives the reason. Its output is the diff of the file against
    /// them, the note that the case compiled, or them where the file is missing. The output is a blob of the store in
    /// `operation`.
    pub(super) async fn tested(
        self,
        runtime: &rt::Context,
        mut tested: Tested,
        (store, operation): (Store, Option<Arc<Operation>>),
        bless: bool,
    ) -> Tested {
        let name = self.path.clone();
        let compared = move || {
            let mut coverage = None;
            let (case, blessed, mut mismatch) = self.compare(bless, &mut coverage)?;
            if let (Some(mismatch), Some(operation)) = (&mut mismatch, operation) {
                let (digest, path) = operation.blob(&store, &mut mismatch.output.as_bytes())?;
                mismatch.blob = Some(Blob { digest, path });
            }
            Ok((case, blessed, mismatch, coverage))
        };
        match runtime.blocking(0, compared).await {
            Ok((case, blessed, mismatch, coverage)) => {
                tested.ui_coverage = coverage;
                tested.cases = vec![(name, case)];
                tested.blessed = blessed;
                if let Some(Mismatch {
                    reason, bless, blob, ..
                }) = mismatch
                {
                    tested.stderr = blob;
                    let error = Diagnostic::error("SR5052", format!("{} fails: {reason}", tested.case(0)));
                    tested.status = Err(match bless {
                        true => error.help("run `sr test --bless` to write the file, when the diagnostics are right"),
                        false => error,
                    });
                }
            }
            Err(error) => {
                tested.cases = vec![(name, Case::Failed)];
                tested.status = Err(store_error(&error));
            }
        }
        tested
    }

    /// Reads the diagnostics from this compile or its stored result.
    fn diagnostics(&mut self) -> io::Result<Vec<Reported>> {
        Ok(match self.diagnostics.take() {
            Some(diagnostics) => diagnostics,
            None => {
                let (store, workspace, done) = &self.record;
                let record = done.and_then(|done| recorded(store, done, workspace));
                record
                    .ok_or_else(|| io::Error::other(format!("the store holds no result of `{}`", self.path)))?
                    .diagnostics
            }
        })
    }

    /// Identifies every input to this version of the compile-fail comparison on this host.
    /// A different compiler action, diagnostic, path mapping, or expected file requires execution.
    fn coverage(&self, diagnostics: &[Reported], expected: &[u8]) -> Option<B3> {
        let (invocation, observed) = self.record.2?;
        let mut key = Encoder::new(Domain::Case);
        key.str("compile-fail coverage v1");
        for field in [&self.host, &self.root, &self.package, &self.path] {
            key.str(field);
        }
        key.digest(&invocation);
        key.digest(&observed);
        key.seq(&self.dependencies, |key, (name, dir, normalization)| {
            key.str(name);
            key.str(dir);
            key.u8(*normalization as u8);
        });
        key.seq(&self.places, |key, (place, dir)| {
            key.str(place);
            key.str(dir);
        });
        key.seq(diagnostics, |key, diagnostic| {
            key.bool(diagnostic.is_error());
            key.bool(diagnostic.renders());
            key.str(diagnostic.json());
        });
        key.bytes(expected);
        Some(key.finish())
    }

    /// Checks the current inputs before runner admission. Read errors require the normal comparison.
    pub(super) fn observed(mut self) -> Option<B3> {
        use std::io::Read;
        const LIMIT: usize = 16 << 20;
        let diagnostics = self.diagnostics().ok()?;
        let mut expected = Vec::new();
        std::fs::File::open(&self.expected)
            .ok()?
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut expected)
            .ok()?;
        (expected.len() <= LIMIT).then(|| self.coverage(&diagnostics, &expected))?
    }

    /// The outcome of the case, the expected file that `--bless` writes when `bless` holds, and why a case fails. It
    /// blocks.
    fn compare(
        mut self,
        bless: bool,
        coverage: &mut Option<B3>,
    ) -> io::Result<(Case, Option<Blessed>, Option<Mismatch>)> {
        let diagnostics = self.diagnostics()?;
        if !diagnostics.iter().any(Reported::is_error) {
            let mismatch = Mismatch {
                reason: "it compiled".to_owned(),
                bless: false,
                output: "The case compiled, but a compile-fail case must not compile.\n".to_owned(),
                blob: None,
            };
            return Ok((Case::Failed, None, Some(mismatch)));
        }
        // trybuild takes each message of rustc once, and no note of level `failure-note`.
        let (mut seen, mut rendered) = (Vec::new(), Vec::new());
        for reported in diagnostics.iter().filter(|reported| reported.renders()) {
            if seen.contains(&reported.json()) {
                continue;
            }
            seen.push(reported.json());
            let text = crate::cli::render::uncolored(&reported.rendered());
            if !FAILURE_NOTES.iter().any(|note| text.starts_with(note)) {
                rendered.push(text);
            }
        }
        let variations = self.normalize(&rendered);
        let text = variations.last().cloned().unwrap_or_default();
        let file = Path::new(&self.path).with_extension("stderr");
        let file = file.display();
        let expected = match std::fs::read(&self.expected) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                let mismatch = Mismatch {
                    reason: format!("`{file}` does not read"),
                    bless: false,
                    output: format!("`{file}` does not read: {error}\n"),
                    blob: None,
                };
                return Ok((Case::Failed, None, Some(mismatch)));
            }
        };
        let read = expected
            .as_deref()
            .map(|bytes| String::from_utf8_lossy(bytes).replace("\r\n", "\n"));
        Ok(match read {
            Some(read) if variations.contains(&read) => {
                *coverage = expected.as_deref().and_then(|bytes| self.coverage(&diagnostics, bytes));
                (Case::Passed, None, None)
            }
            _ if bless => {
                let base = expected.as_deref().map(B3::of);
                let blessed = Blessed {
                    path: self.expected,
                    base,
                    text,
                };
                (Case::Passed, Some(blessed), None)
            }
            Some(read) => {
                let output = format!(
                    "`{file}` differs from the diagnostics (`-` the file, `+` the diagnostics):\n{}",
                    diff(&read, &text)
                );
                let reason = format!("its diagnostics differ from `{file}`");
                (
                    Case::Failed,
                    None,
                    Some(Mismatch {
                        reason,
                        bless: true,
                        output,
                        blob: None,
                    }),
                )
            }
            None => {
                let output =
                    format!("No file `{file}` holds the expected diagnostics. `sr test --bless` writes these:\n{text}");
                let reason = format!("`{file}` is missing");
                (
                    Case::Failed,
                    None,
                    Some(Mismatch {
                        reason,
                        bless: true,
                        output,
                        blob: None,
                    }),
                )
            }
        })
    }
}

/// The starts of the notes of rustc of level `failure-note`, which name `rustc --explain`.
const FAILURE_NOTES: [&str; 2] = [
    "Some errors have detailed explanations: ",
    "For more information about ",
];

impl CaseRun {
    /// Each text that `<case>.stderr` can hold for the diagnostics `rendered` of the compile of the case ([`variations`]).
    fn normalize(&self, rendered: &[String]) -> Vec<String> {
        let source_dir = format!(
            "{}{}{}",
            self.root,
            self.package,
            if self.package.is_empty() { "" } else { "/" }
        );
        let target_dir = format!("{}target/", self.root);
        let context = trybuild::Context {
            krate: CASE_CRATE,
            source_dir: &source_dir,
            workspace: &self.root,
            input_file: &self.path,
            target_dir: &target_dir,
            path_dependencies: &self.dependencies,
        };
        variations(rendered, &context, &self.places)
    }
}

/// The directory of the sources of crates.io in the cache of Cargo. trybuild drops the place of the cache and the 16
/// hex digits of the index.
const CARGO: &str = "/cargo/registry/src/index.crates.io-0000000000000000/";

/// The 16 hex digits of the directory of a build script of Cargo, which trybuild drops.
const HASH: &str = "0000000000000000";

/// Each text that `<case>.stderr` can hold for the diagnostics `rendered` of the compile of the case of `context`, with
/// no color: each variation of trybuild, the one that `--bless` writes last. Each variation of a diagnostic follows
/// those of the diagnostics before it, after a blank line.
fn variations(rendered: &[String], context: &trybuild::Context<'_>, places: &[(String, String)]) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for diagnostic in rendered {
        let diagnostic = absolute(diagnostic, context.workspace, places);
        for (at, variation) in trybuild::variations(&diagnostic, context).into_iter().enumerate() {
            match all.get_mut(at) {
                Some(text) => {
                    if !text.is_empty() && !variation.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&variation);
                }
                None => all.push(variation),
            }
        }
    }
    all
}

/// The diagnostic `text` as trybuild gets it from Cargo, which gives rustc absolute paths. rustc names each file of the
/// case after [`CASE_ROOT`], which becomes the root `root`. It names each other path below the root from the root, as
/// the file of a library of a member, so such a path becomes absolute: after `-->` or `:::` and each space after it, and
/// in a span of a message, a `.rs` file with a `/` in it before `:<line>`. A line of source stays as written. rustc
/// names a span of a short message by the name of its file alone, which stays. A file in a directory of the store of
/// `places`, after `-->` or `:::`, takes the directory that Cargo gives in its place, also when the store is below the
/// root and rustc names the file from the root.
fn absolute(text: &str, root: &str, places: &[(String, String)]) -> String {
    let relative =
        |path: &str| !path.is_empty() && !path.starts_with(['/', '\\', '$', '<']) && path.get(1..2) != Some(":");
    let text = text.replace(CASE_ROOT, root.strip_suffix('/').unwrap_or(root));
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let indent = line.len() - line.trim_start().len();
        let after = line.get(indent..).unwrap_or_default();
        if let Some(rest) = ["--> ", "::: "].iter().find_map(|arrow| after.strip_prefix(arrow)) {
            // rustc sets two spaces before the file of a suggestion in another file, and Cargo gives that line absolute.
            let path = rest.trim_start_matches(' ');
            out.push_str(line.get(..line.len() - path.len()).unwrap_or_default());
            // A crate can name a file below the root by its absolute path, as a file of `OUT_DIR` in a store below the
            // root. The remap of the root then gives it the name `./<path>`.
            let below = path.strip_prefix("./").or_else(|| path.strip_prefix(".\\"));
            let path = match relative(path) {
                true => format!("{root}{}", below.unwrap_or(path)),
                false => path.to_owned(),
            };
            let slashed = path.replace('\\', "/");
            match places.iter().find(|(place, _)| slashed.starts_with(place.as_str())) {
                Some((place, cargo)) => {
                    out.push_str(cargo);
                    out.push_str(path.get(place.len()..).unwrap_or_default());
                }
                None => out.push_str(&path),
            }
            continue;
        }
        // A line of source, `<line> | <code>`.
        let numbered = after.split_once(" |").map(|(number, _)| number);
        if numbered.is_some_and(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())) {
            out.push_str(line);
            continue;
        }
        // A span in a message, such as `{closure@src/main.rs:3:13: 3:15}`.
        let (mut done, mut search) = (0, 0);
        while let Some(found) = line.get(search..).and_then(|rest| rest.find(".rs")) {
            let dot = search + found;
            search = dot + ".rs".len();
            let next = line.get(search..).unwrap_or_default();
            let spans = next
                .strip_prefix(':')
                .is_some_and(|rest| rest.starts_with(|char: char| char.is_ascii_digit()));
            if !spans {
                continue;
            }
            let before = line.get(done..dot).unwrap_or_default();
            let path = |char: char| char.is_ascii_alphanumeric() || "_-./\\".contains(char);
            let start = before.char_indices().rev().find(|&(_, char)| !path(char));
            let opens = start.is_none_or(|(_, char)| " @`'\"(<[{".contains(char));
            let start = done + start.map_or(0, |(at, char)| at + char.len_utf8());
            let found = line.get(start..dot).unwrap_or_default();
            if opens && found.contains(['/', '\\']) && relative(found) {
                out.push_str(line.get(done..start).unwrap_or_default());
                out.push_str(root);
                done = start;
            }
        }
        out.push_str(line.get(done..).unwrap_or_default());
    }
    out
}

/// The lines of `old` and `new` in order: those of their longest common run of lines after a space, each other line of
/// `old` after `-`, and each other line of `new` after `+`.
fn diff(old: &str, new: &str) -> String {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    // The length of the longest common run of the lines of `old` from `i` and of `new` from `j`.
    let mut common = vec![vec![0_u32; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i][j] = match old[i] == new[j] {
                true => common[i + 1][j + 1] + 1,
                false => common[i + 1][j].max(common[i][j + 1]),
            };
        }
    }
    let (mut i, mut j, mut text) = (0, 0, String::new());
    while i < old.len() || j < new.len() {
        let same = i < old.len() && j < new.len() && old[i] == new[j];
        // A line of `old` comes before a line of `new` where both keep a longest common run.
        let gone = !same && i < old.len() && (j == new.len() || common[i + 1][j] >= common[i][j + 1]);
        let (mark, line) = match (same, gone) {
            (true, _) => (' ', old[i]),
            (false, true) => ('-', old[i]),
            (false, false) => ('+', new[j]),
        };
        i += usize::from(same || gone);
        j += usize::from(!gone);
        text.push(mark);
        text.push_str(line);
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    /// Contract: the variations of a case take each path as trybuild takes it from
    /// Cargo, absolute. rustc names the file of the case after the marker of the root, also in quotes, and a file of a
    /// library of a member from the root: after `-->` and `:::`, and in a span of a message. A line of source stays as
    /// written. So the last variation names the case from the package, another file of the package with no line
    /// numbers, and the package as `$DIR` in a message. The crate of the case is `$CRATE`. The first variation is the
    /// `$DIR/<file>` form of the early trybuild. An absolute path of the standard library is `$RUST`. Catches a marker
    /// that stays, a path in a message that stays relative, a path in a line of source that changes, a path of another
    /// crate that keeps its line numbers, and a variation that is not that of trybuild. Oracle: by hand from the rules of
    /// trybuild 1.0.122, in the form of the files of tokio `tests-build/tests/fail` at 75fef53d, and the output of
    /// trybuild under `cargo test` with rustc 1.99.1 for its case `macros_type_mismatch` and for a file with no `main`.
    #[test]
    fn a_variation_takes_each_path_as_trybuild_takes_it() {
        let rendered = [
            "error[E0271]: expected `{async block@case.rs:3:1}` to be a future that resolves to `()`\n \
             --> <sr-root>/app/tests/fail/case.rs:3:1\n  |\n3 | #[tokio::main]\n  | ^^^^^^^^^^^^^^ expected `()`\n  |\n  \
             = note: required for the cast from `&{async block@<sr-root>/app/tests/fail/case.rs:3:1: 3:15}` to \
             `&dyn Future`\n\n"
                .to_owned(),
            "error[E0601]: `main` function not found in crate `trybuild000`\n  --> <sr-root>/app/tests/fail/case.rs:9:2\n   \
             |\n 9 | }\n   |  ^ consider adding a `main` function to `<sr-root>/app/tests/fail/case.rs`\n   |\n  \
             ::: app/src/lib.rs:12:5\n   |\n12 |     pub fn run() {}\n   |     ----------- defined here\n  \
             ::: /rustc/0123456789abcdef0123456789abcdef01234567/library/core/src/fmt/mod.rs:7:1\n"
                .to_owned(),
            "error[E0308]: mismatched types\n  --> <sr-root>/app/tests/fail/case.rs:10:17\n   |\n\
             10 |     let _: u8 = (include_str!(\"src/x.rs\"), app::CLOSE, \"src/lib.rs:3:13\");\n   |            --   \
             ^^^ expected `u8`, found `(&str, {closure@app/src/lib.rs:3:13: 3:15}, &str)`\n"
                .to_owned(),
            "error: aborting due to 2 previous errors\n\n".to_owned(),
        ];
        let context = super::trybuild::Context {
            krate: super::CASE_CRATE,
            source_dir: "/w/app/",
            workspace: "/w/",
            input_file: "tests/fail/case.rs",
            target_dir: "/w/target/",
            path_dependencies: &[],
        };
        let variations = super::variations(&rendered, &context, &[]);
        let last = "error[E0271]: expected `{async block@case.rs:3:1}` to be a future that resolves to `()`\n \
                    --> tests/fail/case.rs:3:1\n  |\n3 | #[tokio::main]\n  | ^^^^^^^^^^^^^^ expected `()`\n  |\n  \
                    = note: required for the cast from `&{async block@$DIR/tests/fail/case.rs:3:1: 3:15}` to \
                    `&dyn Future`\n\nerror[E0601]: `main` function not found in crate `$CRATE`\n \
                    --> tests/fail/case.rs:9:2\n  |\n9 | }\n  |  ^ consider adding a `main` function to \
                    `$DIR/tests/fail/case.rs`\n  |\n ::: src/lib.rs\n  |\n  |     pub fn run() {}\n  |     \
                    ----------- defined here\n ::: $RUST/core/src/fmt/mod.rs\n\nerror[E0308]: mismatched types\n  \
                    --> tests/fail/case.rs:10:17\n   |\n10 |     let _: u8 = (include_str!(\"src/x.rs\"), app::CLOSE, \
                    \"src/lib.rs:3:13\");\n   |            --   ^^^ expected `u8`, found `(&str, \
                    {closure@$DIR/src/lib.rs:3:13: 3:15}, &str)`\n";
        let first = "error[E0271]: expected `{async block@case.rs:3:1}` to be a future that resolves to `()`\n \
                     --> $DIR/case.rs:3:1\n";
        assert_eq!(
            (
                variations.len(),
                variations.last().map(String::as_str),
                variations[0].starts_with(first)
            ),
            (25, Some(last), true),
            "{variations:?}"
        );
    }

    /// Contract: rustc sets two spaces after the arrow of a suggestion in another
    /// file, and the path after them becomes absolute, as Cargo gives it to trybuild. Then trybuild names it from `$DIR`,
    /// with the two spaces. Catches a root set before the spaces, which no variation of trybuild takes. Oracle: the
    /// expected file of pin-project-lite `tests/ui/pin_project/invalid-bounds.stderr` at a5d904d (its third diagnostic),
    /// which `cargo test` passes, and the output of rustc for the case with the pinned nightly, each copied.
    #[test]
    fn a_suggestion_in_another_file_takes_its_path_as_trybuild_takes_it() {
        let rendered = ["error: expected one of `+`, `,`, `=`, or `>`, found `:`\n    \
                         --> <sr-root>/tests/ui/pin_project/invalid-bounds.rs:17:1\n     |\n  17 | / pin_project! {\n  \
                         18 | |     struct Generics3<T: Sized : 'static> { //~ ERROR expected one of `+`, `,`, `=`, or `>`, \
                         found `:`\n  19 | |         field: T,\n  20 | |     }\n  21 | | }\n     | | ^\n     | | |\n     \
                         | | expected one of `+`, `,`, `=`, or `>`\n     | |_unexpected token\n     |   in this macro \
                         invocation\n     |\n     = note: this error originates in the macro \
                         `$crate::__pin_project_parse_generics` which comes from the expansion of the macro `pin_project` \
                         (in Nightly builds, run with -Z macro-backtrace for more info)\nhelp: you might have meant to end \
                         the type parameters here\n    -->  src/lib.rs:1668:40\n     |\n1668 |                     \
                         $(: $generics_bound>)?\n     |                                        +\n\n"
            .to_owned()];
        let expected = "error: expected one of `+`, `,`, `=`, or `>`, found `:`\n  \
                        --> tests/ui/pin_project/invalid-bounds.rs:17:1\n   |\n17 | / pin_project! {\n\
                        18 | |     struct Generics3<T: Sized : 'static> { //~ ERROR expected one of `+`, `,`, `=`, or `>`, \
                        found `:`\n19 | |         field: T,\n20 | |     }\n21 | | }\n   | | ^\n   | | |\n   \
                        | | expected one of `+`, `,`, `=`, or `>`\n   | |_unexpected token\n   |   in this macro \
                        invocation\n   |\n   = note: this error originates in the macro \
                        `$crate::__pin_project_parse_generics` which comes from the expansion of the macro `pin_project` \
                        (in Nightly builds, run with -Z macro-backtrace for more info)\nhelp: you might have meant to end \
                        the type parameters here\n  -->  $DIR/src/lib.rs\n   |\n   |                     \
                        $(: $generics_bound>)?\n   |                                        +\n";
        let context = super::trybuild::Context {
            krate: super::CASE_CRATE,
            source_dir: "/w/",
            workspace: "/w/",
            input_file: "tests/ui/pin_project/invalid-bounds.rs",
            target_dir: "/w/target/",
            path_dependencies: &[],
        };
        let variations = super::variations(&rendered, &context, &[]);
        assert!(
            variations.iter().any(|variation| variation == expected),
            "{variations:#?}"
        );
    }

    /// Contract: a file of the store that rustc names after `-->` or `:::` takes the
    /// place that Cargo gives trybuild. A source of a registry version is below `$CARGO/<name>-$VERSION/`, and a file
    /// of the output of a build script below `$OUT_DIR[<package>]/`, each with no line numbers, as a file of another
    /// crate. Catches a file of the store that keeps its place in the store, so that each expected file that names one
    /// fails. Oracle: the expected files that trybuild wrote for serde
    /// `test_suite/tests/ui/unimplemented/required_by_dependency.stderr` at 0db9b3b5 (its last diagnostic) and uniffi
    /// `fixtures/uitests/tests/ui/interface_cannot_use_mut_self.stderr` at 2c73ed4a, and the rendering of rustc 1.99.1
    /// by hand, with the paths that subrosa gives it.
    #[test]
    fn a_file_of_the_store_takes_the_place_that_cargo_gives() {
        let source = "/s/src-v1/serde_test-1.0.177-0123456789abcdef0123456789abcdef/";
        // `OUT_DIR` of a run in the store.
        let output = "/s/out/0123456789abcdef0123456789abcdef/debug/build/uniffi_uitests-0123456789abcdef/out/";
        let built = format!("/w/target/debug/build/uniffi_uitests-{}/out/", super::HASH);
        let places = [
            (source.to_owned(), format!("{}serde_test-1.0.177/", super::CARGO)),
            (output.to_owned(), built),
        ];
        let context = |source_dir, input_file| super::trybuild::Context {
            krate: super::CASE_CRATE,
            source_dir,
            workspace: "/w/",
            input_file,
            target_dir: "/w/target/",
            path_dependencies: &[],
        };
        let lines = |lines: &[&str]| lines.iter().map(|line| format!("{line}\n")).collect::<String>();
        let call = "serde_test::assert_de_tokens(&MyStruct, &[]);";
        let label = "---------------------------- ^^^^^^^^^ the trait `Debug` is not implemented for `MyStruct`";
        let signature = "pub fn assert_de_tokens<'de, T>(value: &T, tokens: &'de [Token])";
        let bound = "    T: Deserialize<'de> + PartialEq + Debug,";
        let required = "                                      ^^^^^ required by this bound in `assert_de_tokens`";
        let serde = lines(&[
            "error[E0277]: `MyStruct` doesn't implement `Debug`",
            "   --> test_suite/tests/ui/unimplemented/required_by_dependency.rs:5:34",
            "    |",
            &format!("5   |     {call}"),
            &format!("    |     {label}"),
            "    |     |",
            "    |     required by a bound introduced by this call",
            "    |",
            "note: required by a bound in `assert_de_tokens`",
            &format!("   --> {source}src/assert.rs:182:39"),
            "    |",
            &format!("180 | {signature}"),
            "181 | where",
            &format!("182 | {bound}"),
            &format!("    | {required}"),
            "help: consider annotating `MyStruct` with `#[derive(Debug)]`",
            "    |",
            "1   + #[derive(Debug)]",
            "2   | struct MyStruct;",
            "    |",
        ]);
        let note = "= note: this error originates in the attribute macro `::uniffi::export_for_udl` (in Nightly builds, \
                    run with -Z macro-backtrace for more info)";
        let help = "= help: trait `DerefMut` is required to modify through a dereference, but it is not implemented for \
                    `Arc<Counter>`";
        let uniffi = lines(&[
            "error[E0596]: cannot borrow data in an `Arc` as mutable",
            &format!("  --> {output}counter.uniffi.rs:12:1"),
            "   |",
            "12 | #[::uniffi::export_for_udl]",
            "   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^ cannot borrow as mutable",
            "   |",
            &format!("   {help}"),
            &format!("   {note}"),
        ]);
        let input = "tests/ui/unimplemented/required_by_dependency.rs";
        let serde = super::variations(&[serde], &context("/w/test_suite/", input), &places);
        let uniffi = super::variations(&[uniffi], &context("/w/fixtures/uitests/", "tests/ui/case.rs"), &places);
        let expected_serde = lines(&[
            "error[E0277]: `MyStruct` doesn't implement `Debug`",
            " --> tests/ui/unimplemented/required_by_dependency.rs:5:34",
            "  |",
            &format!("5 |     {call}"),
            &format!("  |     {label}"),
            "  |     |",
            "  |     required by a bound introduced by this call",
            "  |",
            "note: required by a bound in `assert_de_tokens`",
            " --> $CARGO/serde_test-$VERSION/src/assert.rs",
            "  |",
            &format!("  | {signature}"),
            "  | where",
            &format!("  | {bound}"),
            &format!("  | {required}"),
            "help: consider annotating `MyStruct` with `#[derive(Debug)]`",
            "  |",
            "1 + #[derive(Debug)]",
            "2 | struct MyStruct;",
            "  |",
        ]);
        let expected_uniffi = lines(&[
            "error[E0596]: cannot borrow data in an `Arc` as mutable",
            " --> $OUT_DIR[uniffi_uitests]/counter.uniffi.rs",
            "  |",
            "  | #[::uniffi::export_for_udl]",
            "  | ^^^^^^^^^^^^^^^^^^^^^^^^^^^ cannot borrow as mutable",
            "  |",
            &format!("  {help}"),
            &format!("  {note}"),
        ]);
        assert_eq!(
            (serde.last(), uniffi.last()),
            (Some(&expected_serde), Some(&expected_uniffi))
        );
    }

    /// Contract: a file of the store takes the place that Cargo gives also when the
    /// store is below the root. A crate names such a file by its absolute path, and the remap of the root makes rustc
    /// name it `./<path from the root>`. Catches a place that matches only an absolute path of rustc: the file then
    /// keeps its place in the store, after `$WORKSPACE/./`. Oracle: the form of a file of `OUT_DIR` in the expected
    /// file of uniffi `fixtures/uitests/tests/ui/interface_cannot_use_mut_self.stderr` at 2c73ed4a, by hand.
    #[test]
    fn a_file_of_a_store_below_the_root_takes_the_place_that_cargo_gives() {
        let places = [(
            "/w/store/out/0123456789abcdef0123456789abcdef/".to_owned(),
            format!("/w/target/debug/build/uniffi_uitests-{}/out/", super::HASH),
        )];
        let context = super::trybuild::Context {
            krate: super::CASE_CRATE,
            source_dir: "/w/fixtures/uitests/",
            workspace: "/w/",
            input_file: "tests/ui/case.rs",
            target_dir: "/w/target/",
            path_dependencies: &[],
        };
        let rendered = "error[E0596]: cannot borrow data in an `Arc` as mutable\n  \
                        --> ./store/out/0123456789abcdef0123456789abcdef/counter.uniffi.rs:12:1\n   |\n\
                        12 | #[::uniffi::export_for_udl]\n   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^ cannot borrow as mutable\n";
        let expected = "error[E0596]: cannot borrow data in an `Arc` as mutable\n \
                        --> $OUT_DIR[uniffi_uitests]/counter.uniffi.rs\n  |\n  \
                        | #[::uniffi::export_for_udl]\n  | ^^^^^^^^^^^^^^^^^^^^^^^^^^^ cannot borrow as mutable\n";
        let variations = super::variations(&[rendered.to_owned()], &context, &places);
        assert_eq!(variations.last().map(String::as_str), Some(expected));
    }
}
