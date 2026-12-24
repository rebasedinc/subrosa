//! The tests and the programs of a document that `sr` can run. In the compile of a test harness, rustc writes a static
//! for each test, with the path of the test function. So the facts name each test, also one that a macro writes.

use std::{collections::BTreeSet, path::Path};

use super::{Answer, Change, Changes, Facts, Located, Open, declined, placed};
use crate::{
    diagnostic::Diagnostic,
    evidence::{
        Known,
        collected::{Collected, Place},
    },
    plan::Plan,
    project::CrateKind,
    sys::rt,
    toolchain::Mode,
};

/// A test, the tests of a module, or a program.
#[derive(Debug)]
pub(crate) struct Run {
    /// Its name, or the start of the file of a module or of a crate.
    pub(crate) place: Located,
    /// What the editor shows there.
    pub(crate) title: &'static str,
    /// The arguments of `sr` that run it at the root of the project.
    pub(crate) args: Vec<String>,
}

/// A place, its title, and the term that selects its tests.
type Found = (Place, &'static str, Option<String>);

impl Facts {
    /// The tests and the programs of `file` among the documents `open`, in the order of their places. `sr bench` selects
    /// no single bench, so a bench has none.
    ///
    /// # Errors
    ///
    /// SR8302 for a file that no current result holds, and for an edit that can change each of its names.
    pub(crate) async fn runs(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        file: &Path,
    ) -> Result<Answer, Diagnostic> {
        let mut changes = Changes::new();
        self.changes(runtime, open, &[file], &mut changes).await;
        if let Some(Change::Other(reason)) = changes.get(file) {
            return Err(declined(reason));
        }
        let (Some(holders), Some(key)) = (self.files.get(file), &self.key) else {
            return Err(declined("no current check result holds this file"));
        };
        let units = self
            .engine
            .get::<Plan>(runtime, &Plan::key(&key.0, &key.1, Mode::Check))
            .await;
        let units = units.map_err(|_| declined("the plan failed"))?;
        let names = self.engine.names().read();
        let mut runs = Vec::new();
        for &(unit, index) in holders {
            let Some(collected) = self.known.get(unit).and_then(Known::collected) else {
                continue;
            };
            let unit = &units.units[unit];
            let [package, krate] = [unit.package, unit.krate].map(|name| names.text(name));
            let program = match unit.kind {
                CrateKind::Bin => Some("--bin"),
                CrateKind::Example => Some("--example"),
                _ => None,
            };
            let found = match unit.harness {
                true if unit.kind != CrateKind::Bench => tests(collected, index),
                false if program.is_some() || unit.kind == CrateKind::Test => main(collected, index),
                _ => continue,
            };
            for (place, title, term) in found {
                let place = self.located(collected, place);
                // An edit does not move the start of the file.
                let place = if place.range.end == 0 {
                    Some(place)
                } else {
                    placed(&changes, place)
                };
                let Some(place) = place else { continue };
                let args = match program.filter(|_| !unit.harness) {
                    Some(option) => ["run", "-p", package, option, krate].map(str::to_owned).to_vec(),
                    None => {
                        let mut args = ["test", "-p", package].map(str::to_owned).to_vec();
                        args.push(format!("kind:{}", unit.kind.as_str()));
                        // A package has one library.
                        args.extend((!unit.kind.is_library()).then(|| format!("crate:{krate}")));
                        args.extend(term);
                        args
                    }
                };
                runs.push(Run { place, title, args });
            }
        }
        // A file can be a module of more than one crate. The first crate runs it.
        runs.sort_by_key(|run| run.place.range.start);
        runs.dedup_by(|again, run| again.place == run.place);
        Ok(Answer::Runs(self.root.clone(), runs))
    }
}

/// The tests in the file `index` of a harness, and the modules there that hold a test, or tests in more than one of their
/// modules. A module has its name, and the start of its own file. A name in a macro that writes more than one test or
/// module has none, because no term selects exactly these. The module around them runs them.
fn tests(collected: &Collected, index: u32) -> Vec<Found> {
    let local = |kind| (collected.definitions()).filter(move |held| held.local && held.kind == kind);
    let functions: BTreeSet<&str> = local("function").map(|function| function.path).collect();
    let tests: BTreeSet<&str> = (local("static").map(|test| test.path))
        .filter(|path| functions.contains(path))
        .collect();
    let mut modules: BTreeSet<&str> = (tests.iter())
        .filter_map(|test| Some(test.rsplit_once("::")?.0))
        .collect();
    // The tests of one module are neighbors in the sorted paths, so two of them differ first below that module.
    for (test, next) in tests.iter().zip(tests.iter().skip(1)) {
        let same = (test.split("::").zip(next.split("::"))).take_while(|(name, other)| name == other);
        let end: usize = same.map(|(name, _)| name.len() + "::".len()).sum();
        modules.extend(end.checked_sub("::".len()).and_then(|end| test.get(..end)));
    }
    let own = |place: &Place| place.file == index;
    // The path without the name of the crate, as the harness names a test.
    let term = |path: &str, rest: &str| Some(format!("test:{}{rest}", path.split_once("::")?.1));
    let named = local("function").filter(|function| tests.contains(function.path));
    let named = named.filter_map(|test| Some((test.name_place.filter(own)?, "Run test", term(test.path, ""))));
    let holding = local("module").filter(|module| modules.contains(module.path));
    let holding = holding.filter_map(|module| {
        let start = (module.head.filter(own)).map(|head| Place {
            start: 0,
            end: 0,
            ..head
        });
        let place = module.name_place.filter(own).or(start)?;
        Some((place, "Run tests", term(module.path, "::*")))
    });
    let mut found: Vec<Found> = named.chain(holding).collect();
    found.sort_by_key(|(place, ..)| place.start);
    let single = (found.chunk_by(|(place, ..), (next, ..)| place == next)).filter(|same| same.len() == 1);
    single.flatten().cloned().collect()
}

/// The `main` function of a crate whose root is the file `index`.
fn main(collected: &Collected, index: u32) -> Vec<Found> {
    let mut functions = (collected.definitions()).filter(|held| held.local && held.kind == "function");
    let main = functions.find(|function| function.name == "main" && function.path.matches("::").count() == 1);
    let place = main.and_then(|main| main.name_place.filter(|place| place.file == index));
    Vec::from_iter(place.map(|place| (place, "Run", None)))
}
