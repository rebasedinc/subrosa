//! Build test crates. Checks packages with Cargo's test layout (SR1018) and files under
//! `tests/` that no compile reads (SR5015).

use std::path::{Path, PathBuf};

use super::Built;
use crate::{
    cli::surface::Legacy,
    diagnostic::Diagnostic,
    digest::{self, B3},
    engine::{
        Cx, Failure, Query,
        inputs::{DirEntries, followed, has_entry},
    },
    format::state::{Decoder, Persist, Writer, persist},
    model::{Sym, hash::FastMap},
    plan::{Lowered, Plan, Request, Unit},
    project::{self, CrateKind, Root},
    store::{self, Look, Store},
    sys::fs::{EntryKind, normal, slashed},
    toolchain::Mode,
};

/// The test layout of Cargo, a legacy form: one test crate for each file of `tests/`.
pub(crate) const CARGO_TESTS: Legacy = Legacy {
    form: "`test-layout = \"cargo\"`",
    code: "SR1018",
    way: "run `sr fix` to remove `test-layout` and combine compatible tests in `tests/main.rs`",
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
    /// A Rust file of `tests/`, relative to the root, that no compile of its package reads.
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
                    .note("`tests/main.rs` is the one test crate of a package, and each other file is a module of it")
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
        let mut tested = Tested::default();
        if !request.kinds.contains(&CrateKind::Test) {
            return Ok(tested);
        }
        let outcome = cx.get::<Built>(key).await?;
        let units = cx.get::<Plan>(&Plan::key(root, request, *mode)).await?;
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
        let outline = cx.get::<project::Load>(root).await?;
        let selected = request.root_packages(None, outline.settings.default_members.as_deref())?;
        let previous = cx.previous::<Self>().await;
        let known: FastMap<(B3, B3), &[String]> = (previous.iter())
            .flat_map(|tested| tested.read.iter().map(|(digests, files)| (*digests, files.as_slice())))
            .collect();
        // The compiles of each member, by its directory. Those of its test crates come first, because they read most
        // files of `tests/`.
        let mut members: FastMap<Sym, Vec<usize>> = FastMap::default();
        for index in 0..lowering.len() {
            let (unit, run) = lowering.unit(index);
            let u = &units.units[unit];
            if !run && u.member() {
                let compiles = members.entry(u.dir).or_default();
                let at = if u.kind == CrateKind::Test { 0 } else { compiles.len() };
                compiles.insert(at, index);
            }
        }
        let store = Store::new(store.clone());
        for dir in outline.packages.iter() {
            let key = (root.clone(), dir.to_path_buf());
            let name = *cx.get::<project::PackageName>(&key).await?;
            let name = name
                .map(|name| cx.names().read().text(name).to_owned())
                .unwrap_or_default();
            let top = root.dir.join(dir);
            let entries = cx.get::<DirEntries>(&top).await?;
            if !(selected.is_empty() || selected.contains(&name))
                || !has_entry(cx, (&top, &entries), "tests", EntryKind::Dir).await?
            {
                continue;
            }
            let package = cx.get::<project::Resolve>(&key).await?;
            let (tests, mut files) = (top.join("tests"), Vec::new());
            for entry in cx.get::<DirEntries>(&tests).await?.iter().flatten() {
                if let Some(name) = entry.name.to_str()
                    && name.ends_with(".rs")
                    && !name.starts_with('.')
                    && followed(cx, &tests, entry).await? == EntryKind::File
                {
                    files.push(format!("tests/{name}"));
                }
            }
            let (compiles, cargo, mut modules) = {
                let names = cx.names().read();
                let dir = names.get(slashed(dir).as_bytes());
                let compiles = dir.and_then(|dir| members.remove(&dir)).unwrap_or_default();
                let built: Vec<&Unit> = (compiles.iter())
                    .map(|&index| &units.units[lowering.unit(index).0])
                    .filter(|u| u.test_binary())
                    .collect();
                // Native discovery finds `tests/main.rs` alone, named for the package. Each other discovered test
                // crate comes from the test layout of Cargo.
                let cargo = (package.crates.iter())
                    .filter(|krate| krate.kind == CrateKind::Test && krate.discovered)
                    .any(|krate| (names.text(krate.name), names.text(krate.path)) != (&name, "tests/main.rs"));
                let cargo = cargo.then(|| built.iter().filter(|u| u.kind == CrateKind::Test).count());
                // A crate with tests that the plan leaves out can read each file.
                let whole = (package.crates.iter())
                    .filter(|krate| krate.test || krate.kind == CrateKind::Test)
                    .all(|krate| built.iter().any(|u| u.path == krate.path));
                files.retain(|path| whole && !package.crates.iter().any(|krate| names.text(krate.path) == path));
                (compiles, cargo, files)
            };
            if let Some(crates) = cargo {
                if crates > 0 {
                    let crates = u64::try_from(crates).unwrap_or(u64::MAX);
                    tested.notices.push(Notice::Cargo { package: name, crates });
                }
                continue;
            }
            for index in compiles {
                if modules.is_empty() {
                    break;
                }
                let digests = (outcome.actions[index].as_ref()).map(|done| (done.invocation, done.observed));
                let files = match digests {
                    Some(digests) if let Some(files) = known.get(&digests) => Some(files.to_vec()),
                    Some(digests) => {
                        let (store, prefix) = (store.clone(), project::display(dir, "tests/"));
                        let workspace = store::workspace(&root.dir);
                        let files = move || observed(&store, digests, &workspace, &prefix);
                        cx.runtime().blocking(0, files).await
                    }
                    None => None,
                };
                match digests.zip(files) {
                    Some(read) => {
                        modules.retain(|module| !read.1.contains(module));
                        tested.read.push(read);
                    }
                    // An action with no result, or with no record of its run, proves no file unread.
                    None => modules.clear(),
                }
            }
            if !modules.is_empty() && project::discovers(cx, root, dir, CrateKind::Test).await? {
                let unread = (modules.iter()).map(|module| Notice::Unread(project::display(dir, module)));
                tested.notices.extend(unread);
            }
        }
        Ok(tested)
    }
}

/// Files under `tests/` that a compile read, relative to the package, from the result record keyed by `digests`, or the
/// local result in `workspace`. `None` when the run has no record.
fn observed(store: &Store, digests: (B3, B3), workspace: &str, prefix: &str) -> Option<Vec<String>> {
    let recorded = super::recorded(store, digests, workspace)?;
    let package = prefix.strip_suffix("tests/").unwrap_or_default();
    // A `#[path]` of a module of the library can hold `..`, as `src/../tests/common.rs`.
    let files = (recorded.observed.paths.iter())
        .filter(|(_, look, _)| *look == Look::Content)
        .map(|(path, ..)| slashed(&normal(Path::new(path))))
        .filter(|path| path.starts_with(prefix))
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
