//! Build test crates. Checks packages with Cargo's test layout (SR1018) and files under
//! `tests/` that no compile reads (SR5015).

use std::path::{Path, PathBuf};

use super::Built;
use crate::{
    cli::surface::Legacy,
    diagnostic::Diagnostic,
    digest::{self, B3},
    engine::{Cx, Failure, Query, inputs::DirEntries},
    format::state::{Decoder, Persist, Writer, persist},
    model::hash::FastMap,
    plan::{Lowered, Plan, Request},
    project::{self, CrateKind, Root},
    store::{self, Look, Store},
    sys::fs::EntryKind,
    toolchain::Mode,
};

/// The test layout of Cargo, a legacy form: one test crate for each file of `tests/`.
pub(crate) const CARGO_TESTS: Legacy = Legacy {
    form: "`test-layout = \"cargo\"`",
    code: "SR1018",
    since: "0.1.0",
    way: "run `sr fix`, which moves each file of `tests/` into a module of `tests/main.rs` and removes `test-layout`: \
          one test crate links once, in place of one link for each file",
};

/// The warnings about the test crates of a plan, after its build. It is a query apart from `Built`, so a warm no-op
/// reads no record.
#[derive(Debug)]
pub(crate) struct TestLayout;

/// The [`TestLayout`] value: digests of native-layout test compiles, files read under the package's `tests/`, and
/// warnings. The next computation reads the record of a run only when its digests changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tested {
    read: Vec<((B3, B3), Vec<String>)>,
    pub(crate) notices: Vec<Notice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// A package that keeps the test layout of Cargo, with the number of its test crates in the build.
    Cargo { package: String, crates: u64 },
    /// A file of `tests/`, relative to the root, that no compile of its package reads.
    Unread(String),
}

impl Notice {
    /// The warning, SR1018 or SR5015.
    pub(crate) fn warning(&self) -> Diagnostic {
        match self {
            Self::Cargo { package, crates } => {
                let times = match crates {
                    1 => "once".to_owned(),
                    crates => format!("{crates} times"),
                };
                let message = format!("`{package}` keeps the test layout of Cargo: its test dependencies link {times}");
                let note = "`test-layout = \"cargo\"` builds each file of `tests/` as its own test crate";
                CARGO_TESTS.warning(message, note, package)
            }
            Self::Unread(file) => {
                let stem = Path::new(file)
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned());
                Diagnostic::warning("SR5015", format!("no compile reads `{file}`"))
                    .note(
                        "each file of `tests/` but `main.rs` is a module of the test crate, so a `mod` item builds it",
                    )
                    .note("a cfg can exclude the `mod` item in this build")
                    .help(format!(
                        "add `mod {};` to `tests/main.rs`, or declare the file as a crate in `[crates]`",
                        stem.unwrap_or_default()
                    ))
            }
        }
    }
}

