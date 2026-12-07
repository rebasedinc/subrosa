//! The `ui` crates that the import writes in place of the trybuild tests of a member.

use super::{Line, TRYBUILD, line};
use crate::{
    diagnostic::Diagnostic,
    engine::{Failure, inputs::DirEntries},
    project::{Crate, CrateKind, DepClass, Package, discover::display},
};
use std::path::Path;

/// What became of the uses of trybuild in a member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Trybuild {
    /// The import converted a test, and no source of the member names trybuild outside each converted test.
    Converted,
    /// A trybuild test stays, and its own SR3011 line gives why.
    Kept,
    /// No trybuild test stays, and a use outside each converted test can stay. It holds the first place where a source
    /// names a crate of trybuild outside each converted test, else `None`. A member with no test dependency on trybuild
    /// has no such crate.
    Found(Option<String>),
}

/// A test crate whose trybuild tests become `ui` crates.
#[derive(Debug)]
pub(super) struct Converted {
    /// The name of the crate in Cargo.
    pub(super) krate: String,
    /// The `ui` crates of its cases, one for each trybuild test.
    pub(super) sets: Vec<UiCrate>,
}

/// A `ui` crate that the import writes for one trybuild test: its name, the test that it replaces, its set, and the
/// file of each of its cases.
#[derive(Debug)]
pub(super) struct UiCrate {
    pub(super) name: String,
    pub(super) test: String,
    pub(super) set: crate::project::CaseSet,
    cases: Vec<String>,
}