impl Query for TestLayout {
    const NAME: &'static str = "TestLayout";
    type Key = (Root, Request, (Mode, PathBuf));
    type Value = Tested;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<Tested, Failure> {
        let (root, request, (mode, store)) = key;
        let outcome = cx.get::<Built>(key).await?;
        let units = cx.get::<Plan>(&Plan::key(root, request)).await?;
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
        let previous = cx.previous::<Self>().await;
        let known: FastMap<(B3, B3), &[String]> = (previous.iter())
            .flat_map(|tested| tested.read.iter().map(|(digests, files)| (*digests, files.as_slice())))
            .collect();
        // The compile of each test crate of a member, by the directory of its package.
        let mut packages: Vec<(String, Vec<usize>)> = Vec::new();
        for index in 0..lowering.len() {
            let (unit, run) = lowering.unit(index);
            let u = &units.units[unit];
            if run || u.kind != CrateKind::Test || !u.member() {
                continue;
            }
            let dir = cx.names().read().text(u.dir).to_owned();
            match packages.iter_mut().find(|(known, _)| *known == dir) {
                Some((_, actions)) => actions.push(index),
                None => packages.push((dir, vec![index])),
            }
        }
        let store = Store::new(store.clone());
        let mut tested = Tested::default();
        for (dir, actions) in packages {
            let package = cx.get::<project::Resolve>(&(root.clone(), PathBuf::from(&dir))).await?;
            let (name, native, cargo, roots) = {
                let names = cx.names().read();
                let name = names.text(package.name).to_owned();
                // Native discovery finds `tests/main.rs` alone, named for the package. Each other discovered test
                // crate comes from the test layout of Cargo.
                let tests = (package.crates.iter()).filter(|krate| krate.kind == CrateKind::Test && krate.discovered);
                let (native, cargo): (Vec<_>, Vec<_>) = tests
                    .partition(|krate| (names.text(krate.name), names.text(krate.path)) == (&name, "tests/main.rs"));
                let roots: Vec<String> = (package.crates.iter())
                    .map(|krate| names.text(krate.path).to_owned())
                    .collect();
                (name, !native.is_empty(), !cargo.is_empty(), roots)
            };
            if cargo {
                let crates = u64::try_from(actions.len()).unwrap_or(u64::MAX);
                tested.notices.push(Notice::Cargo { package: name, crates });
                continue;
            }
            if !native {
                continue;
            }
            let listing = cx.get::<DirEntries>(&root.dir.join(&dir).join("tests")).await?;
            let modules: Vec<String> = (listing.iter().flatten())
                .filter(|entry| entry.kind == EntryKind::File)
                .filter_map(|entry| Some(format!("tests/{}", entry.name.to_str()?)))
                .filter(|path| path.ends_with(".rs") && !roots.contains(path))
                .collect();
            if modules.is_empty() {
                continue;
            }
            let start = tested.read.len();
            let mut whole = true;
            for index in actions {
                // An action with no result proves no file unread.
                let Some(done) = &outcome.actions[index] else {
                    whole = false;
                    continue;
                };
                let digests = (done.invocation, done.observed);
                let files = match known.get(&digests) {
                    Some(files) => Some(files.to_vec()),
                    None => {
                        let (store, prefix) = (store.clone(), tests_of(&dir));
                        let workspace = store::workspace(&root.dir);
                        let files = move || observed(&store, digests, &workspace, &prefix);
                        cx.runtime().blocking(0, files).await
                    }
                };
                match files {
                    Some(files) => tested.read.push((digests, files)),
                    // A run with no record proves no file unread.
                    None => whole = false,
                }
            }
            for module in modules.into_iter().filter(|_| whole) {
                if !tested.read[start..].iter().any(|(_, files)| files.contains(&module)) {
                    let file = match dir.as_str() {
                        "" => module,
                        dir => format!("{dir}/{module}"),
                    };
                    tested.notices.push(Notice::Unread(file));
                }
            }
        }
        Ok(tested)
    }
}

/// The prefix of the paths of the `tests/` directory of the package in `dir`, relative to the root with `/`.
fn tests_of(dir: &str) -> String {
    match dir {
        "" => "tests/".to_owned(),
        dir => format!("{dir}/tests/"),
    }
}

/// Files under `tests/` that a compile read, relative to the package, from the result record keyed by `digests`, or the
/// local result in `workspace`. `None` when the run has no record.
fn observed(store: &Store, digests: (B3, B3), workspace: &str, prefix: &str) -> Option<Vec<String>> {
    let recorded = super::recorded(store, digests, workspace)?;
    let package = prefix.strip_suffix("tests/").unwrap_or_default();
    // A file whose name is not UTF-8 is no crate (SR5067).
    let files = (recorded.observed.paths.iter())
        .filter_map(|(path, look, _)| {
            path.to_str()
                .filter(|path| *look == Look::Content && path.starts_with(prefix))
        })
        .filter_map(|path| path.strip_prefix(package).map(str::to_owned))
        .collect();
    Some(files)
}

impl Persist for Notice {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        match self {
            Self::Cargo { package, crates } => {
                e.u8(0);
                package.encode(e);
                e.u64(*crates);
            }
            Self::Unread(file) => {
                e.u8(1);
                file.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Cargo {
                package: Persist::decode(d)?,
                crates: d.u64()?,
            }),
            1 => Some(Self::Unread(Persist::decode(d)?)),
            _ => None,
        }
    }
}

persist!(Tested { read, notices });