/// The test crates of the member in `dir` whose trybuild tests become `ui` crates. Also the
/// lines of the report, and what became of each use of trybuild in the member. `package` is the Cargo package of the
/// member, and `native` the crates that native discovery finds in it. Only a package with a test dependency on trybuild
/// has such crates. The import reads the root file of each test crate with a harness that `cargo test` tests. A test
/// that runs trybuild converts when the import reads each part of it ([`crate::project::trybuild::unconverted`]), when each of
/// its calls converts, and when the check of `replaces` takes its set. Its `ui` crate replaces the test, so `sr test`
/// runs each other test of the crate. Else the test stays, and its SR3011 line names each cause.
pub(super) async fn trybuild(
    r: &mut impl crate::engine::Reads,
    (root, dir): (&Path, &str),
    (package, native): (&Package, &[Crate]),
) -> Result<(Vec<Converted>, Vec<Line>, Trybuild), Failure> {
    let (aliases, crates, mut taken) = {
        let names = r.names().read();
        // The name of the crate of each test dependency on trybuild.
        let aliases: Vec<String> = (package.deps.iter())
            .filter(|dep| {
                dep.class == DepClass::Test
                    && matches!(&dep.target, crate::project::Target::External(requirement) if names.text(requirement.name) == TRYBUILD)
            })
            .map(|dep| names.text(dep.name).replace('-', "_"))
            .collect();
        if aliases.is_empty() {
            return Ok((Vec::new(), Vec::new(), Trybuild::Found(None)));
        }
        // Each crate that can hold a test of libtest: its name, the path of its root file, its features, and whether
        // the import reads its root. That is a test crate with a harness that `cargo test` tests.
        let crates: Vec<(String, String, Vec<String>, bool)> = (package.crates.iter())
            .filter(|krate| krate.libtest() && super::missing_requirement(krate, package, &names).is_none())
            .map(|krate| {
                let requires = krate.requires.iter().map(|&feature| names.text(feature));
                let requires = requires.filter(|feature| !feature.contains('/')).map(str::to_owned);
                (
                    names.text(krate.name).to_owned(),
                    names.text(krate.path).to_owned(),
                    requires.collect(),
                    krate.kind == CrateKind::Test && krate.test,
                )
            })
            .collect();
        let taken: Vec<String> = (package.crates.iter().chain(native))
            .map(|krate| names.text(krate.name).to_owned())
            .collect();
        (aliases, crates, taken)
    };
    let (mut converted, mut lines, mut kept) = (Vec::new(), Vec::new(), false);
    // The path of each root file that holds a converted test, in the normal form that the walk gives, and the line of
    // its first item that is no test and names trybuild.
    let mut outside = Vec::new();
    // The SR3011 line of the trybuild test `test` of the crate `krate` in `file` that stays as it is, for each cause of
    // `why`.
    let keep = |file: &str, krate: &str, test: &str, why: Vec<String>| {
        let message = format!("{file}: the trybuild test `{test}` of `{krate}` stays a test that runs Cargo");
        let help = "`sr test` runs the test as `cargo test` does. Remove the cause of each note. Then a crate of kind \
                    `ui` with `replaces` can run its cases in its place";
        let line = (why.into_iter()).fold(Diagnostic::warning("SR3011", message), |line, why| line.note(why));
        Line {
            file: file.to_owned(),
            key: test.to_owned(),
            diagnostic: line.help(help),
        }
    };
    for (krate, path, requires, _) in crates.iter().filter(|(.., read)| *read) {
        let file = display(Path::new(dir), path);
        let bytes = r.read(&root.join(dir).join(path)).await?;
        let source = String::from_utf8_lossy(bytes.as_deref().map_or(&[][..], |bytes| &bytes[..]));
        let Some(read) = crate::format::rustc::test_source(&source) else {
            continue;
        };
        let mut sets = Vec::<UiCrate>::new();
        // Each trybuild test is one `TestCases`, so its calls are one set: trybuild builds each of its cases where a pass
        // case of it holds, and checks them where none does.
        for test in read.tests.iter().filter(|test| test.trybuild) {
            if let Some(why) = crate::project::trybuild::unconverted(&read.inner, test, &file) {
                kept = true;
                lines.push(keep(&file, krate, &test.name, vec![why]));
                continue;
            }
            let mut set = UiCrate {
                name: crate::project::free_name(&format!("{krate}-ui"), taken.iter().map(String::as_str)),
                test: test.name.clone(),
                set: crate::project::trybuild::set(&read.inner, requires, test),
                cases: Vec::new(),
            };
            let mut refused = Vec::new();
            // The call of each file of `set.cases`, at the same index.
            let mut callers: Vec<&crate::format::rustc::TrybuildCall> = Vec::new();
            for call in test.calls.iter().flatten() {
                let mut entry = crate::project::trybuild::entry(call);
                let mut files = Vec::new();
                if entry.is_ok() {
                    let mut walk = crate::project::CaseWalk::new(&call.path);
                    while let Some(listed) = walk.next() {
                        let listed = r.get::<DirEntries>(&root.join(dir).join(listed)).await?;
                        walk.listed((*listed).as_ref());
                    }
                    // trybuild skips a file whose name is not UTF-8, and so does a `ui` crate (SR5067). The test stays,
                    // so its import changes no case that runs.
                    let odd;
                    (files, odd) = walk.files();
                    if let Some(odd) = odd.first() {
                        let odd = crate::sys::fs::slashed(odd);
                        entry = Err(format!("it takes `{odd}`, whose name is not UTF-8"));
                    }
                    // A file is the case of one `ui` crate of its package (SR1003).
                    let earlier = || {
                        converted
                            .iter()
                            .flat_map(|converted: &Converted| &converted.sets)
                            .chain(&sets)
                    };
                    // trybuild 1.0.122 makes one case of a file of an earlier glob, of the kind of the later call. It makes
                    // a second case of a file of an earlier path. A `ui` crate makes one case of each file, of the kind
                    // `fail` first. So a file of an earlier call converts only when that call is a glob of the same kind.
                    let again = (set.cases.iter().zip(&callers)).find(|&(case, first)| {
                        files.contains(case) && (first.pass != call.pass || !first.path.contains('*'))
                    });
                    if files.is_empty() && !call.path.contains('*') {
                        entry = Err("it names no file".to_owned());
                    } else if let Some((path, first)) = again {
                        let method = if first.pass { "pass" } else { "compile_fail" };
                        entry = Err(format!(
                            "its file `{path}` is also a file of the call `{method}(\"{}\")` of line {}",
                            first.path, first.line
                        ));
                    } else if let Some(path) = files.iter().find(|path| earlier().any(|set| set.cases.contains(path))) {
                        entry = Err(format!("its file `{path}` is a case of another trybuild test"));
                    }
                }
                match entry {
                    Err(cause) => refused.push(format!("{file}:{}: the case `{}`: {cause}", call.line, call.path)),
                    Ok(entry) => {
                        callers.extend(files.iter().map(|_| call));
                        set.cases.extend(files);
                        match call.pass {
                            true => set.set.pass.push(entry),
                            false => set.set.fail.push(entry),
                        }
                    }
                }
            }
            // A build script can set a custom cfg after the plan selects the cases, even if check-cfg declares it.
            let cases = set
                .set
                .fail
                .iter()
                .chain(&set.set.pass)
                .filter_map(|(_, when)| when.as_ref());
            let mut deferred = std::collections::BTreeSet::new();
            {
                let names = r.names().read();
                let script = package.crates.iter().any(|krate| krate.kind == CrateKind::Build);
                for predicate in set.set.when.iter().chain(&set.set.ignore).chain(cases) {
                    predicate.options(&mut |name, _| {
                        if name != "rustversion"
                            && crate::format::cfg::class(name) == crate::format::cfg::Class::Custom
                            && (script || !package.cfgs.iter().any(|cfg| names.text(cfg.name) == name))
                        {
                            deferred.insert(name);
                        }
                    });
                }
            }
            refused.extend(deferred.into_iter().map(|name| {
                format!(
                    "{file}:{}: the plan cannot determine cfg `{name}` before it selects the cases",
                    test.line
                )
            }));
            // A test whose patterns name no file has no case, so it stays.
            if refused.is_empty() && set.cases.is_empty() {
                refused.push(format!(
                    "{file}:{}: the patterns of the test `{}` name no file",
                    test.line, test.name
                ));
            }
            // The check of `replaces` reads each crate of the name that can hold a test of libtest.
            // The import asks it, so it writes no `replaces` that `sr test` refuses (SR1034, SR1035).
            if refused.is_empty() {
                let mut holders = Vec::new();
                for (_, other, features, _) in crates.iter().filter(|(name, ..)| name == krate) {
                    let shown = display(Path::new(dir), other);
                    let tests = vec![(test.name.clone(), set.set.clone())];
                    let key = (root.join(dir).join(other), shown.clone(), (features.clone(), tests));
                    if let Some((held, _)) = &*r.get::<crate::project::ReplacedTests>(&key).await?
                        && let [(true, cause)] = &held[..]
                    {
                        holders.push((shown, cause.is_some()));
                    }
                }
                match &holders[..] {
                    [(_, false)] => {}
                    // The set is that of the test, so a difference comes from a second test of the name in its file.
                    [(_, true)] => refused.push(format!(
                        "{file}:{}: two tests of the crate have the name `{}`",
                        test.line, test.name
                    )),
                    holders => {
                        let files: Vec<String> = holders.iter().map(|(shown, _)| format!("`{shown}`")).collect();
                        refused.push(format!(
                            "{file}:{}: the crates `{krate}` of {} each hold a test `{}`",
                            test.line,
                            files.join(" and "),
                            test.name
                        ));
                    }
                }
            }
            if !refused.is_empty() {
                kept = true;
                lines.push(keep(&file, krate, &test.name, refused));
                continue;
            }
            taken.push(set.name.clone());
            let why = format!(
                "the crate `{0}` of kind `ui` replaces the test. `sr test` compiles each case of `{0}` as a unit of the \
                 plan. `cargo test` still runs the test",
                set.name
            );
            lines.push(line(
                "SR3004",
                &file,
                format!("the trybuild test `{}`", test.name),
                &why,
            ));
            sets.push(set);
        }
        if !sets.is_empty() {
            let normal = crate::sys::fs::normal(Path::new(path));
            outside.push((crate::sys::fs::slashed(&normal), read.trybuild));
            converted.push(Converted {
                krate: krate.clone(),
                sets,
            });
        }
    }
    if kept {
        return Ok((converted, lines, Trybuild::Kept));
    }
    // The first place where a source of the member names trybuild outside each converted test. A root file of a
    // converted test gives the line of its first item that is no test and names trybuild.
    let key = (root.join(dir), aliases, outside);
    let places = r.get::<crate::project::Named>(&key).await?;
    let uses = match places.iter().flatten().next() {
        None if !converted.is_empty() => Trybuild::Converted,
        place => Trybuild::Found(place.map(|place| display(Path::new(dir), place))),
    };
    Ok((converted, lines, uses))
}

/// Whether Cargo discovers a test crate at `path`, relative to its package: `tests/<name>.rs`, or `tests/<name>/main.rs`.
pub(super) fn cargo_test(path: &str) -> bool {
    match path
        .strip_prefix("tests/")
        .map(|rest| rest.split('/').collect::<Vec<_>>())
    {
        Some(parts) => matches!(parts[..], [file] if file.ends_with(".rs")) || matches!(parts[..], [_, "main.rs"]),
        None => false,
    }
}
