//! Execution through the store, through `ops::query::execute` with the pinned toolchain. Processes come
//! from the trace, which `sys::process` writes, not from the counts of the executor. Expected values come from the
//! fixture and the store rules, by hand.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use super::{Feed, Given, Outcome};
use crate::{
    digest::B3,
    engine::{Counts, Value, inputs::Variables},
    format::{
        events::{self, End, Event, Kind, Wait},
        rustc::Reported,
    },
    model::hash::FastMap,
    ops::query::{self, Build, Request, execute},
    plan,
    store::{self, Look, Store},
    sys::rt::{self, tests::Span},
    toolchain::{Mode, Toolchain},
};

#[path = "../../tests/support/flushed.rs"]
mod flushed;
use flushed::flushed;

#[path = "../../tests/support/json.rs"]
mod json;
#[path = "../../tests/support/reaped.rs"]
mod reaped;

/// A saved warning keeps its target when a later binary reads it.
/// These literal tags pin the older kinds and the example format. Only the ordinary library restricts its output types.
#[test]
fn saved_warnings_keep_their_target_tags() {
    use crate::project::CrateKind;
    // One package named p at version 1, no source, empty directory. Action 7 names crate c in that package.
    let section = |tag: &[u8]| [b"\x01\x01p\x011\0\0\x01\x07\0\x01c".as_slice(), tag, b"\x04c.rs\x02"].concat();
    let cases: &[(&[u8], CrateKind, &[&str])] = &[
        (b"\x00", CrateKind::Lib, &[]),
        (b"\x01", CrateKind::Bin, &[]),
        (b"\x02", CrateKind::ProcMacro, &[]),
        (b"\x03", CrateKind::Cdylib, &[]),
        (b"\x04", CrateKind::Staticlib, &[]),
        (b"\x05", CrateKind::Test, &[]),
        (b"\x06", CrateKind::Bench, &[]),
        (b"\x07", CrateKind::Example, &[]),
        (b"\x08", CrateKind::Build, &[]),
        (b"\x09", CrateKind::Ui, &[]),
        (b"\x0a", CrateKind::Fuzz, &[]),
        (
            b"\xff\x02\x04rlib\x09staticlib",
            CrateKind::Example,
            &["rlib", "staticlib"],
        ),
        (b"\xfe\x02\x05dylib\x04rlib", CrateKind::Lib, &["dylib", "rlib"]),
    ];
    for &(tag, kind, types) in cases {
        let bytes = section(tag);
        let named = super::feed::read_section(&bytes).unwrap();
        let [(7, target)] = named.as_slice() else {
            panic!("{named:?}")
        };
        assert_eq!((target.kind, target.crate_types.0.as_slice()), (kind, types));
        assert_eq!(&*super::feed::section(&named), bytes);
    }
    for tag in [
        b"\xfd".as_slice(),
        b"\xfe\0",
        b"\xff\0",
        b"\xfe\x01\x06cdylib",
        b"\xfe\x02\x04rlib\x04rlib",
    ] {
        assert_eq!(super::feed::read_section(&section(tag)), None);
    }
}

/// Diagnostic edit bases name only relative files whose contents the action reads.
/// Catches metadata digests, absolute paths, or absent files in the source list.
/// Oracle: the paths and digests in the declared observation below.
#[test]
fn diagnostic_sources_keep_relative_content_digests() {
    let (first, second) = (B3::of(b"first"), B3::of(b"second"));
    let outside = std::env::temp_dir().join("outside.rs").to_string_lossy().into_owned();
    let observed = store::Observed {
        paths: vec![
            ("src/lib.rs".into(), Look::Content, Some(first)),
            (outside.into(), Look::Content, Some(second)),
            ("src".into(), Look::Entries, Some(second)),
            ("src/missing.rs".into(), Look::Content, None),
            ("src/kind.rs".into(), Look::Kind, Some(second)),
            ("src/served.rs".into(), Look::Served, Some(second)),
            ("src/sub/mod.rs".into(), Look::Content, Some(second)),
        ],
        env: Vec::new(),
    };
    assert_eq!(
        &*super::sources(&observed).unwrap(),
        &[("src/lib.rs".to_owned(), first), ("src/sub/mod.rs".to_owned(), second)]
    );
}

/// Reuse requires proof that no token can name a changed extern.
/// Catch a raw name hidden after a literal, a lost macro or attribute, and a partial scan accepted as complete.
#[test]
fn an_uncertain_source_cannot_exclude_a_changed_extern() {
    let aliases = ["other", "producer"].map(str::to_owned);
    for source in [
        r#"let url = "https://host"; r#producer::read();"#,
        "use producer as source;",
        "let producer = 3;",
        "extern crate other_crate;",
        "#[derive(Clone)] struct Item;",
        "include!(\"module.rs\");",
        "fn café() {}",
        "/* unfinished",
        "let text = \"unfinished",
    ] {
        assert!(!super::action::excludes_externs(source, &aliases), "{source:?}");
    }
}

/// Check new sources and saved stamps in batches. Keep the recorded order in each checkout.
/// Catch a serial read per source, also in the second revision that a build takes when it makes `target/`. Catch a stale
/// digest and a missing path that appeared.
#[test]
fn a_saved_path_set_batches_file_and_kind_checks_in_record_order() {
    use crate::{
        engine::{Cx, Engine, Failure, Query},
        project::Root,
    };

    struct Paths;

    impl Query for Paths {
        const NAME: &'static str = "test-Paths";
        type Key = (Root, store::PathSet);
        type Value = store::Observed;

        async fn compute(cx: &mut Cx<'_>, (root, set): &Self::Key) -> Result<Self::Value, Failure> {
            super::action::observed_paths(cx, (&root.dir, root), set).await
        }
    }

    let dir = crate::scratch::Scratch::new("saved-paths").unwrap();
    let root = Root {
        dir: Arc::from(dir.as_path()),
        workspace: false,
        trial: None,
        deps: false,
    };
    let mut expected = store::Observed::default();
    for n in 0..128 {
        let file = format!("f{n}.rs");
        let text = format!("// file {n}");
        fs::write(dir.join(&file), &text).unwrap();
        expected
            .paths
            .push((file.into(), Look::Content, Some(B3::of(text.as_bytes()))));
        expected.paths.push((format!("f{n}/mod.rs").into(), Look::Kind, None));
    }
    age(&dir);
    rt::tests::past_change(&dir);
    let trace = dir.join("trace.json");
    rt::Runtime::new().unwrap().run(async |runtime| {
        let mut engine = Engine::new(runtime, Default::default());
        // A different order gives each request a new key with no saved dependencies.
        let key = |observed: &store::Observed| (root.clone(), observed.path_set());
        runtime.start_trace(&trace).unwrap();
        engine.next_revision();
        assert_eq!(*engine.get::<Paths>(runtime, &key(&expected)).await.unwrap(), expected);
        expected.paths.reverse();
        engine.next_revision();
        assert_eq!(*engine.get::<Paths>(runtime, &key(&expected)).await.unwrap(), expected);
        assert!(runtime.end_trace().is_none());

        fs::write(dir.join("f0.rs"), "changed").unwrap();
        fs::create_dir(dir.join("f0")).unwrap();
        fs::write(dir.join("f0/mod.rs"), "").unwrap();
        expected.paths[255].2 = Some(B3::of(b"changed"));
        expected.paths[254].2 = Some(B3::of(&0_u32.to_le_bytes()));
        expected.paths.swap(0, 1);
        engine.next_revision();
        assert_eq!(*engine.get::<Paths>(runtime, &key(&expected)).await.unwrap(), expected);
    });
    let spans = rt::tests::spans(&fs::read(trace).unwrap());
    let jobs = spans
        .iter()
        .filter(|span| span.category == "job" && span.name == "digest");
    assert_eq!(jobs.count(), 4, "split the 128 source reads between the file workers");
    let stats = spans
        .iter()
        .skip_while(|span| span.name != "test-Paths")
        .filter(|span| span.category == "job" && span.name == "stat");
    assert_eq!(stats.count(), 4, "one batch for 128 files and 128 absent modules");
}

/// A workspace: a library `util` with one warning, a library `mid` that re-exports it, and a binary `app` that calls
/// it through `mid`. Thus the compile of `app` reads `util` only through the `-L` closure.
const FILES: &[(&str, &str)] = &[
    ("subrosa.toml", "[workspace]\nmembers = [\"util\", \"mid\", \"app\"]\n"),
    ("util/subrosa.toml", "[package]\nname = \"util\"\n"),
    ("util/src/lib.rs", UTIL),
    ("mid/subrosa.toml", "[package]\nname = \"mid\"\n\n[deps]\nutil = true\n"),
    ("mid/src/lib.rs", "pub use util::greet;\n"),
    ("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nmid = true\n"),
    (
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}\", mid::greet());\n}\n",
    ),
];

/// The library `util`: `unused` is the warning.
const UTIL: &str = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\nfn unused() {}\n";

/// The output directory and the result record of the tracer. On each tracing host, the first build of a store that
/// runs a traced action writes the library of the tracer once, and starts no process for it.
const TRACER: usize = if super::TRACED { 1 } else { 0 };

/// [`TRACER`] for a build in which no action needs a trace. The build writes the tracer only when the tracer of an outer
/// run traces this test, because each action then runs traced (`Exec::traced`).
fn outer_tracer() -> usize {
    if crate::sys::tracer::traced() { TRACER } else { 0 }
}

/// Each output directory of an action in the store under `dir`: not that of the tracer.
fn outputs(dir: &Path) -> Vec<PathBuf> {
    let tracer = |out: &PathBuf| {
        (fs::read_dir(out).unwrap()).any(|file| file.unwrap().file_name().to_string_lossy().contains("sr_tracer"))
    };
    (fs::read_dir(dir.join("store/out")).into_iter().flatten())
        .map(|out| out.unwrap().path())
        .filter(|out| !tracer(out))
        .collect()
}

/// The newest CLI binary beside the test executables, or in `target/debug` of this package. The unit part of the gate
/// builds only the latter, so an earlier commit can have left the former.
/// A Mac embedding test registers its real linker entry.
pub(super) fn program() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    let name = format!("sr{}", std::env::consts::EXE_SUFFIX);
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug").join(&name);
    (test.ancestors().map(|parent| parent.join(&name)))
        .chain([built])
        .filter(|program| program.is_file())
        .max_by_key(|program| fs::metadata(program).unwrap().modified().unwrap())
        .unwrap_or_else(|| panic!("no CLI binary beside {}, and none in `target/debug`", test.display()))
}

/// Gives `sysroot` a `core` of `host`. The compiler of [`Scratch::gate`] reads the library of the pinned one.
fn library(sysroot: &Path, host: &str) {
    let dir = sysroot.join("lib/rustlib").join(host).join("lib");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("libcore-gate.rlib"), "").unwrap();
}

/// A scratch directory with the workspace, its copies, and one store.
struct Scratch {
    dir: crate::scratch::Scratch,
    env: Variables,
    /// The request of each plan and build.
    request: plan::Request,
    /// The reader of a build whose producer waits for consumer events.
    feed: Option<Arc<Feed>>,
    /// The sysroot that the machine key of the pinned channel names: that of the tests, or of a planted compiler.
    sysroot: PathBuf,
    /// Whether each build is one of `sr test`, which runs each run unit after it.
    tests: bool,
}

impl Scratch {
    fn new() -> Self {
        #[cfg(target_os = "macos")]
        assert!(super::mac_link(&program(), &[]).is_none());
        Self::unregistered()
    }

    /// The same workspace before an embedding caller registers a Mac linker entry.
    fn unregistered() -> Self {
        let dir = crate::scratch::Scratch::new("exec").unwrap();
        let mut env = FastMap::default();
        // The variables of the host that the linker reads.
        let host = ["HOME", "USERPROFILE", "PATH", "TMPDIR", "SystemRoot", "TEMP", "TMP"];
        let windows = [
            "SystemDrive",
            "ProgramData",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "LOCALAPPDATA",
        ];
        for name in host.into_iter().chain(windows) {
            if let Ok(value) = std::env::var(name) {
                env.insert(name.to_owned(), value);
            }
        }
        let scratch = Self {
            dir,
            env: env.into(),
            request: plan::Request::default(),
            feed: None,
            sysroot: PathBuf::from(crate::pinned::sysroot()),
            tests: false,
        };
        scratch.workspace("one");
        scratch
    }

    /// Writes the workspace of [`FILES`] into `name`.
    fn workspace(&self, name: &str) -> PathBuf {
        self.write(name, FILES)
    }

    /// Writes `files` into `name`, with the pinned toolchain, an hour old, so that no stamp is racy. The first file is
    /// the root manifest.
    fn write(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = self.dir.join(name);
        let pin = crate::pinned::channel();
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
        }
        let manifest = format!("{}\n[toolchain]\nchannel = \"{pin}\"\n", files[0].1);
        fs::write(root.join("subrosa.toml"), manifest).unwrap();
        age(&root);
        root
    }

    fn store(&self) -> Store {
        Store::new(self.dir.join("store"))
    }

    /// Plans the request of the workspace at `root` with no state, so that its toolchain probes run before a build.
    fn plan(&self, root: &Path) {
        fs::remove_dir_all(self.dir.join("store/state")).unwrap_or_default();
        let (set, counts) = self.set();
        let request = self.request(root, &set, &counts);
        let planned = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| query::plan(runtime, &request, &self.request, Mode::Build).await);
        planned.result.unwrap();
    }

    /// Runs `sr query` on the workspace at `root`, as a command between two builds.
    fn query(&self, root: &Path) {
        let (set, counts) = self.set();
        let request = self.request(root, &set, &counts);
        let declared = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| query::declared(runtime, &request, None).await);
        declared.result.unwrap();
    }

    /// The machine keys of a run: the store, and the toolchain of the pinned channel, with no dist.
    fn set(&self) -> (Vec<(String, String)>, Arc<Counts>) {
        let store = self.dir.join("store").display().to_string();
        let toolchain = crate::pinned::keys(crate::pinned::channel(), &self.sysroot.display().to_string());
        let set = std::iter::once(("store".to_owned(), store)).chain(toolchain).collect();
        (set, Arc::default())
    }

    fn request<'r>(&'r self, root: &'r Path, set: &'r [(String, String)], counts: &'r Arc<Counts>) -> Request<'r> {
        Request {
            start: root,
            env: &self.env,
            set,
            explain: false,
            counts,
            locked: false,
            held: None,
            worker: Default::default(),
            verify_reuse: false,
        }
    }

    /// Runs the request of the workspace at `root` in `mode`. Returns the build and the program of each process that
    /// it started.
    fn run(&self, root: &Path, mode: Mode) -> (Build, Vec<String>) {
        let (build, spans) = self.traced(root, mode);
        (build, spans.into_iter().map(|span| span.name).collect())
    }

    /// Runs the request of the workspace at `root` in `mode`. Returns the build and the trace span of each process
    /// that it started.
    fn traced(&self, root: &Path, mode: Mode) -> (Build, Vec<Span>) {
        self.limited(root, mode, None, false)
    }

    /// As [`Scratch::traced`], with the machine key `jobs` when `jobs` is given, and `--fail-fast` when `fail_fast`
    /// holds.
    fn limited(&self, root: &Path, mode: Mode, jobs: Option<usize>, fail_fast: bool) -> (Build, Vec<Span>) {
        self.inspected(root, mode, jobs, fail_fast, || {})
    }

    /// As [`Scratch::limited`], with `inspect` after each poll on the root.
    fn inspected(
        &self,
        root: &Path,
        mode: Mode,
        jobs: Option<usize>,
        fail_fast: bool,
        mut inspect: impl FnMut() + Send,
    ) -> (Build, Vec<Span>) {
        use std::future::{Future, poll_fn};

        let (set, counts) = self.set();
        let jobs = jobs.map(|jobs| ("jobs".to_owned(), jobs.to_string()));
        let set: Vec<(String, String)> = set.into_iter().chain(jobs).collect();
        let request = self.request(root, &set, &counts);
        let trace = self.dir.join("trace.json");
        let answer = rt::Runtime::new().unwrap().run(async |runtime| {
            runtime.start_trace(&trace).unwrap();
            let (plan, feed) = ((&self.request, None), self.feed.clone());
            let mut work = std::pin::pin!(async {
                match self.tests {
                    true => query::test(runtime, &request, plan, (fail_fast, feed), Default::default()).await,
                    false => execute(runtime, &request, plan, mode, fail_fast, feed).await,
                }
            });
            let answer = poll_fn(|cx| {
                let answer = work.as_mut().poll(cx);
                inspect();
                answer
            })
            .await;
            assert!(runtime.end_trace().is_none());
            answer
        });
        let spans = crate::sys::rt::tests::spans(&fs::read(&trace).unwrap());
        // macOS Xcode `env` probing runs once per state, like plan toolchain probes. Starts no action.
        let processes = (spans.into_iter())
            .filter(|span| span.category == "process" && span.name != "env")
            .collect();
        (answer.result.unwrap(), processes)
    }

    /// The outcome of a build of the workspace at `root`, and the program of each process that it started.
    fn build(&self, root: &Path) -> (Value<Outcome>, Vec<String>) {
        let (build, processes) = self.run(root, Mode::Build);
        (
            build
                .outcome
                .unwrap_or_else(|errors| panic!("{errors:?}\n{:?}", build.report.rendered)),
            processes,
        )
    }

    /// The digest of `file` in the outcome of action `action`.
    fn artifact(outcome: &Outcome, action: usize, extension: &str) -> B3 {
        let artifacts = &outcome.actions[action].as_ref().unwrap().artifacts;
        (artifacts.iter())
            .find_map(|(name, digest)| name.ends_with(extension).then_some(*digest))
            .unwrap()
    }

    /// Makes the static library `library` with the compiler `rustc`. Its one function, `value`, returns `value`. The
    /// source is `value.rs` in the directory of the scratch.
    fn staticlib(&self, rustc: &Path, library: &Path, value: u32) {
        let source = self.dir.join("value.rs");
        let text = format!("#[unsafe(no_mangle)]\npub extern \"C\" fn value() -> u32 {{\n    {value}\n}}\n");
        fs::write(&source, text).unwrap();
        let made = Command::new(rustc)
            .args(["--crate-type", "staticlib", "-o"])
            .args([library, &source])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    /// The pinned toolchain, which the workspace `one` selects.
    fn toolchain(&self) -> Toolchain {
        let (set, counts) = self.set();
        let one = self.dir.join("one");
        let request = self.request(&one, &set, &counts);
        rt::Runtime::new()
            .unwrap()
            .run(async |runtime| query::toolchain(runtime, &request).await)
            .result
            .unwrap()
    }

    /// Whether the pinned compiler builds fixtures for Linux with glibc.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn gnu_fixture(&self) -> bool {
        cfg!(target_os = "linux") && self.toolchain().host.contains("-linux-gnu")
    }

    /// Runs the pinned compiler through a fixture that waits at this lock before the producer exits.
    /// Probes and other compiles pass through. The fixture has its own store, so the test starts with an empty store.
    /// Before it compiles, the producer writes its process ID, which is also its process group, to `producer.group` in
    /// its output directory ([`Scratch::group`]), which its write rule lets it write. It renames a whole file into place,
    /// so a test that sees the file reads the whole ID.
    /// The compile of the crate `hold` gets a fifo `hold` in its output directory, which holds its seal open. The compile
    /// ends only once the test opens the fifo to write. With a sixth line of settings, the fixture names that host
    /// ([`Scratch::planted`]). One test process builds the fixture once. Each gate writes its own settings to `gate`
    /// beside the fixture.
    fn gate(&mut self, producer: &str, fail: bool, hold: Option<&str>) -> fs::File {
        static FIXTURE: std::sync::OnceLock<(Vec<u8>, fs::Permissions)> = std::sync::OnceLock::new();
        let fixture = FIXTURE.get_or_init(|| {
            let compiler = Self::new();
            let toolchain = compiler.toolchain();
            let source = format!(
                r#"fn main() {{
    let gate = std::fs::read_to_string(std::env::current_exe().unwrap().with_file_name("gate")).unwrap();
    let gate: Vec<&str> = gate.lines().collect();
    let (producer, fail, hold, path) = (gate[0], gate[1] == "true", gate[2], gate[3]);
    let (host, real) = (gate.get(4).copied().unwrap_or_default(), {real:?});
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    for (at, arg) in args.iter_mut().filter(|_| !host.is_empty()).enumerate() {{
        let text = arg.to_string_lossy().replace(host, real);
        *arg = match text.strip_prefix('@') {{
            Some(file) => {{
                let copy = std::env::temp_dir().join(format!("{{}}-{{at}}.rsp", std::process::id()));
                std::fs::write(&copy, std::fs::read_to_string(file).unwrap().replace(host, real)).unwrap();
                format!("@{{}}", copy.display()).into()
            }}
            None => text.into(),
        }};
    }}
    if !host.is_empty() && args.iter().any(|arg| arg == "-vV") {{
        let verbose = std::process::Command::new({rustc:?}).args(&args).output().unwrap();
        let text = String::from_utf8(verbose.stdout).unwrap();
        print!("{{}}", text.replace(&format!("host: {{real}}"), &format!("host: {{host}}")));
        std::process::exit(verbose.status.code().unwrap_or(1));
    }}
    let response = args.first().and_then(|arg| arg.to_str()).and_then(|arg| arg.strip_prefix('@'));
    let lines = || args.iter().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>().join("\n");
    let response = response.map(|path| std::fs::read_to_string(path).unwrap()).unwrap_or_else(lines);
    let value = |name: &str| response.lines().zip(response.lines().skip(1)).find_map(|(key, value)| (key == name).then_some(value));
    let producer = value("--crate-name") == Some(producer) && !response.lines().any(|arg| arg == "--test");
    if producer {{
        let group = std::path::Path::new(value("--out-dir").unwrap()).join("producer.group");
        let partial = group.with_extension("partial");
        std::fs::write(&partial, std::process::id().to_string()).unwrap();
        std::fs::rename(partial, group).unwrap();
    }}
    let status = std::process::Command::new({rustc:?}).args(&args).status().unwrap();
    if value("--crate-name") == Some(hold) {{
        let fifo = std::path::Path::new(value("--out-dir").unwrap()).join("hold");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        drop(std::fs::File::open(fifo).unwrap());
    }}
    if producer {{
        let gate = std::fs::File::open(path).unwrap();
        gate.lock_shared().unwrap();
        if fail {{ std::process::exit(1); }}
    }}
    std::process::exit(status.code().unwrap_or(1));
}}
"#,
                rustc = toolchain.rustc,
                real = toolchain.host,
            );
            let project = compiler.write(
                "compiler",
                &[
                    ("subrosa.toml", "[package]\nname = \"compiler\"\n"),
                    ("src/main.rs", &source),
                ],
            );
            let (built, _) = compiler.build(&project);
            let done = built.actions[0].as_ref().unwrap();
            let (file, _) = done
                .artifacts
                .iter()
                .find(|(name, _)| Path::new(name).extension().is_none_or(|extension| extension == "exe"))
                .unwrap();
            let program = compiler.store().path(&done.dir).join(file);
            (
                fs::read(&program).unwrap(),
                fs::metadata(&program).unwrap().permissions(),
            )
        });
        let sysroot = self.dir.join("toolchain");
        let bin = sysroot.join("bin");
        fs::create_dir_all(&bin).unwrap();
        // Store cleanup can run between the test releasing the lock and the compiler opening it.
        let path = sysroot.join("producer.lock");
        let gate = fs::File::create(&path).unwrap();
        gate.lock().unwrap();
        let settings = [
            producer.to_owned(),
            fail.to_string(),
            hold.unwrap_or_default().to_owned(),
            path.display().to_string(),
        ];
        fs::write(bin.join("gate"), settings.join("\n")).unwrap();
        // Reopening the compiler for writes can invalidate its signature on macOS. Set its time only once.
        if self.sysroot != sysroot {
            library(&sysroot, &crate::toolchain::host().unwrap());
            let rustc = bin.join(crate::toolchain::RUSTC);
            fs::write(&rustc, &fixture.0).unwrap();
            fs::set_permissions(&rustc, fixture.1.clone()).unwrap();
            writable(&rustc);
            age(&sysroot);
            self.sysroot = sysroot;
        }
        self.feed = Some(Arc::default());
        gate
    }

    /// The process ID of the producer of [`Scratch::gate`], from `producer.group` in its output directory, once it wrote it.
    fn group(&self) -> Option<String> {
        let mut outs = fs::read_dir(self.dir.join("store/out")).into_iter().flatten().flatten();
        outs.find_map(|out| fs::read_to_string(out.path().join("producer.group")).ok())
    }

    /// The compiler of [`Scratch::gate`] with no producer and no wait, which names `host` as its host. `rustc -vV`
    /// gives it, and each argument that names it, also in a response file, names the host of the pinned compiler again.
    fn planted(&mut self, host: &str) {
        drop(self.gate("", false, None));
        let settings = self.sysroot.join("bin/gate");
        let text = fs::read_to_string(&settings).unwrap();
        fs::write(&settings, format!("{text}\n{host}")).unwrap();
        library(&self.sysroot, host);
        age(&self.sysroot);
    }

    /// Store files with relative paths, bytes, and modification times. Captured after operation flushes remove their
    /// marks. A link of an incremental slot gives its target.
    fn snapshot(&self) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
        let store = self.dir.join("store");
        flushed(&self.dir.join("store"));
        let mut files = Vec::new();
        let mut dirs = vec![store.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let metadata = fs::symlink_metadata(&path).unwrap();
                if metadata.is_dir() {
                    dirs.push(path);
                } else {
                    let bytes = match metadata.is_symlink() {
                        true => fs::read_link(&path).unwrap().into_os_string().into_encoded_bytes(),
                        false => fs::read(&path).unwrap(),
                    };
                    files.push((
                        path.strip_prefix(&store).unwrap().to_owned(),
                        bytes,
                        metadata.modified().unwrap(),
                    ));
                }
            }
        }
        files.sort();
        files
    }
}

/// Sets the modification time and the change time of the open file or directory `file` to `at`. std sets no change
/// time, and `SetFileInformationByHandle` sets each time of `FILE_BASIC_INFO` that is not zero. The handle needs
/// `FILE_WRITE_ATTRIBUTES`.
#[cfg(windows)]
fn date(file: &fs::File, at: std::time::SystemTime) {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::{FILE_BASIC_INFO, FileBasicInfo, SetFileInformationByHandle};
    let since = at.duration_since(std::time::UNIX_EPOCH).unwrap();
    // A time of Windows counts 100 ns from 1601.
    let ticks = i64::try_from(since.as_nanos() / 100).unwrap() + 116_444_736_000_000_000;
    let info = FILE_BASIC_INFO {
        LastWriteTime: ticks,
        ChangeTime: ticks,
        ..FILE_BASIC_INFO::default()
    };
    let size = u32::try_from(size_of::<FILE_BASIC_INFO>()).unwrap();
    // SAFETY: `file` owns an open handle through the call, and `info` is a `FILE_BASIC_INFO` of `size` bytes, the record
    // of the class.
    #[expect(unsafe_code, reason = "a foreign call")]
    let set =
        unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileBasicInfo, (&raw const info).cast(), size) };
    assert_ne!(set, 0, "{}", std::io::Error::last_os_error());
}

/// Ages the fixture's own files and directories. An output link can point into the sealed store.
fn age(root: &Path) {
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            let path = entry.path();
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() {
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
            }
        }
        crate::sys::fs::settle(&dir).unwrap();
    }
}

/// Makes `path` writable again, so that a test can damage it or remove it.
fn writable(path: &Path) {
    let mut permissions = fs::metadata(path).unwrap().permissions();
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "a test damages a store file on purpose"
    )]
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions).unwrap();
}

/// The result record of `done`. The run of a build script that gets a path of its worktree serves one workspace, so its
/// record is at the key of that workspace, which the store names in `state/`.
fn record(store: &Store, done: &super::Done) -> store::Recorded {
    let key = store::key(&done.invocation, &done.observed);
    let mut workspaces = fs::read_dir(store.path("state")).into_iter().flatten().flatten();
    let local = |workspace: fs::DirEntry| store.result(&store::local(&key, workspace.file_name().to_str()?));
    (store.result(&key).or_else(|| workspaces.find_map(local)))
        .unwrap_or_else(|| panic!("the store has no record of the run: {:?}", done.impure))
}

/// Contract (and The build memo): each action writes one output directory in place
/// and makes its files read-only. A final file that one writable hard link of `target/` holds is the exception: on a
/// volume that cannot clone, it takes write access with its link (`sys::fs::share`). It sets the directory time to one
/// second after the epoch, outside the racy
/// interval. One record names the directory, its tree, and consumed artifact digests. Libraries consume library
/// metadata. Binaries consume linked libraries. A check of the tree reads each file again, except a file that the
/// link of a binary names by its key. The binary runs from the store, and it reads `util` only through the closure of
/// `mid`. A warm no-op starts no process, changes no file of the store or the state, and prints the warning of the
/// record again. For people it decodes no Cargo identity. A copy of the workspace at another path reuses each result,
/// and a query between two builds keeps the outcome. `sr check` keeps only metadata. Catches warm builds that run
/// rustc or write the store, and keys with machine paths. Catches incorrect record directories, trees, consumed
/// artifacts, and incomplete library closures. Also catches writable outputs, incorrect sealed-directory times, lost
/// warm warnings, and missing reuse marks. An edit to unread workspace metadata must keep the saved build.
/// Catches a replay for people that names units, outcomes lost from query
/// state, and checks that link. Each executed action traces its full publication key and its matching attempt.
/// Catches invocation digests reported as action keys, absent attempts, and executions reported for reuse.
/// Oracle: the fixture has three crates and one warning.
#[test]
fn a_warm_build_runs_nothing_and_a_second_worktree_reuses_each_result() {
    let mut scratch = Scratch::new();
    let one = scratch.dir.join("one");
    scratch.plan(&one);
    let (cold, processes) = scratch.run(&one, Mode::Build);
    let rustc = format!("rustc{}", std::env::consts::EXE_SUFFIX);
    assert_eq!(processes, [rustc.as_str(); 3]);
    let warning = cold.report.rendered.clone();
    let text = crate::cli::render::compiler(&warning[0].reported.rendered(), false);
    assert!(text.starts_with("warning: function `unused` is never used"), "{text}");
    let cold = cold.outcome.unwrap();
    let store = scratch.store();
    let spans = crate::sys::rt::tests::spans(&fs::read(scratch.dir.join("trace.json")).unwrap());
    let actions: Vec<&Span> = spans.iter().filter(|span| span.category == "execution").collect();
    assert_eq!(actions.len(), 6);
    let consumed = [
        vec![],
        vec![Scratch::artifact(&cold, 0, ".rmeta")],
        vec![
            Scratch::artifact(&cold, 0, ".rmeta"),
            Scratch::artifact(&cold, 0, ".rlib"),
            Scratch::artifact(&cold, 1, ".rmeta"),
            Scratch::artifact(&cold, 1, ".rlib"),
        ],
    ];
    for (index, (done, consumed)) in cold.done().zip(consumed).enumerate() {
        let action = index.to_string();
        let span = |name| {
            actions
                .iter()
                .find(|span| span.name == name && span.args.first().unwrap().1 == action)
                .unwrap()
        };
        let mut expected = vec![
            ("action".to_owned(), action.clone()),
            ("invocation".to_owned(), done.invocation.hex().digits(64).to_owned()),
            ("directory".to_owned(), done.dir.clone()),
        ];
        assert_eq!(span("attempt").args, expected);
        let execution = span("executed");
        let key = execution.args.iter().find(|(name, _)| name == "key").unwrap();
        let key: B3 = format!("b3:{}", key.1).parse().unwrap();
        expected.insert(2, ("key".to_owned(), key.hex().digits(64).to_owned()));
        assert_eq!(execution.args, expected);
        assert_eq!(key, store::key(&done.invocation, &done.observed));
        let recorded = store.result(&key).unwrap();
        assert_eq!(
            (&recorded.dir, &recorded.artifacts, recorded.consumed),
            (&done.dir, &done.artifacts, consumed)
        );
        // The link of `app` names each object and each file of more than one leaf by its key, which no check of the
        // tree reads.
        let large = |path: &Path| {
            index == 2 && (fs::metadata(path).unwrap().len() > crate::digest::LEAF || crate::sys::fs::object(path))
        };
        let named = (fs::read_dir(store.path(&done.dir)).unwrap()).any(|entry| large(&entry.unwrap().path()));
        assert_eq!(store.tree(&done.dir).unwrap() == recorded.tree, !named);
        for entry in fs::read_dir(store.path(&done.dir)).unwrap() {
            let path = entry.unwrap().path();
            let metadata = fs::metadata(&path).unwrap();
            let shared = (done.shared.iter()).any(|(name, _)| path.file_name() == Some(name.as_ref()));
            let linked = shared && crate::sys::fs::links(&path, &metadata).unwrap() == 2;
            assert!(metadata.permissions().readonly() || linked, "{}", path.display());
        }
        let sealed = fs::metadata(store.path(&done.dir)).unwrap().modified().unwrap();
        assert_eq!(sealed, std::time::UNIX_EPOCH + std::time::Duration::from_secs(1));
    }
    let (app, _) = (cold.actions[2].as_ref().unwrap().artifacts.iter())
        .find(|(name, _)| *name == format!("app{}", std::env::consts::EXE_SUFFIX))
        .unwrap();
    let ran = Command::new(store.path(&cold.actions[2].as_ref().unwrap().dir).join(app))
        .output()
        .unwrap();
    assert_eq!(ran.stdout, b"hi\n");

    let before = scratch.snapshot();
    // A reader for people, as the live line of the terminal is. The cold build named no unit of its warning.
    scratch.feed = Some(Arc::new(Feed::new(false)));
    let (warm, processes) = scratch.run(&one, Mode::Build);
    let spans = crate::sys::rt::tests::spans(&fs::read(scratch.dir.join("trace.json")).unwrap());
    assert!(!spans.iter().any(|span| span.category == "execution"), "{spans:?}");
    scratch.feed = None;
    let reused: Vec<Given> = (warning.iter())
        .map(|given| Given {
            reused: true,
            ..given.clone()
        })
        .collect();
    assert_eq!((processes.len(), &warm.report.rendered), (0, &reused));
    assert_eq!(*warm.outcome.unwrap(), *cold);
    assert!(
        scratch.snapshot() == before,
        "a warm no-op wrote the store or the state"
    );
    // A query between two builds keeps the outcome of the build in the state, so the next build is still a no-op.
    scratch.query(&one);
    let (after, processes) = scratch.run(&one, Mode::Build);
    assert_eq!((processes.len(), after.report.fresh), (0, false));

    let manifest = one.join("subrosa.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(manifest, format!("{text}\n[workspace.metadata.fixture]\nlevel = 1\n")).unwrap();
    let (after, processes) = scratch.run(&one, Mode::Build);
    assert!(!after.report.fresh, "unread workspace metadata invalidated the build");
    assert_eq!((processes, after.report.rendered), (Vec::new(), reused));
    assert_eq!(*after.outcome.unwrap(), *cold);

    let two = scratch.workspace("two");
    scratch.plan(&two);
    let (copy, processes) = scratch.build(&two);
    assert_eq!((processes.len(), &*copy), (0, &*cold));

    scratch.plan(&one);
    let (check, processes) = scratch.run(&one, Mode::Check);
    assert_eq!(processes.len(), 3);
    let check = check.outcome.unwrap();
    let kept: Vec<Vec<&str>> = (check.done())
        .map(|done| {
            let mut kinds: Vec<&str> = (done.artifacts.iter())
                .map(|(name, _)| name.rsplit('.').next().unwrap())
                .collect();
            kinds.sort_unstable();
            kinds
        })
        .collect();
    assert_eq!(kept, [["rmeta"], ["rmeta"], ["rmeta"]]);
}

/// Contract: editing `util` rebuilds it and downstream crates. Its metadata holds
/// the spans that the edit moves. Prediction names each new directory. `util` keeps its invocation, so its latest
/// path set predicts its key. `mid` and `app` read new digests. Their new invocations have no records and predict
/// themselves. An edit keeps the paths that `util` reads, so it writes no invocation record. Reverting after nine
/// edits simulates a branch switch. The current digests of the path set give the first build's key. Each action
/// reuses its earlier result. No process starts. Catches keys without source or input digests, and directories named
/// before prediction. Also catches edits that rewrite invocation records and records limited to eight value sets.
/// Oracle: the edit keeps the paths that `util` reads, so its prediction is the key of its run.
#[test]
fn an_edit_rebuilds_and_the_edit_back_reuses_the_earlier_result() {
    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    scratch.plan(&one);
    let (first, _) = scratch.build(&one);
    let record = scratch
        .dir
        .join("store/invocations-v4")
        .join(first.actions[0].as_ref().unwrap().invocation.hex().digits(32));
    let stat = || {
        let metadata = fs::metadata(&record).unwrap();
        (metadata.len(), metadata.modified().unwrap())
    };
    let written = stat();
    let lib = one.join("util/src/lib.rs");
    let named = |digest: &B3| format!("out/{}", digest.hex().digits(32));
    for edit in 0..9 {
        fs::write(&lib, UTIL.replace("\"hi\"", &format!("\"hello {edit}\""))).unwrap();
        let (edited, processes) = scratch.build(&one);
        assert_eq!(processes.len(), 3);
        let util = edited.actions[0].as_ref().unwrap();
        assert_eq!(util.dir, named(&store::key(&util.invocation, &util.observed)));
        for done in edited.actions[1..].iter().flatten() {
            assert_eq!(done.dir, named(&done.invocation));
        }
    }
    assert_eq!(stat(), written);
    fs::remove_file(record).unwrap();
    fs::write(&lib, UTIL).unwrap();
    scratch.plan(&one);
    let (back, processes) = scratch.build(&one);
    assert_eq!((processes.len(), &*back), (0, &*first));
}

/// An edit to an unused dependency or its private input must spare an independent consumer.
/// A comment, a string or a longer name can mention the producer without using the crate.
/// On Windows, the compiler also reads system libraries. Scanning them as source would force an extra compile.
/// The relay still reads the producer. Reusing its caller would give rustc an incompatible library.
/// The shared offset must trigger compilation through scale even after reuse skips an edit to bias.
/// An earlier skipped edit must not hide the file that starts using the producer.
#[test]
fn an_unused_direct_dependency_spares_only_an_independent_library() {
    use events::Why;
    let scratch = Scratch::new();
    let source = |value: &str| format!("pub fn reading() -> u32 {{ inner() }}\nfn inner() -> u32 {{ {value} }}\n");
    let producer = |value: u32| source(&format!("bias::reading() + offset::reading() + {value}"));
    let measure = "/* A reading /* from scale */ without producer. */\n\
                   pub const LABEL: &str = r#\"producer::reading()!\"#;\n\
                   pub fn units() -> u32 { let producer_scale = scale::reading(); producer_scale }\n";
    let root = scratch.write(
        "aliases",
        &[
            (
                "subrosa.toml",
                "[workspace]\nmembers = [\"bias\", \"producer\", \"offset\", \"scale\", \"relay\", \"separate\", \"indirect\", \"app\"]\n",
            ),
            ("bias/subrosa.toml", "[package]\nname = \"bias\"\n"),
            ("bias/src/lib.rs", &source("0")),
            (
                "producer/subrosa.toml",
                "[package]\nname = \"producer\"\n[deps]\nbias = true\noffset = true\n",
            ),
            ("producer/src/lib.rs", &producer(11)),
            ("offset/subrosa.toml", "[package]\nname = \"offset\"\n"),
            ("offset/src/lib.rs", &source("1")),
            (
                "scale/subrosa.toml",
                "[package]\nname = \"scale\"\n[deps]\noffset = true\n",
            ),
            ("scale/src/lib.rs", "pub fn reading() -> u32 { offset::reading() }\n"),
            (
                "relay/subrosa.toml",
                "[package]\nname = \"relay\"\n[deps]\nproducer = true\n",
            ),
            ("relay/src/lib.rs", "pub fn via() -> u32 { producer::reading() }\n"),
            (
                "separate/subrosa.toml",
                "[package]\nname = \"separate\"\n[deps]\nproducer = true\nscale = true\n",
            ),
            (
                "separate/src/lib.rs",
                "//! Report the scale, independent of producer.\nmod measure;\npub use measure::{LABEL, units};\n",
            ),
            ("separate/src/measure.rs", measure),
            (
                "indirect/subrosa.toml",
                "[package]\nname = \"indirect\"\n[deps]\nproducer = true\nrelay = true\n",
            ),
            ("indirect/src/lib.rs", "pub fn through() -> u32 { relay::via() }\n"),
            (
                "app/subrosa.toml",
                "[package]\nname = \"app\"\n[deps]\nproducer = true\nseparate = true\nindirect = true\n",
            ),
            (
                "app/src/main.rs",
                "fn main() { println!(\"{} {} {}\", producer::reading(), separate::units(), indirect::through()); }\n",
            ),
        ],
    );
    scratch.plan(&root);
    let verify = |expected: &[&str], output: &[u8], changed: Option<(&str, Why)>| {
        let rustc = format!("rustc{}", std::env::consts::EXE_SUFFIX);
        for mode in [Mode::Check, Mode::Build] {
            let (build, processes) = scratch.run(&root, mode);
            let mut ran = starts(&build);
            ran.sort_unstable();
            assert_eq!(
                ran,
                expected,
                "{mode:?}: {:?}, {:?}",
                reasons(&build),
                build.report.rendered
            );
            assert_eq!(processes, vec![rustc.as_str(); expected.len()]);
            if let Some(reason) = &changed {
                assert!(reasons(&build).contains(reason), "{mode:?}: {:?}", reasons(&build));
            }
            let outcome = build.outcome.unwrap();
            if mode == Mode::Build {
                assert_eq!(printed(&scratch.store(), &outcome), output);
            }
        }
    };
    let dependency = |name: &str| Why::Output(name.to_owned());
    verify(
        &[
            "app", "bias", "indirect", "offset", "producer", "relay", "scale", "separate",
        ],
        b"12 1 12\n",
        None,
    );
    fs::write(root.join("producer/src/lib.rs"), producer(17)).unwrap();
    verify(
        &["app", "indirect", "producer", "relay"],
        b"18 1 18\n",
        Some(("indirect", dependency("producer"))),
    );
    fs::write(
        root.join("scale/src/lib.rs"),
        "pub fn reading() -> u32 { offset::reading() + 6 }\n",
    )
    .unwrap();
    verify(
        &["app", "scale", "separate"],
        b"18 7 18\n",
        Some(("separate", dependency("scale"))),
    );
    fs::write(root.join("bias/src/lib.rs"), source("2")).unwrap();
    verify(
        &["app", "bias", "indirect", "producer", "relay"],
        b"20 7 20\n",
        Some(("indirect", dependency("bias"))),
    );
    fs::write(root.join("offset/src/lib.rs"), source("3")).unwrap();
    verify(
        &["app", "indirect", "offset", "producer", "relay", "scale", "separate"],
        b"22 9 22\n",
        Some(("separate", dependency("offset"))),
    );
    fs::write(root.join("bias/src/lib.rs"), source("4")).unwrap();
    verify(&["app", "bias", "indirect", "producer", "relay"], b"24 9 24\n", None);
    fs::write(
        root.join("separate/src/measure.rs"),
        measure.replace("scale::reading()", "r#producer::reading()"),
    )
    .unwrap();
    verify(
        &["app", "separate"],
        b"24 24 24\n",
        Some(("separate", Why::File("separate/src/measure.rs".to_owned()))),
    );
    fs::write(root.join("producer/src/lib.rs"), producer(23)).unwrap();
    verify(
        &["app", "indirect", "producer", "relay", "separate"],
        b"30 30 30\n",
        Some(("separate", dependency("producer"))),
    );
}

/// A changing identifier from a dependency's build script must reach the program.
/// Recompiling an independent library wastes a compiler call. A native search path still requires a fresh check.
#[test]
fn an_unused_dependency_can_get_its_identifier_from_a_build_script() {
    let scratch = Scratch::new();
    let root = scratch.write(
        "identifier",
        &[
            (
                "subrosa.toml",
                "[workspace]\nmembers = [\"stamp\", \"other\", \"app\"]\n",
            ),
            ("stamp/subrosa.toml", "[package]\nname = \"stamp\"\n"),
            ("stamp/id", "first"),
            (
                "stamp/build.rs",
                r#"fn main() {
    let id = std::fs::read_to_string("id").unwrap();
    println!("cargo::rustc-env=BUILD_ID={}", id);
    if id.starts_with("native") {
        println!("cargo::rustc-link-search=native={}", std::env::var("OUT_DIR").unwrap());
    }
}
"#,
            ),
            ("stamp/src/lib.rs", "pub const ID: &str = env!(\"BUILD_ID\");\n"),
            (
                "other/subrosa.toml",
                "[package]\nname = \"other\"\n[deps]\nstamp = true\n",
            ),
            ("other/src/lib.rs", "pub fn name() -> &'static str { \"other\" }\n"),
            (
                "app/subrosa.toml",
                "[package]\nname = \"app\"\n[deps]\nstamp = true\nother = true\n",
            ),
            (
                "app/src/main.rs",
                "fn main() { println!(\"{} {}\", other::name(), stamp::ID); }\n",
            ),
        ],
    );
    let (original, _) = scratch.build(&root);
    let edit = |id: &str, expected: &[&str]| {
        fs::write(root.join("stamp/id"), id).unwrap();
        let (build, _) = scratch.run(&root, Mode::Build);
        let mut ran = starts(&build);
        ran.sort_unstable();
        assert_eq!(ran, expected, "{:?}", reasons(&build));
        assert_eq!(
            printed(&scratch.store(), &build.outcome.unwrap()),
            format!("other {id}\n").as_bytes()
        );
    };
    edit("later", &["app", "build-script-build", "stamp"]);
    for id in ["native1", "native2"] {
        edit(id, &["app", "build-script-build", "other", "stamp"]);
    }
    assert_eq!(printed(&scratch.store(), &original), b"other first\n");
}

/// An edit to a binary needs no publication lock for its unchanged libraries.
/// Catches dependencies that wait behind another build even when their results already validate.
/// The fixture changes only `app`.
#[test]
fn an_edit_claims_only_the_action_that_must_publish() {
    let mut scratch = Scratch::new();
    scratch.request.profile = "release".to_owned();
    let root = scratch.dir.join("one");
    scratch.build(&root);
    fs::write(
        root.join("app/src/main.rs"),
        "fn main() { println!(\"{}!\", mid::greet()); }\n",
    )
    .unwrap();
    let (edited, processes) = scratch.run(&root, Mode::Build);
    edited.outcome.unwrap();
    assert_eq!(processes, [format!("rustc{}", std::env::consts::EXE_SUFFIX)]);
    let log = edited.report.log;
    let claims: Vec<_> = log
        .events
        .iter()
        .filter(|event| event.kind == Kind::Wait(Wait::Claim))
        .map(|event| log.name(event.action))
        .collect();
    assert_eq!(claims, ["app"]);
}

/// Contract: each package has one test crate, `tests/main.rs`. Other files under
/// `tests/` are its modules. One linked test binary runs their tests. The legacy form `test-layout = "cargo"` links a
/// test binary for each file of `tests/`, and warns with SR1018, which names the links. The kind `test` also builds
/// the test harness of each library. A Rust file of `tests/` that no compile reads warns with SR5015, also when a
/// macro examines it. A `mod` item for it ends the warning. A file of other data gets no warning. A warm no-op takes
/// the warnings from the stored layout and computes none. Catches test modules built as separate crates and module
/// tests that never run. Also catches legacy layouts that link one binary or warn without counts. Catches missing
/// unread-file warnings, examined files taken as read, and warnings for data files. Catches warnings lost on warm
/// no-ops, a stored layout that does not decode, and warnings retained after the file builds. Oracle: the files below,
/// the summary of libtest, `test result: ok. 1 passed`, and the query spans of the trace.
#[test]
fn a_package_links_one_test_binary_and_the_layout_of_cargo_one_for_each_file() {
    let mut scratch = Scratch::new();
    scratch.request.kinds = vec![crate::project::CrateKind::Test];
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"native\", \"legacy\"]\n"),
        (
            "native/subrosa.toml",
            "[package]\nname = \"native\"\n\n[test-deps]\nprobe = { path = \"../probe\" }\n",
        ),
        ("native/src/lib.rs", "pub fn one() -> u32 {\n    1\n}\n"),
        ("native/tests/main.rs", "mod helper;\n\nprobe::examine!();\n"),
        ("native/tests/data.txt", "one\n"),
        (
            "native/tests/helper.rs",
            "#[test]\nfn helper() {\n    assert_eq!(native::one(), 1);\n}\n",
        ),
        ("native/tests/orphan.rs", "#[test]\nfn orphan() {}\n"),
        (
            "legacy/subrosa.toml",
            "[package]\nname = \"legacy\"\ntest-layout = \"cargo\"\n",
        ),
        ("legacy/src/lib.rs", ""),
        ("legacy/tests/a.rs", "#[test]\nfn a() {}\n"),
        ("legacy/tests/b.rs", "#[test]\nfn b() {}\n"),
        (
            "probe/Cargo.toml",
            "[package]\nname = \"probe\"\nversion = \"1.0.0\"\nedition = \"2024\"\n\n[lib]\nproc-macro = true\n",
        ),
        // The macro examines `orphan.rs` and reads no byte of it, as a macro that makes tests from files can.
        (
            "probe/src/lib.rs",
            "extern crate proc_macro;\n\n#[proc_macro]\n\
             pub fn examine(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
             let dir = std::env::var(\"CARGO_MANIFEST_DIR\").unwrap();\n    \
             assert!(std::path::Path::new(&dir).join(\"tests/orphan.rs\").is_file());\n    \
             proc_macro::TokenStream::new()\n}\n",
        ),
    ];
    let root = scratch.write("layouts", &files);
    scratch.plan(&root);
    let warned = |build: &query::Build| {
        let mut warnings: Vec<(&str, &str)> = (build.warnings.iter())
            .map(|warning| (warning.code, warning.message.as_str()))
            .collect();
        warnings.sort_unstable();
        warnings
            .into_iter()
            .map(|(code, message)| format!("{code} {message}"))
            .collect::<Vec<_>>()
    };
    let legacy = "SR1018 `legacy` keeps the test layout of Cargo: its test dependencies link 2 times".to_owned();
    let orphan = "SR5015 no compile reads `native/tests/orphan.rs`".to_owned();
    let layouts = || {
        let spans = crate::sys::rt::tests::spans(&fs::read(scratch.dir.join("trace.json")).unwrap());
        (spans.iter())
            .filter(|span| span.category == "query" && span.name == "TestLayout")
            .count()
    };
    let (cold, _) = scratch.run(&root, Mode::Build);
    assert_eq!((warned(&cold), layouts()), (vec![legacy.clone(), orphan.clone()], 1));
    let store = scratch.store();
    let mut binaries: Vec<(String, String)> = (cold.outcome.as_ref().unwrap().done())
        .flat_map(|done| done.artifacts.iter().map(move |(name, _)| (done, name)))
        .filter(|(_, name)| Path::new(name).extension().is_none_or(|extension| extension == "exe"))
        .map(|(done, name)| {
            let output = Command::new(store.path(&done.dir).join(name)).output().unwrap();
            let summary = String::from_utf8(output.stdout).unwrap();
            let summary = summary.lines().find(|line| line.starts_with("test result:")).unwrap();
            let passed = summary.split(';').next().unwrap().to_owned();
            // A binary is `<crate>-<hash>` on Unix and `<crate>.exe` on Windows.
            (name.split(['-', '.']).next().unwrap().to_owned(), passed)
        })
        .collect();
    binaries.sort();
    // The kind `test` also builds the test harness of each library, with no test.
    let ran = |name: &str, tests: u8| (name.to_owned(), format!("test result: ok. {tests} passed"));
    assert_eq!(
        binaries,
        [
            ran("a", 1),
            ran("b", 1),
            ran("legacy", 0),
            ran("native", 0),
            ran("native", 1)
        ]
    );
    let (warm, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(
        (processes.len(), warned(&warm), layouts()),
        (0, vec![legacy.clone(), orphan], 0)
    );
    fs::write(
        root.join("native/tests/main.rs"),
        "mod helper;\nmod orphan;\n\nprobe::examine!();\n",
    )
    .unwrap();
    let (edited, _) = scratch.run(&root, Mode::Build);
    assert_eq!(warned(&edited), [legacy]);
}

/// Contract: a Rust file of `tests/` that no compile of its package reads warns with SR5015, also in a package without
/// `tests/main.rs` or without any crate. A file that a declared test crate or the test harness of the library reads
/// gets no warning. Neither does a hidden file, a file of a package whose `discover` leaves tests out, or a file that
/// a crate with a disabled required feature can hold. A request names only the files of its packages. Catches test
/// files that never run and give no message, and warnings for correct packages. Oracle: the files below.
#[test]
fn a_test_file_that_no_compile_reads_is_named_without_a_test_crate() {
    let mut scratch = Scratch::new();
    scratch.request.kinds = vec![crate::project::CrateKind::Test];
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"bare\", \"gated\", \"library\", \"listed\"]\n",
        ),
        ("bare/subrosa.toml", "[package]\nname = \"bare\"\n"),
        ("bare/tests/alone.rs", "#[test]\nfn alone() {}\n"),
        (
            "gated/subrosa.toml",
            "[package]\nname = \"gated\"\n\n[features]\ngpu = []\n\n[crates.gpu]\nkind = \"test\"\n\
             path = \"tests/gpu.rs\"\nrequires = [\"gpu\"]\n",
        ),
        ("gated/tests/main.rs", "#[test]\nfn one() {}\n"),
        ("gated/tests/gpu.rs", "mod device;\n"),
        ("gated/tests/device.rs", ""),
        (
            "library/subrosa.toml",
            "[package]\nname = \"library\"\n\n[crates.declared]\nkind = \"test\"\npath = \"tests/declared.rs\"\n",
        ),
        (
            "library/src/lib.rs",
            "#[cfg(test)]\n#[path = \"../tests/inner.rs\"]\nmod inner;\n",
        ),
        ("library/tests/.hidden.rs", ""),
        ("library/tests/alone.rs", "#[test]\nfn alone() {}\n"),
        ("library/tests/declared.rs", "mod module;\n"),
        ("library/tests/inner.rs", ""),
        ("library/tests/module.rs", ""),
        (
            "listed/subrosa.toml",
            "[package]\nname = \"listed\"\ndiscover = [\"lib\"]\n",
        ),
        ("listed/src/lib.rs", ""),
        ("listed/tests/notes.rs", ""),
    ];
    let root = scratch.write("silent", &files);
    scratch.plan(&root);
    let unread = |package: &str| ("SR5015", format!("no compile reads `{package}/tests/alone.rs`"));
    for (packages, expected) in [
        (Vec::new(), vec![unread("bare"), unread("library")]),
        (vec!["library".to_owned()], vec![unread("library")]),
    ] {
        scratch.request.packages = packages;
        let (build, _) = scratch.run(&root, Mode::Check);
        build.outcome.unwrap();
        let warnings: Vec<_> = (build.warnings.into_iter())
            .map(|warning| (warning.code, warning.message.clone()))
            .collect();
        assert_eq!(warnings, expected);
    }
}

/// Contract: an action that runs again for a key with a record keeps that record, which
/// wins. A nondeterminism finding holds both the record's tree and the run's tree. It is no error, and the outcome
/// takes the winner. A binary names objects by path, so a link in another directory produces another tree. On Linux
/// and macOS that is by design: the binary, and each Linux library, names its objects or `.dwo` files there for the
/// debugger, so it is no finding. The unmanaged MSVC link of this test names its paths in the PDB, so on Windows it is
/// a finding. Catches lost findings, findings for equal trees, a finding for a Linux library, second records that fail
/// the build or replace the first, outcomes that keep losing directories, and needless compiles after an interruption
/// removes the invocation index.
/// Each surviving result holds its observed input paths. An index with a different path set forces another run.
/// The release profile gives each new compile its own directory. With no optimization, the library holds code.
#[test]
fn a_second_tree_for_one_key_is_a_finding() {
    let mut scratch = Scratch::new();
    let one = scratch.dir.join("one");
    let manifest = fs::read_to_string(one.join("subrosa.toml")).unwrap();
    let profile = "\n[profile.traced]\ninherits = \"release\"\ndebug = \"full\"\nopt-level = 0\n";
    fs::write(one.join("subrosa.toml"), format!("{manifest}{profile}")).unwrap();
    age(&one);
    scratch.request.profile = "traced".to_owned();
    scratch.plan(&one);
    let (first, _) = scratch.build(&one);
    fs::remove_dir_all(scratch.dir.join("store/invocations-v4")).unwrap();
    scratch.plan(&one);
    let (restored, processes) = scratch.run(&one, Mode::Build);
    assert_eq!((processes, restored.report.findings), (Vec::new(), Vec::new()));
    assert_eq!(*restored.outcome.unwrap(), *first);
    let store = scratch.store();
    let operation = store.begin("different-input-set").unwrap();
    for done in first.actions.iter().flatten() {
        let (lines, sets) = store.invocation(&done.invocation).unwrap();
        assert_eq!(sets, [record(&store, done).observed.path_set()]);
        fs::remove_file(store.invocation_path(&done.invocation)).unwrap();
        operation
            .observe(
                &store,
                &done.invocation,
                (Vec::new(), store::PathSet::default()),
                &lines,
            )
            .unwrap();
    }
    drop(operation);
    scratch.plan(&one);
    let (again, processes) = scratch.run(&one, Mode::Build);
    assert_eq!(processes.len(), 3);
    let app = record(&scratch.store(), first.actions[2].as_ref().unwrap());
    let findings = &again.report.findings;
    let found: Vec<_> = (findings.iter())
        .map(|(action, recorded, built)| (*action, *recorded == app.tree, *built == app.tree))
        .collect();
    let link = cfg!(windows).then_some((2, true, false));
    assert_eq!(found, Vec::from_iter(link), "{findings:?}");
    assert_eq!(*again.outcome.unwrap(), *first);
}

/// Contract: discard records with bad digests, other versions, or short bodies. Their actions
/// rerun in new directories. Catches a damaged record that is trusted. Oracle: the record layout of the store:
/// magic, kind, version, body, digest.
#[test]
fn a_damaged_record_is_discarded_and_its_action_runs_again() {
    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    let store = scratch.store();
    for damage in [
        |bytes: &mut Vec<u8>| *bytes.last_mut().unwrap() ^= 1,
        |bytes: &mut Vec<u8>| bytes[9] += 1,
        |bytes: &mut Vec<u8>| bytes.truncate(bytes.len() / 2),
    ] {
        let (first, _) = scratch.build(&one);
        let done = first.actions[0].as_ref().unwrap();
        let path = scratch.dir.join("store/results-v15");
        let name = store::key(&done.invocation, &done.observed).hex();
        let path = path.join(name.digits(32));
        let mut bytes = fs::read(&path).unwrap();
        damage(&mut bytes);
        fs::write(&path, bytes).unwrap();
        scratch.plan(&one);
        let (again, processes) = scratch.build(&one);
        assert_eq!(
            Scratch::artifact(&first, 0, ".rmeta"),
            Scratch::artifact(&again, 0, ".rmeta")
        );
        let relink = Scratch::artifact(&first, 0, ".rlib") != Scratch::artifact(&again, 0, ".rlib");
        assert_eq!(processes.len(), 1 + usize::from(relink));
        assert_eq!(again.actions[1], first.actions[1]);
        assert_eq!(
            again.actions[2].as_ref().unwrap().invocation != first.actions[2].as_ref().unwrap().invocation,
            relink
        );
        assert_ne!(again.actions[0].as_ref().unwrap().dir, done.dir);
        assert_eq!(
            record(&store, again.actions[0].as_ref().unwrap()).dir,
            again.actions[0].as_ref().unwrap().dir
        );
    }
}

/// Contract: an operation ends with its mark, which a process of its own removes after its
/// flush. Records from this boot need no tree check, even after their operations die. This boot's page cache retains
/// the written data. A record of an earlier boot whose mark remains is used only when its tree matches again. A
/// damaged output then discards the record and runs its action again, and the new record names the new directory. A
/// mark without its lock is of an operation whose flush ended, and a reader trusts its records. Catches missing or
/// incorrect boot IDs and flushes that retain marks. Catches redundant checks of current-boot records and unjustified
/// trust in earlier-boot records. Also catches invalid records that block replacement. Catches readers that create
/// locks for ending operations, which retain their marks. Catches a reader that takes the question of another command
/// for the owner of the earlier-boot mark: the test holds its lock as such a question does. Oracle: the host boot ID,
/// the record's operation ID, and the tree from the store rules. Boot IDs come from `/proc/sys/kernel/random/boot_id`,
/// `sysctl kern.bootsessionuuid`, or Windows registry `BootId`.
#[test]
fn a_record_of_an_earlier_boot_must_match_its_tree() {
    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    let store = scratch.store();
    let (first, _) = scratch.build(&one);
    let util = record(&store, first.actions[0].as_ref().unwrap());
    let mark = |operation: &str| {
        let dead = scratch.dir.join("store/tmp").join(operation);
        fs::create_dir_all(&dead).unwrap();
        fs::File::create(dead.join("operation.lock")).unwrap()
    };
    flushed(&scratch.dir.join("store"));
    let (rlib, _) = util.artifacts.iter().find(|(name, _)| name.ends_with(".rlib")).unwrap();
    let rlib = store.path(&util.dir).join(rlib);
    writable(&rlib);
    fs::File::options().write(true).open(&rlib).unwrap().set_len(1).unwrap();
    // The operation ID starts with the boot of the host, as the host reports it.
    let reported = match std::env::consts::OS {
        "linux" => fs::read_to_string("/proc/sys/kernel/random/boot_id").ok(),
        "macos" => Command::new("sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned()),
        "windows" => {
            let key = r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PrefetchParameters";
            let output = Command::new("reg").args(["query", key, "/v", "BootId"]).output().ok();
            let text = output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
            let hex = text
                .as_deref()
                .and_then(|text| text.split("0x").nth(1)?.split_whitespace().next());
            hex.and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .map(|id| format!("{id:016x}"))
        }
        _ => None,
    };
    let boot = reported.map(|text| {
        text.chars()
            .filter(char::is_ascii_hexdigit)
            .take(16)
            .collect::<String>()
    });
    let boot = boot.map(|boot| boot.to_ascii_lowercase());
    assert_eq!(util.operation.split('-').next(), Some(boot.as_deref().unwrap_or("0")));
    if boot.is_some() {
        mark(&util.operation);
        scratch.plan(&one);
        let (trusted, processes) = scratch.build(&one);
        assert_eq!((processes.len(), &*trusted), (0, &*first));
    }
    let earlier = of_an_earlier_boot(&store, first.actions[0].as_ref().unwrap());
    // A mark without its lock is of an operation whose flush ended. The reader trusts it, and makes no lock.
    let dead = scratch.dir.join("store/tmp").join(&earlier);
    fs::create_dir_all(&dead).unwrap();
    scratch.plan(&one);
    assert_eq!(scratch.build(&one).1.len(), 0);
    assert!(!dead.join("operation.lock").exists());
    let question = mark(&earlier);
    question.lock().unwrap();
    scratch.plan(&one);
    let (rebuilt, processes) = scratch.build(&one);
    assert_eq!(
        Scratch::artifact(&first, 0, ".rmeta"),
        Scratch::artifact(&rebuilt, 0, ".rmeta")
    );
    let relink = Scratch::artifact(&first, 0, ".rlib") != Scratch::artifact(&rebuilt, 0, ".rlib");
    assert_eq!(processes.len(), 1 + usize::from(relink));
    assert_eq!(rebuilt.actions[1], first.actions[1]);
    assert_eq!(
        rebuilt.actions[2].as_ref().unwrap().invocation != first.actions[2].as_ref().unwrap().invocation,
        relink
    );
    assert_ne!(rebuilt.actions[0].as_ref().unwrap().dir, util.dir);
    assert_eq!(
        record(&store, rebuilt.actions[0].as_ref().unwrap()).dir,
        rebuilt.actions[0].as_ref().unwrap().dir
    );
}

/// Contract: final links name files larger than one leaf by their keys. The seal reads none of
/// their bytes. Libraries and build scripts retain content digests even above one leaf. Compiles or runs read these
/// files. Catches seals that hash large binaries. Also catches libraries or build scripts named by keys, which breaks
/// early cutoff for their readers. Oracle: file digests use BLAKE3 of their bytes. Final-link
/// files larger than 1 MiB are the exception. The library and the build script of `big` each hold a static of 2 MiB,
/// and so does the binary `app`.
#[test]
fn a_final_link_names_each_large_file_by_its_key() {
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"big\", \"app\"]\n"),
        ("big/subrosa.toml", "[package]\nname = \"big\"\n"),
        (
            "big/build.rs",
            "static DATA: [u8; 2 << 20] = [7; 2 << 20];\n\nfn main() {\n    std::hint::black_box(&DATA);\n}\n",
        ),
        ("big/src/lib.rs", "pub static DATA: [u8; 2 << 20] = [7; 2 << 20];\n"),
        ("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nbig = true\n"),
        (
            "app/src/main.rs",
            "fn main() {\n    println!(\"{}\", big::DATA[std::env::args().count()]);\n}\n",
        ),
    ];
    let scratch = Scratch::new();
    let root = scratch.write("large", &files);
    scratch.plan(&root);
    let (build, _) = scratch.run(&root, Mode::Build);
    let (outcome, store) = (build.outcome.unwrap(), scratch.store());
    let mut large = Vec::new();
    for (index, done) in outcome.done().enumerate().filter(|(_, done)| !done.run) {
        let name = build.report.log.name(u32::try_from(index).unwrap());
        for (file, digest) in &done.artifacts {
            let path = store.path(&done.dir).join(file);
            let bytes = B3::read(&mut fs::File::open(&path).unwrap()).unwrap();
            let named = name == "app" && fs::metadata(&path).unwrap().len() > crate::digest::LEAF;
            assert_eq!(*digest == bytes, !named, "{name} {file}");
            if fs::metadata(&path).unwrap().len() > crate::digest::LEAF {
                large.push(name);
            }
        }
    }
    large.sort_unstable();
    large.dedup();
    assert_eq!(large, ["app", "big", "build-script-build"]);
}

/// Writes the result record of `done` again as a record of an operation of an earlier boot, with its digest. Returns
/// the ID of that operation.
fn of_an_earlier_boot(store: &Store, done: &super::Done) -> String {
    let operation = record(store, done).operation;
    let (boot, rest) = operation.split_once('-').unwrap();
    let earlier = format!(
        "{}{}-{rest}",
        if boot.starts_with('0') { '1' } else { '0' },
        boot.get(1..).unwrap()
    );
    let path = store.result_path(&store::key(&done.invocation, &done.observed));
    let mut bytes = fs::read(&path).unwrap();
    let at = (bytes.windows(earlier.len()))
        .position(|window| window == operation.as_bytes())
        .unwrap();
    bytes[at..at + earlier.len()].copy_from_slice(earlier.as_bytes());
    let body = bytes.len() - 32;
    let digest = B3::of(&bytes[10..body]);
    bytes[body..].copy_from_slice(digest.as_bytes());
    writable(&path);
    fs::write(&path, bytes).unwrap();
    earlier
}

/// Contract: final links name files larger than one leaf by keys. Tree checks
/// cannot establish completeness of their bytes. An earlier-boot record with a remaining operation mark cannot match
/// its tree when it contains such a file. The link runs again. Catches a check of a tree that names a final file by
/// its key too, which trusts a binary that a crash cut. Oracle: the binary of `app` with one byte changed, at its
/// size, and the record layout of the store.
#[test]
fn a_final_link_of_an_earlier_boot_runs_again() {
    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    let store = scratch.store();
    let (first, _) = scratch.build(&one);
    flushed(&scratch.dir.join("store"));
    let app = first.actions[2].as_ref().unwrap();
    let earlier = of_an_earlier_boot(&store, app);
    let mark = scratch.dir.join("store/tmp").join(&earlier);
    fs::create_dir_all(&mark).unwrap();
    fs::write(mark.join("operation.lock"), b"").unwrap();
    let (binary, _) = &app.artifacts[0];
    let binary = store.path(&app.dir).join(binary);
    writable(&binary);
    let mut bytes = fs::read(&binary).unwrap();
    bytes[0] ^= 1;
    fs::write(&binary, bytes).unwrap();
    scratch.plan(&one);
    let (rebuilt, processes) = scratch.build(&one);
    assert_eq!(processes.len(), 1);
    assert_eq!(&rebuilt.actions[..2], &first.actions[..2]);
    assert_ne!(rebuilt.actions[2].as_ref().unwrap().dir, app.dir);
}

/// The stable slot of the completed unit in this single-workspace store.
fn slot(store: &Store, done: &super::Done, name: &str) -> PathBuf {
    let workspaces: Vec<PathBuf> = (fs::read_dir(store.path("incr-v1")).unwrap())
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(workspaces.len(), 1, "{workspaces:?}");
    workspaces[0].join(format!("{}-{name}", done.unit.hex().digits(64)))
}

/// The name of each entry in each crate directory of rustc in the slot `slot`: its sessions and their locks.
fn sessions(slot: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(slot).unwrap().map(Result::unwrap) {
        if entry.file_type().unwrap().is_dir() {
            let inner = fs::read_dir(entry.path()).unwrap().map(Result::unwrap);
            names.extend(inner.map(|entry| entry.file_name().to_string_lossy().into_owned()));
        }
    }
    names.sort();
    names
}

/// What the binary `app` of `outcome` prints.
fn printed(store: &Store, outcome: &Outcome) -> Vec<u8> {
    let name = format!("app{}", std::env::consts::EXE_SUFFIX);
    let app = (outcome.done())
        .find(|done| done.artifacts.iter().any(|(artifact, _)| *artifact == name))
        .unwrap();
    Command::new(store.path(&app.dir).join(name)).output().unwrap().stdout
}

/// Contract: an action starts at the result of its producer, while `sr` still saves the compiler state of the producer.
/// The build ends after it saved each state. Catches a save that keeps the next action or its CPU token waiting, and a
/// build that ends without the state. Oracle: each save takes the lock of the growth record. The test holds that lock
/// until `app` starts, and `app` links both libraries. With one job, a save that holds the token stops `app` too.
#[test]
fn a_consumer_starts_before_the_compiler_state_of_its_producer_is_saved() {
    let mut scratch = Scratch::new();
    scratch.feed = Some(Arc::default());
    let root = scratch.write("saves", FILES);
    scratch.plan(&root);
    let store = scratch.store();
    let path = store.gc("written.lock");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let growth = fs::File::create(path).unwrap();
    growth.lock().unwrap();
    let scratch = Arc::new(scratch);
    let (build, _) = gated(&scratch, root, move || drop(growth), 1, false, &[("app", Kind::Start)]);
    let saved = (build.outcome.as_ref().unwrap().done())
        .map(|done| slot(&store, done, "build").is_dir())
        .collect::<Vec<_>>();
    assert_eq!(saved, [true; 3]);
}

/// Contract: first-party `dev` compiles retain rustc state per unit
/// and mode. Slots use `incr-v1/<workspace-id>/<unit>-build` or `-check`. rustc writes through `<slot>.out`, a link
/// to the compile's new output directory. Outputs do not name the slot, except MSVC binary PDBs. The linker records
/// object paths there. Readers need not follow them because PDBs contain all debuginfo. An edit sequence matches a
/// clean build's output and diagnostics. Covers a changed body with an unchanged signature, a removed warning, and an
/// error with its fix. Catches missing slots, shared build/check slots, and links to earlier output directories. Also
/// catches outputs with slot paths: `.dwo` paths, linked debug maps, or MSVC object names. Catches stale results and
/// diagnostics after edits. Oracle: the fixture by hand: `app` prints what `greet` returns, and `util` warns of
/// `unused` while it has it.
#[test]
fn incremental_edits_give_the_results_of_a_clean_build() {
    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    let lib = one.join("util/src/lib.rs");
    let store = scratch.store();
    scratch.plan(&one);
    let build = |text: &str| {
        fs::write(&lib, text).unwrap();
        let (built, _) = scratch.run(&one, Mode::Build);
        let shown: Vec<String> = (built.report.rendered.iter())
            .map(|given| crate::cli::render::compiler(&given.reported.rendered(), false))
            .map(|text| text.lines().next().unwrap().to_owned())
            .collect();
        let ran = built.outcome.as_ref().ok().map(|outcome| printed(&store, outcome));
        (built, shown, ran)
    };
    let warning = "warning: function `unused` is never used".to_owned();
    let greet = |value: &str| format!("pub fn greet() -> &'static str {{\n    {value}\n}}\n");
    let steps = [
        (UTIL.to_owned(), vec![warning.clone()], Some(&b"hi\n"[..])),
        (UTIL.replace("\"hi\"", "\"hello\""), vec![warning], Some(b"hello\n")),
        (greet("\"hello\""), vec![], Some(b"hello\n")),
        (
            greet("missing()"),
            vec![
                "error[E0425]: cannot find function `missing` in this scope".to_owned(),
                "For more information about this error, try `rustc --explain E0425`.".to_owned(),
            ],
            None,
        ),
        (greet("\"fixed\""), vec![], Some(b"fixed\n")),
    ];
    let mut last = None;
    for (text, diagnostics, output) in steps {
        let (built, shown, ran) = build(&text);
        assert_eq!((shown, ran.as_deref()), (diagnostics, output), "{text}");
        last = built.outcome.ok();
    }
    let outcome = last.unwrap();
    let util = |name: &str| slot(&store, outcome.actions[0].as_ref().unwrap(), name);
    let link = fs::canonicalize(util("build.out")).unwrap();
    assert_eq!(
        link,
        fs::canonicalize(store.path(&outcome.actions[0].as_ref().unwrap().dir)).unwrap()
    );
    scratch.plan(&one);
    let (checked, _) = scratch.run(&one, Mode::Check);
    let checked = checked.outcome.unwrap();
    for slot in ["build", "check"] {
        let crates: Vec<String> = (fs::read_dir(util(slot)).unwrap())
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_type().unwrap().is_dir() && entry.file_name() != ".subrosa-names")
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            matches!(&crates[..], [name] if name.starts_with("util-")),
            "{slot}: {crates:?}"
        );
        assert!(!sessions(&util(slot)).is_empty(), "{slot}");
    }
    // The workspace ID names each slot, so it is in each path of a slot.
    let workspace = util("build")
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    for done in outcome.done().chain(checked.done()) {
        for entry in fs::read_dir(store.path(&done.dir)).unwrap() {
            let path = entry.unwrap().path();
            if cfg!(target_env = "msvc") && path.extension().is_some_and(|extension| extension == "pdb") {
                continue;
            }
            let bytes = fs::read(&path).unwrap();
            let named = bytes
                .windows(workspace.len())
                .any(|window| window == workspace.as_bytes());
            assert!(!named, "an output of `{}` names its slot", done.dir);
        }
    }
}

/// Contract: an unregistered caller or failed output link keeps real Mac output paths.
/// Catches a private linker flag left without its entry or output link, and a result that follows mutable paths.
/// Also catches a binary of the unregistered caller linked through the output link. Oracle: an unregistered caller
/// and a directory block each link. Each edit prints hello. Each earlier binary prints hi. No binary names the link.
#[cfg(target_os = "macos")]
#[test]
fn a_blocked_output_link_keeps_immutable_mac_outputs() {
    let linked = |store: &Store, outcome: &Outcome| {
        let binary = fs::read(store.path(&outcome.actions[2].as_ref().unwrap().dir).join("app")).unwrap();
        let link = slot(store, outcome.actions[2].as_ref().unwrap(), "build.out");
        let link = link.to_string_lossy();
        binary.windows(link.len()).any(|bytes| bytes == link.as_bytes())
    };
    let embedded = Scratch::unregistered();
    let root = embedded.dir.join("one");
    let store = embedded.store();
    let (first, _) = embedded.build(&root);
    fs::write(root.join("util/src/lib.rs"), UTIL.replace("\"hi\"", "\"hello\"")).unwrap();
    let (edited, _) = embedded.build(&root);
    assert_eq!(printed(&store, &edited), b"hello\n");
    assert_eq!(printed(&store, &first), b"hi\n");
    assert!(!linked(&store, &edited));

    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    let store = scratch.store();
    let (first, _) = scratch.build(&one);
    let out = slot(&store, first.actions[2].as_ref().unwrap(), "build.out");
    fs::remove_file(&out).unwrap();
    fs::create_dir(&out).unwrap();
    fs::write(one.join("util/src/lib.rs"), UTIL.replace("\"hi\"", "\"hello\"")).unwrap();
    let (edited, _) = scratch.build(&one);
    assert!(out.is_dir());
    assert_eq!(printed(&store, &edited), b"hello\n");
    assert_eq!(printed(&store, &first), b"hi\n");
    assert!(!linked(&store, &edited));
}

/// Contract: a compile takes its slot with no wait. When another operation holds the slot,
/// the compile takes the next free one, `build-1`, which stays for later compiles. The slot that is free again takes
/// the next compile.
/// Catches a compile that waits for a busy slot, a compile in a busy slot, and a fallback slot that does not stay.
/// Oracle: the test holds the lock `build.lock` beside the slot, as another operation would.
#[test]
fn a_busy_slot_gives_the_compile_the_next_free_one() {
    let scratch = Arc::new(Scratch::new());
    let one = scratch.dir.join("one");
    let lib = one.join("util/src/lib.rs");
    scratch.plan(&one);
    let (first, _) = scratch.build(&one);
    let store = scratch.store();
    let util = |name: &str| slot(&store, first.actions[0].as_ref().unwrap(), name);
    let held = fs::File::open(util("build.lock")).unwrap();
    held.try_lock().unwrap();
    let before = sessions(&util("build"));
    fs::write(&lib, UTIL.replace("\"hi\"", "\"one\"")).unwrap();
    let ran = {
        let (scratch, one) = (Arc::clone(&scratch), one.clone());
        in_time(move || scratch.build(&one).1.len())
    };
    assert_eq!(ran, 3);
    assert_eq!(sessions(&util("build")), before);
    let fallback = sessions(&util("build-1"));
    assert!(!fallback.is_empty());
    drop(held);
    fs::write(&lib, UTIL.replace("\"hi\"", "\"two\"")).unwrap();
    scratch.build(&one);
    assert_ne!(sessions(&util("build")), before);
    assert_eq!(sessions(&util("build-1")), fallback);
}

/// Contract: a linked crate reuses each codegen unit that a library edit leaves unchanged.
/// Linux reads the libraries through its stable slot, so debugger scripts keep their paths. Mac keeps each object's
/// debug information in its immutable output directory and leaves the incremental cache writable. A compile of the
/// binary alone moves no field of a file in the slot of a library, so the next take of that slot reads none of them.
/// Catches compiles reading libraries from their output directories, which makes every binary codegen unit red. Also
/// catches stale library links and links for metadata-only consumers. Also catches a hard link of the `.rmeta` file of a
/// library, which rustc keeps in the slot of the library as one file with the output. Oracle: rustc links reused
/// objects into its new session. It writes new files for recompiled codegen units (`rustc_incremental`, work
/// products). It keeps only its newest session. The stat of the host gives each field of a file.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_binary_keeps_its_code_when_a_library_that_it_links_compiles_again() {
    use std::os::unix::fs::MetadataExt;
    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    let store = scratch.store();
    let files = |outcome: &Outcome, index: usize| {
        let mut files = Vec::new();
        let mut dirs = vec![slot(&store, outcome.actions[index].as_ref().unwrap(), "build")];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap().map(Result::unwrap) {
                match entry.file_type().unwrap().is_dir() {
                    true => dirs.push(entry.path()),
                    false => files.push((entry.path(), entry.metadata().unwrap())),
                }
            }
        }
        files
    };
    let objects = |outcome: &Outcome| {
        let mut inodes: Vec<_> = (files(outcome, 2).into_iter())
            .filter(|(path, _)| path.extension().is_some_and(|extension| extension == "o"))
            .map(|(_, metadata)| metadata.ino())
            .collect();
        inodes.sort_unstable();
        inodes
    };
    let (first, _) = scratch.build(&one);
    let before = objects(&first);
    assert!(!before.is_empty());
    fs::write(one.join("util/src/lib.rs"), UTIL.replace("\"hi\"", "\"hello\"")).unwrap();
    let (edited, _) = scratch.build(&one);
    assert_ne!(
        edited.actions[0].as_ref().unwrap().dir,
        first.actions[0].as_ref().unwrap().dir
    );
    assert_eq!(printed(&store, &edited), b"hello\n");
    assert_eq!(objects(&edited), before);
    fs::write(one.join("mid/src/lib.rs"), "pub use util::greet;\n\npub fn more() {}\n").unwrap();
    let (moved, _) = scratch.build(&one);
    assert_ne!(
        moved.actions[1].as_ref().unwrap().dir,
        edited.actions[1].as_ref().unwrap().dir
    );
    assert_eq!(objects(&moved), before);
    // `util` had its result when `mid` compiled again.
    assert!(!slot(&store, moved.actions[1].as_ref().unwrap(), "build.libraries").exists());
    let stat = |m: fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.size(),
            (m.mtime(), m.mtime_nsec()),
            (m.ctime(), m.ctime_nsec()),
        )
    };
    let libraries = |outcome: &Outcome| {
        [0, 1].map(|index| {
            let mut stats: Vec<_> = (files(outcome, index).into_iter())
                .map(|(path, m)| (path, stat(m)))
                .collect();
            stats.sort_unstable();
            stats
        })
    };
    let kept = libraries(&moved);
    fs::write(
        one.join("app/src/main.rs"),
        "fn main() {\n    println!(\"{}!\", mid::greet());\n}\n",
    )
    .unwrap();
    let (last, _) = scratch.build(&one);
    assert_eq!(printed(&store, &last), b"hello!\n");
    assert_eq!(libraries(&last), kept);
}

/// A library with a test, a binary that links it, and a library of two modules, each in a codegen unit of its own.
const STABLE: &[(&str, &str)] = &[
    ("subrosa.toml", "[workspace]\nmembers = [\"util\", \"app\", \"two\"]\n"),
    ("util/subrosa.toml", "[package]\nname = \"util\"\n"),
    ("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hi\"\n}\n"),
    (
        "util/tests/greet.rs",
        "#[test]\nfn greets() {\n    assert_eq!(util::greet(), \"hi\");\n}\n",
    ),
    ("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nutil = true\n"),
    (
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}\", util::greet());\n}\n",
    ),
    ("two/subrosa.toml", "[package]\nname = \"two\"\n"),
    ("two/src/lib.rs", TWO),
];

/// The library `two` of [`STABLE`].
const TWO: &str = "pub mod a {\n    pub fn a() -> u32 {\n        1\n    }\n}\n\npub mod b {\n    pub fn b() -> u32 {\n        2\n    }\n}\n";

/// Contract: an incremental library keeps the code of each codegen unit that an edit leaves
/// unchanged across generated output directories and stable archive names. A changed remap argument discards the
/// compiler session. A write through an archive into its slot also destroys reusable work. Oracle: rustc links or
/// copies a reused object into its new session, which keeps its modification time, and writes a new file for each
/// codegen unit that it compiles again (`rustc_incremental`, work products). The module `b` of `two` does not change,
/// so its object keeps its time, and the published archive names each object with the suffix `0000000`.
#[test]
fn an_incremental_library_reuses_its_code_after_its_archive_gets_stable_names() {
    let scratch = Scratch::new();
    let root = scratch.write("stable", STABLE);
    let two_dir = root.join("two");
    fs::write(two_dir.join("input"), "1").unwrap();
    fs::write(
        two_dir.join("build.rs"),
        r#"fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::copy("input", format!("{out}/number.rs")).unwrap();
    println!("cargo::rerun-if-changed=input");
}
"#,
    )
    .unwrap();
    fs::write(
        two_dir.join("src/lib.rs"),
        TWO.replace(
            "        1",
            r#"        include!(concat!(env!("OUT_DIR"), "/number.rs"))"#,
        ),
    )
    .unwrap();
    let store = scratch.store();
    let two = |outcome: &Outcome| {
        (outcome.done())
            .find_map(|done| {
                let files = fs::read_dir(store.path(&done.dir)).unwrap().map(Result::unwrap);
                let archive = files.map(|file| file.path()).find(|path| {
                    let name = path.file_name().unwrap().to_string_lossy();
                    name.starts_with("libtwo") && name.ends_with(".rlib")
                })?;
                Some((done.clone(), archive))
            })
            .unwrap()
    };
    let objects = |done: &super::Done| {
        let mut times = Vec::new();
        let saved = slot(&store, done, "build");
        let mut dirs = vec![saved.clone()];
        while let Some(dir) = dirs.pop() {
            let entries = fs::read_dir(&dir).unwrap_or_else(|error| {
                let siblings = fs::read_dir(saved.parent().unwrap()).map(|entries| {
                    entries
                        .map(|entry| entry.map(|file| file.file_name()))
                        .collect::<Vec<_>>()
                });
                panic!(
                    "{}: {error}. Slot entries {siblings:?}. Filesystem bytes {:?}",
                    dir.display(),
                    crate::sys::fs::free(store.root())
                );
            });
            for entry in entries.map(Result::unwrap) {
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(entry.path());
                } else if entry.path().extension().is_some_and(|extension| extension == "o") {
                    times.push(entry.metadata().unwrap().modified().unwrap());
                }
            }
        }
        times
    };
    let (first, _) = scratch.build(&root);
    let (before, archive) = two(&first);
    let bytes = fs::read(archive).unwrap();
    let stable = bytes.windows(15).filter(|window| *window == b".0000000.rcgu.o").count();
    assert!(
        stable >= 4,
        "the member name and the link reference of each object have the stable suffix"
    );
    let kept = objects(&before);
    fs::write(two_dir.join("input"), "3").unwrap();
    let (edited, _) = scratch.build(&root);
    let (after, _) = two(&edited);
    assert_ne!(after.dir, before.dir);
    let reused = objects(&after);
    assert!(kept.iter().any(|time| reused.contains(time)), "{kept:?} {reused:?}");
}

/// Three independent libraries, a library with a type error, and a binary that needs it.
const WIDE: &[(&str, &str)] = &[
    (
        "subrosa.toml",
        "[workspace]\nmembers = [\"a\", \"b\", \"c\", \"bad\", \"app\"]\n",
    ),
    ("a/subrosa.toml", "[package]\nname = \"a\"\n"),
    ("a/src/lib.rs", "pub fn a() -> u32 {\n    1\n}\n"),
    ("b/subrosa.toml", "[package]\nname = \"b\"\n"),
    ("b/src/lib.rs", "pub fn b() -> u32 {\n    2\n}\n"),
    ("c/subrosa.toml", "[package]\nname = \"c\"\n"),
    ("c/src/lib.rs", "pub fn c() -> u32 {\n    3\n}\n"),
    ("bad/subrosa.toml", "[package]\nname = \"bad\"\n"),
    ("bad/src/lib.rs", "pub fn bad() -> u32 {\n    \"x\"\n}\n"),
    ("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nbad = true\n"),
    ("app/src/main.rs", "fn main() {\n    bad::bad();\n}\n"),
];

/// Contract: independent actions run at once, each with a token. A failed
/// compile stops only the actions that need it: each independent result still publishes, and the binary that needs
/// the failed library never starts. Catches serial scheduling, failures that stop the whole build, and dependents
/// that start after an input fails. The fixture has four independent libraries. Two can overlap when two CPU slots exist.
#[test]
fn independent_actions_run_at_once_and_a_failure_stops_only_its_dependents() {
    let scratch = Scratch::new();
    let wide = scratch.write("wide", WIDE);
    scratch.plan(&wide);
    let (build, spans) = scratch.traced(&wide, Mode::Build);
    assert_eq!(
        (build.outcome.unwrap_err(), &build.report.failed[..]),
        (vec![], &["bad".to_owned()][..])
    );
    assert_eq!(spans.len(), 4);
    let published = fs::read_dir(scratch.dir.join("store/results-v15")).unwrap().count();
    assert_eq!(published, 3 + TRACER);
    let parallel = std::thread::available_parallelism().unwrap().get() > 1;
    assert_eq!(most_at_once(&spans) > 1, parallel, "{spans:?}");
}

/// Two leaves, and a chain `z1 ← z2 ← z3`. Plan order is by name, so the leaves come first in it.
const CHAIN: &[(&str, &str)] = &[
    (
        "subrosa.toml",
        "[workspace]\nmembers = [\"a1\", \"a2\", \"z1\", \"z2\", \"z3\"]\n",
    ),
    ("a1/subrosa.toml", "[package]\nname = \"a1\"\n"),
    ("a1/src/lib.rs", "pub fn a1() -> u32 {\n    1\n}\n"),
    ("a2/subrosa.toml", "[package]\nname = \"a2\"\n"),
    ("a2/src/lib.rs", "pub fn a2() -> u32 {\n    2\n}\n"),
    ("z1/subrosa.toml", "[package]\nname = \"z1\"\n"),
    ("z1/src/lib.rs", "pub fn z1() -> u32 {\n    1\n}\n"),
    ("z2/subrosa.toml", "[package]\nname = \"z2\"\n\n[deps]\nz1 = true\n"),
    ("z2/src/lib.rs", "pub fn z2() -> u32 {\n    z1::z1() + 1\n}\n"),
    ("z3/subrosa.toml", "[package]\nname = \"z3\"\n\n[deps]\nz2 = true\n"),
    ("z3/src/lib.rs", "pub fn z3() -> u32 {\n    z2::z2() + 1\n}\n"),
];

/// The crate of each action that started, in order.
fn starts(build: &Build) -> Vec<&str> {
    (build.report.log.events.iter())
        .filter(|event| event.kind == Kind::Start)
        .map(|event| build.report.log.name(event.action))
        .collect()
}

/// The most process spans that run at once.
fn most_at_once(spans: &[Span]) -> i32 {
    let mut edges: Vec<(f64, i32)> = (spans.iter())
        .flat_map(|span| [(span.start, 1), (span.start + span.duration, -1)])
        .collect();
    edges.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let running = edges.iter().scan(0, |running, (_, change)| {
        *running += change;
        Some(*running)
    });
    running.max().unwrap_or(0)
}

/// Contract: with the machine key `jobs` at 1, the jobserver serves one token, so
/// one process runs at a time. A token goes to the ready action with the longest path of dependents: `z1`, then `z2`.
/// Catches a pool that ignores `jobs`, a token that subrosa takes besides the jobserver, and a queue in plan order.
/// Oracle: the longest paths of the fixture, by hand: `z1` 3, `z2` 2, and each other action 1.
#[test]
fn one_token_runs_one_action_at_a_time_on_the_critical_path_first() {
    let scratch = Scratch::new();
    let chain = scratch.write("chain", CHAIN);
    scratch.plan(&chain);
    let (build, spans) = scratch.limited(&chain, Mode::Build, Some(1), false);
    build.outcome.as_ref().unwrap();
    let started = starts(&build);
    assert_eq!((started.len(), &started[..2]), (5, &["z1", "z2"][..]));
    assert_eq!(most_at_once(&spans), 1, "{spans:?}");
}

/// A cold build gives its first token to the longest chain through nested build-script dependencies.
/// Three scripts add three steps each after `seed`. The independent root weighs eight steps.
/// Counting only the direct dependents starts the independent root. The fixture gives `seed` at least nine
/// steps.
#[test]
fn nested_build_scripts_receive_the_full_downstream_priority() {
    let scratch = Scratch::new();
    let root = scratch.write(
        "scripts",
        &[
            (
                "subrosa.toml",
                "[workspace]\nmembers = [\"a\", \"seed\", \"first\", \"middle\", \"last\"]\n",
            ),
            ("a/subrosa.toml", "[package]\nname = \"a\"\n"),
            ("seed/subrosa.toml", "[package]\nname = \"seed\"\n"),
            ("seed/src/lib.rs", ""),
            (
                "first/subrosa.toml",
                "[package]\nname = \"first\"\n[build-deps]\nseed = true\n",
            ),
            ("first/src/lib.rs", ""),
            ("first/build.rs", "fn main() {}"),
            (
                "middle/subrosa.toml",
                "[package]\nname = \"middle\"\n[build-deps]\nfirst = true\n",
            ),
            ("middle/src/lib.rs", ""),
            ("middle/build.rs", "fn main() {}"),
            (
                "last/subrosa.toml",
                "[package]\nname = \"last\"\n[build-deps]\nmiddle = true\n",
            ),
            ("last/src/lib.rs", ""),
            ("last/build.rs", "fn main() {}"),
            ("a/src/lib.rs", &" ".repeat(8 * 1024)),
        ],
    );
    scratch.plan(&root);
    let (build, _) = scratch.limited(&root, Mode::Build, Some(1), false);
    build.outcome.as_ref().unwrap();
    assert_eq!(starts(&build).first(), Some(&"seed"));
}

/// A cold build starts the library that supplies the work of a build script before an independent crate.
/// The library weighs eight milliseconds. Its compile and its use by the script each count on the path.
/// The independent crate weighs fourteen milliseconds. Counting only the script source starts it first.
#[test]
fn a_cold_build_script_uses_the_weight_of_its_linked_libraries() {
    let mut scratch = Scratch::new();
    scratch.request.packages = vec!["a".to_owned(), "native".to_owned()];
    let root = scratch.write(
        "script-weight",
        &[
            (
                "subrosa.toml",
                "[workspace]\nmembers = [\"a\", \"helper\", \"native\"]\n",
            ),
            ("a/subrosa.toml", "[package]\nname = \"a\"\n"),
            ("a/src/lib.rs", &" ".repeat(14 * 1024)),
            ("helper/subrosa.toml", "[package]\nname = \"helper\"\n"),
            (
                "helper/src/lib.rs",
                &format!("pub fn generate() {{}}{}", " ".repeat(8 * 1024)),
            ),
            (
                "native/subrosa.toml",
                "[package]\nname = \"native\"\n[build-deps]\nhelper = true\n",
            ),
            ("native/build.rs", "fn main() { helper::generate(); }"),
            ("native/src/lib.rs", ""),
        ],
    );
    scratch.plan(&root);
    let (build, _) = scratch.limited(&root, Mode::Build, Some(1), false);
    build.outcome.as_ref().unwrap();
    assert_eq!(starts(&build).first(), Some(&"helper"));
}

/// A library that fails after its metadata, a library that needs it, and two leaves.
const FAILING: &[(&str, &str)] = &[
    (
        "subrosa.toml",
        "[workspace]\nmembers = [\"g1\", \"g2\", \"bad\", \"x\"]\n",
    ),
    ("g1/subrosa.toml", "[package]\nname = \"g1\"\n"),
    ("g1/src/lib.rs", "pub fn g1() -> u32 {\n    1\n}\n"),
    ("g2/subrosa.toml", "[package]\nname = \"g2\"\n"),
    ("g2/src/lib.rs", "pub fn g2() -> u32 {\n    2\n}\n"),
    ("bad/subrosa.toml", "[package]\nname = \"bad\"\n"),
    ("bad/src/lib.rs", "pub fn bad() -> u32 {\n    0\n}\n"),
    ("x/subrosa.toml", "[package]\nname = \"x\"\n\n[deps]\nbad = true\n"),
    ("x/src/lib.rs", "pub use bad::bad;\n"),
];

/// Contract: a build keeps going past a failure, so each independent action
/// still runs. With `--fail-fast`, no action starts after the first failure: each queued action ends as skipped. The
/// action that needs the failed one is skipped either way. Catches ineffective flags, stops that skip running work or
/// run remaining work, lost end events, and retained output directories after stops. Also catches cleanup that
/// removes independent queued actions. Oracle: with one token, `bad` starts first, because its path of dependents is
/// the longest (2). The fail-fast run comes first, so the store holds no result of a leaf yet. A lock holds `bad`
/// until `x` waits for its claim: with one token, `bad` holds the one unit of the claims until its seal.
#[test]
fn a_build_keeps_going_unless_it_fails_fast() {
    let mut scratch = Scratch::new();
    let failing = scratch.write("failing", FAILING);
    drop(scratch.gate("bad", true, None));
    let mut scratch = Arc::new(scratch);
    for fail_fast in [true, false] {
        Arc::get_mut(&mut scratch).unwrap().feed = Some(Arc::default());
        let gate = fs::File::open(scratch.sysroot.join("producer.lock")).unwrap();
        gate.lock().unwrap();
        scratch.plan(&failing);
        let (build, _) = gated(
            &scratch,
            failing.clone(),
            move || drop(gate),
            1,
            fail_fast,
            &[("x", Kind::Wait(Wait::Claim))],
        );
        let ends: Vec<(&str, End)> = (build.report.log.events.iter())
            .filter_map(|event| match event.kind {
                Kind::End(end, _) => Some((build.report.log.name(event.action), end)),
                _ => None,
            })
            .collect();
        let started = starts(&build);
        assert_eq!(started[0], "bad");
        let (skipped, ran) = if fail_fast { (End::Skipped, 1) } else { (End::Ran, 3) };
        // A stopped action leaves no output directory.
        assert_eq!(outputs(&scratch.dir).len(), ran - 1, "{fail_fast}");
        assert_eq!(started.len(), ran, "{ends:?}");
        for (name, expected) in [
            ("bad", End::Failed),
            ("x", End::Skipped),
            ("g1", skipped),
            ("g2", skipped),
        ] {
            assert_eq!(
                ends.iter()
                    .filter(|(crate_name, _)| *crate_name == name)
                    .collect::<Vec<_>>(),
                [&(name, expected)]
            );
        }
    }
}

/// One library whose constant takes rustc far longer than a second to evaluate.
const SLOW: &[(&str, &str)] = &[
    ("subrosa.toml", "[workspace]\nmembers = [\"slow\"]\n"),
    ("slow/subrosa.toml", "[package]\nname = \"slow\"\n"),
    (
        "slow/src/lib.rs",
        "#![allow(long_running_const_eval)]\n\npub const SUM: u64 = {\n    let (mut sum, mut i) = (0u64, 0u64);\n    while i < 1_000_000_000 {\n        \
         sum = sum.wrapping_add(i);\n        i += 1;\n    }\n    sum\n};\n",
    ),
];

/// Contract: dropping a running build, as an interrupt does, kills its
/// process tree. Removes output directories of unpublished actions. The private directory of the operation stays,
/// with a free lock, so a reader of a later boot verifies each record of the operation. Catches an output directory
/// that stays after an interrupt, and an operation that looks flushed. Oracle: the compile of the fixture runs far
/// longer than the second after which the build drops. The plan flush ends before the cancellation phase.
/// The sweep lock excludes GC probes, so only the cancelled build can retain the operation lock.
#[test]
fn an_interrupted_build_leaves_no_unpublished_output() {
    let scratch = Scratch::new();
    let slow = scratch.write("slow", SLOW);
    scratch.plan(&slow);
    let store = scratch.dir.join("store");
    flushed(&store);
    // A sweep's free-lock probe takes the operation lock briefly. Exclude it from this cancellation check.
    let _sweep = Store::new(store.clone()).run_lock().unwrap();
    let (set, counts) = scratch.set();
    let request = scratch.request(&slow, &set, &counts);
    let everything = plan::Request::default();
    let ended = rt::Runtime::new().unwrap().run(async |runtime| {
        let build = execute(runtime, &request, (&everything, None), Mode::Build, false, None);
        tokio::time::timeout(std::time::Duration::from_secs(1), build)
            .await
            .is_ok()
    });
    assert!(!ended, "the compile ended within a second");
    assert_eq!(outputs(&scratch.dir), Vec::<PathBuf>::new());
    let operations: Vec<PathBuf> = (fs::read_dir(store.join("tmp")).unwrap())
        .map(|dir| dir.unwrap().path())
        .collect();
    assert_eq!(operations.len(), 1);
    drop(crate::sys::fs::lock(&operations[0].join("operation")).unwrap());
}

/// Contract: an interrupt keeps each output directory that a record names, so the next build starts a process only for each
/// crate with no record. Catches a dropped build that removes the directory of a run whose record a job creates: that job
/// ends also after the drop. On Linux the job moves debug files into the directory, so the removal can also stop half
/// way. The library is then gone, and each later test that links it fails (2026-12-27). Oracle: the build drops at the
/// first record that appears between two polls, so the scheduler does not see that its job ended.
#[test]
fn an_interrupt_keeps_each_output_that_a_record_names() {
    const CRATES: usize = 8;
    let scratch = Scratch::new();
    let names: Vec<String> = (0..CRATES).map(|at| format!("c{at}")).collect();
    let mut files = vec![("subrosa.toml".to_owned(), format!("[workspace]\nmembers = {names:?}\n"))];
    for name in &names {
        files.push((
            format!("{name}/subrosa.toml"),
            format!("[package]\nname = \"{name}\"\n"),
        ));
        files.push((format!("{name}/src/lib.rs"), "pub fn value() {}\n".to_owned()));
    }
    let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (&**path, &**text)).collect();
    let root = scratch.write("recorded", &files);
    scratch.plan(&root);
    let records = || fs::read_dir(scratch.dir.join("store/results-v15")).map_or(0, Iterator::count);
    let (set, counts) = scratch.set();
    let request = scratch.request(&root, &set, &counts);
    rt::Runtime::new().unwrap().run(async |runtime| {
        let plan = (&scratch.request, None);
        let mut build = std::pin::pin!(execute(runtime, &request, plan, Mode::Build, false, None));
        let mut seen = outer_tracer();
        std::future::poll_fn(|cx| {
            if records() > seen || std::future::Future::poll(build.as_mut(), cx).is_ready() {
                return std::task::Poll::Ready(());
            }
            seen = seen.max(records());
            std::task::Poll::Pending
        })
        .await;
    });
    let recorded = records() - outer_tracer();
    let (_, processes) = scratch.build(&root);
    assert_eq!(processes.len() + recorded, CRATES);
}

/// Contract: action weights use previous durations. Without one, the weight is 1 ms per KiB
/// of root source. The first build starts `large`, whose source is larger. After an edit of both and a new crate
/// `tiny`, the second build starts `heavy`, whose constant took far longer to compile, and `tiny` last. Catches
/// weights that ignore the previous outcome or the source size, and an estimate in another unit than the recorded
/// microseconds. Oracle: `large` holds 8 KiB of comments, and `heavy` evaluates a loop of half a million steps at
/// compile time. Plan order starts `heavy` first. The source of `tiny` weighs 1 ms, less than any compile.
#[test]
fn recorded_durations_weigh_each_action() {
    let scratch = Scratch::new();
    let large = format!(
        "{}pub fn large() -> u32 {{\n    1\n}}\n",
        "// A comment line of the fixture.\n".repeat(240)
    );
    let heavy = "#![allow(long_running_const_eval)]\n\npub const HEAVY: u64 = {\n    let (mut sum, mut i) = (0u64, 0u64);\n    while i < 500_000 {\n        \
                 sum = sum.wrapping_add(i);\n        i += 1;\n    }\n    sum\n};\n";
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"heavy\", \"large\"]\n"),
        ("heavy/subrosa.toml", "[package]\nname = \"heavy\"\n"),
        ("heavy/src/lib.rs", heavy),
        ("large/subrosa.toml", "[package]\nname = \"large\"\n"),
        ("large/src/lib.rs", large.as_str()),
    ];
    let root = scratch.write("weights", &files);
    scratch.plan(&root);
    let (first, _) = scratch.limited(&root, Mode::Build, Some(1), false);
    first.outcome.as_ref().unwrap();
    assert_eq!(starts(&first), ["large", "heavy"]);
    let (heavy, large) = (format!("{heavy}// edited\n"), format!("{large}// edited\n"));
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"heavy\", \"large\", \"tiny\"]\n",
        ),
        ("heavy/src/lib.rs", heavy.as_str()),
        ("large/src/lib.rs", large.as_str()),
        ("tiny/subrosa.toml", "[package]\nname = \"tiny\"\n"),
        ("tiny/src/lib.rs", "pub fn tiny() {}\n"),
    ];
    scratch.write("weights", &files);
    let (second, _) = scratch.limited(&root, Mode::Build, Some(1), false);
    second.outcome.as_ref().unwrap();
    assert_eq!(starts(&second), ["heavy", "large", "tiny"]);
}

/// Contract: after the first failure, `--fail-fast` starts no action, including
/// later-ready actions. `after` needs `slow`, which publishes after `bad` fails. The output directory of a stopped
/// action goes. Catches a stop that only empties the queue of that moment, and the output directory of a stopped
/// action that stays. Oracle: two tokens start `bad` and `slow` together. rustc spends far longer on `slow`'s constant
/// than on `bad`'s type error.
#[test]
fn fail_fast_starts_no_action_that_becomes_ready_later() {
    let scratch = Scratch::new();
    let slow = "#![allow(long_running_const_eval)]\n\npub const SLOW: u64 = {\n    let (mut sum, mut i) = (0u64, 0u64);\n    \
                while i < 500_000 {\n        sum = sum.wrapping_add(i);\n        i += 1;\n    }\n    sum\n};\n";
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"bad\", \"slow\", \"after\"]\n",
        ),
        ("bad/subrosa.toml", "[package]\nname = \"bad\"\n"),
        ("bad/src/lib.rs", "pub fn bad() -> u32 {\n    \"x\"\n}\n"),
        ("slow/subrosa.toml", "[package]\nname = \"slow\"\n"),
        ("slow/src/lib.rs", slow),
        (
            "after/subrosa.toml",
            "[package]\nname = \"after\"\n\n[deps]\nslow = true\n",
        ),
        ("after/src/lib.rs", "pub const AFTER: u64 = slow::SLOW;\n"),
    ];
    let root = scratch.write("later", &files);
    scratch.plan(&root);
    let (build, _) = scratch.limited(&root, Mode::Build, Some(2), true);
    let mut started = starts(&build);
    started.sort_unstable();
    assert_eq!(started, ["bad", "slow"]);
    // `slow` alone published. No action needs a trace, so the build writes the tracer only under an outer run.
    for area in ["out", "results-v15"] {
        let entries = fs::read_dir(scratch.dir.join("store").join(area)).unwrap().count();
        assert_eq!(entries, 1 + outer_tracer(), "{area}");
    }
}

/// Contract: build-script failures stop new actions, as compile failures do. This
/// includes actions that become ready later. Catches a failed run of a build script that `--fail-fast` lets go on.
/// Oracle: the gate holds `slow` until the run of the script of `bad` ends failed. The binary `after` links `slow`,
/// so it becomes ready only after that failure.
#[test]
fn fail_fast_stops_at_a_build_script_that_fails() {
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"bad\", \"slow\", \"after\"]\n",
        ),
        ("bad/subrosa.toml", "[package]\nname = \"bad\"\n"),
        ("bad/build.rs", "fn main() {\n    std::process::exit(1);\n}\n"),
        ("bad/src/lib.rs", "pub fn bad() {}\n"),
        ("slow/subrosa.toml", "[package]\nname = \"slow\"\n"),
        ("slow/src/lib.rs", "pub const SLOW: u32 = 1;\n"),
        (
            "after/subrosa.toml",
            "[package]\nname = \"after\"\n\n[deps]\nslow = true\n",
        ),
        (
            "after/src/main.rs",
            "fn main() {\n    println!(\"{}\", slow::SLOW);\n}\n",
        ),
    ];
    let mut scratch = Scratch::new();
    let root = scratch.write("script-stops", &files);
    let gate = scratch.gate("slow", false, None);
    let scratch = Arc::new(scratch);
    scratch.plan(&root);
    let held = Arc::clone(&scratch);
    let release = move || {
        let feed = held.feed.as_ref().unwrap();
        let mut failed = false;
        while !failed {
            let mut events = Vec::new();
            assert!(!feed.take(&mut events, true), "the build ended while `slow` held");
            let names = &feed.header.get().unwrap().crates;
            failed = (events.iter()).any(|(_, event)| {
                names[event.action as usize] == "build-script-build" && matches!(event.kind, Kind::End(End::Failed, _))
            });
        }
        drop(gate);
    };
    let (build, _) = gated(&scratch, root, release, 2, true, &[]);
    let codes: Vec<&str> = (build.outcome.as_ref().unwrap_err().iter())
        .map(|error| error.code)
        .collect();
    assert_eq!(codes, ["SR5009"]);
    let started = starts(&build);
    assert!(started.contains(&"slow") && !started.contains(&"after"), "{started:?}");
}

/// Contract: inside an operation, a build reads the free bytes of the filesystem of its store before it starts each
/// action. Below the floor, a quarter of `store-free`, it waits for a pass of the evictor of its command. Once a pass
/// frees nothing and nothing is left, it starts no more actions, and it fails once with SR5020, which names the live
/// set and the crates that it skips. Catches a floor that only the start of a command checks, a stop that starts the
/// next action anyway, and a `store-free` of the command that does not reach its build. Oracle: `store-free=4KiB` puts
/// the floor at 1 KiB, under the free bytes of each filesystem that builds, so the start passes. The gate holds the
/// compile of the build script of `big` until the test sets the free bytes that the build reads for its store to 0
/// ([`crate::sys::fs::FREE`]). The run of the script and the compiles of `big` and `app` come after that compile, and
/// the note names them in the order of the plan. No other writer of the filesystem can change the outcome.
#[test]
fn a_build_below_the_floor_starts_no_more_actions() {
    use std::time::{Duration, Instant};

    /// Clears the free bytes of the store of the test at its end, also on a panic.
    struct Cleared;
    impl Drop for Cleared {
        fn drop(&mut self) {
            *crate::sys::fs::FREE.lock() = None;
        }
    }
    let _cleared = Cleared;
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"big\", \"app\"]\n"),
        ("big/subrosa.toml", "[package]\nname = \"big\"\n"),
        ("big/build.rs", "fn main() {}\n"),
        ("big/src/lib.rs", "pub const BIG: u8 = 1;\n"),
        ("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nbig = true\n"),
        ("app/src/main.rs", "fn main() {\n    println!(\"{}\", big::BIG);\n}\n"),
    ];
    let mut scratch = Scratch::new();
    let root = scratch.write("floor", &files);
    let gate = scratch.gate("build_script_build", false, None);
    scratch.plan(&root);
    // The fixture comes back out, so its removal, which waits for the flush of the build, is outside the deadline.
    let (build, scratch) = in_time(move || {
        let (mut set, counts) = scratch.set();
        set.push(("store-free".to_owned(), "4KiB".to_owned()));
        let request = scratch.request(&root, &set, &counts);
        let store = scratch.dir.join("store");
        let build = std::thread::scope(|scope| {
            scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(45);
                while scratch.group().is_none() {
                    assert!(
                        Instant::now() < deadline,
                        "the compiler did not open its gate. Store {} has filesystem bytes {:?}",
                        store.display(),
                        crate::sys::fs::free(&store)
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                *crate::sys::fs::FREE.lock() = Some((store, 0));
                drop(gate);
            });
            let answer = rt::Runtime::new().unwrap().run(async |runtime| {
                execute(runtime, &request, (&scratch.request, None), Mode::Build, false, None).await
            });
            answer.result.unwrap()
        });
        (build, scratch)
    });
    // The live set holds what the build wrote, whose bytes each host gives.
    let errors: Vec<_> = (build.outcome.as_ref().unwrap_err().iter())
        .map(|error| {
            let live = |note: &String| note.starts_with("the running commands hold or wrote ");
            let notes: Vec<&str> = (error.notes.iter())
                .map(|note| if live(note) { "<live set>" } else { note.as_str() })
                .collect();
            (error.code, notes)
        })
        .collect();
    let note = "the build starts no more actions · it skips 3 crates (big, app, build-script-build)";
    assert_eq!(
        errors,
        [("SR5020", vec!["<live set>", note])],
        "filesystem bytes {:?}, failed crates {:?}, messages {:?}",
        crate::sys::fs::free(&scratch.dir.join("store")),
        build.report.failed,
        build.report.unsaid
    );
    assert_eq!(starts(&build), ["build-script-build"]);
}

/// Contract: ready actions wait for the lane. Actions that must run then wait for
/// a token, start, and end. A library gives its metadata between its start and its end. A build writes its events
/// into the next log of the workspace. The state keeps the last 16 logs in at most 64 MiB. A log that cannot be
/// written is SR5006, and the build keeps its result. A trace holds the run of each action on the lane of its token,
/// from its start to its end, so around its process. Catches lost or misplaced events, missing or unreadable logs,
/// reused log numbers, exceeded bounds, and lost write errors. Also catches trace spans with incorrect lanes, clocks,
/// or actions. Oracle: in the fixture, `mid` needs `util`, `app` needs `mid`, and one token runs it. Each action
/// therefore runs alone on the first token, in the order `util`, `mid`, `app`. Each `sys::process` trace process
/// matches the action at that position. `mid` becomes ready at the metadata of `util`, so the events of the two
/// interleave, and each action has its events in order. Sixteen logs wait in the directory before the first build,
/// and the log after them is 64 MiB. A prior build makes the state of the workspace, where the logs are. Source edits
/// then force all three units to compile for the event proof.
#[test]
fn a_build_writes_its_events_into_the_next_log() {
    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    scratch.plan(&one);
    scratch.run(&one, Mode::Build).0.outcome.unwrap();
    for name in ["util/src/lib.rs", "mid/src/lib.rs", "app/src/main.rs"] {
        let path = one.join(name);
        let source = fs::read_to_string(&path).unwrap();
        fs::write(path, format!("{source}\n\n")).unwrap();
    }
    let state = fs::read_dir(scratch.dir.join("store/state"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let logs = state.join("events");
    fs::create_dir_all(&logs).unwrap();
    for number in 1..=16 {
        fs::write(logs.join(number.to_string()), "an older log").unwrap();
    }
    let numbers = || {
        let mut numbers: Vec<u64> = (fs::read_dir(&logs).unwrap())
            .map(|entry| entry.unwrap().file_name().to_str().unwrap().parse().unwrap())
            .collect();
        numbers.sort_unstable();
        numbers
    };
    let (cold, processes) = scratch.limited(&one, Mode::Build, Some(1), false);
    assert_eq!(numbers(), (2..=17).collect::<Vec<_>>());
    let spans = crate::sys::rt::tests::spans(&fs::read(scratch.dir.join("trace.json")).unwrap());
    let lanes: Vec<(u64, &str)> = (spans.iter())
        .filter(|span| span.category.is_empty())
        .map(|span| (span.lane, span.args[0].1.as_str()))
        .collect();
    let actions: Vec<_> = spans.iter().filter(|span| span.category == "action").collect();
    let names: Vec<&str> = actions.iter().map(|span| span.name.as_str()).collect();
    assert_eq!(names, ["util", "mid", "app"]);
    assert_eq!(processes.len(), 3, "the tracer starts no process");
    for (action, process) in actions.iter().zip(&processes) {
        assert_eq!(action.lane, actions[0].lane, "one lane for each token");
        assert!(lanes.contains(&(action.lane, "token 1")), "{lanes:?}");
        assert_eq!(action.args, [("reason".to_owned(), "ran".to_owned())]);
        assert!(action.start <= process.start, "{action:?} {process:?}");
        assert!(
            process.start + process.duration <= action.start + action.duration,
            "{action:?} {process:?}"
        );
    }
    let log = events::read(&fs::read(logs.join("17")).unwrap()).unwrap();
    let mut happened: Vec<(&str, Kind)> = (log.events.iter())
        .map(|event| (log.name(event.action), event.kind))
        .map(|(name, kind)| {
            (
                name,
                if let Kind::End(end, _) = kind {
                    Kind::End(end, 0)
                } else {
                    kind
                },
            )
        })
        .collect();
    let chain = ["util", "mid", "app"];
    happened.sort_by_key(|&(name, _)| chain.iter().position(|&known| known == name));
    let mut expected = Vec::new();
    for name in chain {
        let metadata = (name != "app").then_some(Kind::Metadata);
        // An action waits for the lane, takes its claim, and waits for the lane again to check the store under it.
        let kinds = [
            Kind::Wait(Wait::Lane),
            Kind::Wait(Wait::Claim),
            Kind::Wait(Wait::Lane),
            Kind::Wait(Wait::Token),
            Kind::Start,
        ];
        let kinds = kinds.into_iter().chain(metadata).chain([Kind::End(End::Ran, 0)]);
        expected.extend(kinds.map(|kind| (name, kind)));
    }
    assert_eq!(happened, expected);
    assert_eq!(log, cold.report.log);
    scratch.run(&one, Mode::Build);
    assert_eq!(numbers(), (2..=17).collect::<Vec<_>>());
    fs::File::create(logs.join("17")).unwrap().set_len(64 << 20).unwrap();
    fs::write(one.join("util/src/lib.rs"), format!("{UTIL}\n")).unwrap();
    scratch.run(&one, Mode::Build);
    assert_eq!(numbers(), [18]);
    fs::remove_dir_all(&logs).unwrap();
    fs::write(&logs, "not a directory").unwrap();
    fs::write(one.join("util/src/lib.rs"), UTIL).unwrap();
    let (unlogged, _) = scratch.run(&one, Mode::Build);
    unlogged.outcome.unwrap();
    let codes: Vec<&str> = unlogged.warnings.iter().map(|warning| warning.code).collect();
    assert_eq!(codes, ["SR5006"]);
}

/// Contract: the scheduler never waits for the reader of its events. With 256 records in the
/// queue, a wait or a start drops, and an end always enters. Each record keeps its sequence. An ended feed ends the
/// wait of its reader. Catches unbounded queues, lost end events, sequences that omit dropped events, and readers
/// that wait after the end. Oracle: 300 starts, then 300 ends, by hand: the first 256 starts and each end stay, with
/// their sequences.
#[test]
fn a_full_feed_drops_progress_and_keeps_each_end() {
    let feed = Feed::default();
    let event = |action, kind| Event { at: 0, action, kind };
    let end = Kind::End(End::Ran, 1);
    for action in 0..300 {
        feed.push(event(action, Kind::Start));
    }
    for action in 0..300 {
        feed.push(event(action, end));
    }
    let mut taken = Vec::new();
    assert!(!feed.take(&mut taken, false));
    let starts = (0..256).map(|action| (u64::from(action), event(action, Kind::Start)));
    let ends = (0..300).map(|action| (300 + u64::from(action), event(action, end)));
    assert_eq!(taken, starts.chain(ends).collect::<Vec<_>>());
    feed.end();
    assert!(feed.take(&mut taken, true));
}

/// Contract: the scheduler awaits nothing that leaves the work beside the lane
/// unpolled, so a wide build ends. Work that is not polled keeps the slot that a fair semaphore gave it, and a step
/// that then waits for a slot waits forever. Catches engine awaits outside the lane, such as reads of published
/// output directories. Concurrent publications can then hang the build with an exited, unreaped child. Oracle: 40
/// libraries in a tree, each after the one at a quarter of its number, with 16 tokens. Each runs once, and the build
/// ends within a minute.
#[test]
fn a_wide_build_ends() {
    let scratch = Scratch::new();
    let names: Vec<String> = (0..40).map(|number| format!("c{number:02}")).collect();
    let mut files = vec![(
        "subrosa.toml".to_owned(),
        format!(
            "[workspace]\nmembers = [{}]\n",
            names
                .iter()
                .map(|name| format!("\"{name}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )];
    for (number, name) in names.iter().enumerate() {
        let deps = if number == 0 {
            String::new()
        } else {
            format!("\n[deps]\n{} = true\n", names[number / 4])
        };
        files.push((
            format!("{name}/subrosa.toml"),
            format!("[package]\nname = \"{name}\"\n{deps}"),
        ));
        files.push((
            format!("{name}/src/lib.rs"),
            format!("pub fn {name}() -> u32 {{\n    {number}\n}}\n"),
        ));
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let root = scratch.write("wide", &files);
    scratch.plan(&root);
    let ran = in_time(move || scratch.limited(&root, Mode::Build, Some(16), false).0.report.ran);
    assert_eq!(ran, 40);
}

/// Runs `work` on its own thread. A build that hangs keeps its thread, so the test fails at a minute instead of waiting
/// with it.
fn in_time<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || sender.send(work()).unwrap_or_default());
    (ended.recv_timeout(std::time::Duration::from_secs(60))).expect("the build ends")
}

/// Runs `release` only after each named event, so the producer waits until then. A missing transition fails at the
/// limit of [`in_time`].
fn gated(
    scratch: &Arc<Scratch>,
    root: PathBuf,
    release: impl FnOnce() + Send + 'static,
    jobs: usize,
    fail_fast: bool,
    expected: &'static [(&'static str, Kind)],
) -> (Build, Vec<Span>) {
    let scratch = Arc::clone(scratch);
    in_time(move || {
        let feed = Arc::clone(scratch.feed.as_ref().unwrap());
        let notify = Arc::clone(&feed);
        let build = std::thread::spawn(move || {
            let build = scratch.limited(&root, Mode::Build, Some(jobs), fail_fast);
            notify.end();
            build
        });
        let mut pending = expected.to_vec();
        while !pending.is_empty() {
            let mut events = Vec::new();
            let ended = feed.take(&mut events, true);
            // A diagnostic also ends the wait. This helper drops it.
            feed.diagnostics(&mut Vec::new(), std::time::Duration::ZERO);
            let names = &feed.header.get().unwrap().crates;
            pending.retain(|(name, kind)| {
                !events
                    .iter()
                    .any(|(_, event)| names[event.action as usize] == *name && event.kind == *kind)
            });
            assert!(!ended || pending.is_empty(), "missing events: {pending:?}");
        }
        release();
        build.join().unwrap()
    })
}

/// The events of the action of crate `name` in the log of `build`, with their times.
fn events_of(build: &Build, name: &str) -> Vec<(u64, Kind)> {
    let log = &build.report.log;
    (log.events.iter())
        .filter(|event| log.name(event.action) == name)
        .map(|event| (event.at, event.kind))
        .collect()
}

/// The time of the end of the action of crate `name` in the log of `build`.
fn end_of(build: &Build, name: &str) -> u64 {
    let ends = events_of(build, name).into_iter();
    ends.filter_map(|(at, kind)| matches!(kind, Kind::End(..)).then_some(at))
        .next()
        .unwrap()
}

/// Contract (overview §6.3): metadata consumers start at the running producer's
/// `.rmeta` notification. They read its output directory in place and key the metadata digest. It creates its record
/// only after its producer creates its own, and it waits for that without a token, so the token runs other work.
/// Pipelining keeps to the jobserver. Catches consumers waiting for producer exit, missing metadata digests, records
/// published before producer records, and waits that retain tokens. Oracle: a file lock holds `heavy` open until both
/// consumers wait for it. The pinned compiler produces each file. With two tokens, the first consumer must release
/// its token before the second can run.
#[test]
fn a_consumer_starts_at_the_metadata_of_its_producer() {
    let mut scratch = Scratch::new();
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"heavy\", \"a\", \"b\"]\n"),
        ("heavy/subrosa.toml", "[package]\nname = \"heavy\"\n"),
        ("heavy/src/lib.rs", "pub fn heavy(x: u64) -> u64 { x }\n"),
        ("a/subrosa.toml", "[package]\nname = \"a\"\n\n[deps]\nheavy = true\n"),
        ("a/src/lib.rs", "pub fn a(x: u64) -> u64 {\n    heavy::heavy(x)\n}\n"),
        ("b/subrosa.toml", "[package]\nname = \"b\"\n\n[deps]\nheavy = true\n"),
        ("b/src/lib.rs", "pub fn b(x: u64) -> u64 {\n    heavy::heavy(x)\n}\n"),
    ];
    let root = scratch.write("pipeline", &files);
    let gate = scratch.gate("heavy", false, None);
    let scratch = Arc::new(scratch);
    scratch.plan(&root);
    let (build, spans) = gated(
        &scratch,
        root,
        move || drop(gate),
        2,
        false,
        &[("a", Kind::Wait(Wait::Producer)), ("b", Kind::Wait(Wait::Producer))],
    );
    let outcome = build.outcome.as_ref().unwrap();
    let ended = end_of(&build, "heavy");
    for name in ["a", "b"] {
        let events = events_of(&build, name);
        let kinds: Vec<Kind> = events.iter().map(|&(_, kind)| kind).collect();
        let started = events.iter().find(|(_, kind)| *kind == Kind::Start).unwrap().0;
        assert!(started < ended, "{name} {events:?} {ended}");
        assert!(kinds.contains(&Kind::Wait(Wait::Producer)), "{name} {kinds:?}");
        assert!(end_of(&build, name) >= ended, "{name} {events:?} {ended}");
    }
    let action = |name: &str| (0..3).find(|&action| build.report.log.name(action) == name).unwrap() as usize;
    let metadata = Scratch::artifact(outcome, action("heavy"), ".rmeta");
    for name in ["a", "b"] {
        assert_eq!(
            record(&scratch.store(), outcome.actions[action(name)].as_ref().unwrap()).consumed,
            [metadata]
        );
    }
    assert!(most_at_once(&spans) <= 2, "{spans:?}");
}

/// A library test can start at metadata. A generated import after an edit must see the new library value.
/// Hold the producer until the first test waits to publish. The second test must link the current archive.
/// The last process runs the case. Its trace must show a file worker reading the tree without blocking the root.
#[test]
fn a_generated_test_can_start_using_its_own_library() {
    let mut scratch = Scratch::new();
    scratch.tests = true;
    scratch.request.tests = true;
    scratch.request.kinds = vec![crate::project::CrateKind::Test];
    let root = scratch.write(
        "self",
        &[
            (
                "subrosa.toml",
                "[package]\nname = \"own\"\n[test-deps]\nown = { path = \".\" }\n",
            ),
            (
                "src/lib.rs",
                "pub fn value() -> u32 { include!(\"value\") }\n#[cfg(test)]\ninclude!(concat!(env!(\"OUT_DIR\"), \"/case.rs\"));\n",
            ),
            (
                "build.rs",
                r#"fn main() {
    println!("cargo::rerun-if-changed=case");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::copy("case", out.join("case.rs")).unwrap();
}"#,
            ),
            ("src/value", "41"),
            ("case", "#[test] fn local() { assert_eq!(value(), 41); }\n"),
        ],
    );
    let gate = scratch.gate("own", false, None);
    gate.unlock().unwrap();
    scratch.feed = None;
    let passed = |build: &Build, name: &str| {
        let report = &build.report;
        assert!(report.failed.is_empty(), "{:?} {:?}", report.failed, report.rendered);
        assert!(
            !report.rendered.iter().any(|given| given.reported.is_error()),
            "{:?}",
            report.rendered
        );
        let cases: Vec<_> = report
            .tests
            .as_ref()
            .unwrap()
            .ran
            .iter()
            .flat_map(|(_, run)| run.cases.iter())
            .collect();
        assert_eq!(cases, [&(name.to_owned(), super::Case::Passed)]);
    };
    passed(&scratch.limited(&root, Mode::Build, Some(2), false).0, "local");
    let spans = rt::tests::spans(&fs::read(scratch.dir.join("trace.json")).unwrap());
    let read = spans
        .iter()
        .rev()
        .take_while(|span| span.category != "process")
        .find(|span| span.category == "job" && span.name == "trace read")
        .expect("a fresh case needs its process tree");
    let thread = spans
        .iter()
        .find(|span| span.name == "thread_name" && span.lane == read.lane)
        .unwrap();
    assert_eq!(thread.args, [("name".to_owned(), "sr-worker".to_owned())]);
    scratch.feed = Some(Arc::default());
    let scratch = Arc::new(scratch);
    let write = |case| fs::write(root.join("case"), case).unwrap();
    write("#[test] fn edited() { assert_eq!(value(), 41); }\n");
    gate.lock().unwrap();
    let (first, _) = gated(
        &scratch,
        root.clone(),
        move || drop(gate),
        2,
        false,
        &[("own", Kind::Wait(Wait::Producer))],
    );
    passed(&first, "edited");
    let mut scratch = Arc::into_inner(scratch).unwrap();
    scratch.feed = None;
    let (same, processes) = scratch.limited(&root, Mode::Build, Some(2), false);
    passed(&same, "edited");
    assert!(!processes.iter().any(|span| span.name == "rustc"), "{processes:?}");
    fs::write(root.join("src/value"), "42").unwrap();
    write("#[test] fn imported() { assert_eq!(::own::value(), 42); }\n");
    passed(&scratch.limited(&root, Mode::Build, Some(2), false).0, "imported");
}

/// Contract: a peer runs metadata consumers before the holder exits, without publishing their records.
/// Full producer validation retries consumers of different metadata and discards their provisional diagnostics.
/// A peer rebuilds after holder death during metadata handoff.
/// A concurrent sweep retains each shared metadata copy while its consumer runs.
/// Catches a retained claim permit at jobs=1, early publication, stale errors, and reuse across different source views.
/// Oracle: the first `heavy` takes u64. The other view takes str and returns String. Both real binaries print their values.
#[test]
fn peer_metadata_releases_consumers_and_retries_different_inputs() {
    use json::Json;
    use std::{io::BufRead, process::Stdio, sync::mpsc, time::Duration};

    for case in ["same", "failed", "killed", "different"] {
        let (failed, killed, different) = (case == "failed", case == "killed", case == "different");
        let mut scratch = Scratch::new();
        let files = [
            (
                "subrosa.toml",
                "[workspace]\nmembers = [\"heavy\", \"a\", \"b\", \"app\"]\n",
            ),
            ("heavy/subrosa.toml", "[package]\nname = \"heavy\"\n"),
            ("heavy/src/lib.rs", "pub fn heavy(x: u64) -> u64 { x }\n"),
            ("a/subrosa.toml", "[package]\nname = \"a\"\n\n[deps]\nheavy = true\n"),
            ("a/src/lib.rs", "pub fn a() -> u64 { heavy::heavy(7) }\n"),
            ("b/subrosa.toml", "[package]\nname = \"b\"\n\n[deps]\nheavy = true\n"),
            ("b/src/lib.rs", "pub fn b() -> u64 { heavy::heavy(9) }\n"),
            ("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\na = true\n"),
            ("app/src/main.rs", "fn main() { println!(\"{}\", a::a()); }\n"),
        ];
        let first_root = scratch.write("peer-first", &files);
        let second_root = if different {
            let root = scratch.write("peer-second", &files);
            fs::write(
                root.join("heavy/src/lib.rs"),
                "pub fn heavy(x: &str) -> String { x.to_owned() }\n",
            )
            .unwrap();
            fs::write(
                root.join("a/src/lib.rs"),
                "pub fn a() -> String { heavy::heavy(\"world\") }\n",
            )
            .unwrap();
            age(&root);
            root
        } else {
            first_root.clone()
        };
        let gate = scratch.gate("heavy", failed, None);
        scratch.plan(&first_root);
        let command = |root: &Path| {
            let (set, _) = scratch.set();
            let mut command = Command::new(program());
            for (key, value) in set {
                command.args(["--set", &format!("{key}={value}")]);
            }
            command.current_dir(root).env_clear().envs(&scratch.env.vars);
            let (admission, shared) = crate::scratch::admission().unwrap();
            command.env(admission, shared);
            command
        };
        let spawn = |root: &Path, package: &str| {
            let child = command(root)
                .args([
                    "build",
                    "--release",
                    "-p",
                    package,
                    "--format",
                    "json",
                    "--set",
                    "jobs=1",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut child = reaped::Reaped(Some(child));
            let output = child.0.as_mut().unwrap().stdout.take().unwrap();
            let (send, lines) = mpsc::channel();
            let reader = std::thread::spawn(move || {
                for line in std::io::BufReader::new(output).lines() {
                    if send.send(line.unwrap()).is_err() {
                        break;
                    }
                }
            });
            (child, lines, reader)
        };
        // Each line of a build until its end closes its output. A build that gives no line for 120 s fails the test, and
        // the drop of its child kills it.
        let drain = |lines: mpsc::Receiver<String>, records: &mut Vec<String>| loop {
            match lines.recv_timeout(Duration::from_secs(120)) {
                Ok(line) => records.push(line),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => panic!("a build gives no line for 120 s: {records:?}"),
            }
        };
        let (mut first, first_lines, first_reader) = spawn(&first_root, "b");
        let mut first_records = Vec::new();
        loop {
            let line = first_lines.recv_timeout(Duration::from_secs(60)).unwrap();
            let record = Json::parse(&line);
            let ready = record.get("crate").text() == "heavy" && record.get("event").text() == "metadata";
            first_records.push(line);
            if ready {
                break;
            }
        }
        let (mut second, second_lines, second_reader) = spawn(&second_root, "app");
        let mut second_records = Vec::new();
        loop {
            let line = second_lines.recv_timeout(Duration::from_secs(60)).unwrap();
            let record = Json::parse(&line);
            let waiting = record.get("crate").text() == "a"
                && record.get("event").text() == "wait"
                && record.get("reason").text() == "producer";
            second_records.push(line);
            if waiting {
                break;
            }
        }
        assert_eq!(first.0.as_mut().unwrap().try_wait().unwrap(), None);
        let store = scratch.store();
        let mut artifacts: Vec<_> = fs::read_dir(store.root())
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("results-v"))
            .flat_map(|entry| fs::read_dir(entry.path()).unwrap().map(Result::unwrap))
            .flat_map(|entry| {
                let bytes = fs::read(entry.path()).unwrap();
                // A result record starts with ten header bytes, then its full key.
                assert_eq!(&bytes[..10], b"sr-store\x01\x0f");
                let key = B3::from_bytes(bytes[10..42].try_into().unwrap());
                store.result(&key).unwrap().artifacts.into_iter().map(|(name, _)| name)
            })
            .collect();
        // The second build writes the tracer beside its first action, so its record can come at each time.
        artifacts.retain(|name| !name.contains("sr_tracer"));
        assert_eq!(
            artifacts,
            Vec::<String>::new(),
            "no action publishes before the producer validates"
        );
        let shared: Vec<_> = fs::read_dir(store.root().join("out"))
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with("-metadata-v1"))
            .flat_map(|entry| fs::read_dir(entry.path()).unwrap().map(Result::unwrap))
            .map(|entry| (entry.path(), fs::read(entry.path()).unwrap()))
            .collect();
        assert!(
            !shared.is_empty(),
            "the provisional consumer uses a shared metadata copy"
        );
        let swept = command(&second_root)
            .args(["store", "gc", "--set", "store-size=0"])
            .output()
            .unwrap();
        assert_eq!(
            swept.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&swept.stderr)
        );
        for (path, bytes) in shared {
            assert_eq!(fs::read(path).unwrap(), bytes, "a live consumer retains its metadata");
        }
        if killed {
            first.0.as_mut().unwrap().kill().unwrap();
            let status = first.0.as_mut().unwrap().wait().unwrap();
            assert_eq!(status.code(), if cfg!(windows) { Some(1) } else { None });
        }
        drop(gate);
        drain(second_lines, &mut second_records);
        second_reader.join().unwrap();
        let second_output = second.0.take().unwrap().wait_with_output().unwrap();
        drain(first_lines, &mut first_records);
        first_reader.join().unwrap();
        let first_output = first.0.take().unwrap().wait_with_output().unwrap();
        assert_eq!(
            first_output.status.success(),
            !failed && !killed,
            "{first_records:?}\n{}",
            String::from_utf8_lossy(&first_output.stderr)
        );
        assert_eq!(
            second_output.status.success(),
            !failed,
            "{}\n{}",
            second_records.join("\n"),
            String::from_utf8_lossy(&second_output.stderr)
        );
        let records: Vec<_> = second_records.iter().map(|line| Json::parse(line)).collect();
        let mut ends: Vec<_> = records
            .iter()
            .filter(|record| record.get("event").text() == "end")
            .map(|record| (record.get("crate").text(), record.get("reason").text()))
            .collect();
        ends.sort_unstable();
        assert_eq!(
            ends,
            if failed {
                vec![("a", "skipped"), ("app", "skipped"), ("heavy", "failed")]
            } else {
                vec![
                    ("a", "ran"),
                    ("app", "ran"),
                    ("heavy", if different || killed { "ran" } else { "reused" }),
                ]
            }
        );
        let build = records
            .iter()
            .find(|record| record.get("type").text() == "build")
            .unwrap();
        assert_eq!(
            build.get("failed").texts(),
            if failed { vec!["heavy"] } else { Vec::new() }
        );
        if !failed {
            assert!(
                !records.iter().any(|record| record.get("type").text() == "diagnostic"),
                "no provisional diagnostic remains: {second_records:?}"
            );
            let binary = second_root
                .join("target/release")
                .join(format!("app{}", std::env::consts::EXE_SUFFIX));
            assert_eq!(
                Command::new(binary).output().unwrap().stdout,
                if different {
                    b"world\n".as_slice()
                } else {
                    b"7\n".as_slice()
                }
            );
        }
        let verified = command(&second_root).args(["store", "verify"]).output().unwrap();
        assert_eq!(
            verified.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&verified.stderr)
        );
    }
}

/// The exact invocation and output of one published metadata offer.
#[cfg(unix)]
fn offered_claim(store: &Store, name: &str) -> Option<(B3, crate::format::claim::Metadata)> {
    let dir = store.root().join("locks-v1");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => panic!("{}: {error}", dir.display()),
    };
    entries.map(Result::unwrap).find_map(|entry| {
        let file = entry.file_name();
        let key = file.to_str()?.strip_prefix("metadata-")?.strip_suffix(".lock")?;
        let metadata = crate::format::claim::read(&fs::read(entry.path()).unwrap())?;
        metadata
            .name
            .starts_with(name)
            .then(|| (format!("b3:{key}").parse().unwrap(), metadata))
    })
}

/// Requests the same invocation with a paid token. A native child proves spare capacity before the claim wait.
/// The second child can change the marker only after claim acquisition. Cancellation joins the bounded native wait.
#[cfg(unix)]
fn claim_peer(store: Store, invocation: B3, marker: &Path) -> Vec<u8> {
    use crate::sys::process::{self, Status};

    rt::Runtime::new().unwrap().run(async |runtime| {
        let token = runtime.tokens().acquire().await.unwrap();
        let mark = async |bytes: &str| {
            let mut spec = process::tests::spec("/bin/sh", &["-c", "printf %s \"$1\" > \"$2\"", "sh", bytes]);
            spec.args.push(marker.as_os_str().to_owned());
            let result = process::run(runtime, &spec, &token, std::future::pending(), |_| {})
                .await
                .unwrap();
            assert_eq!((result.status, result.cleaned), (Status::Exited(0), true));
        };
        mark("ready").await;
        assert_eq!(fs::read(marker).unwrap(), b"ready");
        let claims = rt::Claims::new(1);
        let (opened, ready) = tokio::sync::oneshot::channel();
        let wait = claims
            .take(
                runtime,
                move || {
                    let file = store.open_claim(&invocation)?;
                    opened.send(()).unwrap();
                    Ok(file)
                },
                async {
                    ready.await.unwrap();
                    rt::sleep(std::time::Duration::from_secs(2)).await;
                },
            )
            .unwrap();
        match wait.await {
            Ok(_claim) => mark("ran").await,
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::Interrupted),
        }
    });
    fs::read(marker).unwrap()
}

/// Contract: unconfirmed cleanup retains the invocation and its unpublished output. After confirmed
/// cleanup, the claim returns and a peer build completes in a new output directory. Catches a scheduler that drops the
/// claim, or removes the output, when an ordinary process failure returns. Oracle: macOS counts a killed member of a
/// process group until its parent, this test, reaps it. A paid peer must not write through the claim before then.
/// The peer's result equals a fresh build in another store.
#[cfg(target_os = "macos")]
#[test]
fn unconfirmed_failure_retains_its_invocation() {
    in_time(|| {
        use std::os::unix::process::CommandExt;

        let files = [
            ("subrosa.toml", "[package]\nname = \"a\"\n"),
            ("src/lib.rs", "pub fn a() {}\n"),
        ];
        let mut scratch = Scratch::new();
        scratch.request.profile = "release".to_owned();
        let root = scratch.write("failed", &files);
        let mut gate = Some(scratch.gate("a", false, None));
        let store = scratch.store();
        let mut offered = None;
        let mut member = reaped::Reaped(None);
        let (build, _) = scratch.inspected(&root, Mode::Build, Some(2), false, || {
            if gate.is_some()
                && let Some((invocation, metadata)) = offered_claim(&store, "liba")
            {
                assert_eq!(
                    (store.open_claim(&invocation).unwrap().take(crate::sys::fs::try_lock))
                        .unwrap_err()
                        .kind(),
                    std::io::ErrorKind::WouldBlock
                );
                assert!(store.path(&metadata.dir).join(&metadata.name).is_file());
                let group = scratch.group().unwrap();
                let mut command = Command::new("/bin/sleep");
                member.0 = Some(
                    command
                        .arg("600")
                        .process_group(group.parse().unwrap())
                        .spawn()
                        .unwrap(),
                );
                offered = Some((invocation, metadata));
                drop(gate.take());
            }
        });
        assert!(gate.is_none(), "the action reaches its unconfirmed cleanup");
        let expected_error = format!(
            "cannot start `{}`: cannot confirm that the process tree is empty",
            scratch.sysroot.join("bin/rustc").display()
        );
        assert_eq!(
            build
                .outcome
                .unwrap_err()
                .iter()
                .map(|error| (error.code, error.message.as_str()))
                .collect::<Vec<_>>(),
            [("SR5004", expected_error.as_str())]
        );
        let (invocation, metadata) = offered.unwrap();
        let marker = claim_peer(store.clone(), invocation, &scratch.dir.join("peer"));
        assert_eq!(marker, b"ready", "unconfirmed cleanup must exclude the peer");
        assert!(
            store.path(&metadata.dir).is_dir(),
            "unconfirmed cleanup must retain the attempted output"
        );
        member.0.take().unwrap().wait().unwrap();
        scratch.feed = None;
        let (peer, _) = scratch.build(&root);
        let mut fresh = Scratch::new();
        fresh.sysroot = scratch.sysroot.clone();
        fresh.request.profile = "release".to_owned();
        let (clean, _) = fresh.build(&fresh.write("failed", &files));
        assert_eq!(
            peer.actions[0].as_ref().unwrap().artifacts,
            clean.actions[0].as_ref().unwrap().artifacts
        );
        assert_ne!(
            peer.actions[0].as_ref().unwrap().dir,
            metadata.dir,
            "the peer writes a new output directory"
        );
        assert!(store.path(&metadata.dir).is_dir());
    });
}

/// Contract: on Linux, a group whose remaining members are zombies is empty,
/// because a zombie cannot write. The build publishes and returns its claim. Catches a cleanup check that waits for a
/// reaper that a container can lack, and so holds the claim until `sr` exits. Oracle: the test keeps a killed member
/// of the producer's group unreaped, and `/proc` shows it as a zombie. A paid peer then claims the invocation. A peer
/// build's artifacts equal a fresh build in another store.
#[cfg(target_os = "linux")]
#[test]
fn a_zombie_member_does_not_hold_cleanup() {
    in_time(|| {
        use std::os::unix::process::CommandExt;

        let files = [
            ("subrosa.toml", "[package]\nname = \"a\"\n"),
            ("src/lib.rs", "pub fn a() {}\n"),
        ];
        let mut scratch = Scratch::new();
        scratch.request.profile = "release".to_owned();
        let root = scratch.write("zombie", &files);
        let mut gate = Some(scratch.gate("a", false, None));
        let store = scratch.store();
        let mut offered = None;
        let mut member = reaped::Reaped(None);
        let (build, _) = scratch.inspected(&root, Mode::Build, Some(2), false, || {
            if gate.is_some()
                && let Some(offer) = offered_claim(&store, "liba")
            {
                let group = scratch.group().unwrap();
                let mut command = Command::new("/bin/sleep");
                member.0 = Some(
                    command
                        .arg("600")
                        .process_group(group.parse().unwrap())
                        .spawn()
                        .unwrap(),
                );
                offered = Some(offer);
                drop(gate.take());
            }
        });
        build.outcome.unwrap_or_else(|errors| panic!("{errors:?}"));
        let pid = member.0.as_ref().unwrap().id();
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        assert!(
            stat.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with("Z ")),
            "the member stays a zombie: {stat}"
        );
        let (invocation, _) = offered.unwrap();
        let marker = claim_peer(store, invocation, &scratch.dir.join("peer"));
        assert_eq!(marker, b"ran", "confirmed cleanup returns the claim");
        scratch.feed = None;
        let (peer, _) = scratch.build(&root);
        let mut fresh = Scratch::new();
        fresh.sysroot = scratch.sysroot.clone();
        fresh.request.profile = "release".to_owned();
        let (clean, _) = fresh.build(&fresh.write("zombie", &files));
        assert_eq!(
            peer.actions[0].as_ref().unwrap().artifacts,
            clean.actions[0].as_ref().unwrap().artifacts
        );
        member.0.take().unwrap().wait().unwrap();
    });
}

/// Contract: a dropped build removes an output directory only after confirmed cleanup of its
/// run. Until then, the invocation and the private compiler slot stay locked. Catches a drop that allows a new
/// writer while an old writer can still reach these paths. Oracle: on macOS, an unreaped member keeps the interrupted
/// producer's process group past the one second that the drop waits. The slot file stays locked and a paid peer waits
/// for the invocation. After the test reaps the member, a peer build completes in a new output directory.
#[cfg(target_os = "macos")]
#[test]
fn an_unconfirmed_interrupt_keeps_its_output() {
    in_time(|| {
        use std::{future::Future, os::unix::process::CommandExt, task::Poll};

        let mut scratch = Scratch::new();
        let root = scratch.write(
            "interrupted",
            &[
                ("subrosa.toml", "[package]\nname = \"a\"\n"),
                ("src/lib.rs", "pub fn a() {}\n"),
            ],
        );
        let gate = scratch.gate("a", false, None);
        let store = scratch.store();
        let mut member = reaped::Reaped(None);
        let (invocation, metadata) = {
            let (set, counts) = scratch.set();
            let request = scratch.request(&root, &set, &counts);
            rt::Runtime::new().unwrap().run(async |runtime| {
                let feed = scratch.feed.clone();
                let mut build = std::pin::pin!(execute(
                    runtime,
                    &request,
                    (&scratch.request, None),
                    Mode::Build,
                    false,
                    feed
                ));
                std::future::poll_fn(|cx| {
                    assert!(build.as_mut().poll(cx).is_pending(), "the gate holds the producer");
                    let Some(offered) = offered_claim(&store, "liba") else {
                        return Poll::Pending;
                    };
                    let group = scratch.group().unwrap();
                    let mut command = Command::new("/bin/sleep");
                    member.0 = Some(
                        command
                            .arg("600")
                            .process_group(group.parse().unwrap())
                            .spawn()
                            .unwrap(),
                    );
                    Poll::Ready(offered)
                })
                .await
            })
        };
        assert!(
            store.path(&metadata.dir).is_dir(),
            "unconfirmed cleanup must retain the interrupted output"
        );
        let workspaces: Vec<_> = fs::read_dir(store.root().join("incr-v1"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(workspaces.len(), 1, "{workspaces:?}");
        let locks: Vec<_> = fs::read_dir(&workspaces[0])
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "lock"))
            .collect();
        assert_eq!(locks.len(), 1, "{locks:?}");
        assert!(
            crate::sys::fs::held(&locks[0].with_extension("")),
            "unconfirmed cleanup must retain the slot lock"
        );
        let marker = claim_peer(store, invocation, &scratch.dir.join("peer"));
        assert_eq!(marker, b"ready", "unconfirmed cleanup must exclude the peer");
        member.0.take().unwrap().wait().unwrap();
        drop(gate);
        scratch.feed = None;
        let (peer, _) = scratch.build(&root);
        assert_ne!(
            peer.actions[0].as_ref().unwrap().dir,
            metadata.dir,
            "the peer writes a new output directory"
        );
    });
}

/// Contract: a metadata retry requires confirmed cleanup of its old process tree.
/// The aborted consumer keeps its invocation claim and output directory until then.
/// Catches an aborted run that discards its cleanup error and restarts the consumer.
/// Also catches an aborted run that gives its invocation to a peer or removes its output.
/// Oracle: the kernel denies signal-zero queries after the consumer releases metadata.
/// Both holder and warm-up build the producer as a dependency. The cached producer needs no child.
/// The child test process keeps its kernel filter and cleanup thread until it exits.
#[cfg(target_os = "linux")]
#[test]
fn unconfirmed_cleanup_prevents_a_metadata_retry() {
    if !crate::alone::alone("exec::tests::unconfirmed_cleanup_prevents_a_metadata_retry") {
        return;
    }
    in_time(|| {
        use std::{io::BufRead, process::Stdio};

        use json::Json;

        let mut scratch = Scratch::new();
        let files = [
            ("subrosa.toml", "[workspace]\nmembers = [\"heavy\", \"a\", \"b\"]\n"),
            ("heavy/subrosa.toml", "[package]\nname = \"heavy\"\n"),
            ("heavy/src/lib.rs", "pub fn heavy(x: u64) -> u64 { x }\n"),
            ("a/subrosa.toml", "[package]\nname = \"a\"\n\n[deps]\nheavy = true\n"),
            ("a/src/lib.rs", "pub fn a() -> u64 { heavy::heavy(7) }\n"),
            ("b/subrosa.toml", "[package]\nname = \"b\"\n\n[deps]\nheavy = true\n"),
            ("b/src/lib.rs", "pub fn b() -> u64 { heavy::heavy(9) }\n"),
        ];
        let first_root = scratch.write("holder", &files);
        let second_root = scratch.write("peer", &files);
        fs::write(
            second_root.join("heavy/src/lib.rs"),
            "pub struct View;\npub fn heavy(x: u64) -> u64 { x }\n",
        )
        .unwrap();
        age(&second_root);
        let gate = scratch.gate("heavy", false, Some("a"));
        gate.unlock().unwrap();
        scratch.request.profile = "release".to_owned();
        scratch.request.packages = vec!["b".to_owned()];
        let (warm, _) = scratch.build(&second_root);
        let expected_digest = Scratch::artifact(&warm, 0, ".rmeta");
        let store = scratch.store();
        let warm_key = store::key(
            &warm.actions[0].as_ref().unwrap().invocation,
            &warm.actions[0].as_ref().unwrap().observed,
        );
        let area = store.result_path(&warm_key).parent().unwrap().to_owned();
        let records = || {
            fs::read_dir(&area)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>()
        };
        let mut expected_records = records();
        gate.lock().unwrap();
        scratch.request.packages = vec!["a".to_owned()];
        scratch.feed = Some(Arc::default());
        // Keep this process's holder probes. The CLI uses a separate state file.
        scratch.plan(&first_root);
        let (set, _) = scratch.set();
        let (admission, shared) = crate::scratch::admission().unwrap();
        let mut command = Command::new(program());
        for (key, value) in &set {
            command.args(["--set", &format!("{key}={value}")]);
        }
        let child = command
            .args(["build", "--release", "-p", "b", "--format", "json", "--set", "jobs=1"])
            .current_dir(&first_root)
            .env_clear()
            .envs(&scratch.env.vars)
            .env(admission, shared)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut first = reaped::Reaped(Some(child));
        let stdout = first.0.as_mut().unwrap().stdout.take().unwrap();
        let mut lines = std::io::BufReader::new(stdout).lines();
        loop {
            let line = lines.next().unwrap().unwrap();
            let record = Json::parse(&line);
            if record.get("crate").text() == "heavy" && record.get("event").text() == "metadata" {
                break;
            }
        }
        // The holder reports its metadata event before it rewrites the shared offer. Wait for its record.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while offered_claim(&store, "libheavy").is_none_or(|(_, offer)| offer.digest == expected_digest) {
            assert!(std::time::Instant::now() < deadline, "the holder offers its metadata");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let feed = Arc::clone(scratch.feed.as_ref().unwrap());
        let mut gate = Some(gate);
        let mut taken = Vec::new();
        let mut started = false;
        let mut metadata_seen = false;
        let mut offered_digest = None;
        let mut consumer_claim = None;
        let (build, spans) = scratch.inspected(&second_root, Mode::Build, Some(1), false, || {
            feed.take(&mut taken, false);
            let Some(header) = feed.header.get() else {
                return;
            };
            for (_, event) in taken.drain(..) {
                let name = &header.crates[usize::try_from(event.action).unwrap()];
                if name == "a" && event.kind == Kind::Start {
                    assert!(
                        !std::mem::replace(&mut started, true),
                        "unconfirmed cleanup cannot retry"
                    );
                }
                if name == "a" && event.kind == Kind::Metadata {
                    metadata_seen = true;
                }
            }
            if metadata_seen
                && gate.is_some()
                && let Some((invocation, metadata)) = offered_claim(&store, "liba")
            {
                assert!(started);
                assert_eq!(
                    (store.open_claim(&invocation).unwrap().take(crate::sys::fs::try_lock))
                        .unwrap_err()
                        .kind(),
                    std::io::ErrorKind::WouldBlock
                );
                assert!(store.path(&metadata.dir).join(&metadata.name).is_file());
                consumer_claim = Some((invocation, metadata));
                let (_, offered) = offered_claim(&store, "libheavy").unwrap();
                assert_ne!(offered.digest, expected_digest);
                offered_digest = Some(offered.digest);
                crate::sys::tests::deny(libc::SYS_kill, Some(0));
                drop(gate.take());
            }
        });
        assert!(gate.is_none(), "the consumer reaches the kernel fault");
        let output = first.0.take().unwrap().wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let errors = build.outcome.as_ref().unwrap_err();
        let expected_error = format!(
            "cannot start `{}`: cannot confirm that the process tree is empty",
            scratch.sysroot.join("bin/rustc").display()
        );
        assert_eq!(
            errors
                .iter()
                .map(|error| (error.code, error.message.as_str()))
                .collect::<Vec<_>>(),
            [("SR5004", expected_error.as_str())]
        );
        let consumer = events_of(&build, "a");
        let states: Vec<_> = consumer
            .iter()
            .filter_map(|&(_, kind)| match kind {
                Kind::Start => Some("start"),
                Kind::End(End::Failed, _) => Some("failed"),
                Kind::End(..) => Some("other end"),
                _ => None,
            })
            .collect();
        assert_eq!(states, ["start", "failed"], "{consumer:?}");
        let producer = events_of(&build, "heavy");
        let ends: Vec<_> = producer
            .iter()
            .filter_map(|&(_, kind)| match kind {
                Kind::End(end, _) => Some(end),
                _ => None,
            })
            .collect();
        assert_eq!(ends, [End::Reused], "{producer:?}");
        let cancelled: Vec<_> = spans
            .iter()
            .filter(|span| {
                span.args
                    .iter()
                    .any(|(key, value)| key == "status" && value == "Cancelled")
            })
            .map(|span| {
                span.args
                    .iter()
                    .filter(|(key, _)| ["cleaned", "stdout_complete", "stderr_complete"].contains(&key.as_str()))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(
            cancelled,
            [vec![
                ("cleaned".to_owned(), "false".to_owned()),
                ("stdout_complete".to_owned(), "true".to_owned()),
                ("stderr_complete".to_owned(), "true".to_owned()),
            ]]
        );
        scratch.feed = None;
        scratch.request.packages = vec!["b".to_owned()];
        let (holder, processes) = scratch.build(&first_root);
        assert_eq!(processes, Vec::<String>::new());
        assert_eq!(Scratch::artifact(&holder, 0, ".rmeta"), offered_digest.unwrap());
        for done in holder.done() {
            let key = store::key(&done.invocation, &done.observed);
            expected_records.push(store.result_path(&key).file_name().unwrap().to_owned());
        }
        expected_records.sort();
        expected_records.dedup();
        let mut actual_records = records();
        actual_records.sort();
        assert_eq!(actual_records, expected_records, "the consumer publishes no record");
        let trees = u64::try_from(expected_records.len()).unwrap();
        assert_eq!(store.verify().map(|verified| verified.trees), Ok(trees));
        let (invocation, metadata) = consumer_claim.unwrap();
        let retained = store.path(&metadata.dir).is_dir();
        let marker = claim_peer(store, invocation, &scratch.dir.join("peer-marker"));
        assert_eq!(marker, b"ready", "unconfirmed cleanup must exclude the peer");
        assert!(retained, "unconfirmed cleanup must retain the attempted output");
    });
}

/// Contract: a producer can fail after releasing metadata
/// to a consumer. The consumer and downstream actions stop immediately and end as skipped. A consumer that waits for
/// the producer to publish is skipped too. None leaves an output directory or a record. Catches consumers running
/// after producer failure, skipped consumers publishing, and retained outputs. Includes outputs waiting for their
/// producers. Oracle: `bad` writes valid metadata, then exits with status 1. A lock holds that exit until `quick`
/// waits and `user` starts. `user` evaluates a constant that never ends, so it runs until `bad` fails. `last` needs
/// `user`. A stop that never comes fails the test at its time limit.
#[test]
fn a_producer_that_fails_after_its_metadata_stops_its_consumers() {
    let mut scratch = Scratch::new();
    let bad = "pub fn bad() {}\n";
    let user = "#![allow(long_running_const_eval)]\n\npub const USER: u64 = {\n    let (mut sum, mut i) = (0u64, 0u64);\n    \
                while i < u64::MAX {\n        sum = sum.wrapping_add(i);\n        i += 1;\n    }\n    sum\n};\n\npub use bad::bad;\n";
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"bad\", \"user\", \"last\", \"quick\"]\n",
        ),
        ("bad/subrosa.toml", "[package]\nname = \"bad\"\n"),
        ("bad/src/lib.rs", bad),
        (
            "user/subrosa.toml",
            "[package]\nname = \"user\"\n\n[deps]\nbad = true\n",
        ),
        ("user/src/lib.rs", user),
        (
            "last/subrosa.toml",
            "[package]\nname = \"last\"\n\n[deps]\nuser = true\n",
        ),
        ("last/src/lib.rs", "pub use user::USER;\n"),
        (
            "quick/subrosa.toml",
            "[package]\nname = \"quick\"\n\n[deps]\nbad = true\n",
        ),
        ("quick/src/lib.rs", "pub use bad::bad;\n"),
    ];
    let root = scratch.write("failing", &files);
    let gate = scratch.gate("bad", true, None);
    let scratch = Arc::new(scratch);
    scratch.plan(&root);
    let (build, spans) = gated(
        &scratch,
        root,
        move || drop(gate),
        3,
        false,
        &[("quick", Kind::Wait(Wait::Producer)), ("user", Kind::Start)],
    );
    assert_eq!(build.report.failed, ["bad"]);
    let mut statuses: Vec<&str> = spans.iter().map(|span| span.args[0].1.as_str()).collect();
    statuses.sort_unstable();
    assert_eq!(statuses, ["Cancelled", "Exited(0)", "Exited(1)"]);
    let quick: Vec<Kind> = events_of(&build, "quick").into_iter().map(|(_, kind)| kind).collect();
    assert!(quick.contains(&Kind::Wait(Wait::Producer)), "{quick:?}");
    for (name, end) in [
        ("bad", End::Failed),
        ("user", End::Skipped),
        ("last", End::Skipped),
        ("quick", End::Skipped),
    ] {
        let kinds: Vec<Kind> = events_of(&build, name).into_iter().map(|(_, kind)| kind).collect();
        assert!(
            matches!(kinds.last(), Some(Kind::End(found, _)) if *found == end),
            "{name} {kinds:?}"
        );
    }
    assert!(events_of(&build, "user").iter().any(|(_, kind)| *kind == Kind::Start));
    assert_eq!(outputs(&scratch.dir), Vec::<PathBuf>::new());
    let records = (fs::read_dir(scratch.dir.join("store/results-v15"))
        .into_iter()
        .flatten())
    .count();
    assert_eq!(records, outer_tracer());
}

/// Contract: a consumer that the metadata of its producer released seals its
/// output directory beside the lane. When the producer fails before that seal ends, the consumer ends skipped, and
/// its sealed output directory goes once the seal ends. Catches a seal that finishes after producer failure and parks
/// its consumer. The consumer then waits after ending and leaves an unrecorded output directory. Oracle: a FIFO in
/// the output of `quick` holds its seal open. One byte confirms the seal reader before `bad` fails. The writer holds
/// the seal until `quick` ends as skipped. The gate holds `bad` until the test releases it.
#[cfg(unix)]
#[test]
fn a_consumer_whose_seal_ends_after_its_producer_failed_leaves_no_output() {
    use std::io::Write;

    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"bad\", \"quick\"]\n"),
        ("bad/subrosa.toml", "[package]\nname = \"bad\"\n"),
        ("bad/src/lib.rs", "pub fn bad() {}\n"),
        (
            "quick/subrosa.toml",
            "[package]\nname = \"quick\"\n\n[deps]\nbad = true\n",
        ),
        ("quick/src/lib.rs", "pub use bad::bad;\n"),
    ];
    let mut scratch = Scratch::new();
    let root = scratch.write("late-seal", &files);
    let gate = scratch.gate("bad", true, Some("quick"));
    let scratch = Arc::new(scratch);
    scratch.plan(&root);
    let held = Arc::clone(&scratch);
    let release = move || {
        let fifo = loop {
            let found = outputs(&held.dir)
                .into_iter()
                .map(|dir| dir.join("hold"))
                .find(|fifo| fifo.exists());
            match found {
                Some(fifo) => break fifo,
                None => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        };
        // The open ends once the compile of `quick` opens the fifo to read it. The seal makes the fifo read-only just
        // before it opens it, and its read waits for the end of this writer.
        let mut writer = fs::OpenOptions::new().write(true).open(&fifo).unwrap();
        while !fs::metadata(&fifo).unwrap().permissions().readonly() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        while let Err(error) = writer.write_all(&[0]) {
            assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(gate);
        let feed = held.feed.as_ref().unwrap();
        let mut skipped = false;
        while !skipped {
            let mut events = Vec::new();
            assert!(
                !feed.take(&mut events, true),
                "the build ended while the seal of `quick` held"
            );
            let names = &feed.header.get().unwrap().crates;
            skipped = (events.iter()).any(|(_, event)| {
                names[event.action as usize] == "quick" && matches!(event.kind, Kind::End(End::Skipped, _))
            });
        }
        drop(writer);
    };
    let (build, _) = gated(&scratch, root, release, 2, false, &[]);
    assert_eq!(build.report.failed, ["bad"]);
    let quick: Vec<Kind> = events_of(&build, "quick").into_iter().map(|(_, kind)| kind).collect();
    assert!(matches!(quick.last(), Some(Kind::End(End::Skipped, _))), "{quick:?}");
    assert_eq!(outputs(&scratch.dir), Vec::<PathBuf>::new());
    let records = (fs::read_dir(scratch.dir.join("store/results-v15"))
        .into_iter()
        .flatten())
    .count();
    assert_eq!(records, outer_tracer());
}

/// Contract: links observe their linker program. They also
/// observe linker reads outside the store and sysroot. On Linux that program is the `cc` of `PATH`: an edit of it
/// relinks the binary alone, and the edit back takes the earlier result. On macOS it is the `clang` of Xcode, with
/// its SDK, so the link is tracked: the SIP `/usr/bin/cc` loads no tracer. Catches missing linker inputs and unkeyed
/// linkers. Also catches observed link objects or toolchain libraries whose paths change with output directories, and
/// the `lib/rustlib/<target>/lib` of the sysroot below the SDK, which ld64 looks for when rustc names it (with the
/// `libLLVM.dylib` of `llvm-tools` there).
/// Catches macOS links through SIP programs such as `/usr/bin/cc`, or through `xcrun` without `SDKROOT`. Oracle: on
/// Linux, rustc runs the `cc` of `PATH`, here a script that runs the `cc` after it. On macOS, `xcrun --find clang` of
/// the test. The C runtime of each host is a file that its linker reads: `libSystem.tbd` on macOS, and `crti.o` with
/// glibc.
#[cfg(unix)]
#[test]
fn a_link_observes_its_linker_and_the_files_that_it_read() {
    use std::os::unix::fs::PermissionsExt;

    let mut scratch = Scratch::new();
    let path = scratch.env.vars["PATH"].clone();
    let cc = (std::env::split_paths(&path).map(|dir| dir.join("cc")))
        .find(|cc| cc.is_file())
        .unwrap();
    let bin = scratch.dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("cc");
    let script = format!("#!/bin/sh\nexec {} \"$@\"\n", cc.display());
    fs::write(&wrapper, &script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    scratch
        .env
        .vars
        .insert("PATH".to_owned(), format!("{}:{path}", bin.display()));
    let one = scratch.dir.join("one");
    scratch.plan(&one);
    let (first, _) = scratch.build(&one);
    let link = record(&scratch.store(), first.actions[2].as_ref().unwrap()).observed;
    let observed: Vec<&str> = link.paths.iter().map(|(path, _, _)| path.to_str().unwrap()).collect();
    let linker = match cfg!(target_os = "macos") {
        true => {
            let found = Command::new("xcrun").args(["--find", "clang"]).output().unwrap();
            PathBuf::from(String::from_utf8(found.stdout).unwrap().trim())
        }
        false => wrapper.clone(),
    };
    assert!(observed.contains(&linker.to_str().unwrap()), "{observed:?}");
    let runtime = if cfg!(target_vendor = "apple") {
        Some("/libSystem.tbd")
    } else if scratch.gnu_fixture() {
        Some("/crti.o")
    } else {
        None
    };
    if let Some(runtime) = runtime {
        assert!(observed.iter().any(|path| path.ends_with(runtime)), "{observed:?}");
    }
    let leaked = |path: &&&str| path.contains("/store/") || path.contains("/lib/rustlib/");
    assert_eq!(observed.iter().filter(leaked).count(), 0, "{observed:?}");
    if cfg!(target_os = "macos") {
        let store = scratch.store();
        assert_eq!(
            record(&store, first.actions[2].as_ref().unwrap()).purity,
            store::Purity::Tracked
        );
        return;
    }
    fs::write(&wrapper, format!("{script}# edited\n")).unwrap();
    let (edited, processes) = scratch.build(&one);
    assert_eq!((processes.len(), &edited.actions[..2]), (1, &first.actions[..2]));
    assert_ne!(edited.actions[2], first.actions[2]);
    fs::write(&wrapper, &script).unwrap();
    let (back, processes) = scratch.build(&one);
    assert_eq!((processes.len(), &*back), (0, &*first));
}

/// A package whose build script reports its Xcode tools and runs the optional probe.
#[cfg(target_os = "macos")]
const XCODE: &[(&str, &str)] = &[
    ("subrosa.toml", "[package]\nname = \"tools\"\n"),
    (
        "build.rs",
        r#"fn main() {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    let target = var("TARGET");
    let [cc, cxx, ar] = ["CC", "CXX", "AR"].map(|tool| var(&format!("{tool}_{target}")));
    assert_eq!(cc, var("HOST_CC"));
    let name = |path: String| {
        let path = std::path::Path::new(&path);
        assert!(path.is_absolute() || path.as_os_str().is_empty());
        path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    };
    println!("cargo::rustc-env=TOOLS={}|{}|{ar}|{}|{}", name(cc), name(cxx), var("CC"), var("SDKROOT"));
    PROBE
}"#,
    ),
    ("src/lib.rs", "pub const TOOLS: &str = env!(\"TOOLS\");\n"),
];

/// A Mac build script receives the selected Xcode tools and keeps its own compiler setting.
/// The script compares its host and target drivers. The compiler supplies the implicit SDK when it runs.
/// A change of the selected compiler reruns the script. A protected tool that drops the tracer also requires another run.
/// The system supplies the archive tool path and the protected tool from the selected developer directory.
#[cfg(target_os = "macos")]
#[test]
fn a_macos_build_script_gets_the_tools_of_xcode() {
    use events::Why;
    let xcrun = |args: &[&str]| {
        let output = Command::new("xcrun").args(args).output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let ar = xcrun(&["--find", "ar"]);
    let developer = Command::new("xcode-select")
        .arg("--print-path")
        .output()
        .unwrap()
        .stdout;
    let notarytool = Path::new(String::from_utf8(developer).unwrap().trim()).join("usr/bin/notarytool");
    let script = |probe: &str| XCODE[1].1.replace("PROBE", probe);
    let mut scratch = Scratch::new();
    let tracked = script("");
    let root = scratch.write("xcode", &[XCODE[0], ("build.rs", &tracked), XCODE[2]]);
    scratch.plan(&root);
    let tools = |scratch: &Scratch| {
        let (build, _) = scratch.run(&root, Mode::Build);
        let outcome = build.outcome.as_ref().unwrap();
        let found = outcome.done().find(|done| done.run).unwrap().found.as_ref().unwrap();
        assert_eq!(found.env[0].0, "TOOLS");
        (
            found.env[0].1.text.clone(),
            reasons(&build).into_iter().map(|(_, why)| why).collect::<Vec<_>>(),
        )
    };
    let (first, _) = tools(&scratch);
    assert_eq!(first, format!("clang|clang++|{ar}||"));
    let named = format!("|clang++|{ar}|/usr/bin/cc|");
    assert_eq!(tools(&scratch), (first, vec![]));
    // Adding CC replaces the Xcode default. The rebuild names that setting and the changed script output.
    scratch.env.vars.insert("CC".to_owned(), "/usr/bin/cc".to_owned());
    let cc = Why::Variable("CC".to_owned());
    let tools_changed = Why::Variable("TOOLS".to_owned());
    assert_eq!(tools(&scratch), (named.clone(), vec![cc, tools_changed]));
    let probe =
        format!("assert!(std::process::Command::new({notarytool:?}).arg(\"--version\").status().unwrap().success());");
    fs::write(root.join("build.rs"), script(&probe)).unwrap();
    assert_eq!(tools(&scratch).0, named);
    let gap = Why::Impure(format!(
        "package `tools` has missing process records. `build_script_build` started `{}` in the developer directory. macOS System Integrity Protection (SIP) can remove DYLD_INSERT_LIBRARIES and hide child processes",
        notarytool.display(),
    ));
    assert_eq!(tools(&scratch), (named, vec![gap]));
}

/// Contract: a declared tool variable supplied by subrosa retains its first-run value. The `cc` crate's target `CC`
/// declaration is one example. So a build that keys the script again and changes no input of it takes the earlier
/// result. Catches missing first-run values for declared Xcode tools, which rerun scripts after a cold build. Oracle:
/// the reasons of the build after an edit of the library name only the edited file.
#[cfg(target_os = "macos")]
#[test]
fn a_declared_tool_of_xcode_keeps_the_value_of_the_first_run() {
    use events::Why;
    let scratch = Scratch::new();
    let script = "fn main() {\n    println!(\"cargo::rerun-if-changed=build.rs\");\n    \
                  println!(\"cargo::rerun-if-env-changed=CC_{}\", std::env::var(\"TARGET\").unwrap());\n}\n";
    let files = [
        ("subrosa.toml", "[package]\nname = \"declared\"\n"),
        ("build.rs", script),
        ("src/lib.rs", "pub fn f() {}\n"),
    ];
    let root = scratch.write("declared", &files);
    scratch.plan(&root);
    scratch.run(&root, Mode::Build);
    fs::write(root.join("src/lib.rs"), "pub fn f() {}\n// edit\n").unwrap();
    let (build, _) = scratch.run(&root, Mode::Build);
    assert_eq!(reasons(&build), [("declared", Why::File("src/lib.rs".to_owned()))]);
}

/// Contract: a macOS build script gets the `DEVELOPER_DIR` of the user, as under Cargo. So the `xcrun` that it starts
/// selects the developer directory whose tools and SDK subrosa gives it. Catches a script with no `DEVELOPER_DIR`,
/// whose `xcrun` answers for the default developer directory while `SDKROOT` names the SDK of the directory of the
/// user. Oracle: the test sets the variable to the path that `xcode-select --print-path` gives, and the script
/// reports the value that it got. Declaring that value must not start a second run.
#[cfg(target_os = "macos")]
#[test]
fn a_macos_build_script_gets_the_developer_directory_of_the_user() {
    let selected = Command::new("xcode-select")
        .arg("--print-path")
        .output()
        .unwrap()
        .stdout;
    let selected = String::from_utf8(selected).unwrap().trim().to_owned();
    let mut scratch = Scratch::new();
    scratch.env.vars.insert("DEVELOPER_DIR".to_owned(), selected.clone());
    let script = "fn main() {\n    let got = std::env::var(\"DEVELOPER_DIR\").unwrap_or_default();\n    \
                  println!(\"cargo::rerun-if-env-changed=DEVELOPER_DIR\");\n    \
                  println!(\"cargo::rustc-env=DEVELOPER={got}\");\n}\n";
    let files = [
        ("subrosa.toml", "[package]\nname = \"selected\"\n"),
        ("build.rs", script),
        ("src/lib.rs", "pub const DEVELOPER: &str = env!(\"DEVELOPER\");\n"),
    ];
    let root = scratch.write("selected", &files);
    scratch.plan(&root);
    let (build, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(processes, ["rustc", "build_script_build", "rustc"]);
    let outcome = build.outcome.as_ref().unwrap();
    let found = outcome.done().find(|done| done.run).unwrap().found.as_ref().unwrap();
    assert_eq!(
        (found.env[0].0.as_str(), found.env[0].1.text.as_str()),
        ("DEVELOPER", selected.as_str())
    );
}

/// Contract: the run of a macOS build script that asks `/usr/bin/xcrun` for the path or the version of the SDK of
/// macOS keeps its result, and its key holds that SDK: its path and its version ([`Look::Sdk`]). `xcrun` is a SIP
/// program, which loads no tracer and writes no record. The `cc` crate asks for the version in each build with no
/// `MACOSX_DEPLOYMENT_TARGET`. Each other query of `xcrun` still keeps no result. Catches a build script of `cc` that
/// runs again in each build, with each crate after it, and a key with no SDK, which keeps the result after the user
/// selects another Xcode. Oracle: the script reports the answers of its `xcrun`, which are those of the `xcrun` of the
/// test. The digest of the key is BLAKE3 of that path, a NUL byte, and that version.
#[cfg(target_os = "macos")]
#[test]
fn a_macos_build_script_that_asks_xcrun_for_the_sdk_keeps_its_result() {
    use events::Why;
    let xcrun = |args: &[&str]| {
        let output = Command::new("xcrun").args(args).output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let sdk = format!(
        "{}|{}",
        xcrun(&["--show-sdk-path", "--sdk", "macosx"]),
        xcrun(&["--show-sdk-version", "--sdk", "macosx"])
    );
    let script = |more: &str| {
        format!(
            "fn main() {{\n    let ask = |args: &[&str]| {{\n        \
             let output = std::process::Command::new(\"xcrun\").args(args).output().unwrap();\n        \
             String::from_utf8(output.stdout).unwrap().trim().to_owned()\n    }};\n    \
             let path = ask(&[\"--sdk\", \"macosx\", \"--show-sdk-path\"]);\n    \
             let version = ask(&[\"--show-sdk-version\", \"--sdk\", \"macosx\"]);\n    \
             println!(\"cargo::rustc-env=SDK={{path}}|{{version}}\");\n    {more}\n}}\n"
        )
    };
    let scratch = Scratch::new();
    let files = [
        ("subrosa.toml", "[package]\nname = \"asks\"\n"),
        ("build.rs", &script("")),
        ("src/lib.rs", "pub const SDK: &str = env!(\"SDK\");\n"),
    ];
    let root = scratch.write("asks", &files);
    scratch.plan(&root);
    let (first, _) = scratch.run(&root, Mode::Build);
    let run = (first.outcome.as_ref().unwrap().done()).find(|done| done.run).unwrap();
    assert_eq!(run.found.as_ref().unwrap().env[0].1.text, sdk);
    let observed = record(&scratch.store(), run).observed.paths;
    let keyed: Vec<_> = (observed.iter()).filter(|(_, look, _)| *look == Look::Sdk).collect();
    let digest = B3::of(sdk.replace('|', "\0").as_bytes());
    assert_eq!(keyed, [&("macosx".into(), Look::Sdk, Some(digest))]);
    let (second, _) = scratch.run(&root, Mode::Build);
    assert_eq!(reasons(&second), []);
    fs::write(root.join("build.rs"), script("ask(&[\"--find\", \"clang\"]);")).unwrap();
    scratch.run(&root, Mode::Build);
    let (fourth, _) = scratch.run(&root, Mode::Build);
    let gap = Why::Impure(
        "package `asks` has missing process records. `build_script_build` started `/usr/bin/xcrun`. macOS System Integrity Protection (SIP) can remove DYLD_INSERT_LIBRARIES and hide child processes"
            .to_owned(),
    );
    assert_eq!(reasons(&fourth), [("build-script-build", gap)]);
}

/// Contract: the run of a build script that read the bytes of a file keys them, and a reply of the metadata of that
/// file keys its kind, not its times or its identity. So a rewrite of the file with equal bytes, as a checkout makes,
/// reuses the run, and a change of its bytes runs it again. Catches a run that keys the times of a file that it also
/// read: the build script of ripgrep, which runs `git rev-parse`, ran again on each switch back to a built commit,
/// because the checkout rewrote `HEAD`. Oracle: the script takes the metadata of `data.txt` and reads it. The test
/// replaces the file with a new one of equal bytes, and the build gives no reason. After a change of its bytes, the
/// script runs again for `data.txt`. On Unix the directory probe must keep its trailing slash.
/// Dropping it makes an unchanged file appear to replace a failed lookup.
#[test]
fn a_build_script_that_read_a_file_keys_its_bytes_and_not_its_times() {
    use events::Why;
    let scratch = Scratch::new();
    let script = "fn main() {\n    let path = std::path::Path::new(\"data.txt\");\n    \
                  #[cfg(unix)]\n    \
                  assert_eq!(std::fs::metadata(\"data.txt/\").unwrap_err().kind(), std::io::ErrorKind::NotADirectory);\n    \
                  let size = std::fs::metadata(path).unwrap().len();\n    \
                  let text = std::fs::read_to_string(path).unwrap();\n    \
                  println!(\"cargo::rustc-env=DATA={size}:{}\", text.trim());\n}\n";
    let files = [
        ("subrosa.toml", "[package]\nname = \"reads\"\n"),
        ("build.rs", script),
        ("data.txt", "one\n"),
        ("src/lib.rs", "pub const DATA: &str = env!(\"DATA\");\n"),
    ];
    let root = scratch.write("reads", &files);
    scratch.plan(&root);
    scratch.run(&root, Mode::Build);
    let data = root.join("data.txt");
    fs::remove_file(&data).unwrap();
    fs::write(&data, "one\n").unwrap();
    let (rewritten, _) = scratch.run(&root, Mode::Build);
    assert_eq!(reasons(&rewritten), []);
    fs::write(&data, "two\n").unwrap();
    let (changed, _) = scratch.run(&root, Mode::Build);
    assert_eq!(
        reasons(&changed).first(),
        Some(&("build-script-build", Why::File("data.txt".to_owned())))
    );
}

/// MSVC links use the toolchain's lld. They key all traced file reads, including libraries outside the
/// workspace and in the Windows SDK. Replacing that library relinks the binary. Restoring its bytes reuses the first
/// result. Catches the former Visual Studio metadata fallback and a link whose observed set omits a native input.
/// Oracle: the native function returns seven, then nine. The two binaries print those literal numbers.
#[cfg(target_env = "msvc")]
#[test]
fn an_msvc_link_observes_its_actual_inputs() {
    let scratch = Scratch::new();
    let library = scratch.dir.join("value.lib");
    let rustc = scratch.toolchain().rustc;
    let native = |value: u32| scratch.staticlib(&rustc, &library, value);
    native(7);
    let original = fs::read(&library).unwrap();
    let main = format!(
        "#[link(name = {:?}, kind = \"static\", modifiers = \"+verbatim\")]\n\
         unsafe extern \"C\" {{ fn value() -> u32; }}\n\
         fn main() {{ let _ = mid::greet(); println!(\"{{}}\", unsafe {{ value() }}); }}\n",
        library.to_str().unwrap()
    );
    let files: Vec<_> = FILES
        .iter()
        .map(|&(path, text)| (path, if path == "app/src/main.rs" { main.as_str() } else { text }))
        .collect();
    let root = scratch.write("linked", &files);
    scratch.plan(&root);
    let (first, _) = scratch.build(&root);
    let store = scratch.store();
    assert_eq!(printed(&store, &first), b"7\n");
    let link = record(&store, first.actions[2].as_ref().unwrap()).observed;
    let observed = &link.paths;
    for name in ["value.lib", "kernel32.lib"] {
        let (path, _, _) = observed
            .iter()
            .find(|(path, look, digest)| {
                path.to_str().unwrap().to_ascii_lowercase().ends_with(name)
                    && *look == store::Look::Content
                    && digest.is_some()
            })
            .unwrap_or_else(|| panic!("{name}: {observed:?}"));
        if name == "kernel32.lib" {
            // The linker opened the requested spelling. A query of its handle can return the stored spelling.
            let stored = crate::sys::fs::real(Path::new(path)).unwrap();
            assert!(
                observed.iter().any(|(path, look, digest)| {
                    path == stored.as_os_str()
                        && matches!(look, store::Look::Content | store::Look::Kind)
                        && digest.is_some()
                }),
                "{}: {observed:?}",
                stored.display()
            );
        }
    }
    native(9);
    let (edited, processes) = scratch.build(&root);
    assert_eq!(printed(&store, &edited), b"9\n");
    assert_eq!((processes.len(), &edited.actions[..2]), (1, &first.actions[..2]));
    fs::write(&library, original).unwrap();
    let (back, processes) = scratch.build(&root);
    assert_eq!((processes, &*back), (vec![], &*first));
}

/// Contract: an observed set holds each variable that a crate read with `env!` or `option_env!`.
/// A variable of the host keeps the value that the action got, and takes its value again when the set is checked. A
/// change of `PATH`, which each action gets, rebuilds the library that read it, for that reason, and each crate after
/// it. With `PATH` as it was, the library keeps its result. Catches recorded variable values replacing current
/// values, which can reuse libraries with stale values. Also catches values taken from another variable. Also a set
/// that keeps the value that rustc read: rustc on Windows changes its own `PATH`, so each build runs the library
/// again. Oracle: `util` reads `option_env!("PATH")`, which becomes a literal of the crate, so its metadata changes
/// too. The prefix of `PATH` is a directory that does not exist, so each tool is found as before.
#[test]
fn a_host_variable_that_a_crate_read_rebuilds_it() {
    let mut scratch = Scratch::new();
    let name = if cfg!(windows) {
        "PSModuleAnalysisCachePath"
    } else {
        "PATH"
    };
    let util = format!(
        "pub fn greet() -> &'static str {{ \"hi\" }}\npub fn path() -> Option<&'static str> {{ option_env!({name:?}) }}\n"
    );
    let files: Vec<(&str, &str)> = FILES
        .iter()
        .map(|&(path, text)| (path, if path == "util/src/lib.rs" { util.as_str() } else { text }))
        .collect();
    let root = scratch.write("variables", &files);
    scratch.plan(&root);
    let (first, _) = scratch.build(&root);
    // An edit of `app` checks the observed set of `util` with the same environment.
    fs::write(
        root.join("app/src/main.rs"),
        "fn main() {\n    println!(\"{}!\", mid::greet());\n}\n",
    )
    .unwrap();
    let (edited, processes) = scratch.build(&root);
    assert_eq!((processes.len(), &edited.actions[..2]), (1, &first.actions[..2]));
    let path = scratch.env.vars.get(name).cloned().unwrap_or_default();
    let extra = scratch.dir.join("nothing-here");
    let paths = std::iter::once(extra).chain(std::env::split_paths(&path));
    let joined = std::env::join_paths(paths).unwrap().into_string().unwrap();
    scratch.env.vars.insert(name.to_owned(), joined);
    let (second, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(processes.len(), 3, "{processes:?}");
    assert_eq!(reasons(&second)[0], ("util", events::Why::Variable(name.to_owned())));
    assert_ne!(second.outcome.unwrap().actions[0], first.actions[0]);
}

/// The reason of each action of `build` that must run, by crate.
fn reasons(build: &Build) -> Vec<(&str, events::Why)> {
    let log = &build.report.log;
    (log.reasons.iter())
        .map(|(action, why)| (log.name(*action), why.clone()))
        .collect()
}

/// Contract: each action that runs states why against its earlier workspace result. Matches by
/// unit first, then place. Features and flags do not change the place. A cold build has no earlier result. An edit
/// names the file. A crate after it names the crate whose output it reads. A feature or a flag names itself, also
/// when it changes the unit, and so does a variable of the invocation. Catches a reason that names another input, a
/// reason lost to a new unit, and a derived argument named as a flag. Oracle, calculated from the fixture: `mid`
/// reads `util` metadata whose spans the edit moves. `app` links `util` through `mid`'s closure. The feature `extra`
/// of `util` comes from `mid`. `opt-level` goes into each compile, and the version of `util` is its
/// `CARGO_PKG_VERSION`.
#[test]
fn each_run_states_why_it_runs() {
    use events::Why;
    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    scratch.plan(&one);
    let (cold, _) = scratch.run(&one, Mode::Build);
    assert_eq!(
        reasons(&cold),
        [("util", Why::New), ("mid", Why::New), ("app", Why::New)]
    );
    fs::write(one.join("util/src/lib.rs"), format!("\n{UTIL}")).unwrap();
    let (edited, _) = scratch.run(&one, Mode::Build);
    let output = |name: &str| Why::Output(name.to_owned());
    assert_eq!(
        reasons(&edited),
        [
            ("util", Why::File("util/src/lib.rs".to_owned())),
            ("mid", output("util")),
            ("app", output("util")),
        ]
    );
    fs::write(
        one.join("util/subrosa.toml"),
        "[package]\nname = \"util\"\n\n[features]\nextra = []\n",
    )
    .unwrap();
    let mid = "[package]\nname = \"mid\"\n\n[deps]\nutil = { features = [\"extra\"] }\n";
    fs::write(one.join("mid/subrosa.toml"), mid).unwrap();
    let (featured, _) = scratch.run(&one, Mode::Build);
    assert_eq!(
        reasons(&featured),
        [
            ("util", Why::Feature("extra".to_owned())),
            ("mid", output("util")),
            ("app", output("mid")),
        ]
    );
    let manifest = fs::read_to_string(one.join("subrosa.toml")).unwrap();
    fs::write(
        one.join("subrosa.toml"),
        format!("{manifest}\n[profile.dev]\nopt-level = 1\n"),
    )
    .unwrap();
    let (flagged, _) = scratch.run(&one, Mode::Build);
    let flag = Why::Flag("-C opt-level=1".to_owned());
    assert_eq!(
        reasons(&flagged),
        [("util", flag.clone()), ("mid", flag.clone()), ("app", flag)]
    );
    let util = "[package]\nname = \"util\"\nversion = \"0.2.0\"\n\n[features]\nextra = []\n";
    fs::write(one.join("util/subrosa.toml"), util).unwrap();
    let (versioned, _) = scratch.run(&one, Mode::Build);
    let variable = Why::Variable("CARGO_PKG_VERSION".to_owned());
    assert_eq!(reasons(&versioned)[0], ("util", variable));
    fs::write(
        one.join("util/subrosa.toml"),
        util.replace("[package]\n", "[package]\nedition = \"2021\"\n"),
    )
    .unwrap();
    let (edition, _) = scratch.run(&one, Mode::Build);
    assert_eq!(reasons(&edition)[0], ("util", Why::Flag("--edition=2021".to_owned())));
}

/// A package build that introduces a warning must preserve the rebuild reasons of other requests.
/// Dropping the library's lookup also dropped the earlier workspace result. Both callers then reported `new`.
/// The new line moves the spans in the metadata of `util`. Both callers read it, one through `mid`.
#[test]
fn a_new_warning_keeps_the_rebuild_history_of_callers() {
    let mut scratch = Scratch::new();
    let root = scratch.dir.join("one");
    let lib = root.join("util/src/lib.rs");
    fs::write(&lib, UTIL.split_once("fn unused").unwrap().0).unwrap();
    scratch.build(&root);
    scratch.request.packages.push("util".to_owned());
    fs::write(&lib, format!("\n{UTIL}")).unwrap();
    scratch.build(&root);
    scratch.request.packages.clear();
    let (workspace, _) = scratch.run(&root, Mode::Build);
    let codes: Vec<_> = workspace.report.rendered.iter().map(|d| d.reported.code()).collect();
    assert_eq!(codes, [Some("dead_code")]);
    assert_eq!(
        reasons(&workspace),
        ["mid", "app"].map(|name| (name, events::Why::Output("util".to_owned())))
    );
}

/// Contract: a build after a compile error knows the last good build, so it names the file that changed since then.
/// Catches a failed build that drops the last good build from the state: the next build then reported `new`.
/// Oracle: by hand, the edits change one file of `app`.
#[test]
fn a_build_after_a_compile_error_knows_the_last_good_build() {
    let scratch = Scratch::new();
    let root = scratch.dir.join("one");
    let main = root.join("app/src/main.rs");
    let good = fs::read_to_string(&main).unwrap();
    scratch.build(&root);
    fs::write(&main, "fn main() { missing() }\n").unwrap();
    let (broken, _) = scratch.run(&root, Mode::Build);
    assert_eq!(broken.report.failed, ["app"]);
    fs::write(&main, format!("{good}\n")).unwrap();
    let (fixed, _) = scratch.run(&root, Mode::Build);
    let file = events::Why::File("app/src/main.rs".to_owned());
    assert_eq!(reasons(&fixed), [("app", file)]);
}

/// Contract: the reader gets each diagnostic at once. Its wait ends when a diagnostic comes or
/// the feed ends, and else at its limit.
/// Catches a wait that lasts to its limit with a diagnostic ready, and a wait that ends at once with nothing to give.
/// Oracle: by hand. A minute is far longer than each wait that ends at once, and 200 ms is the limit of a wait with
/// nothing to give.
#[test]
fn a_diagnostic_ends_the_wait_of_its_reader() {
    use std::time::{Duration, Instant};
    let feed = Feed::default();
    let one = Given {
        action: 0,
        reported: Reported::warning("one", "warning: one\n"),
        named: None,
        clippy_root: None,
        sources: None,
        reused: false,
        denied: false,
        repeat: false,
    };
    feed.diagnostic(one.clone());
    let (mut taken, started) = (Vec::new(), Instant::now());
    feed.diagnostics(&mut taken, Duration::from_secs(60));
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(taken, [one]);
    let started = Instant::now();
    feed.diagnostics(&mut taken, Duration::from_millis(200));
    assert!(started.elapsed() >= Duration::from_millis(100));
    feed.end();
    let started = Instant::now();
    feed.diagnostics(&mut taken, Duration::from_secs(60));
    assert!(started.elapsed() < Duration::from_secs(30));
}

/// Contract: the `[lints]` of the project give each warning its severity after the
/// compile. A change between `warn` and `deny` keys no action again. A denied warning fails its crate, which keeps
/// its result, and the record keeps the level of rustc. A group denies each of its lints, and a later setting by
/// priority wins. Only a denied lint other than `warnings` runs `rustc -W help` for the groups, once. `forbid`
/// reaches rustc, so an `allow` in the source cannot lift it. `warnings` denies no lint that rustc exempts from it.
/// Catches severity in invocations, denied warnings that do not fail crates, and levels saved in records. Catches
/// unexpanded groups and probes for `warnings` alone. Also catches missing probes for independently denied groups, lost
/// priority order, and `forbid` lowered as a warning.
/// Oracle: rustc puts `dead_code` in the group `unused`, and an `allow` under a `forbid` is error E0453. The fixture
/// has one warning: `dead_code` in `util`.
#[test]
fn lint_severity_applies_after_the_compile_and_keeps_its_results() {
    let scratch = Scratch::new();
    let root = scratch.dir.join("one");
    scratch.plan(&root);
    let manifest = fs::read_to_string(root.join("subrosa.toml")).unwrap();
    let build = |lints: &str| {
        fs::write(root.join("subrosa.toml"), format!("{manifest}\n[lints]\n{lints}\n")).unwrap();
        let (build, spans) = scratch.traced(&root, Mode::Build);
        let levels: Vec<&str> = (build.report.rendered.iter())
            .map(|given| match (given.denied, given.reported.is_warning()) {
                (true, _) => "error",
                (false, true) => "warning",
                (false, false) => "other",
            })
            .collect();
        let summary = (spans.len(), build.report.failed.join(","), levels.join(","));
        (build, summary, spans)
    };
    // `deny` reaches rustc as `warn`, so the builds in the loop keep each invocation of the first and compile nothing.
    let (first, ..) = build("unused = \"warn\"");
    let first = first.outcome.unwrap();
    // Only a denied lint other than `warnings` needs the lint groups: one `rustc -W help`.
    for (lints, processes, failed, level) in [
        ("unused = \"warn\"\nwarnings = \"deny\"", 0, "util", "error"),
        ("unused = \"warn\"\nwarnings = \"warn\"", 0, "", "warning"),
        ("unused = \"deny\"", 1, "util", "error"),
    ] {
        let (build, summary, spans) = build(lints);
        assert_eq!(
            summary,
            (processes, failed.to_owned(), level.to_owned()),
            "{lints}: {spans:?}, {:?}",
            reasons(&build)
        );
        let outcome = build.outcome.unwrap();
        assert_eq!(*outcome, *first);
        // The record also keeps the unused externs of the member compile, which render nothing.
        let kept = record(&scratch.store(), outcome.actions[0].as_ref().unwrap()).diagnostics;
        assert!(kept.iter().find(|kept| kept.renders()).unwrap().is_warning());
    }
    let grouped = build("unused = { level = \"warn\", priority = -1 }\ndead_code = \"warn\"");
    assert_eq!(grouped.1.0, 3);
    let grouped = grouped.0.outcome.unwrap();
    for (lints, processes, failed, level) in [
        (
            "unused = { level = \"deny\", priority = -1 }\ndead_code = \"warn\"",
            0,
            "",
            "warning",
        ),
        (
            "unused = { level = \"warn\", priority = -1 }\ndead_code = \"deny\"",
            0,
            "util",
            "error",
        ),
        (
            "unused = { level = \"deny\", priority = 1 }\ndead_code = \"warn\"",
            3,
            "util",
            "error",
        ),
    ] {
        let (build, summary, spans) = build(lints);
        assert_eq!(
            summary,
            (processes, failed.to_owned(), level.to_owned()),
            "{lints}: {spans:?}, {:?}",
            reasons(&build)
        );
        if processes == 0 {
            assert_eq!(*build.outcome.unwrap(), *grouped);
        }
    }
    fs::write(
        root.join("util/src/lib.rs"),
        UTIL.replace("fn unused", "#[allow(dead_code)]\nfn unused"),
    )
    .unwrap();
    let (forbid, ..) = build("dead_code = \"forbid\"");
    let codes: Vec<_> = (forbid.report.rendered.iter())
        .map(|given| given.reported.code())
        .collect();
    // The error, then the note of rustc that points to `rustc --explain`.
    assert_eq!(
        (forbid.report.failed, codes),
        (vec!["util".to_owned()], vec![Some("E0453"), None])
    );
    // For a member of a forbidden group, rustc gives a warning that its `-D warnings` leaves a warning.
    let (_, (_, failed, levels), _) = build("unused = \"forbid\"\nwarnings = \"deny\"");
    assert_eq!((failed.as_str(), levels.as_str()), ("", "warning"));
}

/// Contract: the root `[lints]` cover each member, and a member with `[lints] workspace = false` takes none of them: it
/// holds its own lints alone, as a member of Cargo with no `workspace = true` does. Catches a root lint that reaches
/// such a member, and a member that loses its own lints with the key. Oracle: the fixture has one warning, `dead_code`
/// in `util`, which the root denies.
#[test]
fn a_member_with_workspace_false_takes_no_root_lint() {
    let scratch = Scratch::new();
    let root = scratch.dir.join("one");
    let manifest = fs::read_to_string(root.join("subrosa.toml")).unwrap();
    fs::write(
        root.join("subrosa.toml"),
        format!("{manifest}\n[lints]\nwarnings = \"deny\"\n"),
    )
    .unwrap();
    let member = fs::read_to_string(root.join("util/subrosa.toml")).unwrap();
    let failed = |lints: &str| {
        fs::write(root.join("util/subrosa.toml"), format!("{member}{lints}")).unwrap();
        scratch.plan(&root);
        scratch.run(&root, Mode::Build).0.report.failed
    };
    assert_eq!(failed(""), ["util"]);
    assert_eq!(failed("\n[lints]\nworkspace = false\n"), [""; 0]);
    assert_eq!(failed("\n[lints]\nworkspace = false\ndead_code = \"deny\"\n"), ["util"]);
}

/// Contract: an outcome reads the record of each result that holds diagnostics. So a warm
/// build whose record is gone runs the action again, prints its warning again, and still fails on a denied warning.
/// Catches a warm build that trusts an outcome without the record of its diagnostics, which hides a denied warning.
/// Oracle: the fixture has one warning, in `util`, which the manifest denies. The test removes only its record.
#[test]
fn a_warm_build_without_the_record_of_a_warning_runs_its_action_again() {
    let scratch = Scratch::new();
    let root = scratch.dir.join("one");
    let manifest = fs::read_to_string(root.join("subrosa.toml")).unwrap();
    fs::write(
        root.join("subrosa.toml"),
        format!("{manifest}\n[lints]\nwarnings = \"deny\"\n"),
    )
    .unwrap();
    scratch.plan(&root);
    let (cold, _) = scratch.run(&root, Mode::Build);
    assert_eq!(cold.report.failed, ["util"]);
    let cold = cold.outcome.unwrap();
    let util = cold.actions[0].as_ref().unwrap();
    let record = scratch
        .store()
        .result_path(&store::key(&util.invocation, &util.observed));
    writable(&record);
    fs::remove_file(&record).unwrap();
    // The library can take other bytes, so the binary can link again. Its metadata stays, so `mid` takes its result.
    let (warm, _) = scratch.run(&root, Mode::Build);
    assert_eq!(starts(&warm)[0], "util");
    assert!(!starts(&warm).contains(&"mid"));
    assert_eq!(warm.report.failed, ["util"]);
    assert_eq!(warm.report.rendered[0].reported.code(), Some("dead_code"));
}

/// Contract: an action that runs build-time code
/// links the facts of its view into its operation. When the store holds no view, the action publishes it first. A
/// link that fails for another cause fails with SR5002, which names the link. A publication without input capacity
/// fails with SR0012. Catches a view published again after each failed link, which drops the path from the error.
/// Also catches exhausted input capacity reported as a failed store. Oracle: the link of `app` runs traced, so it
/// takes the facts. A file in place of `views-v1` stops the link with `ENOTDIR`. A reservation of all but 32 KiB of
/// the 512 MiB input class leaves no room for the 64 KiB buffer of a publication.
#[test]
fn a_view_that_cannot_link_or_publish_fails_with_its_cause() {
    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    scratch.plan(&one);
    scratch.build(&one);
    let views = scratch.dir.join("store/views-v1");
    fs::rename(&views, scratch.dir.join("store/views-v0")).unwrap();
    let main = one.join("app/src/main.rs");
    let edit = |text: &str| fs::write(&main, format!("fn main() {{\n    println!(\"{text}\");\n}}\n")).unwrap();
    let failed = |build: Build| -> Vec<(&str, String)> {
        let errors = build.outcome.unwrap_err();
        errors.iter().map(|error| (error.code, error.message.clone())).collect()
    };
    // Windows gives a missing path for a file in the path, so there the action publishes the view.
    #[cfg(unix)]
    {
        fs::write(&views, "").unwrap();
        edit("one");
        let errors = failed(scratch.run(&one, Mode::Build).0);
        let [("SR5002", message)] = &errors[..] else {
            panic!("{errors:?}")
        };
        let named =
            message.starts_with("the store failed: /") && message.ends_with("/facts: Not a directory (os error 20)");
        assert!(named, "{message}");
        fs::remove_file(&views).unwrap();
    }
    edit("two");
    let (set, counts) = scratch.set();
    let request = scratch.request(&one, &set, &counts);
    let answer = rt::Runtime::new().unwrap().run(async |runtime| {
        let _pressure = runtime.buffers().reserve((512 << 20) - (32 << 10)).unwrap();
        execute(runtime, &request, (&scratch.request, None), Mode::Build, false, None).await
    });
    let exhausted = "cannot read the view input: file buffer limit exceeded (536870912 bytes)".to_owned();
    assert_eq!(failed(answer.result.unwrap()), [("SR0012", exhausted)]);
}

/// A library `util` with a module in its own file, and a library `mid` that needs its metadata.
const DRIFT: &[(&str, &str)] = &[
    ("subrosa.toml", "[workspace]\nmembers = [\"util\", \"mid\"]\n"),
    ("util/subrosa.toml", "[package]\nname = \"util\"\n"),
    (
        "util/src/lib.rs",
        "mod extra;\n\npub fn greet() -> &'static str {\n    extra::WORD\n}\n",
    ),
    ("util/src/extra.rs", "pub const WORD: &str = \"hi\";\n"),
    ("mid/subrosa.toml", "[package]\nname = \"mid\"\n\n[deps]\nutil = true\n"),
    ("mid/src/lib.rs", "pub use util::greet;\n"),
];

/// Contract: an input change during execution prevents the action's result record. The build
/// continues and names the changed input. A file that keying did not read must show no change since the start. A file
/// that keying read must read the same. The next build runs the action again, also when the file does not change
/// again, and then records it. A consumer of its metadata keeps its own record. The build then fails with SR5032: the
/// compile can hold either state of the file. Catches records keyed by input bytes the action might not
/// read, lost reports, and omitted checks of new or known files. Also catches warm reuse of changed-run outcomes, and a
/// build that gives such a run as a success. Oracle: the fixture compiler waits after rustc until the test edits the
/// file. The edit comes after `mid` starts on the metadata of `util`, so after the start of `util`.
#[test]
fn an_input_that_changes_while_its_action_runs_keeps_no_result() {
    let mut scratch = Scratch::new();
    let root = scratch.write("drift", DRIFT);
    let gate = scratch.gate("util", false, None);
    let mut scratch = Arc::new(scratch);
    scratch.plan(&root);
    let changed = |build: &Build| -> Vec<String> {
        (build.warnings.iter())
            .filter(|warning| warning.code == "SR5012")
            .map(|warning| warning.message.clone())
            .collect()
    };
    let (extra, lib) = ("util/src/extra.rs", "util/src/lib.rs");
    // The first build reads `extra.rs` only after the start. The second reads `lib.rs` before, and it changed since.
    let mut gate = Some(gate);
    // Each edit before a build adds an item, so the metadata of `util` changes, and `mid` runs again.
    for (edited, before) in [
        (extra, None),
        (lib, Some(format!("{}pub fn before() {{}}\n", DRIFT[2].1))),
    ] {
        // An hour-old time makes the stamp that keying takes not racy, so only a new stat shows the edit.
        if let Some(text) = &before {
            fs::write(root.join(lib), text).unwrap();
            let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
            let file = fs::File::options().write(true).open(root.join(lib)).unwrap();
            file.set_modified(old).unwrap();
        }
        Arc::get_mut(&mut scratch).unwrap().feed = Some(Arc::default());
        let gate = gate.take().unwrap_or_else(|| {
            let gate = fs::File::open(scratch.sysroot.join("producer.lock")).unwrap();
            gate.lock().unwrap();
            gate
        });
        let path = root.join(edited);
        let edit = move || {
            let text = fs::read_to_string(&path).unwrap();
            fs::write(&path, format!("{text}// edited\n")).unwrap();
            drop(gate);
        };
        // `mid` starts on the metadata of `util`, so `util` runs when the edit comes.
        let (build, _) = gated(&scratch, root.clone(), edit, 2, false, &[("mid", Kind::Start)]);
        assert_eq!(
            changed(&build),
            [format!("`{edited}` changed while the compile of `util` ran")]
        );
        let stale = build.stale.as_ref().map(|stale| (stale.code, stale.message.clone()));
        assert_eq!(
            stale,
            Some(("SR5032", format!("`{edited}` changed while subrosa used it")))
        );
        let outcome = build.outcome.unwrap();
        let store = scratch.store();
        let result = |done: &super::Done| store.result(&store::key(&done.invocation, &done.observed));
        assert!(result(outcome.actions[0].as_ref().unwrap()).is_none());
        assert!(result(outcome.actions[1].as_ref().unwrap()).is_some());
        let (again, _) = scratch.run(&root, Mode::Build);
        assert_eq!((starts(&again)[0], changed(&again).len()), ("util", 0));
        assert!(result(again.outcome.unwrap().actions[0].as_ref().unwrap()).is_some());
    }
}

/// Contract: a time in whole seconds cannot show that a file stayed in the 2 s before a
/// run. A compile that first reads such a file warns with SR5012 and keeps no result. The file did not move, so the
/// build passes with no SR5032. Catches a build that fails for its times alone, as on a file system with times in
/// whole seconds. Oracle: the new module keeps its bytes, and its times are the whole second just before the build.
/// Windows alone: there a test can set the change time ([`date`]). A Unix change time takes the time of each change of
/// times.
#[cfg(windows)]
#[test]
fn a_file_with_times_in_whole_seconds_warns_and_its_build_passes() {
    use std::time::SystemTime;

    let scratch = Scratch::new();
    let root = scratch.write("seconds", DRIFT);
    scratch.run(&root, Mode::Build);
    // A new module gives `util` a new invocation, so its compile reads the module only after its run.
    let lib = format!("pub mod fresh;\n\n{}", DRIFT[2].1);
    fs::write(root.join("util/src/lib.rs"), lib).unwrap();
    let fresh = root.join("util/src/fresh.rs");
    fs::write(&fresh, "pub const FRESH: u8 = 1;\n").unwrap();
    let elapsed = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap();
    let second = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(elapsed.as_secs() + 1);
    while SystemTime::now() < second {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    date(&fs::File::options().write(true).open(&fresh).unwrap(), second);
    // The start of the run comes from the clock of file changes, 15.625 ms behind, so it waits for a later tick.
    std::thread::sleep(std::time::Duration::from_millis(32));
    let (build, _) = scratch.run(&root, Mode::Build);
    let warned: Vec<&str> = (build.warnings.iter())
        .filter(|warning| warning.code == "SR5012")
        .map(|warning| warning.message.as_str())
        .collect();
    assert_eq!(warned, ["`util/src/fresh.rs` changed while the compile of `util` ran"]);
    assert!(build.stale.is_none() && build.outcome.is_ok(), "{:?}", build.stale);
}

/// Contract: a file that another file replaces is a change, also when the new file has the size, the times,
/// and the attributes of the old file, as a copy that keeps times gives it (`robocopy`, `cp -p`, or `tar`). The stamp
/// of each host holds the identity of the file: its device and inode on Unix, and its volume serial and file index on
/// Windows. Catches a Windows stamp with no identity and the creation time as its change time, which kept the stamp of
/// the old file, so the build reused the result of the old bytes. Oracle: the new bytes, by hand, so the next build
/// compiles `util` first.
#[test]
fn a_file_that_another_file_of_its_size_and_times_replaces_is_a_change() {
    let scratch = Scratch::new();
    let root = scratch.write("replaced", DRIFT);
    scratch.run(&root, Mode::Build);
    let (extra, copy) = (root.join("util/src/extra.rs"), root.join("util/src/extra.copy"));
    fs::write(&copy, "pub const WORD: &str = \"yo\";\n").unwrap();
    let old = fs::metadata(&extra).unwrap();
    let times = fs::FileTimes::new().set_modified(old.modified().unwrap());
    #[cfg(windows)]
    let times = std::os::windows::fs::FileTimesExt::set_created(times, old.created().unwrap());
    fs::File::options()
        .write(true)
        .open(&copy)
        .unwrap()
        .set_times(times)
        .unwrap();
    fs::rename(&copy, &extra).unwrap();
    let (build, _) = scratch.run(&root, Mode::Build);
    assert_eq!(starts(&build).first(), Some(&"util"));
}

/// Contract (the slots of a new worktree): on a toolchain that remaps the working directory of a
/// compile, a new slot of one worktree starts from the newest slot of its unit in another, and rustc reuses that state.
/// The program of each worktree still holds the constants of its own sources and its own `CARGO_MANIFEST_DIR`. Catches
/// a seed that gives a worktree a value of another worktree. Oracle: the two fixtures, by hand.
#[test]
fn a_slot_from_another_worktree_gives_the_program_of_its_own_sources() {
    let scratch = Scratch::new();
    let main = |word: &str| {
        format!(
            "const WORD: &str = \"{word}\";\n\nfn main() {{\n    let dir = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\"));\n    \
             println!(\"{{WORD}} {{}}\", dir.file_name().unwrap().to_str().unwrap());\n}}\n"
        )
    };
    let printed = |name: &str| {
        let main = main(name);
        let root = scratch.write(
            name,
            &[("subrosa.toml", "[package]\nname = \"tell\"\n"), ("src/main.rs", &main)],
        );
        let (build, _) = scratch.run(&root, Mode::Build);
        assert!(build.outcome.is_ok(), "{:?}", build.stale);
        let program = root
            .join("target/debug")
            .join(format!("tell{}", std::env::consts::EXE_SUFFIX));
        String::from_utf8(Command::new(program).output().unwrap().stdout).unwrap()
    };
    assert_eq!(
        (printed("one"), printed("two")),
        ("one one\n".to_owned(), "two two\n".to_owned())
    );
}

/// Equal generated trees share a directory across worktrees and revisions. A script keeps its directory when
/// a value names it twice, because only the first occurrence follows the directory. A discarded directory
/// would leave a stale path in the program. Each path from `OUT_DIR` and `PAIR` must contain the original `made.rs`.
#[test]
fn the_runs_of_a_build_script_with_equal_trees_give_one_directory() {
    let scratch = Scratch::new();
    let script = |pair: &str| {
        format!(
            "fn main() {{\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
             std::fs::write(format!(\"{{out}}/made.rs\"), \"const MADE: u32 = 7;\\n\").unwrap();\n    \
             println!(\"cargo::rustc-env=PAIR={pair}\");\n}}\n"
        )
    };
    let printed = |name: &str, pair: &str| {
        let (script, main) = (
            script(pair),
            format!(
                "include!(concat!(env!(\"OUT_DIR\"), \"/made.rs\"));\n\nfn main() {{\n    \
                 println!(\"{name} {{MADE}}|{{}}|{{}}\", env!(\"OUT_DIR\"), env!(\"PAIR\"));\n}}\n"
            ),
        );
        let files = [
            ("subrosa.toml", "[package]\nname = \"made\"\n"),
            ("build.rs", script.as_str()),
            ("src/main.rs", main.as_str()),
        ];
        let root = scratch.write(name, &files);
        let (build, _) = scratch.run(&root, Mode::Build);
        assert!(build.outcome.is_ok(), "{:?}", build.stale);
        let program = root
            .join("target/debug")
            .join(format!("made{}", std::env::consts::EXE_SUFFIX));
        let printed = String::from_utf8(Command::new(program).output().unwrap().stdout).unwrap();
        let parts: Vec<String> = printed.trim_end().split('|').map(str::to_owned).collect();
        assert_eq!(parts[0], format!("{name} 7"));
        for dir in &parts[1..] {
            assert!(Path::new(dir).join("made.rs").is_file(), "{printed}");
        }
        parts[1].clone()
    };
    assert_eq!(printed("one", "{out}"), printed("two", "{out}"));
    printed("three", "{out}|{out}");
}

/// A generated `file!()` identifies the source that rustc read. Equal file trees can occupy different directories
/// when a build script reports its directory. Reusing the earlier compile would give the new executable the old name.
/// Each retained executable must also read the data of its own generation.
#[test]
fn generated_source_names_follow_the_selected_output_directory() {
    let mut scratch = Scratch::new();
    let script = r#"fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let input = std::fs::read_to_string("input").unwrap();
    let value = input.split_once('/').unwrap().0;
    std::fs::write(format!("{out}/data"), value).unwrap();
    std::fs::write(format!("{out}/made.rs"), "const SOURCE: &str = file!();").unwrap();
    println!("cargo::rerun-if-changed=input");
    println!("cargo::warning=generated in {out}");
}
"#;
    let main = r#"include!(concat!(env!("OUT_DIR"), "/made.rs"));
fn main() {
    let value = std::fs::read_to_string(concat!(env!("OUT_DIR"), "/data")).unwrap();
    println!("{SOURCE}|{value}");
}
"#;
    let root = scratch.write(
        "generated",
        &[
            ("subrosa.toml", "[package]\nname = \"app\"\n"),
            ("build.rs", script),
            ("src/main.rs", main),
            ("input", "one/a"),
        ],
    );
    let store = scratch.store();
    let names = |outcome: &Outcome| {
        let run = outcome.done().find(|done| done.run).unwrap();
        let output = store.path(&run.dir);
        let mut crates = fs::read_dir(output.join("debug/build")).unwrap();
        let made = crates.next().unwrap().unwrap().path().join("out/made.rs");
        assert!(crates.next().is_none());
        assert_eq!(fs::read_to_string(&made).unwrap(), "const SOURCE: &str = file!();");
        let version = made.strip_prefix(store.path("out")).unwrap();
        let canonical = made.strip_prefix(output).unwrap();
        (
            Path::new("sr-generated").join(version),
            Path::new("target").join(canonical),
        )
    };
    let output = |outcome: &Outcome| {
        let bytes = printed(&store, outcome);
        String::from_utf8(bytes).unwrap().trim_end().replace('\\', "/")
    };
    let expected = |name: &Path, value: &str| format!("{}|{value}", crate::sys::fs::slashed(name));
    let policy = "SUBROSA_GENERATED_PATHS".to_owned();
    let (one, _) = scratch.build(&root);
    let original = expected(&names(&one).0, "one");
    assert_eq!(output(&one), original);
    fs::write(root.join("input"), "two/b").unwrap();
    let (two, _) = scratch.build(&root);
    let second = expected(&names(&two).0, "two");
    assert_eq!(output(&two), second);
    fs::write(root.join("input"), "two/c").unwrap();
    let (three, _) = scratch.build(&root);
    let third = expected(&names(&three).0, "two");
    assert_ne!(second, third);
    assert_eq!(output(&three), third);
    assert_eq!(output(&one), original);
    fs::write(root.join("input"), "one/a").unwrap();
    let (reverted, processes) = scratch.build(&root);
    assert_eq!(output(&reverted), original);
    assert!(processes.is_empty(), "{processes:?}");
    scratch.env.vars.insert(policy.clone(), "canonical".to_owned());
    let (canonical, _) = scratch.build(&root);
    assert_eq!(output(&canonical), expected(&names(&canonical).1, "one"));
    assert_eq!(output(&two), second);

    scratch.env.vars.insert(policy, "versioned".to_owned());
    scratch.request.once = true;
    let (ci, _) = scratch.build(&root);
    assert_eq!(output(&ci), expected(&names(&ci).1, "one"));
    scratch.request.once = false;
    let manifest = root.join("subrosa.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        format!("{original}\n[profile.dev]\nrustflags = [\"--remap-path-prefix\", \"example=src\"]\n"),
    )
    .unwrap();
    let (explicit, _) = scratch.build(&root);
    assert_eq!(output(&explicit), expected(&names(&explicit).1, "one"));
}

/// Contract: a build captures the state of its inputs at its start. Another writer edits two crates while
/// the build runs: `util` after its compile read it, and `app` before its compile reads it. No compile sees its file
/// change while it runs, so no action drifts (SR5012), but the two compiles hold two states of the sources. The build
/// fails with SR5032, which names the file of `util`, and places no final file. The next build prints what a clean
/// build of the new sources prints. A change after the last read mixes nothing: the build places the files of the state
/// of its start, and the next build takes the change. The lock is an input too. In the first build of a second
/// workspace, another writer writes `subrosa.lock` after the plan read it, and `app` before its compile reads it. That build
/// is one of `sr test`. It fails with SR5032 for `subrosa.lock`, runs no test, and places no final file. subrosa reads no byte of
/// a lock to check it, so a write of the same bytes is a change. Catches a mixed program that a build places as a
/// success, a false SR5032 for a change after each read, a state that hides such a change, a check that skips the lock,
/// and a `sr test` that runs the tests of a mixed build. Oracle: literal programs. The old sources print `hi!`, the new
/// ones `hello again`, and a mix `hi again`. With one token, `mid` starts after `util` publishes, and `app` starts
/// after the gate releases `mid`. A first build reads the file of `app` only after its compile, which waits for the
/// gate. A build takes its start from the clock of file changes, which runs up to one tick behind: the coarse clock on
/// Linux, and 15.625 ms on Windows. Each build starts a tick after the gate writes its settings.
/// Each read of an edit waits for a later tick.
#[test]
fn a_build_that_reads_two_states_of_its_sources_places_nothing() {
    let mut scratch = Scratch::new();
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"util\", \"mid\", \"app\"]\n"),
        ("util/subrosa.toml", "[package]\nname = \"util\"\n"),
        ("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hi\"\n}\n"),
        ("mid/subrosa.toml", "[package]\nname = \"mid\"\n\n[deps]\nutil = true\n"),
        ("mid/src/lib.rs", "pub use util::greet;\n"),
        ("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nmid = true\n"),
        (
            "app/src/main.rs",
            "fn main() {\n    println!(\"{}!\", mid::greet());\n}\n",
        ),
    ];
    let root = scratch.write("torn", &files);
    let mut relocked = files;
    relocked[2].1 = "pub fn greet() -> &'static str {\n    \"yo\"\n}\n";
    let other = scratch.write("relock", &relocked);
    let gate = scratch.gate("mid", false, None);
    let mut scratch = Arc::new(scratch);
    scratch.plan(&root);
    let (set, counts) = scratch.set();
    let request = scratch.request(&other, &set, &counts);
    rt::Runtime::new()
        .unwrap()
        .run(async |runtime| query::lock(runtime, &request).await)
        .result
        .unwrap();
    scratch.plan(&other);
    let program = |root: &Path| {
        root.join("target/debug")
            .join(format!("app{}", std::env::consts::EXE_SUFFIX))
    };
    let app = program(&root);
    let printed = || Command::new(&app).output().unwrap().stdout;
    let write = {
        let root = root.clone();
        move |path: &str, text: &str| fs::write(root.join(path), text).unwrap()
    };
    let (util, main) = ("util/src/lib.rs", "app/src/main.rs");
    let tick = || std::thread::sleep(std::time::Duration::from_millis(32));
    let edit = {
        let write = write.clone();
        move || {
            write(util, "pub fn greet() -> &'static str {\n    \"hello\"\n}\n");
            write(main, "fn main() {\n    println!(\"{} again\", mid::greet());\n}\n");
            tick();
            drop(gate);
        }
    };
    let (torn, _) = gated(&scratch, root.clone(), edit, 1, false, &[("mid", Kind::Start)]);
    let stale = torn.stale.as_ref().map(|stale| (stale.code, stale.message.clone()));
    assert_eq!(
        stale,
        Some(("SR5032", format!("`{util}` changed while subrosa used it")))
    );
    assert!(
        torn.warnings.iter().all(|warning| warning.code != "SR5012"),
        "{:?}",
        torn.warnings
    );
    assert!(torn.placed.is_none() && !app.exists());
    let (next, _) = scratch.run(&root, Mode::Build);
    assert!(next.stale.is_none() && next.placed.is_some(), "{:?}", next.stale);
    assert_eq!(printed(), b"hello again\n");
    // The gate holds `app` after its compile, and `util` changes then.
    write(main, "fn main() {\n    println!(\"{} again!\", mid::greet());\n}\n");
    let gate = Arc::get_mut(&mut scratch).unwrap().gate("app", false, None);
    tick();
    let late = {
        let write = write.clone();
        move || {
            write(util, "pub fn greet() -> &'static str {\n    \"hey\"\n}\n");
            drop(gate);
        }
    };
    let (captured, _) = gated(&scratch, root.clone(), late, 1, false, &[("app", Kind::Start)]);
    assert!(
        captured.stale.is_none() && captured.placed.is_some(),
        "{:?}",
        captured.stale
    );
    assert_eq!(printed(), b"hello again!\n");
    scratch.run(&root, Mode::Build);
    assert_eq!(printed(), b"hey again!\n");
    // The gate holds `util` after the plan read the lock. The lock and `app` change then.
    let gate = Arc::get_mut(&mut scratch).unwrap().gate("util", false, None);
    tick();
    let (lock, file) = (other.join("subrosa.lock"), other.join(main));
    let relock = move || {
        fs::write(&lock, fs::read(&lock).unwrap()).unwrap();
        fs::write(&file, "fn main() {\n    println!(\"{}?\", mid::greet());\n}\n").unwrap();
        tick();
        drop(gate);
    };
    // This build is one of `sr test`, whose runs read the final files.
    Arc::get_mut(&mut scratch).unwrap().tests = true;
    let (relocked, _) = gated(&scratch, other.clone(), relock, 1, false, &[("util", Kind::Start)]);
    let stale = relocked.stale.as_ref().map(|stale| (stale.code, stale.message.clone()));
    assert_eq!(
        stale,
        Some(("SR5032", "`subrosa.lock` changed while subrosa used it".to_owned()))
    );
    assert!(relocked.placed.is_none() && !program(&other).exists());
    assert!(relocked.report.tests.is_some_and(|tests| tests.ran.is_empty()));
    Arc::get_mut(&mut scratch).unwrap().tests = false;
    scratch.run(&other, Mode::Build);
    assert_eq!(Command::new(program(&other)).output().unwrap().stdout, b"yo?\n");
}

/// Contract: a write of a command is its own in each spelling of its root. The request names the root
/// through a link, as Windows keeps an 8.3 name or a junction of a working directory. `sr package` reads the package
/// below the real path of the root. Its first run writes `subrosa.lock` into the root, so its read of the root is late. Its
/// archive makes `target/` in the root after that read. On Windows, a second run after the removal of `target/` reads
/// a root whose times come after its start, and it writes no lock. Catches a false SR5032 for the root: a write that
/// is its own only in the spelling that names it, and a `target/` of an archive that is not its own. Oracle: each run
/// packages `util` into `target/package/` below the real path of the root.
#[test]
fn a_package_keeps_its_own_writes_in_each_spelling_of_its_root() {
    let scratch = Scratch::new();
    let manifest = "[package]\nname = \"util\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"Marks.\"\n\
                    publish = [\"crates-io\"]\n";
    let root = scratch.write(
        "linked",
        &[("subrosa.toml", manifest), ("src/lib.rs", "pub const MARK: u8 = 1;\n")],
    );
    let link = scratch.dir.join("link");
    crate::sys::fs::relink(&root, &link, true).unwrap();
    let (set, counts) = scratch.set();
    let request = scratch.request(&link, &set, &counts);
    let archive = crate::sys::fs::real(&root)
        .unwrap()
        .join("target/package/util-0.1.0.crate");
    let packaged = Ok(vec![("util".to_owned(), Some(archive))]);
    let package = || {
        let wanted = crate::ops::package::Wanted::default();
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| crate::ops::package::package(runtime, &request, &wanted).await);
        let archives = (answer.result.map(|packages| packages.archives))
            .map_err(|errors| errors.iter().map(|error| error.message.clone()).collect::<Vec<_>>());
        archives.map(|archives| {
            (archives.into_iter())
                .map(|(archive, file)| (archive.name.clone(), file))
                .collect()
        })
    };
    assert_eq!(package(), packaged);
    // A Unix change time takes the time of each change of times, so only Windows can date the root after the start.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES};

        crate::sys::fs::remove_protected(&root.join("target")).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        let dir = (fs::File::options().access_mode(FILE_WRITE_ATTRIBUTES))
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&root);
        date(&dir.unwrap(), later);
        assert_eq!(package(), packaged);
    }
}

/// Contract: a write of a run into a directory above the root is its
/// own at its real path, also when the request names the root through a link, and the directory is a link too. The
/// build script lists `../shared` and writes a file into it, as git of Windows lists `.git` and writes its index there.
/// The write moves the time of the listing, so the run keeps no result (SR5012), and the build passes. Catches a false
/// SR5032 for `../shared`: a check of own writes that compares its path as text, which names the link and not its
/// target. Oracle: a change of a write of the build is no change of another writer. A message gives the absolute path
/// of a file that is not below the root.
#[test]
fn a_write_above_the_root_is_its_own_in_each_spelling_of_the_root() {
    let scratch = Scratch::new();
    let script = "fn main() {\n    std::fs::read_dir(\"../shared\").unwrap().for_each(drop);\n    \
                  std::fs::write(\"../shared/out.txt\", \"\").unwrap();\n}\n";
    let root = scratch.write(
        "repo/ws",
        &[
            ("subrosa.toml", "[package]\nname = \"above\"\n"),
            ("build.rs", script),
            ("src/lib.rs", ""),
        ],
    );
    // A `.git` makes `repo` the top of the checkout, so the trace names the directory `../shared`.
    for dir in ["repo/.git", "elsewhere"] {
        fs::create_dir(scratch.dir.join(dir)).unwrap();
    }
    crate::sys::fs::relink(&scratch.dir.join("elsewhere"), &scratch.dir.join("repo/shared"), true).unwrap();
    let link = scratch.dir.join("link");
    crate::sys::fs::relink(&root, &link, true).unwrap();
    scratch.plan(&link);
    let (build, _) = scratch.run(&link, Mode::Build);
    let changed: Vec<&str> = (build.warnings.iter())
        .filter(|warning| warning.code == "SR5012")
        .map(|warning| warning.message.as_str())
        .collect();
    let shared = crate::sys::fs::real(root.parent().unwrap()).unwrap().join("shared");
    let message = format!("`{}` changed while the build script of `above` ran", shared.display());
    assert_eq!(
        (changed, build.stale.as_ref().map(|stale| stale.message.as_str())),
        (vec![message.as_str()], None)
    );
}

/// Contract: a write of a run counts at its real path, and no other file takes
/// it. The request names the root through a link, and a directory `shared` stands beside the link, apart from the
/// `shared` above the real root. The build script writes `../shared/out.txt`, then reads the file of that name beside
/// the link, which another writer changes while the script runs. The build fails with SR5032 for that file. Catches a
/// write that counts at `link/../shared/out.txt` in lexical normal form, the file beside the link: then the change of
/// the other writer is a write of the run, and the build places files that can hold either state. Oracle: a
/// change of another writer to a source that the build read fails the build. The file is a source, because it is in the
/// checkout. In a second layout with no link, it is in a path package outside the checkout.
#[test]
fn a_change_beside_the_link_of_the_root_is_no_write_of_the_run() {
    for (git, deps) in [
        (".git", ""),
        ("repo/.git", "\n[deps]\nshared = { path = \"../../shared\" }\n"),
    ] {
        let scratch = Scratch::new();
        let (beside, read) = (scratch.dir.join("shared/out.txt"), scratch.dir.join("read"));
        // The script reads the file beside the link, then tells the test so, and waits up to 30 s for the other writer.
        let script = format!(
            "fn main() {{\n    std::fs::write(\"../shared/out.txt\", \"\").unwrap();\n    let beside = {beside:?};\n    \
             let first = std::fs::read(beside).unwrap();\n    std::fs::write({read:?}, \"\").unwrap();\n    \
             let start = std::time::Instant::now();\n    \
             while std::fs::read(beside).unwrap() == first && start.elapsed().as_secs() < 30 {{\n        \
             std::thread::sleep(std::time::Duration::from_millis(10));\n    }}\n}}\n"
        );
        let shared = "[package]\nname = \"shared\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
        let mut root = scratch.write(
            "repo/ws",
            &[
                ("subrosa.toml", &format!("[package]\nname = \"beside\"\n{deps}")),
                ("build.rs", &script),
                ("src/lib.rs", ""),
                ("../../shared/Cargo.toml", shared),
                ("../../shared/src/lib.rs", ""),
                ("../../shared/out.txt", "before"),
            ],
        );
        for dir in [git, "repo/shared"] {
            fs::create_dir(scratch.dir.join(dir)).unwrap();
        }
        if deps.is_empty() {
            let link = scratch.dir.join("link");
            crate::sys::fs::relink(&root, &link, true).unwrap();
            root = link;
        }
        scratch.plan(&root);
        let writer = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while !read.exists() && start.elapsed().as_secs() < 60 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            fs::write(&beside, "after").unwrap();
        });
        let (build, _) = scratch.run(&root, Mode::Build);
        writer.join().unwrap();
        // The trace names the file from the root, as the script names it, or at its real path.
        let named = (build.stale.as_ref()).and_then(|stale| {
            let (path, _) = stale.message.strip_prefix('`')?.split_once('`')?;
            Some((stale.code, Path::new(path).ends_with("shared/out.txt")))
        });
        assert_eq!(named, Some(("SR5032", true)), "{git}: {:?}", build.stale);
    }
}

/// Contract: a change outside the project ends no build. A script looks at a directory beside the project until it sees
/// a change. Another program changes that directory until the build ends, as a shell changes the home directory and
/// `xcrun` its cache. The build passes, SR5012 names the change, and the run of the script keeps no result. Catches
/// SR5032 for a new name in a directory, for new bytes of a file, and for two sizes of one file, while the script runs
/// and also after it (2026-12-26). Oracle: Cargo, whose build passes.
#[test]
fn a_change_outside_the_project_ends_no_build() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let scratch = Scratch::new();
    for (at, look) in [
        "std::fs::read_dir(DIR).unwrap().count()",
        "std::fs::read(FILE).unwrap()",
        "std::fs::metadata(FILE).unwrap().len()",
    ]
    .into_iter()
    .enumerate()
    {
        let beside = scratch.dir.join(format!("beside-{at}"));
        let cache = beside.join("cache");
        fs::create_dir(&beside).unwrap();
        fs::write(&cache, "").unwrap();
        let script = format!(
            "const DIR: &str = {beside:?};\nconst FILE: &str = {cache:?};\n\nfn main() {{\n    \
             println!(\"cargo::metadata=dir={{DIR}}{{FILE}}\");\n    \
             let (first, start) = ({look}, std::time::Instant::now());\n    \
             while {look} == first && start.elapsed().as_secs() < 30 {{\n        \
             std::thread::sleep(std::time::Duration::from_millis(5));\n    }}\n}}\n"
        );
        let files = [
            ("subrosa.toml", "[package]\nname = \"looks\"\n"),
            ("build.rs", script.as_str()),
            ("src/lib.rs", ""),
        ];
        let root = scratch.write(&format!("looks-{at}"), &files);
        scratch.plan(&root);
        let ended = AtomicBool::new(false);
        let (build, _) = std::thread::scope(|scope| {
            scope.spawn(|| {
                for name in (0..30_000).take_while(|_| !ended.load(Ordering::Relaxed)) {
                    fs::write(beside.join(name.to_string()), "").unwrap();
                    fs::write(&cache, name.to_string()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            });
            let ran = scratch.run(&root, Mode::Build);
            ended.store(true, Ordering::Relaxed);
            ran
        });
        let codes: Vec<&str> = build.warnings.iter().map(|warning| warning.code).collect();
        let stale = build.stale.as_ref().map(|stale| &stale.message);
        assert_eq!((codes, stale), (vec!["SR5012"], None), "{look}");
        let (store, outcome) = (scratch.store(), build.outcome.unwrap());
        let kept: Vec<bool> = (outcome.done().filter(|done| done.run))
            .map(|done| store.result(&store::key(&done.invocation, &done.observed)).is_some())
            .collect();
        assert_eq!(kept, [false], "{look}");
    }
}

/// Contract: a file or a directory that another writer changes after the start of a run, and before the run reads or
/// lists it, is a correct input: the run saw it after the change. A directory that the run only opened gave it no entry.
/// The build script opens the directory `opened`, tells the test that it runs, then waits for a lock that the test holds.
/// The test writes the file, adds an entry to both directories, and releases the lock. The script then reads the file
/// and lists the directory `listed`. The build passes with no SR5012 and no SR5032, the script saw the new bytes and the
/// new entry, and the next build runs nothing. The script declares the file by its absolute path, and its trace names
/// the file from the root. Catches a check that finds the open under one of the two names only.
/// Catches a check that compares the change time of each read file with the start of the run. It fails a build for a
/// file that changed before its read, as MSBuild loads a native image that NGen just wrote. It fails one of two nested
/// Cargos that unpack one package, and each nested Cargo on macOS, which opens its registry to mark it. Oracle: the
/// order that the lock gives: the write comes before the read and the listing.
#[test]
fn a_file_that_changes_before_its_run_opens_it_is_a_correct_input() {
    let scratch = Scratch::new();
    let [lock, started, copy] = ["lock", "started", "copy"].map(|name| scratch.dir.join(name));
    // Windows opens a directory only with a flag that std does not set.
    let script = format!(
        "fn main() {{\n    let _opened = cfg!(unix).then(|| std::fs::File::open(\"opened\").unwrap());\n    \
         println!(\"cargo::rerun-if-changed={{}}/input.txt\", std::env::var(\"CARGO_MANIFEST_DIR\").unwrap());\n    \
         std::fs::write({started:?}, \"\").unwrap();\n    \
         std::fs::File::open({lock:?}).unwrap().lock_shared().unwrap();\n    \
         let input = std::fs::read_to_string(\"input.txt\").unwrap();\n    \
         let listed = std::fs::read_dir(\"listed\").unwrap().count();\n    \
         std::fs::write({copy:?}, format!(\"{{input}} {{listed}}\")).unwrap();\n}}\n"
    );
    let root = scratch.write(
        "held",
        &[
            ("subrosa.toml", "[package]\nname = \"held\"\n"),
            ("build.rs", &script),
            ("src/lib.rs", ""),
            ("input.txt", "before"),
            ("listed/one", ""),
            ("opened/one", ""),
        ],
    );
    let held = fs::File::create(&lock).unwrap();
    held.lock().unwrap();
    scratch.plan(&root);
    let writer = std::thread::spawn({
        let root = root.clone();
        move || {
            let start = std::time::Instant::now();
            while !started.exists() && start.elapsed().as_secs() < 60 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            for (name, text) in [("input.txt", "after"), ("listed/two", ""), ("opened/two", "")] {
                fs::write(root.join(name), text).unwrap();
            }
            // The open of the script comes in a later tick of the clock of file changes than the write.
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(held);
        }
    });
    let (cold, _) = scratch.run(&root, Mode::Build);
    writer.join().unwrap();
    let drift: Vec<&str> = (cold.warnings.iter())
        .filter(|warning| warning.code == "SR5012")
        .map(|warning| warning.message.as_str())
        .collect();
    assert_eq!(
        (drift, cold.stale.as_ref().map(|stale| stale.message.as_str())),
        (vec![], None)
    );
    assert_eq!(fs::read_to_string(&copy).unwrap(), "after 2");
    let (_, warm) = scratch.build(&root);
    assert_eq!(warm, Vec::<String>::new());
}

/// Contract: an image that another writer changes after the start of a run, and before the run loads it, is a correct
/// input, as a file that the run opens to read is. The build script tells the test that it runs, then waits for a lock
/// that the test holds. The test writes a copy of `version.dll` outside the workspace and releases the lock. The script
/// then loads the copy with `LoadLibraryW`. The build passes with no SR5012 and no SR5032. Catches a load with no
/// identity of its file: the loader opens an image with no right to read its attributes, so the check compares the
/// change time with the start of the run. MSBuild failed so while NGen wrote its native images (2026-12-05). Oracle:
/// the order that the lock gives: the write comes before the load.
#[cfg(windows)]
#[test]
fn an_image_that_changes_before_its_run_loads_it_is_a_correct_input() {
    let scratch = Scratch::new();
    let [lock, started, image] = ["lock", "started", "image.dll"].map(|name| scratch.dir.join(name));
    let script = format!(
        "#[link(name = \"kernel32\")]\nunsafe extern \"system\" {{\n    \
         fn LoadLibraryW(path: *const u16) -> *mut core::ffi::c_void;\n}}\n\n\
         fn main() {{\n    std::fs::write({started:?}, \"\").unwrap();\n    \
         std::fs::File::open({lock:?}).unwrap().lock_shared().unwrap();\n    \
         let path: Vec<u16> = {image:?}.encode_utf16().chain([0]).collect();\n    \
         assert!(!unsafe {{ LoadLibraryW(path.as_ptr()) }}.is_null());\n}}\n"
    );
    let root = scratch.write(
        "image",
        &[
            ("subrosa.toml", "[package]\nname = \"image\"\n"),
            ("build.rs", &script),
            ("src/lib.rs", ""),
        ],
    );
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32\\version.dll");
    let bytes = fs::read(&system).unwrap();
    fs::write(&image, &bytes).unwrap();
    let held = fs::File::create(&lock).unwrap();
    held.lock().unwrap();
    scratch.plan(&root);
    let writer = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        while !started.exists() && start.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        fs::write(&image, &bytes).unwrap();
        // The load of the script comes in a later tick of the clock of file changes than the write.
        std::thread::sleep(std::time::Duration::from_millis(50));
        drop(held);
    });
    let (cold, _) = scratch.run(&root, Mode::Build);
    writer.join().unwrap();
    let drift: Vec<&str> = (cold.warnings.iter())
        .filter(|warning| warning.code == "SR5012")
        .map(|warning| warning.message.as_str())
        .collect();
    assert_eq!(
        (drift, cold.stale.as_ref().map(|stale| stale.message.as_str())),
        (vec![], None)
    );
}

/// Contract: on Windows, a build script that starts PowerShell gets the precompiled images of .NET, as under Cargo.
/// NGen replaces an image at any time, so no image is an input, and the assembly of each image is one. Catches a switch
/// that turns the images off, so that each start of PowerShell or MSBuild takes ten times as long. Also catches an
/// image in the observed set, which stops a build while NGen runs, and a missing assembly, whose update then keeps an
/// old result. Oracle: the modules that Windows lists for the process, and the assembly cache of the .NET Framework.
#[cfg(windows)]
#[test]
fn a_script_loads_the_images_of_dotnet_and_observes_their_assemblies() {
    let scratch = Scratch::new();
    let script = r#"fn main() {
    let modules = "[Diagnostics.Process]::GetCurrentProcess().Modules.ModuleName -like 'mscorlib*'";
    let output = std::process::Command::new("powershell").args(["-NoProfile", "-Command", modules]).output().unwrap();
    println!("cargo::rustc-env=MODULES={}", String::from_utf8(output.stdout).unwrap().trim());
}
"#;
    let root = scratch.write(
        "images",
        &[
            ("subrosa.toml", "[package]\nname = \"images\"\n"),
            ("build.rs", script),
            ("src/lib.rs", ""),
        ],
    );
    scratch.plan(&root);
    let (built, _) = scratch.build(&root);
    assert_eq!(script_value(&built), "mscorlib.ni.dll");
    let run = built.done().find(|done| done.run).unwrap();
    let observed = record(&scratch.store(), run).observed;
    let paths: Vec<_> = (observed.paths.iter())
        .map(|(path, ..)| path.to_string_lossy().to_lowercase())
        .collect();
    let images = paths
        .iter()
        .filter(|path| path.contains(r"\assembly\nativeimages_"))
        .count();
    let assembly = |path: &String| path.contains(r"\assembly\gac_64\mscorlib\") && path.ends_with(r"\mscorlib.dll");
    assert_eq!((images, paths.iter().any(assembly)), (0, true), "{paths:#?}");
}

/// Contract: metadata consumers need only `.rmeta`. When a producer emits equal
/// metadata, its consumer reuses its earlier result. That result still waits
/// for the producer to publish, because the binary that links it reads the library of the producer. Catches consumers
/// rerunning for equal metadata and hits completing before their producers. Early completion can start a binary
/// against an incomplete library. Oracle: without its result record, `heavy` runs again on the same inputs, so rustc
/// writes the same metadata. A file lock holds it open until its metadata consumer waits. Changed library bytes must
/// still relink the binary.
#[test]
fn a_consumer_of_equal_metadata_reuses_its_result_and_waits_for_its_producer() {
    let mut scratch = Scratch::new();
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"heavy\", \"a\", \"app\"]\n"),
        ("heavy/subrosa.toml", "[package]\nname = \"heavy\"\n"),
        ("heavy/src/lib.rs", "pub fn heavy(x: u64) -> u64 { x }\n"),
        ("a/subrosa.toml", "[package]\nname = \"a\"\n\n[deps]\nheavy = true\n"),
        ("a/src/lib.rs", "pub fn a(x: u64) -> u64 {\n    heavy::heavy(x)\n}\n"),
        ("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\na = true\n"),
        ("app/src/main.rs", "fn main() {\n    println!(\"{}\", a::a(1));\n}\n"),
    ];
    let root = scratch.write("cutoff", &files);
    let gate = scratch.gate("heavy", false, None);
    gate.unlock().unwrap();
    scratch.plan(&root);
    let (cold, _) = scratch.run(&root, Mode::Build);
    let first = cold.outcome.as_ref().unwrap();
    gate.lock().unwrap();
    scratch.feed = Some(Arc::default());
    let scratch = Arc::new(scratch);
    let action = (0..3)
        .find(|&action| {
            first.actions[action]
                .as_ref()
                .unwrap()
                .artifacts
                .iter()
                .any(|(name, _)| name.starts_with("libheavy"))
        })
        .unwrap();
    let done = first.actions[action].as_ref().unwrap();
    let key = store::key(&done.invocation, &done.observed).hex();
    fs::remove_file(scratch.dir.join("store/results-v15").join(key.digits(32))).unwrap();
    scratch.plan(&root);
    let (again, spans) = gated(
        &scratch,
        root,
        move || drop(gate),
        2,
        false,
        &[("a", Kind::Wait(Wait::Producer))],
    );
    let outcome = again.outcome.as_ref().unwrap();
    assert_eq!(
        Scratch::artifact(first, action, ".rmeta"),
        Scratch::artifact(outcome, action, ".rmeta")
    );
    let relink = Scratch::artifact(first, action, ".rlib") != Scratch::artifact(outcome, action, ".rlib");
    let expected = &["heavy", "app"][..1 + usize::from(relink)];
    let reasons = reasons(&again);
    let ran: Vec<&str> = reasons.iter().map(|(name, _)| *name).collect();
    let lost: Vec<&str> = first.done().filter_map(|done| done.impure.as_deref()).collect();
    assert_eq!(
        (&ran[..], spans.len(), &lost[..]),
        (expected, expected.len(), &[][..]),
        "{reasons:?}, {:?}, {:?}",
        cold.report.warnings,
        again.report.warnings
    );
    assert_eq!(outcome.actions[1], first.actions[1]);
    assert_eq!(
        outcome.actions[2].as_ref().unwrap().invocation != first.actions[2].as_ref().unwrap().invocation,
        relink
    );
    let ended = end_of(&again, "heavy");
    let kinds: Vec<Kind> = events_of(&again, "a").into_iter().map(|(_, kind)| kind).collect();
    assert_eq!(
        kinds,
        [
            Kind::Wait(Wait::Lane),
            Kind::Wait(Wait::Producer),
            Kind::End(End::Reused, 0)
        ]
    );
    assert!(end_of(&again, "a") >= ended && end_of(&again, "app") >= ended);
}

/// Host macros load from the store, also through a re-export. Each consumer keys the dylib that it reads. A macro
/// input edit changes the program. A consumer keys the dylib without its helper's separate artifacts. A warm build
/// and another worktree reuse each result. A warm build writes nothing, also after the time of a directory that a
/// compile examined moved. Check mode also loads the complete macro. The process contract includes re-exported macros
/// in check mode, but excludes macros used only by a build script. Catches missing dylib digests or search paths,
/// metadata-only macros, excess rebuilds, and incorrect macro access. Also catches kind stamps that depend on
/// directory times. Oracle: the macro emits one literal, whose changed value must appear when the program runs.
#[test]
fn proc_macros_expand_from_the_store_and_track_their_inputs() {
    use crate::project::CrateKind;

    let helper = "pub fn source() -> &'static str { \"pub const ANSWER: u32 = 7;\" }\n";
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"helper\", \"mac\", \"facade\", \"app\", \"plain\"]\n",
        ),
        ("helper/subrosa.toml", "[package]\nname = \"helper\"\n"),
        ("helper/src/lib.rs", helper),
        (
            "mac/subrosa.toml",
            "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n\n[deps]\nhelper = true\n",
        ),
        (
            "mac/src/lib.rs",
            "extern crate proc_macro;\n#[proc_macro]\n\
             pub fn answer(_: proc_macro::TokenStream) -> proc_macro::TokenStream { helper::source().parse().unwrap() }\n",
        ),
        (
            "facade/subrosa.toml",
            "[package]\nname = \"facade\"\n\n[deps]\nmac = true\n",
        ),
        ("facade/src/lib.rs", "pub use mac::answer;\n"),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nfacade = true\n",
        ),
        (
            "app/src/main.rs",
            "facade::answer!();\nfn main() { println!(\"{ANSWER}\"); }\n",
        ),
        (
            "plain/subrosa.toml",
            "[package]\nname = \"plain\"\n\n[build-deps]\nmac = true\n",
        ),
        ("plain/src/lib.rs", "pub const PLAIN: u32 = 1;\n"),
        (
            "plain/build.rs",
            "mac::answer!();\nfn main() { assert_eq!(ANSWER, 7); }\n",
        ),
    ];
    let mut scratch = Scratch::new();
    let root = scratch.write("macros", &files);
    scratch.request.packages = vec!["app".to_owned(), "plain".to_owned()];
    let (set, counts) = scratch.set();
    let request = scratch.request(&root, &set, &counts);
    let planned = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| query::plan(runtime, &request, &scratch.request, Mode::Check).await)
        .result
        .unwrap();
    let names = planned.names.read();
    let mut contracts: Vec<_> = (0..planned.actions.len())
        .map(|index| {
            let (unit, run) = planned.actions.unit(index);
            let u = &planned.units.units[unit];
            let kind = if run { "run".to_owned() } else { format!("{:?}", u.kind) };
            let contract = planned.actions.contract(&planned.units, &names, index);
            (format!("{} {kind}", names.text(u.package)), contract.processes)
        })
        .collect();
    contracts.sort();
    assert_eq!(
        contracts,
        [
            ("app Bin".to_owned(), true),
            ("facade Lib".to_owned(), true),
            ("helper Lib".to_owned(), false),
            ("mac ProcMacro".to_owned(), true),
            ("plain Build".to_owned(), true),
            ("plain Lib".to_owned(), false),
            ("plain run".to_owned(), true),
        ]
    );
    let mac = planned
        .units
        .units
        .iter()
        .find(|u| u.kind == CrateKind::ProcMacro)
        .unwrap();
    assert_eq!(mac.role, plan::Role::Host);
    drop(names);

    scratch.request.packages = vec!["app".to_owned()];
    scratch.plan(&root);
    let (build, processes) = scratch.run(&root, Mode::Build);
    let rustc = format!("rustc{}", std::env::consts::EXE_SUFFIX);
    assert_eq!(processes, [rustc.as_str(); 4]);
    let action = |name| {
        (0..build.report.log.actions.len())
            .find(|&index| build.report.log.name(u32::try_from(index).unwrap()) == name)
            .unwrap()
    };
    let (mac, facade, app) = (action("mac"), action("facade"), action("app"));
    let cold = build.outcome.as_ref().unwrap();
    let store = scratch.store();
    let dylib = Scratch::artifact(cold, mac, std::env::consts::DLL_SUFFIX);
    assert_eq!(record(&store, cold.actions[facade].as_ref().unwrap()).consumed, [dylib]);
    assert_eq!(
        record(&store, cold.actions[app].as_ref().unwrap()).consumed,
        [
            dylib,
            Scratch::artifact(cold, facade, ".rmeta"),
            Scratch::artifact(cold, facade, ".rlib")
        ]
    );
    let run = |outcome: &Outcome| {
        let done = outcome.actions[app].as_ref().unwrap();
        let (name, _) = done
            .artifacts
            .iter()
            .find(|(name, _)| *name == format!("app{}", std::env::consts::EXE_SUFFIX))
            .unwrap();
        Command::new(store.path(&done.dir).join(name)).output().unwrap().stdout
    };
    assert_eq!(run(cold), b"7\n");
    // A compile examined the root, and the build then made `target/` in it. A time far from the root stamp exposes
    // stamps following directory timestamps. Such stamps make warm builds save state.
    crate::sys::fs::settle(&root).unwrap();
    let snapshot = scratch.snapshot();
    let (warm, processes) = scratch.build(&root);
    assert_eq!((processes.len(), &*warm), (0, &**cold));
    assert!(scratch.snapshot() == snapshot, "a warm macro build writes the store");
    let helper = helper.replace("= 7", "= 9");
    fs::write(root.join("helper/src/lib.rs"), &helper).unwrap();
    let (edited, _) = scratch.run(&root, Mode::Build);
    assert!(reasons(&edited).contains(&("app", events::Why::Output("mac".to_owned()))));
    let edited = edited.outcome.unwrap();
    assert_ne!(Scratch::artifact(&edited, mac, std::env::consts::DLL_SUFFIX), dylib);
    assert_eq!(run(&edited), b"9\n");
    let (checked, _) = scratch.run(&root, Mode::Check);
    let checked = checked.outcome.unwrap();
    assert_eq!(checked.actions[mac], edited.actions[mac]);
    assert_eq!(
        record(&store, checked.actions[app].as_ref().unwrap()).consumed,
        [
            Scratch::artifact(&checked, mac, std::env::consts::DLL_SUFFIX),
            Scratch::artifact(&checked, facade, ".rmeta"),
        ]
    );

    let copy = scratch.write("macros-copy", &files);
    scratch.plan(&copy);
    let (reused, processes) = scratch.build(&copy);
    assert_eq!((processes.len(), &*reused), (0, &**cold));
}

/// A workspace proc macro reads its caller's `.sqlx/query.json`, as `sqlx::query!` reads offline data. It uses
/// `std::fs`, so rustc dep-info does not name the file.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
const OFFLINE: &[(&str, &str)] = &[
    ("subrosa.toml", "[workspace]\nmembers = [\"query\", \"app\"]\n"),
    (
        "query/subrosa.toml",
        "[package]\nname = \"query\"\n\n[crates.query]\nkind = \"proc-macro\"\n",
    ),
    (
        "query/src/lib.rs",
        include_str!("../../tests/fixtures/tracer/offline.rs"),
    ),
    (
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nquery = true\n",
    ),
    ("app/src/lib.rs", "query::query!();\n"),
    ("app/.sqlx/query.json", "Int4"),
];

/// Contract (a file keys each field but its access time): each field of a native metadata reply
/// that a proc macro receives is an input of the compile that expands it. The macro emits the length of `app/data` and
/// reads none of its bytes, with both default and dynamic standard-library linkage. Catches a compile that keys only
/// the kind of a path, which reuses the compile and prints the old length. Oracle: the lengths of the two literal
/// strings.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn a_file_length_that_a_proc_macro_reads_is_an_input() {
    let mac = r#"extern crate proc_macro;
#[proc_macro]
pub fn length(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR").unwrap();
    let path = std::path::PathBuf::from(dir).join("data");
    std::fs::metadata(path).unwrap().len().to_string().parse().unwrap()
}
"#;
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"query\", \"app\"]\n"),
        (
            "query/subrosa.toml",
            "[package]\nname = \"query\"\n\n[crates.query]\nkind = \"proc-macro\"\n",
        ),
        ("query/src/lib.rs", mac),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nquery = true\n",
        ),
        ("app/src/main.rs", "fn main() { println!(\"{}\", query::length!()); }\n"),
        ("app/data", "abc"),
    ];
    let scratch = Scratch::new();
    let root = scratch.write("macro-length", &files);
    let manifest = fs::read_to_string(root.join("subrosa.toml")).unwrap();
    let store = scratch.store();
    for flags in ["", "\n[profile.dev.host]\nrustflags = [\"-C\", \"prefer-dynamic\"]\n"] {
        fs::write(root.join("subrosa.toml"), format!("{manifest}{flags}")).unwrap();
        fs::write(root.join("app/data"), "abc").unwrap();
        scratch.plan(&root);
        let output = || printed(&store, &scratch.build(&root).0);
        assert_eq!(output(), b"3\n", "{flags}");
        fs::write(root.join("app/data"), "abcdefg").unwrap();
        assert_eq!(output(), b"7\n", "{flags}");
    }
}

/// Contract (a file keys each field but its access time): a metadata reply that a dependency of a
/// proc macro receives through a handle is an input of the expanding compile. The macro reads the bytes too.
/// rustc names the file by its absolute path in dep-info. Catches a lost metadata reply that refuses an unchanged file,
/// or reuses the old time after only the modification time changes. Oracle: the times that the test sets.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn a_proc_macro_can_read_content_and_metadata_of_the_same_file() {
    let clock = r"pub fn modified(path: &std::path::Path) -> u64 {
    let time = std::fs::File::open(path).unwrap().metadata().unwrap().modified().unwrap();
    time.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}";
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"clock\", \"query\", \"app\"]\n",
        ),
        ("clock/subrosa.toml", "[package]\nname = \"clock\"\n"),
        ("clock/src/lib.rs", clock),
        (
            "query/subrosa.toml",
            "[package]\nname = \"query\"\n\n[crates.query]\nkind = \"proc-macro\"\n\n[deps]\nclock = true\n",
        ),
        (
            "query/src/lib.rs",
            include_str!("../../tests/fixtures/tracer/modified.rs"),
        ),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nquery = true\n",
        ),
        (
            "app/src/main.rs",
            r#"fn main() {
    let (text, time) = query::value!();
    assert_eq!(text.as_bytes(), include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/.sqlx/query.json")));
    println!("{} {}", text, time);
}
"#,
        ),
        ("app/.sqlx/query.json", "Int4"),
    ];
    let scratch = Scratch::new();
    let root = scratch.write("macro-timestamp", &files);
    scratch.plan(&root);
    let store = scratch.store();
    let path = root.join("app/.sqlx/query.json");
    for (seconds, expected) in [
        (1_000_000_000, "Int4 1000000000\n"),
        (1_000_000_100, "Int4 1000000100\n"),
    ] {
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
        assert_eq!(
            String::from_utf8(printed(&store, &scratch.build(&root).0)).unwrap(),
            expected
        );
    }
}

/// Contract: proc-macro reads through the C library are inputs to each expanding compile, and so is each field but the
/// access time of the metadata that the macro receives. `sqlx::query!` reads offline data this
/// way. A change of the file compiles the crate again. The change back compiles it again too, and gives the earlier
/// bytes: std reads the metadata of the file for the size of its buffer, so the new modification time is an input.
///
/// A second worktree takes the proc macro from the store. It compiles `app` itself, because the macro reads
/// `CARGO_MANIFEST_DIR`, a path of its worktree, by name, and the metadata of `app` is that of the bytes of its own file.
/// On Windows the DLL initializer reads the file before the loader returns. Catches compiles keyed only by rustc
/// dep-info, which omits proc-macro reads through `std::fs`. Such keys can reuse stale compiles (cargo-rail#20). Also
/// catches a compile that keeps a result after the metadata of a file that its macro read changed, which expands from
/// a stale length or time. Oracle: the macro writes the text of `app/.sqlx/query.json` into a constant of `app`, so
/// the metadata of `app` and its digest change with the file.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn a_file_that_a_proc_macro_reads_is_an_input() {
    let scratch = Scratch::new();
    let one = scratch.write("offline", OFFLINE);
    scratch.plan(&one);
    let (first, processes) = scratch.build(&one);
    assert_eq!(processes.len(), 2);
    let data = one.join("app/.sqlx/query.json");
    fs::write(&data, "Int8").unwrap();
    let (changed, processes) = scratch.build(&one);
    assert_eq!(processes.len(), 1);
    assert_eq!(changed.actions[0], first.actions[0]);
    assert_ne!(
        Scratch::artifact(&changed, 1, ".rmeta"),
        Scratch::artifact(&first, 1, ".rmeta")
    );
    fs::write(&data, "Int4").unwrap();
    let (back, processes) = scratch.build(&one);
    assert_eq!((processes.len(), &back.actions[0]), (1, &first.actions[0]));
    assert_eq!(
        Scratch::artifact(&back, 1, ".rmeta"),
        Scratch::artifact(&first, 1, ".rmeta")
    );
    let two = scratch.write("offline-two", OFFLINE);
    fs::write(two.join("app/.sqlx/query.json"), "Int8").unwrap();
    scratch.plan(&two);
    let (copy, processes) = scratch.build(&two);
    assert_eq!((processes.len(), &copy.actions[0]), (1, &first.actions[0]));
    assert_eq!(
        Scratch::artifact(&copy, 1, ".rmeta"),
        Scratch::artifact(&changed, 1, ".rmeta")
    );
}

/// Contract (subrosa carries the tracer): Linux host units of `rustix` build with `--cfg rustix_use_libc`.
/// Their calls then reach the C library and tracer. Its build script gets `CARGO_CFG_RUSTIX_USE_LIBC`, and each
/// dependency that the cfg enables comes with it. A unit of `rustix` for the target keeps the cfg of the request.
/// Catches a build script or a proc macro that reads through the raw system calls of rustix, which no trace sees.
/// Oracle: the fixture `rustix` exposes its cfg in a constant. The value comes from cfg-enabled dependency `sys` and
/// its build script's received variable.
#[cfg(target_os = "linux")]
#[test]
fn a_unit_of_rustix_on_the_host_calls_the_c_library() {
    let rustix = "#[cfg(rustix_use_libc)]\npub const LIBC: bool = sys::SYS;\n#[cfg(not(rustix_use_libc))]\n\
                  pub const LIBC: bool = false;\npub const SEEN: &str = env!(\"SEEN\");\n";
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"app\", \"rustix\", \"sys\"]\n",
        ),
        ("sys/subrosa.toml", "[package]\nname = \"sys\"\n"),
        ("sys/src/lib.rs", "pub const SYS: bool = true;\n"),
        (
            "rustix/subrosa.toml",
            "[package]\nname = \"rustix\"\n\n[cfg]\nrustix_use_libc = []\n\n[deps]\n\
             sys = { path = \"../sys\", when = \"cfg(rustix_use_libc)\" }\n",
        ),
        (
            "rustix/build.rs",
            "fn main() {\n    let seen = std::env::var(\"CARGO_CFG_RUSTIX_USE_LIBC\").is_ok();\n    \
             println!(\"cargo::rustc-env=SEEN={seen}\");\n}\n",
        ),
        ("rustix/src/lib.rs", rustix),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nrustix = true\n\n[build-deps]\nrustix = true\n",
        ),
        (
            "app/build.rs",
            "fn main() {\n    println!(\"cargo::rustc-env=HOST={}-{}\", rustix::LIBC, rustix::SEEN);\n}\n",
        ),
        (
            "app/src/main.rs",
            "fn main() {\n    println!(\"{} {}-{}\", env!(\"HOST\"), rustix::LIBC, rustix::SEEN);\n}\n",
        ),
    ];
    let scratch = Scratch::new();
    let root = scratch.write("rustix", &files);
    scratch.plan(&root);
    let (built, _) = scratch.build(&root);
    let store = scratch.store();
    let ran: Vec<String> = (built.done())
        .flat_map(|done| done.artifacts.iter().map(move |(name, _)| (done, name)))
        .filter(|(_, name)| name.as_str() == "app")
        .map(|(done, name)| Command::new(store.path(&done.dir).join(name)).output().unwrap().stdout)
        .map(|stdout| String::from_utf8(stdout).unwrap())
        .collect();
    assert_eq!(ran, ["true-true false-false\n"]);
}

/// Contract: the key of a compile holds its source files and the kind of each module's alternative path. rustc checks
/// `m/mod.rs` beside `m.rs`, and `n.rs` beside `n/mod.rs`. A compile that needs no trace, one without proc macros or
/// links, keys them from its dep-info, and nothing else. The trace of an outer run adds nothing: `sr test` traces each
/// build that a test starts, and that build must be the one of a user. Another compile, as that of a binary, takes them
/// from the lookups of rustc in its trace, and files of the host beside them, so only the entries of the package count.
/// A second file of a module compiles the crate again. Catches missing alternative module paths in untraced keys, and a
/// trace that drops the lookup of a path that rustc did not find. Those keys can retain results impossible in clean
/// builds. Catches also a build inside `sr test` that keys files of the host. Oracle: rustc reports E0761 when both
/// module files exist, per the Rust reference.
#[test]
fn a_compile_keys_the_other_file_of_each_module() {
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"plain\", \"app\"]\n"),
        ("plain/subrosa.toml", "[package]\nname = \"plain\"\n"),
        ("plain/src/lib.rs", "mod m;\npub mod n;\n\npub use m::M;\n"),
        ("plain/src/m.rs", "pub const M: u32 = 1;\n"),
        ("plain/src/n/mod.rs", "pub const N: u32 = 1;\n"),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nplain = true\n",
        ),
        (
            "app/src/main.rs",
            "mod k;\n\nfn main() {\n    println!(\"{} {}\", plain::M, k::K);\n}\n",
        ),
        ("app/src/k.rs", "pub const K: u32 = 1;\n"),
    ];
    let scratch = Scratch::new();
    let root = scratch.write("plain", &files);
    scratch.plan(&root);
    let (build, _) = scratch.run(&root, Mode::Build);
    assert_eq!([build.report.log.name(0), build.report.log.name(1)], ["plain", "app"]);
    let observed = |action: usize, package: &str| {
        let done = build.outcome.as_ref().unwrap().actions[action].as_ref().unwrap();
        let mut observed: Vec<(String, Look, bool)> = (record(&scratch.store(), done).observed.paths.iter())
            .map(|(path, look, digest)| (path.to_str().unwrap().to_owned(), *look, digest.is_some()))
            .filter(|(path, ..)| path.starts_with(package))
            .collect();
        observed.sort();
        observed
    };
    let file = |path: &str, look, exists| (path.to_owned(), look, exists);
    let expected = [
        file("plain/src/lib.rs", Look::Content, true),
        file("plain/src/m.rs", Look::Content, true),
        file("plain/src/m/mod.rs", Look::Kind, false),
        file("plain/src/n.rs", Look::Kind, false),
        file("plain/src/n/mod.rs", Look::Content, true),
    ];
    assert_eq!(observed(0, ""), expected);
    let expected = [
        file("app/src/k.rs", Look::Content, true),
        file("app/src/k/mod.rs", Look::Kind, false),
        file("app/src/main.rs", Look::Content, true),
    ];
    assert_eq!(observed(1, "app/src/"), expected);
    let shown = || {
        let (again, processes) = scratch.run(&root, Mode::Build);
        let shown: Vec<String> = (again.report.rendered.iter())
            .map(|given| crate::cli::render::compiler(&given.reported.rendered(), false))
            .map(|text| text.lines().next().unwrap_or_default().to_owned())
            .collect();
        (shown, processes.len())
    };
    fs::create_dir(root.join("plain/src/m")).unwrap();
    fs::write(root.join("plain/src/m/mod.rs"), "pub const M: u32 = 2;\n").unwrap();
    let (lines, processes) = shown();
    assert_eq!(processes, 1);
    assert!(lines.iter().any(|line| line.starts_with("error[E0761]")), "{lines:?}");
    // The library takes its first result again, and the second file of `k` compiles the binary alone.
    fs::remove_dir_all(root.join("plain/src/m")).unwrap();
    fs::create_dir(root.join("app/src/k")).unwrap();
    fs::write(root.join("app/src/k/mod.rs"), "pub const K: u32 = 2;\n").unwrap();
    let (lines, processes) = shown();
    assert_eq!(processes, 1);
    assert!(lines.iter().any(|line| line.starts_with("error[E0761]")), "{lines:?}");
}

/// Contract: search directories from run discoveries or `rustflags` require traced
/// compilation. rustc lists them and copies matching `#[link]` static libraries into its output library. Dep-info
/// names neither input. So the compile keys both, and a new static library compiles it again. Catches untraced
/// compiles with discovered or `rustflags` search directories. Dep-info and argument text alone omit changed objects.
/// The retained library then makes the binary print an old value. Oracle: the native function returns seven, nine,
/// then eleven. The binaries print those literal numbers.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn a_compile_that_searches_a_directory_runs_traced() {
    let scratch = Scratch::new();
    let native = scratch.dir.join("native");
    fs::create_dir(&native).unwrap();
    let name = if cfg!(windows) { "value.lib" } else { "libvalue.a" };
    let rustc = scratch.toolchain().rustc;
    let make = |value: u32| scratch.staticlib(&rustc, &native.join(name), value);
    let directory = native.display().to_string();
    let script = format!("fn main() {{\n    println!(\"cargo::rustc-link-search=native={{}}\", {directory:?});\n}}\n");
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"nat\", \"app\"]\n"),
        ("nat/subrosa.toml", "[package]\nname = \"nat\"\n"),
        ("nat/build.rs", script.as_str()),
        (
            "nat/src/lib.rs",
            "#[link(name = \"value\", kind = \"static\")]\nunsafe extern \"C\" {\n    fn value() -> u32;\n}\n\n\
             pub fn get() -> u32 {\n    unsafe { value() }\n}\n",
        ),
        ("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nnat = true\n"),
        ("app/src/main.rs", "fn main() {\n    println!(\"{}\", nat::get());\n}\n"),
    ];
    let root = scratch.write("searched", &files);
    make(7);
    scratch.plan(&root);
    let store = scratch.store();
    let action = |outcome: &Outcome, file: &str| {
        let found = (outcome.done()).find(|done| done.artifacts.iter().any(|(name, _)| name.starts_with(file)));
        found.unwrap().clone()
    };
    let (built, _) = scratch.run(&root, Mode::Build);
    let first = built.outcome.unwrap();
    assert_eq!(printed(&store, &first), b"7\n");
    let observed = &record(&store, &action(&first, "libnat")).observed.paths;
    let held = |look: Look, ends: &str| {
        let lowered = |path: &str| path.to_ascii_lowercase().replace('\\', "/");
        observed
            .iter()
            .any(|(path, kind, _)| *kind == look && lowered(path.to_str().unwrap()).ends_with(ends))
    };
    assert!(
        held(Look::Entries, "/native") && held(Look::Content, name),
        "{observed:?}"
    );
    make(9);
    assert_eq!(printed(&store, &scratch.build(&root).0), b"9\n");
    // `rustflags` names the directory, and the run discovers none.
    fs::write(root.join("nat/build.rs"), "fn main() {}\n").unwrap();
    let manifest = fs::read_to_string(root.join("subrosa.toml")).unwrap();
    let flags = format!(
        "\n[profile.dev]\nrustflags = [\"-L\", {:?}]\n",
        format!("native={directory}")
    );
    fs::write(root.join("subrosa.toml"), manifest + &flags).unwrap();
    age(&root);
    assert_eq!(printed(&store, &scratch.build(&root).0), b"9\n");
    make(11);
    assert_eq!(printed(&store, &scratch.build(&root).0), b"11\n");
}

/// Contract: two runs of one build script never overlap. Each runs in its package directory,
/// which it can write: a `cc` compile of MSVC writes its object there (the build script of `sqlite3-parser`). A run that
/// fails releases the run that waits behind it.
/// Catches two runs of one script at once: the second finds the mark of the first and fails. Also a failed run that
/// takes the run behind it out of the queue, so that it never runs.
/// Oracle: `[profile.dev.host]` sets `debug`, so the host unit of the library `twin` compiles on its own.
/// `twin` thus takes two contexts, one for the proc macro `mac` on the host and one for `app`, so its
/// script runs twice. Each run makes the file `running` in its package directory as a new file, holds it for 300 ms,
/// and removes it. A new file fails when the file exists.
#[test]
fn two_runs_of_one_build_script_never_overlap() {
    let script = "fn main() {\n    std::fs::File::create_new(\"running\").expect(\"no other run of this script runs\");\n    \
                  std::thread::sleep(std::time::Duration::from_millis(300));\n    \
                  std::fs::remove_file(\"running\").unwrap();\n}\n";
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"twin\", \"mac\", \"app\"]\n\n[profile.dev.host]\ndebug = \"none\"\n",
        ),
        ("twin/subrosa.toml", "[package]\nname = \"twin\"\n"),
        ("twin/build.rs", script),
        ("twin/src/lib.rs", "pub const TWIN: u32 = 2;\n"),
        (
            "mac/subrosa.toml",
            "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n\n[deps]\ntwin = true\n",
        ),
        (
            "mac/src/lib.rs",
            "extern crate proc_macro;\n#[proc_macro]\n\
             pub fn twin(_: proc_macro::TokenStream) -> proc_macro::TokenStream { twin::TWIN.to_string().parse().unwrap() }\n",
        ),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\ntwin = true\nmac = true\n",
        ),
        (
            "app/src/main.rs",
            "fn main() {\n    println!(\"{} {}\", mac::twin!(), twin::TWIN);\n}\n",
        ),
    ];
    let scratch = Scratch::new();
    let root = scratch.write("twins", &files);
    scratch.plan(&root);
    let (build, processes) = scratch.run(&root, Mode::Build);
    let runs = (processes.iter())
        .filter(|name| name.starts_with("build_script_build"))
        .count();
    assert_eq!(runs, 2, "{processes:?}");
    let outcome = build
        .outcome
        .unwrap_or_else(|errors| panic!("{errors:?}\n{:?}", build.report.rendered));
    assert_eq!(printed(&scratch.store(), &outcome), b"2 2\n");
    // The first run fails, and the run behind it still runs.
    let failing = "fn main() {\n    if std::fs::File::create_new(\"failed\").is_ok() {\n        std::process::exit(1);\n    }\n}\n";
    fs::write(root.join("twin/build.rs"), failing).unwrap();
    let (build, processes) = scratch.run(&root, Mode::Build);
    let runs = (processes.iter())
        .filter(|name| name.starts_with("build_script_build"))
        .count();
    let codes: Vec<&str> = build.outcome.unwrap_err().iter().map(|error| error.code).collect();
    assert_eq!((runs, codes), (2, vec!["SR5009"]), "{processes:?}");
}

/// Contract: a toolchain of a host that the tracer of `sr` does not serve fails each traced action, and gives SR5014
/// once, with both hosts in its note. Untraced actions still run. Catches a tracer that enters the processes of another
/// host, a report for each traced action, and traced actions that run with no tracer. Oracle: the planted compiler
/// names `riscv64gc-unknown-linux-gnu` as its host. The host of the tracer of each `sr` is that of the table of
/// `build.rs`, by hand. The links of `quick` and `late` are traced, and the library compile of `slow`, which `late`
/// links, is not.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn a_toolchain_of_another_host_fails_each_traced_action_once() {
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"quick\", \"slow\", \"late\"]\n",
        ),
        ("quick/subrosa.toml", "[package]\nname = \"quick\"\n"),
        ("quick/src/main.rs", "fn main() {}\n"),
        ("slow/subrosa.toml", "[package]\nname = \"slow\"\n"),
        ("slow/src/lib.rs", "pub fn zero() -> u64 {\n    0\n}\n"),
        (
            "late/subrosa.toml",
            "[package]\nname = \"late\"\n\n[deps]\nslow = true\n",
        ),
        (
            "late/src/main.rs",
            "fn main() {\n    println!(\"{}\", slow::zero());\n}\n",
        ),
    ];
    let served = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => "`aarch64-apple-darwin`",
        ("linux", "x86_64") => "`x86_64-unknown-linux-gnu` or `x86_64-unknown-linux-musl`",
        ("linux", _) => "`aarch64-unknown-linux-gnu` or `aarch64-unknown-linux-musl`",
        _ => "`x86_64-pc-windows-msvc`",
    };
    let mut scratch = Scratch::new();
    let root = scratch.write("untraceable", &files);
    scratch.planted("riscv64gc-unknown-linux-gnu");
    scratch.plan(&root);
    let (build, _) = scratch.run(&root, Mode::Build);
    for (name, end) in [("quick", End::Failed), ("slow", End::Ran), ("late", End::Failed)] {
        let kinds: Vec<Kind> = events_of(&build, name).into_iter().map(|(_, kind)| kind).collect();
        assert!(
            matches!(kinds.last(), Some(Kind::End(found, _)) if *found == end),
            "{name} {kinds:?}"
        );
    }
    let errors: Vec<(&str, Vec<String>)> = (build.outcome.unwrap_err().iter())
        .map(|error| (error.code, error.notes.clone()))
        .collect();
    let note = format!("the toolchain runs on `riscv64gc-unknown-linux-gnu`. This release supports {served}");
    assert_eq!(errors, [("SR5014", vec![note])]);
}

/// Contract: the Linux library of the tracer needs no glibc version above `GLIBC_2.17`, that of CentOS 7. So the glibc of
/// the host that builds `sr` sets no floor. The loader of a glibc that lacks a needed version stops each traced
/// program. Catches a link with the glibc of the host that builds `sr`, which no lane on a newer glibc sees: glibc 2.39
/// gives `GLIBC_2.34` (`dlclose`) and `GLIBC_2.33` (`fstat`). Also catches an import at a newer version. Oracle: the first
/// glibc of each architecture, by hand: 2.2.5 on x86_64 and 2.17 on AArch64. Each version that the library needs is a
/// name `GLIBC_<version>` in its bytes.
#[cfg(target_os = "linux")]
#[test]
fn the_linux_tracer_needs_no_glibc_above_2_17() {
    let library = super::trace::LIBRARY;
    let names: std::collections::BTreeSet<&str> = (0..library.len())
        .filter(|&at| library[at..].starts_with(b"GLIBC_"))
        .map(|at| std::str::from_utf8(library[at..].split(|&byte| byte == 0).next().unwrap()).unwrap())
        .collect();
    let newer: Vec<&str> = (names.iter().copied())
        .filter(|name| {
            let version = name.strip_prefix("GLIBC_").unwrap().split('.');
            let version: Vec<u32> = version.map(|part| part.parse().unwrap()).collect();
            version[..] > [2, 17][..]
        })
        .collect();
    let first = if cfg!(target_arch = "x86_64") {
        "GLIBC_2.2.5"
    } else {
        "GLIBC_2.17"
    };
    assert_eq!((names.contains(first), newer), (true, Vec::<&str>::new()), "{names:?}");
}

/// Contract: a compile reading a worktree-path variable through `env!` embeds that path in its
/// output. So another worktree compiles it again, with its own path. So does a compile that reads a variable that a
/// build script gave it with such a path, and that script runs again there: the script of a member gets the path of
/// its worktree. A crate that reads only a variable whose value is no path is reused there.
/// Catches variable checks using recorded values, which can reuse another worktree's embedded path. Also catches run
/// variables retaining their old worktree paths. Catches recompiling every crate that reads any variable. Oracle:
/// `here` embeds `CARGO_MANIFEST_DIR` in a constant. `given` embeds the same path through build-script
/// `cargo::rustc-env`. Each crate's metadata therefore names its worktree directory.
#[test]
fn a_compile_that_reads_a_path_of_its_worktree_compiles_again_in_another() {
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"here\", \"plain\", \"given\"]\n",
        ),
        ("here/subrosa.toml", "[package]\nname = \"here\"\n"),
        (
            "here/src/lib.rs",
            "pub const DIR: &str = env!(\"CARGO_MANIFEST_DIR\");\n",
        ),
        ("plain/subrosa.toml", "[package]\nname = \"plain\"\n"),
        ("plain/src/lib.rs", "pub const NAME: &str = env!(\"CARGO_PKG_NAME\");\n"),
        ("given/subrosa.toml", "[package]\nname = \"given\"\n"),
        (
            "given/build.rs",
            "fn main() {\n    println!(\"cargo::rustc-env=GIVEN={}\", std::env::var(\"CARGO_MANIFEST_DIR\").unwrap());\n}\n",
        ),
        ("given/src/lib.rs", "pub const DIR: &str = env!(\"GIVEN\");\n"),
    ];
    let scratch = Scratch::new();
    let one = scratch.write("path-one", &files);
    scratch.plan(&one);
    let (first, processes) = scratch.build(&one);
    assert_eq!(processes.len(), 5);
    let two = scratch.write("path-two", &files);
    scratch.plan(&two);
    let (copy, mut processes) = scratch.build(&two);
    processes.sort();
    let rustc = format!("rustc{}", std::env::consts::EXE_SUFFIX);
    let script = format!("build_script_build{}", std::env::consts::EXE_SUFFIX);
    assert_eq!(processes, [script, rustc.clone(), rustc]);
    let store = scratch.store();
    let metadata = |outcome: &Outcome, krate: &str| {
        let done = (outcome.done())
            .find(|done| {
                done.artifacts
                    .iter()
                    .any(|(name, _)| name.starts_with(&format!("lib{krate}")))
            })
            .unwrap();
        let (name, _) = done
            .artifacts
            .iter()
            .find(|(name, _)| name.ends_with(".rmeta"))
            .unwrap();
        (done.dir.clone(), fs::read(store.path(&done.dir).join(name)).unwrap())
    };
    assert_eq!(metadata(&copy, "plain"), metadata(&first, "plain"));
    let holds = |text: &[u8], name: &str| text.windows(name.len()).any(|window| window == name.as_bytes());
    for krate in ["here", "given"] {
        let (one_dir, one_text) = metadata(&first, krate);
        let (two_dir, two_text) = metadata(&copy, krate);
        assert_ne!(one_dir, two_dir, "{krate}");
        assert_eq!(
            (
                holds(&one_text, "path-one"),
                holds(&two_text, "path-two"),
                holds(&two_text, "path-one")
            ),
            (true, true, false),
            "{krate}"
        );
    }
}

/// Windows observes native functions found through GetProcAddress, also in a child with an empty environment. A thread
/// with a stack of 256 KiB starts that child, so the hook of a process start fits a small stack. The first thread of
/// each process initializes it, as in a start without subrosa. A file read, a kind
/// check, and a directory listing each change the build script's literal output. The read opens its file by the NT name
/// of its volume, as Git for Windows opens a path, before any other open. The listing follows another listing whose
/// closed handle Windows can give to it. A lookup of one exact name in a directory keys that path, not the entries of
/// the directory. A named restart must detect a new matching file, even when the first search used a different name.
/// A device with no path under it is no filesystem input: a DOS device, a disk, and a volume through
/// `GLOBALROOT`. A wait for a pipe that opens `\DosDevices\pipe\` is no filesystem input either, nor is the root of
/// pipes in each other form of the root of DOS names, with no regard to case, and a file through the NT name of its
/// volume in another case is that file. A lookup in a share that does not exist, through `\DosDevices\UNC\` or
/// `\??\UNC\`, is an input with its UNC name, and `UNC\x` below a directory is a name below that directory. A file
/// under `GLOBALROOT`, the mode of the run, is a file input. A socket or an outside write keeps a local result, which
/// its workspace reuses. A missing child footer prevents reuse, even when the child exits successfully. Read host
/// variables key the run, including beside declared variables. A changed value reruns it. Restoring the first value
/// reuses the first result. Catches missing dynamic hooks, lost child settings, metadata treated as content, and
/// incomplete records reused. Catches stack overflows during process starts and file writes. A rename runs on the 64 KiB stack of a claim worker.
/// It also catches reused handles hiding listings and name lookups treated as directory listings, which key directories leading to linker outputs. Catches
/// unkeyed host variables, including ones hidden by declarations. Catches unrecognized NT volume paths that prevent
/// warm reuse. Catches a device query taken as a gap, which kept each `link.exe` 14.51 result from reuse, and a file
/// under a device taken as a device or as a gap. Catches the wait for a pipe taken as a gap, which kept each MSBuild
/// with worker nodes from reuse (`libz-ng-sys` 1.1.31). Catches a lookup of the tracer that connects to a pipe after a
/// failed write, in place of the next client: a traced `sr` then lost its helper and failed after ten seconds. Catches a
/// prefix of that root or a volume name compared by its
/// bytes, which gave a gap, and a relative `UNC\x` taken for a share. Catches a process that another thread initializes,
/// in which `fork` of the MSYS runtime hangs (`git submodule` in the build script of git2-rs). Also catches a tracer that
/// refuses that runtime, whose import slots lie on 4 bytes, and a job that lets it start each child outside the tree. The
/// script then ran again in each build.
#[cfg(windows)]
#[test]
fn windows_children_keep_the_trace_and_each_effect() {
    use events::Why;
    let mut scratch = Scratch::new();
    let root = scratch.write(
        "native",
        &[
            ("subrosa.toml", "[workspace]\nmembers = [\"effects\"]\n"),
            ("effects/subrosa.toml", "[package]\nname = \"effects\"\n"),
            (
                "effects/build.rs",
                include_str!("../../tests/fixtures/tracer/windows.rs"),
            ),
            ("effects/src/lib.rs", "pub const VALUE: &str = env!(\"VALUE\");\n"),
            ("effects/unread.txt", "one"),
            ("mode", "pure"),
            ("данные.txt", "one"),
            ("kind", "file"),
            ("before/one.txt", "one"),
            ("exact/one.txt", "one"),
            ("restart/one.txt", "one"),
            ("listed/one.txt", "one"),
        ],
    );
    let value = |outcome: &Outcome| {
        let found = outcome.done().find(|done| done.run).unwrap().found.as_ref().unwrap();
        assert_eq!(found.env.len(), 1);
        assert_eq!(found.env[0].0, "VALUE");
        found.env[0].1.text.clone()
    };
    scratch.plan(&root);
    let (first, _) = scratch.build(&root);
    assert_eq!(value(&first), "one|false|[\"one.txt\"]");
    let run = first.done().find(|done| done.run).unwrap();
    flushed(&scratch.dir.join("store"));
    let mut unc: Vec<String> = (record(&scratch.store(), run).observed.paths.iter())
        .map(|(path, ..)| path.to_str().unwrap().to_owned())
        .filter(|path| path.contains("subrosa-absent") || path.contains("UNC"))
        .collect();
    unc.sort();
    // A name outside the root has the form of a drive name (`trace::normal`).
    let unc_names = [
        r"\\localhost\subrosa-absent\f",
        r"\\localhost\subrosa-absent\g",
        "effects/UNC/x",
    ];
    assert_eq!(unc, unc_names);
    let (warm, processes) = scratch.build(&root);
    assert_eq!((processes, &*warm), (vec![], &*first));
    fs::write(root.join("effects/unread.txt"), "two").unwrap();
    let (unread, processes) = scratch.build(&root);
    assert_eq!((processes, &*unread), (vec![], &*first));
    fs::write(root.join("exact/two.txt"), "two").unwrap();
    let (beside, processes) = scratch.build(&root);
    assert_eq!((processes, &*beside), (vec![], &*first));
    let added = root.join("restart/new.txt");
    fs::write(&added, "two").unwrap();
    let (changed, _) = scratch.build(&root);
    assert_eq!(value(&changed), "one|false|[\"one.txt\"]|new.txt");
    fs::remove_file(added).unwrap();
    let local = scratch.env.vars["LOCALAPPDATA"].clone();
    scratch
        .env
        .vars
        .insert("LOCALAPPDATA".to_owned(), format!("{local}-other"));
    let (_, processes) = scratch.build(&root);
    assert_eq!(processes, ["build_script_build.exe"]);
    scratch.env.vars.insert("LOCALAPPDATA".to_owned(), local);
    let (back, processes) = scratch.build(&root);
    assert_eq!((processes, &*back), (vec![], &*first));

    fs::write(root.join("данные.txt"), "two").unwrap();
    let (read, _) = scratch.build(&root);
    assert_eq!(value(&read), "two|false|[\"one.txt\"]");
    assert_ne!(
        Scratch::artifact(&read, 1, ".rmeta"),
        Scratch::artifact(&first, 1, ".rmeta")
    );
    fs::remove_file(root.join("kind")).unwrap();
    fs::create_dir(root.join("kind")).unwrap();
    let (kind, _) = scratch.build(&root);
    assert_eq!(value(&kind), "two|true|[\"one.txt\"]");
    fs::write(root.join("listed/two.txt"), "two").unwrap();
    let (listed, _) = scratch.build(&root);
    assert_eq!(value(&listed), "two|true|[\"one.txt\", \"two.txt\"]");

    for mode in ["socket", "write", "rename", "dns"] {
        fs::write(root.join("mode"), mode).unwrap();
        let (changed, _) = scratch.build(&root);
        assert_eq!(value(&changed), "two|true|[\"one.txt\", \"two.txt\"]");
        let (again, processes) = scratch.build(&root);
        assert_eq!((processes, &*again), (vec![], &*changed), "{mode}");
    }
    assert_eq!(fs::read_to_string(root.join("written")).unwrap(), "effect");
    fs::write(root.join("mode"), "gap").unwrap();
    let (changed, _) = scratch.build(&root);
    assert_eq!(value(&changed), "");
    let (again, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(processes, ["build_script_build.exe"], "{:?}", changed.actions);
    let reason = "`build_script_build.exe` ended before its record".to_owned();
    assert_eq!(reasons(&again), [("build-script-build", Why::Impure(reason))]);
    assert_eq!(value(&again.outcome.unwrap()), "");
}

/// Contract: a traced name is the name that Windows looked up. A build script examines `../sub \` beside the directory
/// `sub`, as cl.exe can examine an include directory. Windows finds no directory `sub `, and that exact name keys the
/// run: the build passes with no SR5012, and the next build reuses its result. A new directory `sub ` runs the script
/// again, and the removal of the scratch removes it. Catches a second read of the name by the Win32 rules, which remove
/// the space and find `sub`. Oracle: Windows, which reads a `\\?\` name as it is.
#[cfg(windows)]
#[test]
fn a_traced_name_is_the_exact_name_that_windows_looked_up() {
    let scratch = Scratch::new();
    let script = "fn main() {\n    let _ = std::fs::metadata(\"../sub \\\\\");\n}\n";
    let root = scratch.write(
        "space",
        &[
            ("subrosa.toml", "[package]\nname = \"space\"\n"),
            ("build.rs", script),
            ("src/lib.rs", ""),
        ],
    );
    fs::create_dir(scratch.dir.join("sub")).unwrap();
    scratch.plan(&root);
    let (cold, _) = scratch.run(&root, Mode::Build);
    let drift: Vec<&str> = (cold.warnings.iter())
        .filter(|warning| warning.code == "SR5012")
        .map(|warning| warning.message.as_str())
        .collect();
    assert_eq!(
        (drift, cold.stale.as_ref().map(|stale| stale.message.as_str())),
        (vec![], None)
    );
    let (_, warm) = scratch.build(&root);
    assert_eq!(warm, Vec::<String>::new());
    let mut spaced = std::ffi::OsString::from(r"\\?\");
    spaced.push(scratch.dir.join("sub "));
    fs::create_dir(&spaced).unwrap();
    let (_, again) = scratch.build(&root);
    assert_eq!(again, ["build_script_build.exe"]);
}

/// A package whose build script runs `list`, a function that lists `../sdk`, and then holds a connection of the test
/// until the test closes it ([`serve`]). Gives the root of the package, `sdk` with the names of 200 `.dll` files, which
/// make a digest of 8 chunks of BLAKE3, and the listener of the test.
#[cfg(windows)]
fn listing(scratch: &Scratch, list: &str) -> (PathBuf, PathBuf, std::net::TcpListener) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let script = format!(
        "{list}\nfn main() {{\n    list();\n    let mut test = std::net::TcpStream::connect(\"{address}\").unwrap();\n    \
         test.set_read_timeout(Some(std::time::Duration::from_secs(60))).unwrap();\n    \
         let _ = std::io::Read::read(&mut test, &mut [0]);\n}}\n"
    );
    let root = scratch.write(
        "listing",
        &[
            ("subrosa.toml", "[package]\nname = \"listing\"\n"),
            ("build.rs", &script),
            ("src/lib.rs", ""),
        ],
    );
    let sdk = scratch.dir.join("sdk");
    fs::create_dir(&sdk).unwrap();
    for at in 0..200 {
        fs::write(sdk.join(format!("component-{at:03}.dll")), "").unwrap();
    }
    scratch.plan(&root);
    (root, sdk, listener)
}

/// Takes the connection of the next run of the script of [`listing`], makes `change` in `sdk`, and lets the script end.
#[cfg(windows)]
fn serve(listener: &std::net::TcpListener, sdk: &Path, change: fn(&Path)) -> std::thread::JoinHandle<()> {
    let (listener, sdk) = (listener.try_clone().unwrap(), sdk.to_path_buf());
    std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let start = std::time::Instant::now();
        let peer = loop {
            match listener.accept() {
                Ok((peer, _)) => break peer,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && start.elapsed().as_secs() < 120 => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => panic!("{error}"),
            }
        };
        change(&sdk);
        drop(peer);
    })
}

/// `FindFirstFileW` on `..\sdk\*.dll`, as MSBuild asks for the assemblies of .NET.
#[cfg(windows)]
fn dlls(body: &str) -> String {
    const SEARCH: &str = r#"#[link(name = "kernel32")]
unsafe extern "system" {
    fn FindFirstFileW(name: *const u16, found: *mut [u32; 148]) -> isize;
    fn FindNextFileW(find: isize, found: *mut [u32; 148]) -> i32;
    fn FindClose(find: isize) -> i32;
}

fn searches(count: usize) -> usize {
    let name: Vec<u16> = "..\\sdk\\*.dll".encode_utf16().chain([0]).collect();
    let mut found = [0; 148];
    let handles: Vec<_> = (0..count).map(|_| {
        let find = unsafe { FindFirstFileW(name.as_ptr(), &mut found) };
        assert_ne!(find, -1);
        find
    }).collect();
    let mut entries = handles.len();
    for find in handles {
        while unsafe { FindNextFileW(find, &mut found) } != 0 { entries += 1; }
        unsafe { FindClose(find) };
    }
    entries
}
"#;
    format!("{SEARCH}\nfn list() {{ {body} }}")
}

/// Contract: a directory query keys the entries that it returned. A build script lists `sdk` and then holds a
/// connection of the test. Meanwhile the test makes and removes `ngen.lock` in `sdk`, as the NGen service of .NET does
/// in its directory. The build passes with no SR5012, and the next build reuses its result. A new `.dll` runs the
/// script again. The query is the search of `*.dll` of MSBuild, then `read_dir`, whose query takes each entry. Catches
/// a query that keys each entry of the directory by its times: the lock file moves them, so the build fails with
/// SR5032, as a Windows gate did with MSBuild (2026-12-03). Catches a key that misses an entry, which reuses the result
/// after the new `.dll`. One `.dll` has a second name, which gains a link, as in a store of pnpm. Windows compresses
/// another one, as the image of GitHub does with the files of .NET. Catches a refusal of the older change time and of the
/// missing allocation in these two entries: each build runs the script again, as CI showed for PowerShell (2026-12-26).
/// Oracle: Windows, whose `*.dll` selects no `.lock` file, and whose query of each entry ended before the lock file came.
#[cfg(windows)]
#[test]
fn a_directory_query_keys_the_entries_that_it_returned() {
    let read_dir = "fn list() {\n    std::fs::read_dir(\"../sdk\").unwrap().for_each(drop);\n}\n";
    let dlls = dlls("searches(1);");
    for list in [dlls.as_str(), read_dir] {
        let scratch = Scratch::new();
        let (root, sdk, listener) = listing(&scratch, list);
        let second = scratch.dir.join("second.dll");
        fs::hard_link(sdk.join("component-000.dll"), &second).unwrap();
        fs::hard_link(&second, scratch.dir.join("third.dll")).unwrap();
        let large = sdk.join("component-001.dll");
        fs::write(&large, vec![0; 1 << 16]).unwrap();
        let compact = Command::new("compact").args(["/c", "/exe:lzx"]).arg(large).output();
        assert!(compact.unwrap().status.success());
        let writer = serve(&listener, &sdk, |sdk| {
            for _ in 0..20 {
                fs::write(sdk.join("ngen.lock"), "").unwrap();
                fs::remove_file(sdk.join("ngen.lock")).unwrap();
            }
        });
        let (cold, _) = scratch.run(&root, Mode::Build);
        writer.join().unwrap();
        let drift: Vec<&str> = (cold.warnings.iter())
            .filter(|warning| warning.code == "SR5012")
            .map(|warning| warning.message.as_str())
            .collect();
        assert_eq!(
            (drift, cold.stale.as_ref().map(|stale| stale.code)),
            (vec![], None),
            "{list}"
        );
        let (_, warm) = scratch.build(&root);
        assert_eq!(warm, Vec::<String>::new(), "{list}");
        // A change to an existing file can leave the parent directory timestamp unchanged.
        fs::write(sdk.join("component-000.dll"), "longer").unwrap();
        let writer = serve(&listener, &sdk, |_| {});
        let (_, resized) = scratch.build(&root);
        writer.join().unwrap();
        assert_eq!(resized, ["build_script_build.exe"], "{list}");
        fs::write(sdk.join("new.dll"), "").unwrap();
        let writer = serve(&listener, &sdk, |_| {});
        let (_, again) = scratch.build(&root);
        writer.join().unwrap();
        assert!(
            again.contains(&"build_script_build.exe".to_owned()),
            "{list}: {again:?}"
        );
    }
}

/// Simultaneous SDK searches must let a build finish with a stable directory.
/// A scan that starts recording on its second page falsely reports SR5032.
#[cfg(windows)]
#[test]
fn concurrent_directory_searches_keep_their_own_start() {
    let scratch = Scratch::new();
    let list = dlls("assert_eq!(searches(24), 24 * 200);");
    let (root, sdk, listener) = listing(&scratch, &list);
    let writer = serve(&listener, &sdk, |_| {});
    let (cold, _) = scratch.run(&root, Mode::Build);
    writer.join().unwrap();
    assert_eq!(cold.stale.as_ref().map(|error| error.code), None);
    assert!(cold.passed(), "{:?}", cold.report.failed);
}

/// `FindFirstFileW` and one `FindNextFileW` on `..\sdk\*`, then `FindClose`: a query that its program stops before
/// its end, as the loader of the CLR does in a directory of native images. `FindFirstFileW` asks Windows for one entry,
/// and `FindNextFileW` asks for a buffer of the next entries.
#[cfg(windows)]
const FIRST: &str = r#"#[link(name = "kernel32")]
unsafe extern "system" {
    fn FindFirstFileW(name: *const u16, found: *mut [u32; 148]) -> isize;
    fn FindNextFileW(find: isize, found: *mut [u32; 148]) -> i32;
    fn FindClose(find: isize) -> i32;
}

fn list() {
    let name: Vec<u16> = "..\\sdk\\*".encode_utf16().chain([0]).collect();
    let mut found = [0; 148];
    let find = unsafe { FindFirstFileW(name.as_ptr(), &mut found) };
    assert_ne!(find, -1);
    assert_ne!(unsafe { FindNextFileW(find, &mut found) }, 0);
    unsafe { FindClose(find) };
}
"#;

/// Contract: a directory query that its program stops early keys the entries that it returned, and no later entry.
/// A build script takes the entries `.` and `..` of `sdk` and closes the query. Windows returns `..` in a buffer with
/// the entries after it. Then the test makes and removes `zz-ngen.lock` and leaves `zz-late.dll`. The build passes
/// with no SR5012, and the next build reuses its result. A new entry `a-first.dll`, which comes directly after `..`,
/// runs the script again. Catches a stopped query that keys each entry of the directory by its times: the lock file
/// moves them, so the build fails with SR5032, as it did under MSBuild in a directory of native images while NGen ran
/// (2026-12-03). Also catches a key that takes no entry of the buffer, which reuses the result after `a-first.dll`.
/// Oracle: Windows, which returns the entries of an NTFS directory in the order of their names: `.`, `..`, then each
/// other name. The first reply of `FindFirstFileW` holds only `.`, as the key `*|1` of a Windows host showed
/// (2026-12-05).
#[cfg(windows)]
#[test]
fn a_directory_query_that_its_program_stops_keys_the_entries_that_it_returned() {
    let scratch = Scratch::new();
    let (root, sdk, listener) = listing(&scratch, FIRST);
    let writer = serve(&listener, &sdk, |sdk| {
        for _ in 0..20 {
            fs::write(sdk.join("zz-ngen.lock"), "").unwrap();
            fs::remove_file(sdk.join("zz-ngen.lock")).unwrap();
        }
        fs::write(sdk.join("zz-late.dll"), "").unwrap();
    });
    let (cold, _) = scratch.run(&root, Mode::Build);
    writer.join().unwrap();
    let drift: Vec<&str> = (cold.warnings.iter())
        .filter(|warning| warning.code == "SR5012")
        .map(|warning| warning.message.as_str())
        .collect();
    assert_eq!((drift, cold.stale.as_ref().map(|stale| stale.code)), (vec![], None));
    let (_, warm) = scratch.build(&root);
    assert_eq!(warm, Vec::<String>::new());
    fs::write(sdk.join("a-first.dll"), "").unwrap();
    let writer = serve(&listener, &sdk, |_| {});
    let (_, again) = scratch.build(&root);
    // A reused result never connects, so its check comes before the wait for the connection.
    assert!(again.contains(&"build_script_build.exe".to_owned()), "{again:?}");
    writer.join().unwrap();
}

/// Contract: a change of the entries that a directory query returned, while its program runs, is a change of the
/// directory. A build script asks for `..\sdk\*.dll`, and the test makes `late.dll` while the script holds the
/// connection of the test. The build warns with SR5012 for `sdk`. Catches a check that takes the entries after the run
/// as those that the script received, and a message that names the search name. Oracle: the rule of SR5012 for a change
/// of another writer to an input.
#[cfg(windows)]
#[test]
fn a_new_entry_of_a_directory_query_while_its_program_runs_keeps_no_result() {
    let scratch = Scratch::new();
    let (root, sdk, listener) = listing(&scratch, &dlls("searches(1);"));
    let writer = serve(&listener, &sdk, |sdk| fs::write(sdk.join("late.dll"), "").unwrap());
    let (changed, _) = scratch.run(&root, Mode::Build);
    writer.join().unwrap();
    // Each message names the path between its first two backticks.
    let named = |message: &str| fs::canonicalize(message.strip_prefix('`')?.split_once('`')?.0).ok();
    let drift: Vec<_> = (changed.warnings.iter())
        .filter(|warning| warning.code == "SR5012")
        .map(|warning| named(&warning.message))
        .collect();
    let stale = changed.stale.as_ref().map(|stale| &stale.message);
    assert_eq!((drift, stale), (vec![fs::canonicalize(&sdk).ok()], None));
}

/// Contract: on Windows, a traced name below a skipped prefix in another
/// case stays out of the trace, because NTFS compares names with no regard to case. A build script makes a file in its
/// temporary directory, examines it by its name in lower case, and removes it, as MSBuild probes TEMP. Catches a
/// comparison of the name with the prefix byte for byte: the trace keys the file, which is gone after the run, so each
/// build warns with SR5012 and keeps no result. Oracle: NTFS, which finds the file by its name in lower case.
#[cfg(windows)]
#[test]
fn a_traced_name_in_another_case_is_below_its_prefix() {
    let scratch = Scratch::new();
    let script = "fn main() {\n    let probe = std::env::temp_dir().join(\"CaseProbe\");\n    \
                  std::fs::write(&probe, \"\").unwrap();\n    \
                  assert!(std::fs::metadata(probe.to_str().unwrap().to_lowercase()).is_ok());\n    \
                  std::fs::remove_file(&probe).unwrap();\n}\n";
    let root = scratch.write(
        "case",
        &[
            ("subrosa.toml", "[package]\nname = \"case\"\n"),
            ("build.rs", script),
            ("src/lib.rs", ""),
        ],
    );
    scratch.plan(&root);
    let (cold, _) = scratch.run(&root, Mode::Build);
    let drift: Vec<&str> = (cold.warnings.iter())
        .filter(|warning| warning.code == "SR5012")
        .map(|warning| warning.message.as_str())
        .collect();
    assert_eq!(drift, Vec::<&str>::new());
    let (_, warm) = scratch.build(&root);
    assert_eq!(warm, Vec::<String>::new());
}

/// Contract: on Windows, a query of an open file keys the path of its open, for each file that a program holds open. A
/// build script opens 64 files by names in another case than their entries, and then takes the metadata of each file
/// from its handle. Catches a tracer that loses the path of an open handle, and takes the name that Windows gives, in
/// the case of the entry. The numbers of the handles of a linker change with its threads. So two equal links gave two
/// sets of inputs, and `--verify-reuse` could not confirm the pass of a doctest. Oracle: the names in the script.
#[cfg(windows)]
#[test]
fn a_query_of_an_open_file_keys_the_path_of_its_open() {
    let scratch = Scratch::new();
    let script = "fn main() {\n    \
                  let open = |at| std::fs::File::open(format!(\"data/file{}\", at)).unwrap();\n    \
                  let files: Vec<_> = (0..64).map(open).collect();\n    \
                  assert!(files.iter().all(|file| file.metadata().is_ok()));\n}\n";
    let root = scratch.write(
        "held",
        &[
            ("subrosa.toml", "[package]\nname = \"held\"\n"),
            ("build.rs", script),
            ("src/lib.rs", ""),
        ],
    );
    fs::create_dir(root.join("DATA")).unwrap();
    for at in 0..64 {
        fs::write(root.join(format!("DATA/FILE{at}")), "").unwrap();
    }
    scratch.plan(&root);
    let (built, _) = scratch.build(&root);
    let kept = record(&scratch.store(), built.done().find(|done| done.run).unwrap());
    let named: std::collections::BTreeSet<String> = (kept.observed.paths.iter())
        .map(|(path, ..)| path.to_str().unwrap().to_owned())
        .filter(|path| path.to_lowercase().starts_with("data/"))
        .collect();
    assert_eq!(named, (0..64).map(|at| format!("data/file{at}")).collect());
}

/// Contract: on Windows, a read of a file that a program opens by its file ID keys the path that Windows names for the
/// file, and the bytes that it read. A build script takes the file ID of `input` from its handle. It opens the file
/// again by that ID (`OpenFileById`), and reads it. The next build reuses the result. A new file at `input` with the
/// same bytes keeps the result, as a rewrite with equal bytes does (owner, 2026-12-05). A new file with other bytes runs
/// the script again. Catches an open by file ID that the tracer cannot name: a gap, which keeps no result. `FindFirstFileNameW` opens each parent directory so, and the seal of a nested subrosa calls it. Oracle:
/// Windows, whose file ID is unique on its volume (`FILE_ID_INFO`), by hand.
#[cfg(windows)]
#[test]
fn a_file_that_a_program_opens_by_its_id_keys_its_path_and_its_id() {
    let scratch = Scratch::new();
    let script = r#"use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

#[repr(C)]
struct Id {
    volume: u64,
    file: [u8; 16],
}

#[repr(C, align(8))]
struct Descriptor {
    size: u32,
    kind: u32,
    file: [u8; 16],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(file: *mut std::ffi::c_void, class: u32, info: *mut Id, size: u32) -> i32;
    fn OpenFileById(
        hint: *mut std::ffi::c_void,
        id: *const Descriptor,
        access: u32,
        share: u32,
        security: *const std::ffi::c_void,
        flags: u32,
    ) -> *mut std::ffi::c_void;
}

fn main() {
    let input = std::fs::File::open("input").unwrap();
    let mut id = Id { volume: 0, file: [0; 16] };
    assert_ne!(unsafe { GetFileInformationByHandleEx(input.as_raw_handle(), 18, &raw mut id, 24) }, 0);
    let descriptor = Descriptor { size: 24, kind: 2, file: id.file };
    let opened = unsafe { OpenFileById(input.as_raw_handle(), &descriptor, 0x8000_0000, 7, std::ptr::null(), 0) };
    assert_ne!(opened as isize, -1);
    let text = std::io::read_to_string(std::fs::File::from(unsafe { OwnedHandle::from_raw_handle(opened) }));
    println!("cargo::rustc-env=TEXT={}", text.unwrap());
}
"#;
    let root = scratch.write(
        "byid",
        &[
            ("subrosa.toml", "[package]\nname = \"byid\"\n"),
            ("build.rs", script),
            ("src/lib.rs", ""),
            ("input", "one"),
        ],
    );
    scratch.plan(&root);
    scratch.build(&root);
    let (_, warm) = scratch.build(&root);
    assert_eq!(warm, Vec::<String>::new());
    fs::write(root.join("other"), "one").unwrap();
    fs::rename(root.join("other"), root.join("input")).unwrap();
    let (_, same) = scratch.build(&root);
    assert_eq!(same, Vec::<String>::new());
    fs::write(root.join("other"), "two").unwrap();
    fs::rename(root.join("other"), root.join("input")).unwrap();
    // The script reports the new text, so the compile of the library that takes it runs again.
    let (_, again) = scratch.build(&root);
    assert_eq!(again, ["build_script_build.exe", "rustc.exe"]);
}

/// The first environment value that the build script reported.
#[cfg(windows)]
fn script_value(outcome: &Outcome) -> &str {
    &outcome
        .done()
        .find(|done| done.run)
        .unwrap()
        .found
        .as_ref()
        .unwrap()
        .env[0]
        .1
        .text
}

/// Contract: on Windows, a lookup that fails with a status that no stat of
/// subrosa checks again is a gap, so the run keeps no result, and the next build runs it again. A sharing violation is
/// such a status: a later read can succeed. A build script reads a file that the test holds with no sharing, and goes
/// on. Catches a tracer that drops such a lookup: the next build takes the result of the failed read, though the read
/// now succeeds. Oracle: Windows, which refuses a read of a file that another handle holds with no sharing
/// (`STATUS_SHARING_VIOLATION`).
#[cfg(windows)]
#[test]
fn a_lookup_that_windows_refuses_for_a_moment_keeps_no_result() {
    use std::os::windows::fs::OpenOptionsExt;
    let scratch = Scratch::new();
    let script = "fn main() {\n    println!(\"cargo::rustc-env=READ={}\", std::fs::read(\"../locked\").is_ok());\n}\n";
    let root = scratch.write(
        "share",
        &[
            ("subrosa.toml", "[package]\nname = \"share\"\n"),
            ("build.rs", script),
            ("src/lib.rs", "pub const READ: &str = env!(\"READ\");\n"),
        ],
    );
    let locked = scratch.dir.join("locked");
    fs::write(&locked, "one").unwrap();
    scratch.plan(&root);
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();
    let (first, _) = scratch.build(&root);
    drop(held);
    assert_eq!(script_value(&first), "false");
    let (again, processes) = scratch.build(&root);
    // The script runs again and reads the file, so its crate compiles again.
    let processes: Vec<&str> = processes.iter().map(String::as_str).collect();
    assert_eq!(
        (processes, script_value(&again)),
        (vec!["build_script_build.exe", "rustc.exe"], "true")
    );
}

/// Contract: on Windows, an open that the rights of an existing file refuse is a gap, so the run
/// keeps no result, and the next build runs it again. The stat of subrosa holds no change time on Windows, so no key
/// can show a later change of those rights. Catches a refusal recorded as a path that exists: the next build takes the
/// result of the refused read, though the read now succeeds. Oracle: Windows, which refuses a read of a file whose
/// access list denies the read to each user (`icacls /deny`), and gives its attributes.
#[cfg(windows)]
#[test]
fn an_open_that_the_rights_of_a_windows_file_refuse_keeps_no_result() {
    let scratch = Scratch::new();
    let script = "fn main() {\n    println!(\"cargo::rustc-env=READ={}\", std::fs::read(\"../denied\").is_ok());\n}\n";
    let root = scratch.write(
        "rights",
        &[
            ("subrosa.toml", "[package]\nname = \"rights\"\n"),
            ("build.rs", script),
            ("src/lib.rs", "pub const READ: &str = env!(\"READ\");\n"),
        ],
    );
    let denied = scratch.dir.join("denied");
    fs::write(&denied, "one").unwrap();
    let icacls = |change: &[&str]| {
        let status = std::process::Command::new("icacls")
            .arg(&denied)
            .args(change)
            .status()
            .unwrap();
        assert!(status.success());
    };
    // `S-1-1-0` is each user, and `RD` the right to read the data of the file.
    icacls(&["/deny", "*S-1-1-0:(RD)"]);
    assert_eq!(
        fs::read(&denied).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    fs::metadata(&denied).unwrap();
    scratch.plan(&root);
    let (first, _) = scratch.build(&root);
    assert_eq!(script_value(&first), "false");
    icacls(&["/remove:d", "*S-1-1-0"]);
    let (again, processes) = scratch.build(&root);
    // The script runs again and reads the file, so its crate compiles again.
    let processes: Vec<&str> = processes.iter().map(String::as_str).collect();
    assert_eq!(
        (processes, script_value(&again)),
        (vec!["build_script_build.exe", "rustc.exe"], "true")
    );
}

/// Removes the backup and restore privileges from the token of this process, which each process that it starts
/// copies. With either privilege, the stat of std passes each deny entry, because it opens with
/// `FILE_FLAG_BACKUP_SEMANTICS`. A service and the elevated logon of SSH hold both privileges enabled.
#[cfg(windows)]
#[expect(unsafe_code, reason = "foreign calls")]
fn unprivileged() {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows_sys::Win32::{
        Foundation::LUID,
        Security::{
            AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_BACKUP_NAME, SE_PRIVILEGE_REMOVED,
            SE_RESTORE_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    // SAFETY: the call has no precondition, and its pseudo handle needs no close.
    let process = unsafe { GetCurrentProcess() };
    let mut token = std::ptr::null_mut();
    // SAFETY: `token` is a writable handle.
    let opened = unsafe { OpenProcessToken(process, TOKEN_ADJUST_PRIVILEGES, &raw mut token) };
    assert_ne!(opened, 0);
    // SAFETY: the call gave this function the handle, and `OwnedHandle` closes it once.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    for name in [SE_BACKUP_NAME, SE_RESTORE_NAME] {
        let mut luid = LUID::default();
        // SAFETY: `name` is a constant with a NUL, and `luid` is writable.
        let found = unsafe { LookupPrivilegeValueW(std::ptr::null(), name, &raw mut luid) };
        assert_ne!(found, 0);
        let removed = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_REMOVED,
            }],
        };
        // A token with no such privilege gives success with `ERROR_NOT_ALL_ASSIGNED`. That is the state that the test
        // needs, so the last error has no use. The test asks Windows for the result.
        // SAFETY: the token stays open, and `removed` holds its one entry. The call writes no previous state.
        let adjusted = unsafe {
            AdjustTokenPrivileges(
                token.as_raw_handle(),
                0,
                &raw const removed,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_ne!(adjusted, 0);
    }
}

/// Contract: on Windows, a lookup that the rights of a path deny is the class `D`. While the stat of subrosa is denied
/// the path too, the run keeps its result, and the next build reuses it. When the rights allow the path, the script
/// runs again. Catches a denial that the tracer records as a gap, an absence, or an entry: the second build runs the
/// script again, though the path stays denied. Catches a reuse of the denied read after the rights allow it. Oracle:
/// Windows, which denies the open and the attributes of a file that denies `RA` in a directory that denies `RD`, to a
/// process with no backup or restore privilege.
#[cfg(windows)]
#[test]
fn a_windows_lookup_that_the_rights_deny_is_reused_until_they_allow_it() {
    unprivileged();
    let scratch = Scratch::new();
    let script =
        "fn main() {\n    println!(\"cargo::rustc-env=READ={}\", std::fs::read(\"../locked/denied\").is_ok());\n}\n";
    let root = scratch.write(
        "denial",
        &[
            ("subrosa.toml", "[package]\nname = \"denial\"\n"),
            ("build.rs", script),
            ("src/lib.rs", "pub const READ: &str = env!(\"READ\");\n"),
        ],
    );
    let locked = scratch.dir.join("locked");
    let denied = locked.join("denied");
    fs::create_dir(&locked).unwrap();
    fs::write(&denied, "one").unwrap();
    let icacls = |path: &Path, change: &[&str]| {
        let status = std::process::Command::new("icacls")
            .arg(path)
            .args(change)
            .status()
            .unwrap();
        assert!(status.success());
    };
    // `S-1-1-0` is each user. `RA` is the right to read the attributes of a file, and `RD` the right to list a
    // directory.
    icacls(&denied, &["/deny", "*S-1-1-0:(RA)"]);
    icacls(&locked, &["/deny", "*S-1-1-0:(RD)"]);
    assert_eq!(
        fs::metadata(&denied).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    scratch.plan(&root);
    let (first, _) = scratch.build(&root);
    assert_eq!(script_value(&first), "false");
    let (_, processes) = scratch.build(&root);
    assert_eq!(processes, Vec::<String>::new());
    icacls(&locked, &["/remove:d", "*S-1-1-0"]);
    icacls(&denied, &["/remove:d", "*S-1-1-0"]);
    let (again, processes) = scratch.build(&root);
    // The script runs again and reads the file, so its crate compiles again.
    let processes: Vec<&str> = processes.iter().map(String::as_str).collect();
    assert_eq!(
        (processes, script_value(&again)),
        (vec!["build_script_build.exe", "rustc.exe"], "true")
    );
}

/// Contract: on Windows each absolute name of an observed set has one form, the one of
/// a drive name, so each form of one file gives one name. A trace record names `C:/dir/f` and `//server/share/f`, a
/// dep-info line or a variable `c:\dir\f` and `\\server\share\f`, and rustc can write `\\?\C:\dir\f` and
/// `\\?\UNC\server\share\f`. A name below the root is relative in each form, and a name that ends with a space keeps
/// the form `\\?\`. Catches a prefix that keeps the text of its form, which named `//server/share\f` beside
/// `\\server\share\f`: a missed key or a false drift. Oracle: Windows, which names one file by each of these forms.
#[cfg(windows)]
#[test]
fn each_form_of_a_windows_name_gives_one_name() {
    let place = (Path::new(r"C:\root"), None);
    let names = |forms: [&str; 3]| forms.map(|form| super::trace::name(place, Path::new(form)));
    let share = ["//server/share/f", r"\\server\share\f", r"\\?\UNC\server\share\f"];
    assert_eq!(names(share), [r"\\server\share\f"; 3]);
    assert_eq!(names(["C:/dir/f", r"c:\dir\f", r"\\?\C:\dir\f"]), [r"C:\dir\f"; 3]);
    assert_eq!(
        names(["C:/root/src/f", r"c:\root\src\f", r"\\?\C:\root\src\f"]),
        ["src/f"; 3]
    );
    assert_eq!(
        names(["c:/dir/sub ", r"C:\dir\sub ", r"\\?\c:\dir\sub "]),
        [r"\\?\C:\dir\sub "; 3]
    );
}

/// Contract (`tracer/src/record.rs`): the record of a test says whether it read the realtime
/// clock and whether it requested system entropy, and a socket of the internet has its event `I` also when it connects
/// nothing. Each case of a libtest binary runs alone with `--exact`, as `sr test` runs it, under the tracer of
/// the store, through the start of each action. `clock` reads `SystemTime`, `instant` reads only `Instant`, `map` makes
/// a `HashMap`, whose seeds std requests and a run with no seed takes from the system on Windows alone
/// (`tracer/src/entropy.rs`), `device` reads `/dev/urandom` (Unix), `other` reads the clock as a subrosa of
/// another version (Unix), `boot` reads the ID of this boot and `uuid` a UUID that the kernel draws for each read
/// (Linux), `socket` binds a UDP socket and connects nothing, so its record has the event `I` and no other socket
/// event, and `empty` does nothing, so libtest, std, and the C library request nothing of their own. Catches a hook
/// that misses the call of std on a host, a monotonic clock taken for the time of day, a boot ID taken for entropy, a
/// socket seen only at a connect, a tracer that trusts another version, and a flag of the start of each process, which
/// would keep each test from reuse. Oracle: the fixture, by hand, and `random` in `admin-guide/sysctl/kernel.rst` of
/// Linux.
#[test]
fn a_test_record_marks_the_realtime_clock_entropy_and_each_socket() {
    use crate::{
        format::trace,
        sys::process::{self, Status},
    };
    use std::{collections::BTreeSet, time::Duration};

    let scratch = Scratch::new();
    let (library, binary) = marks(&scratch);
    let run = |case: &str| {
        let records = scratch.dir.join(format!("records-{case}"));
        fs::create_dir(&records).unwrap();
        let mut spec = process::tests::spec(binary.to_str().unwrap(), &["--exact", case]);
        spec.observation = Some(process::Observation::new(&library, &records.join(""), "".into()));
        spec.deadline = Some(Duration::from_secs(60));
        let result = rt::Runtime::new().unwrap().run(async |context| {
            let token = context.tokens().acquire().await.unwrap();
            process::run(context, &spec, &token, std::future::pending(), |_| {})
                .await
                .unwrap()
        });
        assert_eq!(result.status, Status::Exited(0), "{case}");
        let bytes = recorded(&records.join("0"));
        let record = trace::parse(&bytes).unwrap();
        let sockets: BTreeSet<String> = (record.events.iter())
            .filter_map(|event| match event {
                trace::Event::Socket(address) => Some(String::from_utf8_lossy(address).into_owned()),
                trace::Event::Opened(_) => Some("I".to_owned()),
                _ => None,
            })
            .collect();
        (case.to_owned(), record.clock, record.entropy, sockets)
    };
    let socket = BTreeSet::from(["I".to_owned()]);
    let mut expected = vec![
        ("clock", true, false, BTreeSet::new()),
        ("instant", false, false, BTreeSet::new()),
        ("map", false, cfg!(windows), BTreeSet::new()),
        ("socket", false, false, socket),
        ("empty", false, false, BTreeSet::new()),
    ];
    if cfg!(unix) {
        expected.push(("device", false, true, BTreeSet::new()));
        expected.push(("other", true, false, BTreeSet::new()));
    }
    if cfg!(target_os = "linux") {
        expected.push(("boot", false, false, BTreeSet::new()));
        expected.push(("uuid", false, true, BTreeSet::new()));
    }
    let found: Vec<_> = expected.iter().map(|(case, ..)| run(case)).collect();
    let expected: Vec<_> = (expected.into_iter())
        .map(|(case, clock, entropy, sockets)| (case.to_owned(), clock, entropy, sockets))
        .collect();
    assert_eq!(found, expected);
}

/// The tracer library that a build puts into the store of `scratch`, and the libtest binary of the fixture
/// `tests/fixtures/tracer/marks.rs`, which the pinned compiler builds.
fn marks(scratch: &Scratch) -> (PathBuf, PathBuf) {
    // A build script runs traced, so the build puts the tracer into the store.
    let root = scratch.write(
        "marks",
        &[
            ("subrosa.toml", "[package]\nname = \"marks\"\n"),
            ("build.rs", "fn main() {}\n"),
            ("src/lib.rs", ""),
        ],
    );
    scratch.plan(&root);
    scratch.build(&root);
    let name = format!(
        "{}sr_tracer{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let library = (fs::read_dir(scratch.dir.join("store/out")).unwrap().flatten())
        .map(|out| out.path().join(&name))
        .find(|library| library.is_file())
        .unwrap();
    let source = scratch.dir.join("cases.rs");
    let binary = source.with_extension(std::env::consts::EXE_EXTENSION);
    fs::write(&source, include_str!("../../tests/fixtures/tracer/marks.rs")).unwrap();
    let made = Command::new(scratch.toolchain().rustc)
        .args(["--edition", "2024", "--test", "-o"])
        .args([&binary, &source])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    (library, binary)
}

/// The bytes of the record at `path`. A record keeps the size of its mapping, and its header gives the bytes that its
/// events hold.
fn recorded(path: &Path) -> Vec<u8> {
    use std::io::Read;

    let mut header = [0; crate::format::trace::HEADER];
    fs::File::open(path).unwrap().read_exact(&mut header).unwrap();
    let length = u64::try_from(crate::format::trace::length(&header).unwrap()).unwrap();
    let mut bytes = Vec::new();
    fs::File::open(path)
        .unwrap()
        .take(length)
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

/// Contract (`tracer/src/entropy.rs`): a test run with a seed takes each request for system
/// entropy from the stream of its process, the BLAKE3 keyed XOF of its token under the key of the seed and the case. A
/// served request leaves `ENTROPY` clear, and a request that the tracer cannot serve keeps it. Each case runs alone, as
/// in `marks`, with the seed that `Tracer::observation` supplies. `served` requests entropy through each served
/// function of its host, then its child of a fork (Unix) and its child `child`, started with no variable on Unix,
/// request it too. `map` makes a `HashMap`, and `device` reads `/dev/urandom` (Unix). Catches a hook that does not
/// serve on a host, a child of a fork that repeats the bytes of its parent, a key that a cleared environment loses, a
/// served request that sets the flag, and a request that the tracer cannot serve but that clears the flag. Oracle:
/// `rscrypto::Blake3::keyed_xof` under the key of the domain `Entropy`, and the rule of OpenBSD for
/// `arc4random_uniform`.
#[test]
fn a_test_run_takes_its_entropy_from_the_stream_of_its_seed() {
    use crate::{
        format::trace,
        sys::process::{self, Status},
    };
    use rscrypto::{Blake3, Xof};
    use std::{io::Read, time::Duration};

    const SEED: u64 = 0x3f9a_0c1d_2e4b_5a67;
    let scratch = Scratch::new();
    let (_, binary) = marks(&scratch);
    let toolchain = (vec![scratch.sysroot.clone()], scratch.toolchain().host);
    let shared = Arc::new(super::Shared::new(scratch.store()));
    let tracer = rt::Runtime::new()
        .unwrap()
        .run(async |context| (super::trace::tracer(context, shared, toolchain, (None, &[])).await).unwrap());
    let stream = |case: &str, token: &[u8], len: usize| {
        let key = Blake3::derive_key(
            "subrosa 2026-11-18 entropy v1",
            &[&SEED.to_le_bytes(), case.as_bytes()].concat(),
        );
        let mut bytes = vec![0; len];
        Blake3::keyed_xof(&key, token).squeeze(&mut bytes);
        bytes
    };
    let run = |case: &str| {
        let records = scratch.dir.join(format!("served-{case}"));
        let temporary = scratch.dir.join(format!("temporary-{case}"));
        fs::create_dir(&records).unwrap();
        fs::create_dir(&temporary).unwrap();
        let mut spec = process::tests::spec(binary.to_str().unwrap(), &["--exact", case, "--nocapture"]);
        let seed = super::trace::Seed { seed: SEED, case };
        spec.observation = Some(tracer.observation(&records.join(""), (None, None, None), Some(seed)));
        spec.env.extend(super::trace::temporaries(&temporary));
        spec.deadline = Some(Duration::from_secs(60));
        let result = rt::Runtime::new().unwrap().run(async |context| {
            let token = context.tokens().acquire().await.unwrap();
            process::run(context, &spec, &token, std::future::pending(), |_| {})
                .await
                .unwrap()
        });
        assert_eq!(result.status, Status::Exited(0), "{case}");
        let mut printed = String::new();
        result.stdout.reader().unwrap().read_to_string(&mut printed).unwrap();
        (printed, records)
    };
    let entropy = |records: &Path, token: &[u8]| {
        let bytes = recorded(&records.join(String::from_utf8(token.to_vec()).unwrap()));
        trace::parse(&bytes).unwrap().entropy
    };

    let (printed, records) = run("served");
    let line = |name: &str| {
        (printed.lines())
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
            .unwrap_or_else(|| panic!("no line `{name}` in {printed}"))
            .to_owned()
    };
    let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    // The children of the image `0`, by whether each runs a program: a fork runs none.
    let bytes = recorded(&records.join("0"));
    let starts: Vec<(Vec<u8>, bool)> = (trace::parse(&bytes).unwrap().events.iter())
        .filter_map(|event| match event {
            trace::Event::Start(start) => Some((start.token.to_vec(), start.program.is_empty())),
            _ => None,
        })
        .collect();
    let child = starts.iter().find(|(_, fork)| !fork).unwrap().0.clone();
    let mut expected = stream("served", b"0", 68 + 64);
    if cfg!(unix) {
        // `arc4random_uniform` takes the first value of the stream after the other requests that is at least
        // `2^32 mod bound`, then gives it modulo the bound.
        const BOUND: u32 = 0x8000_0001;
        let values = expected.split_off(68);
        let value = (values.as_chunks::<4>().0.iter().map(|four| u32::from_le_bytes(*four)))
            .find(|&value| value >= BOUND.wrapping_neg() % BOUND)
            .unwrap();
        expected.extend((value % BOUND).to_le_bytes());
    } else {
        expected.truncate(48);
    }
    let mut found = vec![
        (line("0"), hex(&expected)),
        (line("child"), hex(&stream("served", &child, 16))),
    ];
    let mut tokens = vec![b"0".to_vec(), child];
    if cfg!(unix) {
        let fork = starts.iter().find(|(_, fork)| *fork).unwrap().0.clone();
        found.push((line("fork"), hex(&stream("served", &fork, 16))));
        tokens.push(fork);
    }
    for (found, expected) in found {
        assert_eq!(found, expected);
    }
    for token in tokens {
        assert!(!entropy(&records, &token), "{}", String::from_utf8_lossy(&token));
    }
    let (_, records) = run("map");
    assert!(!entropy(&records, b"0"));
    if cfg!(unix) {
        let (_, records) = run("device");
        assert!(entropy(&records, b"0"));
    }
}

/// Contract (`tracer/src/unix.rs`): between a copy of a process and its exec, no hook waits for a lock of the loader.
/// The record keeps what the copy asked, and what the libraries that the image loaded read. The fixture
/// `tests/fixtures/tracer/copies.rs` copies itself while a thread holds that lock. No thread releases the lock in the
/// copy, so a hook that takes it there never returns. Catches three walks of the loaded objects in a copy: the lookup of
/// the next definition (`chdir`), the check for later objects (`procfs`), and the scan of those before an exec (`exec`).
/// Also catches a scan that a copy leaves out, or that marks each library. The child of a `clone3` runs no handler of a
/// fork, and writes into the record of the image. Oracle: the text of the two libraries, of which one lists the
/// environment when the copy calls it.
#[cfg(target_os = "linux")]
#[test]
fn a_copy_of_a_process_waits_for_no_lock_of_the_loader() {
    use crate::{
        format::trace,
        sys::process::{self, Status},
    };

    let scratch = Scratch::new();
    let toolchain = (vec![scratch.sysroot.clone()], scratch.toolchain().host);
    let shared = Arc::new(super::Shared::new(scratch.store()));
    let tracer = rt::Runtime::new()
        .unwrap()
        .run(async |context| (super::trace::tracer(context, shared, toolchain, (None, &[])).await).unwrap());
    let build = |name: &str, text: &str, options: &[&str]| {
        let source = scratch.dir.join(format!("{name}.rs"));
        fs::write(&source, text).unwrap();
        let made = Command::new(scratch.toolchain().rustc)
            .args(["--edition", "2024", "-o"])
            .args([&source.with_extension("out"), &source])
            .args(options)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        source.with_extension("out").into_os_string().into_string().unwrap()
    };
    let program = build("copies", include_str!("../../tests/fixtures/tracer/copies.rs"), &[]);
    let library = "#[unsafe(no_mangle)]\npub extern \"C\" fn variables() -> usize {\n    \
                   if cfg!(reads) { std::env::vars_os().count() } else { 0 }\n}\n";
    let plain = build("plain", library, &["--crate-type", "cdylib"]);
    let reads = build("reads", library, &["--crate-type", "cdylib", "--cfg", "reads"]);

    // What the record of the copy says of it: whether later code learned where it runs or can read the environment.
    let run = |case: usize, copy: &str, action: &str, library: Option<&String>| {
        let records = scratch.dir.join(format!("records-{case}"));
        fs::create_dir(&records).unwrap();
        let arguments: Vec<&str> = [copy, action].into_iter().chain(library.map(String::as_str)).collect();
        let mut spec = process::tests::spec(&program, &arguments);
        spec.observation = Some(tracer.observation(&records.join(""), (None, None, None), None));
        let result = rt::Runtime::new().unwrap().run(async |context| {
            let token = context.tokens().acquire().await.unwrap();
            process::run(context, &spec, &token, std::future::pending(), |_| {})
                .await
                .unwrap()
        });
        assert_eq!(result.status, Status::Exited(0), "{arguments:?}");
        let image = recorded(&records.join("0"));
        let image = trace::parse(&image).unwrap();
        let fork = image.events.iter().find_map(|event| match event {
            trace::Event::Start(start) if start.program.is_empty() => Some(start.token),
            _ => None,
        });
        assert_eq!(fork.is_some(), copy == "fork");
        match fork {
            Some(token) => {
                let copy = recorded(&records.join(str::from_utf8(token).unwrap()));
                let copy = trace::parse(&copy).unwrap();
                assert!(copy.ended(), "{arguments:?}");
                copy.loaded
            }
            None => image.loaded,
        }
    };
    let cases = [
        ("fork", "chdir", None, false),
        ("clone3", "chdir", None, false),
        ("fork", "procfs", None, false),
        ("clone3", "procfs", None, false),
        ("fork", "procfs", Some(&plain), true),
        ("fork", "exec", Some(&plain), false),
        ("fork", "exec", Some(&reads), true),
    ];
    for (case, (copy, action, library, expected)) in cases.into_iter().enumerate() {
        assert_eq!(
            run(case, copy, action, library),
            expected,
            "{copy} {action} {library:?}"
        );
    }
}

/// Cancellation and deadlines cover tracer initialization while the main thread stays suspended.
/// Catches a failed library load during a flush, a blocking injector, an early resume, and a job left alive.
/// Oracle: a writer holds the DLL for 500 ms. The fixture then writes `ready` inside sr_trace and waits.
/// The main program must print nothing.
#[cfg(windows)]
#[test]
fn a_stalled_windows_tracer_stays_under_process_supervision() {
    use crate::sys::process::{self, Status};
    use std::time::Duration;

    let scratch = Scratch::new();
    let source = scratch.dir.join("stalled.rs");
    let library = scratch.dir.join("stalled.dll");
    let marker = scratch.dir.join("ready");
    fs::write(&source, include_str!("../../tests/fixtures/tracer/stalled.rs")).unwrap();
    let made = Command::new(scratch.toolchain().rustc)
        .args(["--crate-type", "cdylib", "-o"])
        .args([&library, &source])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe");
    for expected in [Status::Cancelled, Status::Deadline] {
        let held = fs::File::options().write(true).open(&library).unwrap();
        let mut spec = process::tests::spec(cmd.to_str().unwrap(), &["/D", "/C", "echo main ran"]);
        spec.observation = Some(process::Observation::new(&library, &marker, "".into()));
        spec.deadline = Some(Duration::from_secs(3));
        let result = rt::Runtime::new().unwrap().run(async |context| {
            let stop = async {
                // The fixture creates the marker before it writes to it, so only its text says that it is ready.
                while fs::read_to_string(&marker).ok().as_deref() != Some("ready") {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                if expected == Status::Deadline {
                    std::future::pending::<()>().await;
                }
            };
            let release = async move {
                rt::sleep(Duration::from_millis(500)).await;
                drop(held);
            };
            let token = context.tokens().acquire().await.unwrap();
            let running = process::run(context, &spec, &token, stop, |_| {});
            let (result, ()) = tokio::time::timeout(Duration::from_secs(10), rt::both(running, release))
                .await
                .expect("supervision stays responsive");
            result.unwrap()
        });
        assert_eq!(fs::read_to_string(&marker).unwrap(), "ready");
        assert_eq!((result.status, result.cleaned), (expected, true));
        assert_eq!((result.stdout.bytes(), result.stderr.bytes()), (0, 0));
        fs::remove_file(&marker).unwrap();
    }
}

/// A workspace whose runs and compiles do what only a trace shows. The `reads` run reads external `shared.txt` and
/// examines the kind of `kind`. It also attempts a missing program through `fork` and `exec`. The `tool` run examines
/// external `made`, then starts `PROGRAM`. That program writes no record and creates `made`. On Linux, `shell` starts programs through `system`, `execl`, `execlp`, and
/// `execle`. glibc uses internal calls for these starts. Each program reads its call's file. Each variadic exec list
/// has eleven arguments. Its last arguments use the caller's stack on x86_64 and aarch64. The shell checks each
/// argument. The proc macro `net` connects to a socket, then examines `written` and `never`, and writes `written`.
/// The proc macro `gap` names `unread.txt` in the dep-info of `tracked` and never opens it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const PURITY: &[(&str, &str)] = &[
    (
        "subrosa.toml",
        "[workspace]\nmembers = [\"reads\", \"tool\", \"net\", \"online\", \"gap\", \"tracked\", \"shell\"]\n",
    ),
    ("shared.txt", "one"),
    ("system.txt", "one"),
    ("execl.txt", "one"),
    ("execlp.txt", "one"),
    ("execle.txt", "one"),
    ("shell/subrosa.toml", "[package]\nname = \"shell\"\n"),
    ("shell/build.rs", include_str!("../../tests/fixtures/tracer/shell.rs")),
    ("shell/src/lib.rs", "pub fn shell() {}\n"),
    ("kind", "one"),
    ("reads/subrosa.toml", "[package]\nname = \"reads\"\n"),
    ("reads/other.txt", "one"),
    (
        "reads/build.rs",
        "use std::{env, fs, os::unix::process::CommandExt, path::Path, process::Command};\n\nfn main() {\n    \
         let shared = fs::read_to_string(\"../shared.txt\").unwrap();\n    \
         let _ = Path::new(\"../kind\").is_dir();\n    \
         let mut missing = Command::new(\"sr-missing-program\");\n    \
         unsafe { missing.pre_exec(|| Ok(())) };\n    \
         assert!(missing.status().is_err());\n    \
         let out = env::var(\"OUT_DIR\").unwrap();\n    \
         fs::write(Path::new(&out).join(\"shared.rs\"), format!(\"pub const SHARED: &str = {shared:?};\\n\")).unwrap();\n}\n",
    ),
    (
        "reads/src/lib.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/shared.rs\"));\n",
    ),
    ("tool/subrosa.toml", "[package]\nname = \"tool\"\n"),
    (
        "tool/build.rs",
        "fn main() {\n    let _ = std::path::Path::new(\"../made\").exists();\n    \
         let status = std::process::Command::new(PROGRAM)\n        \
         .args([\"-c\", \"touch ../made\"])\n        \
         .status();\n    \
         assert!(status.unwrap().success());\n}\n",
    ),
    ("tool/src/lib.rs", "pub fn tool() {}\n"),
    (
        "net/subrosa.toml",
        "[package]\nname = \"net\"\n\n[crates.net]\nkind = \"proc-macro\"\n",
    ),
    (
        "net/src/lib.rs",
        "extern crate proc_macro;\n\n#[proc_macro]\npub fn online(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
         let _ = std::os::unix::net::UnixStream::connect(\"socket\");\n    \
         let dir = std::env::var(\"CARGO_MANIFEST_DIR\").unwrap();\n    \
         let written = std::path::Path::new(&dir).join(\"../written\");\n    \
         let _ = written.exists();\n    \
         let _ = std::path::Path::new(&dir).join(\"../never\").exists();\n    \
         let _ = std::fs::write(&written, \"\");\n    \
         \"pub const ONLINE: u32 = 1;\".parse().unwrap()\n}\n",
    ),
    (
        "online/subrosa.toml",
        "[package]\nname = \"online\"\n\n[deps]\nnet = true\n",
    ),
    ("online/src/lib.rs", "net::online!();\n"),
    (
        "gap/subrosa.toml",
        "[package]\nname = \"gap\"\n\n[crates.gap]\nkind = \"proc-macro\"\n",
    ),
    (
        "gap/src/lib.rs",
        "#![feature(proc_macro_tracked_path)]\nextern crate proc_macro;\n\n#[proc_macro]\n\
         pub fn tracked(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
         let dir = std::env::var(\"CARGO_MANIFEST_DIR\").unwrap();\n    \
         proc_macro::tracked::path(format!(\"{dir}/unread.txt\"));\n    \
         \"pub const TRACKED: u32 = 1;\".parse().unwrap()\n}\n",
    ),
    (
        "tracked/subrosa.toml",
        "[package]\nname = \"tracked\"\n\n[deps]\ngap = true\n",
    ),
    ("tracked/unread.txt", "one"),
    ("tracked/src/lib.rs", "gap::tracked!();\n"),
];

/// Contract: external reads key the run.
/// Changes to those files rerun it. Changes to other package files do not. It runs again when a path whose kind it
/// examined changes its kind. On Linux, it also runs again when a file changes that a program read, which `system` or
/// `execl` started. The run of the build script of a member serves its workspace alone, since its process gets the
/// path of its worktree. A start that fails changes nothing of that. A build script that starts a program without a record runs on each build. A path observed
/// absent that exists afterward changes during execution. The run keeps no result record, and the build reports
/// SR5012. It passes, because the program without a record can have made the path. Paths written by the run are not
/// inputs and cause no such warning. A file that the run examined, and
/// whose times a program with no record then moved, is such a write. Paths that remain absent do not change
/// when their directory times change. A proc macro that connects to a socket and writes outside the store makes its
/// compile result local. Only its workspace reuses that result. A compile is impure when dep-info names a file absent
/// from its trace. It keeps no result record, runs on each build, and states why. Catches package-tree keys replacing
/// observed inputs, unkeyed external reads, and kinds that fail to distinguish files from directories. Catches failed
/// starts causing impurity and reuse after an unrecorded program. Also catches
/// post-run stats inventing observed paths and absent paths keyed by directory times. Catches warnings for
/// self-written paths, cross-worktree reuse of local results, and stale compiles from trace gaps. Catches `execl`
/// records without image ends, incorrect stack-argument offsets, and unkeyed `system` shell inputs. Oracle: the
/// fixture, by hand. `PROGRAM` loads no tracer library. On Linux, a static program creates `made`. On macOS, SIP
/// `/bin/sh` ignores dyld variables. The Windows fixture below checks native effects.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_run_is_pure_only_when_its_trace_shows_each_effect() {
    use events::Why;
    let scratch = Scratch::new();
    let program = match cfg!(target_os = "macos") {
        true => PathBuf::from("/bin/sh"),
        false => {
            let (source, program) = (scratch.dir.join("static.rs"), scratch.dir.join("static"));
            fs::write(
                &source,
                "fn main() {\n    std::fs::write(\"../made\", \"\").unwrap();\n}\n",
            )
            .unwrap();
            let built = Command::new(scratch.toolchain().rustc)
                .args(["-C", "target-feature=+crt-static", "-o"])
                .args([&program, &source])
                .output()
                .unwrap();
            assert!(built.status.success(), "{built:?}");
            program
        }
    };
    let files: Vec<(&str, String)> = (PURITY.iter())
        .map(|&(path, text)| (path, text.replace("PROGRAM", &format!("{program:?}"))))
        .collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (*path, text.as_str())).collect();
    let root = scratch.write("purity", &files);
    scratch.plan(&root);
    let (cold, _) = scratch.run(&root, Mode::Build);
    let drift: Vec<&str> = (cold.warnings.iter())
        .filter(|warning| warning.code == "SR5012")
        .map(|warning| warning.message.as_str())
        .collect();
    assert_eq!(drift, ["`tool/../made` changed while the build script of `tool` ran"]);
    assert!(cold.stale.is_none(), "{:?}", cold.stale);
    let (second, _) = scratch.build(&root);
    let store = scratch.store();
    let gap = if cfg!(target_os = "macos") {
        "package `tool` has missing process records. `build_script_build` started `/bin/sh`. macOS System Integrity Protection (SIP) can remove DYLD_INSERT_LIBRARIES and hide child processes"
            .to_owned()
    } else {
        "`static` wrote no record".to_owned()
    };
    let runs = || second.done().filter(|done| done.run);
    assert_eq!(
        runs().filter_map(|done| done.impure.as_deref()).collect::<Vec<_>>(),
        [gap.as_str()]
    );
    let local = store::Purity::Local("the process can observe its workspace path".to_owned());
    assert!(
        runs()
            .filter(|done| done.impure.is_none())
            .all(|done| record(&store, done).purity == local)
    );
    // The shell and its child must contribute both the executable and the file input.
    if cfg!(target_os = "linux") {
        let shell = (second.done())
            .find(|done| {
                done.run
                    && done.impure.is_none()
                    && (record(&store, done).observed.paths.iter())
                        .any(|(path, ..)| path.to_str().unwrap().ends_with("system.txt"))
            })
            .unwrap();
        let observed = &record(&store, shell).observed.paths;
        assert!(observed.iter().any(|(path, ..)| path == "/bin/sh"), "{observed:?}");
    }

    // The untraced tool and the compile with incomplete dep-info run on each build.
    let impure = [
        ("build-script-build", Why::Impure(gap)),
        (
            "tracked",
            Why::Impure("its trace misses `tracked/unread.txt`, which rustc read".to_owned()),
        ),
    ];
    let only_impure = |(build, processes): (Build, Vec<String>)| {
        let mut ran = reasons(&build);
        ran.sort_unstable_by_key(|(name, _)| *name);
        assert_eq!(processes.len(), impure.len(), "{processes:?}");
        assert_eq!(ran, impure);
    };
    only_impure(scratch.run(&root, Mode::Build));
    let edit = |path: &str| fs::write(root.join(path), "two").unwrap();
    edit("reads/other.txt");
    only_impure(scratch.run(&root, Mode::Build));
    let shell = ["system.txt", "execl.txt", "execlp.txt", "execle.txt"]
        .into_iter()
        .filter(|_| cfg!(target_os = "linux"));
    for path in ["shared.txt"].into_iter().chain(shell) {
        edit(path);
        let (edited, _) = scratch.run(&root, Mode::Build);
        let edited = reasons(&edited);
        assert!(
            (edited.iter()).any(|(_, why)| matches!(why, Why::File(name) if name.ends_with(path))),
            "{path}: {edited:?}"
        );
    }
    fs::remove_file(root.join("kind")).unwrap();
    fs::create_dir(root.join("kind")).unwrap();
    let (changed, _) = scratch.run(&root, Mode::Build);
    let changed = reasons(&changed);
    assert!(
        changed.contains(&("build-script-build", Why::File("reads/../kind".to_owned()))),
        "{changed:?}"
    );
    // The compile of `online` keeps a local result, which another worktree does not reuse.
    let two = scratch.write("purity-two", &files);
    scratch.plan(&two);
    let (other, _) = scratch.run(&two, Mode::Build);
    let other = reasons(&other);
    assert!(other.contains(&("online", Why::New)), "{other:?}");
}

/// Contract: each call of the C library that makes, renames,
/// links, truncates, or removes a path, or changes its owner, mode or times, is a write of the run. A write outside the store
/// keeps a local result, whose reason names the path. Catches a call with no hook: its write is in no trace, so the run
/// is tracked and shared, and the late-read check takes the write for one of another writer. Oracle: the
/// fixture writes one path in each mode, by
/// hand. `std::fs::hard_link` calls `linkat`, and `std::fs::set_permissions` calls `chmod`. `std::fs::set_times` calls
/// `utimensat` on Linux and `setattrlist` on macOS.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn each_call_that_writes_a_path_is_a_write_of_the_run() {
    let changed = [
        "truncate",
        "remove",
        "chown",
        "lchown",
        "fchownat",
        "chmod",
        "fchmodat",
        "utime",
        "utimes",
        "lutimes",
        #[cfg(target_os = "linux")]
        "futimesat",
        "utimensat",
        "set_times",
    ];
    let made: Vec<(String, &str)> = (changed.iter()).map(|mode| (format!("out/{mode}"), "made")).collect();
    let mut files = vec![
        ("subrosa.toml", "[package]\nname = \"writes\"\n"),
        ("build.rs", include_str!("../../tests/fixtures/tracer/writes.rs")),
        ("src/lib.rs", ""),
        ("mode", "linkat"),
    ];
    files.extend(made.iter().map(|(path, text)| (path.as_str(), *text)));
    let scratch = Scratch::new();
    let root = scratch.write("writes", &files);
    let host: &[&str] = match cfg!(target_os = "macos") {
        true => &["renamex_np", "renameatx_np", "clonefile", "clonefileat"],
        false if scratch.gnu_fixture() => &[
            "mkfifoat",
            "mknodat",
            "creat64",
            "mkstemps64",
            "mkostemps64",
            "renameat2",
        ],
        false => &["mkfifoat", "mknodat"],
    };
    let modes = [
        "linkat",
        "symlinkat",
        "freopen",
        "mkfifo",
        "mknod",
        "mkostemp",
        "mkstemps",
        "mkostemps",
    ]
    .iter()
    .chain(&changed)
    .chain(host);
    scratch.plan(&root);
    let (store, workspace) = (scratch.store(), store::workspace(&root));
    let (mut purities, mut expected) = (Vec::new(), Vec::new());
    for mode in modes {
        fs::write(root.join("mode"), mode).unwrap();
        let (built, _) = scratch.build(&root);
        let run = built.done().find(|done| done.run).unwrap();
        let key = store::key(&run.invocation, &run.observed);
        let recorded = (store.result(&store::local(&key, &workspace))).or_else(|| store.result(&key));
        purities.push((*mode, recorded.unwrap().purity));
        // The one path below `out/` that the mode wrote. `remove` leaves none.
        let names = fs::read_dir(root.join("out"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name());
        let named = |name: &String| *name == **mode || name.starts_with(&format!("{mode}."));
        let path = names.map(|name| name.into_string().unwrap()).find(named);
        let path = path.unwrap_or_else(|| mode.to_string());
        expected.push((
            *mode,
            store::Purity::Local(format!("`build_script_build` wrote `out/{path}`")),
        ));
    }
    assert_eq!(purities, expected);
}

/// Contract: each call of the C library that reads a file, lists a directory, or asks for the access of a path makes the
/// path an input of the run. So a change of the path runs the script again, and the reason names it. Catches a call with
/// no hook: the next build then gives the result of other inputs. Also catches a hook of `freopen` that loses the stream
/// of a `Cargo.toml` of the package that subrosa does not generate. Oracle: the fixture, by hand: each call looks at its
/// own path.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn each_call_that_looks_at_a_path_makes_it_an_input_of_the_run() {
    use events::Why;
    let scratch = Scratch::new();
    let mut calls = vec![("freopen", "in/freopen/Cargo.toml"), ("scandir", "in/scandir/")];
    if scratch.gnu_fixture() {
        calls.extend([
            ("freopen64", "in/freopen64/Cargo.toml"),
            ("scandir64", "in/scandir64/"),
            ("scandirat", "in/scandirat/"),
            ("scandirat64", "in/scandirat64/"),
            ("eaccess", "in/eaccess"),
            ("euidaccess", "in/euidaccess"),
        ]);
    }
    let lines: String = calls.iter().map(|(call, path)| format!("{call} {path}\n")).collect();
    let files = [
        ("subrosa.toml", "[package]\nname = \"looks\"\n"),
        ("build.rs", include_str!("../../tests/fixtures/tracer/looks.rs")),
        ("src/lib.rs", ""),
        ("calls", &lines),
        ("in/freopen/Cargo.toml", "one"),
        ("in/freopen64/Cargo.toml", "one"),
    ];
    let root = scratch.write("looks", &files);
    for (_, directory) in calls.iter().filter(|(_, path)| path.ends_with('/')) {
        fs::create_dir(root.join(directory)).unwrap();
    }
    scratch.plan(&root);
    scratch.build(&root);
    for (_, path) in calls {
        let new = if path.ends_with('/') { "new" } else { "" };
        fs::write(root.join(format!("{path}{new}")), "two").unwrap();
        let (changed, _) = scratch.run(&root, Mode::Build);
        assert_eq!(reasons(&changed), [("build-script-build", Why::File(path.to_owned()))]);
    }
}

/// Contract: each open of the C library that creates a file under the tracer gives the file the mode of its call. The
/// mode is a variadic argument, which arm64 macOS passes on the stack and Linux in a register. Catches a hook that
/// reads the mode from the wrong place, or passes none. Oracle: the fixture creates each file with the mode 0o600, by
/// hand, which no usual umask changes.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_traced_open_gives_a_new_file_the_mode_of_its_call() {
    use std::os::unix::fs::PermissionsExt as _;
    let scratch = Scratch::new();
    let root = scratch.write(
        "modes",
        &[
            ("subrosa.toml", "[package]\nname = \"modes\"\n"),
            ("build.rs", include_str!("../../tests/fixtures/tracer/modes.rs")),
            ("src/lib.rs", ""),
        ],
    );
    scratch.plan(&root);
    scratch.build(&root);
    let mut modes: Vec<(String, u32)> = (fs::read_dir(root.join("out")).unwrap())
        .map(|entry| {
            let entry = entry.unwrap();
            let mode = entry.metadata().unwrap().permissions().mode() & 0o777;
            (entry.file_name().into_string().unwrap(), mode)
        })
        .collect();
    modes.sort();
    let mut expected = vec!["open", "openat", "std"];
    if scratch.gnu_fixture() {
        expected.insert(2, "openat64");
    }
    let expected: Vec<(String, u32)> = expected.into_iter().map(|name| (name.to_owned(), 0o600)).collect();
    assert_eq!(modes, expected);
}

/// Contract: a hard link of a file
/// of the workspace keeps the file an input of the run. The late-read check takes the modification time of the file in
/// place of its change time, which the link moved. So the first build passes and keeps its result, a warm build runs
/// nothing, and a replace of the file runs the script again, and the library, whose `OUT_DIR` holds the new bytes. A
/// replace of another writer while the script runs, after its link, fails the build with SR5032 and keeps no result.
/// Catches the source of a link taken as a plain read, whose new change time fails the first build (SR5032), a source
/// taken as a write, which is no input, and a linked file whose each change counts as a change of the build. Oracle:
/// the fixture, by hand: each script links `input.txt` into `OUT_DIR`. The script of `held` then writes `linked`, and
/// waits up to 30 s for other bytes in `input.txt`. `programs_that_the_tracer_cannot_enter_run_under_sr`
/// (`tests/build/compat.rs`) checks the event of a link of a static program.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_hard_link_of_an_input_keeps_it_an_input_and_is_no_change_of_another_writer() {
    use events::Why;
    let scratch = Scratch::new();
    let link = "let out = std::path::PathBuf::from(std::env::var(\"OUT_DIR\").unwrap());\n    \
                std::fs::hard_link(\"input.txt\", out.join(\"input\")).unwrap();\n";
    let linked = scratch.dir.join("linked");
    let hold = format!(
        "    std::fs::write({linked:?}, \"\").unwrap();\n    let start = std::time::Instant::now();\n    \
         while std::fs::read(\"input.txt\").unwrap() == b\"one\" && start.elapsed().as_secs() < 30 {{\n        \
         std::thread::sleep(std::time::Duration::from_millis(10));\n    }}\n"
    );
    let workspace = |name: &str, script: &str| {
        let manifest = format!("[package]\nname = \"{name}\"\n");
        let files = [
            ("subrosa.toml", manifest.as_str()),
            ("build.rs", script),
            ("src/lib.rs", ""),
            ("input.txt", "one"),
        ];
        let root = scratch.write(name, &files);
        scratch.plan(&root);
        root
    };
    // A replace, as an editor saves: a new file takes the name. The store sealed the old file, which `OUT_DIR` holds.
    let replace = |root: &Path| {
        let new = root.with_extension("new");
        fs::write(&new, "two").unwrap();
        fs::rename(&new, root.join("input.txt")).unwrap();
    };
    let root = workspace("linkin", &format!("fn main() {{\n    {link}}}\n"));
    let (first, _) = scratch.run(&root, Mode::Build);
    let codes: Vec<&str> = first.warnings.iter().map(|warning| warning.code).collect();
    assert_eq!((codes, first.stale.is_none()), (vec![], true));
    let (_, warm) = scratch.build(&root);
    assert_eq!(warm, Vec::<String>::new());
    replace(&root);
    let (replaced, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(
        (processes, reasons(&replaced)),
        (
            vec!["build_script_build".to_owned(), "rustc".to_owned()],
            vec![
                ("build-script-build", Why::File("input.txt".to_owned())),
                ("linkin", Why::Output("build-script-build".to_owned())),
            ]
        )
    );

    let held = workspace("held", &format!("fn main() {{\n    {link}{hold}}}\n"));
    let writer = std::thread::spawn({
        let held = held.clone();
        move || {
            let start = std::time::Instant::now();
            while !linked.exists() && start.elapsed().as_secs() < 60 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            replace(&held);
        }
    });
    let (build, _) = scratch.run(&held, Mode::Build);
    writer.join().unwrap();
    let drift: Vec<&str> = (build.warnings.iter())
        .filter(|warning| warning.code == "SR5012")
        .map(|warning| warning.message.as_str())
        .collect();
    let stale = build.stale.as_ref().map(|stale| (stale.code, stale.message.as_str()));
    assert_eq!(
        (drift, stale),
        (
            vec!["`input.txt` changed while the build script of `held` ran"],
            Some(("SR5032", "`input.txt` changed while subrosa used it"))
        )
    );
    // The bytes of `input.txt` are those of the replace, so only a run with no result runs again.
    let (_, again) = scratch.run(&held, Mode::Build);
    assert!(again.contains(&"build_script_build".to_owned()), "{again:?}");
}

/// Contract: the seal of the output of a build-script run gives each file with another name
/// a file of its own. A script that hard-links a file of the workspace into `OUT_DIR` thus leaves that file writable,
/// and an edit of it leaves the sealed bytes as they were. Catches a seal that makes the shared file read-only, which
/// makes the file of the user read-only, and a store file that changes with each edit of the user. Oracle: the
/// fixture, by hand: the script links `input.txt` into `OUT_DIR`, and the store holds it as `input`.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn the_seal_gives_a_file_that_a_build_script_linked_a_file_of_its_own() {
    let scratch = Scratch::new();
    let script = "fn main() {\n    let out = std::path::PathBuf::from(std::env::var(\"OUT_DIR\").unwrap());\n    \
                  std::fs::hard_link(\"input.txt\", out.join(\"input\")).unwrap();\n}\n";
    let files = [
        ("subrosa.toml", "[package]\nname = \"sealed\"\n"),
        ("build.rs", script),
        ("src/lib.rs", ""),
        ("input.txt", "one"),
    ];
    let root = scratch.write("sealed", &files);
    scratch.plan(&root);
    let (outcome, _) = scratch.build(&root);
    let run = outcome.done().find(|done| done.run).unwrap();
    let (mut dirs, mut stored) = (vec![scratch.store().path(&run.dir)], Vec::new());
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => dirs.push(path),
                false if path.file_name().is_some_and(|name| name == "input") => stored.push(path),
                false => {}
            }
        }
    }
    let [stored] = &stored[..] else { panic!("{stored:?}") };
    let input = root.join("input.txt");
    let readonly = |path: &Path| fs::metadata(path).unwrap().permissions().readonly();
    let state = (readonly(&input), readonly(stored), crate::sys::fs::same(&input, stored));
    assert_eq!(state, (false, true, false));
    fs::write(&input, "edited").unwrap();
    assert_eq!(fs::read_to_string(stored).unwrap(), "one");
}

/// A package whose build script starts itself as its child, then puts a directory in place of the record of the child.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const HIDDEN: &[(&str, &str)] = &[
    ("subrosa.toml", "[package]\nname = \"hidden\"\n"),
    (
        "build.rs",
        "use std::{env, fs, process::Command};\n\nfn main() {\n    if env::args().len() > 1 {\n        return;\n    }\n    \
         assert!(Command::new(env::current_exe().unwrap()).arg(\"child\").status().unwrap().success());\n    \
         let dir = env::temp_dir().parent().unwrap().join(\"reports\");\n    \
         for entry in fs::read_dir(dir).unwrap().flatten() {\n        \
         if entry.file_name().to_string_lossy().split_once('.').is_some_and(|(_, token)| token.starts_with(\"0.\")) {\n            \
         fs::remove_file(entry.path()).unwrap();\n            \
         fs::create_dir(entry.path()).unwrap();\n        }\n    }\n}\n",
    ),
    ("src/lib.rs", "pub fn hidden() {}\n"),
];

/// Contract: a record that exists but does not read leaves its run impure. The run keeps no
/// result, and the next build runs it again and states why. Catches unreadable records treated as missing program
/// records. That mistake retains a tool-bound result keyed only by the program. Oracle: the fixture, by hand. A read
/// of a directory fails with EISDIR, which is 21 on Linux and on macOS.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_record_that_does_not_read_keeps_no_result() {
    use events::Why;
    let scratch = Scratch::new();
    let root = scratch.write("hidden", HIDDEN);
    scratch.plan(&root);
    scratch.build(&root);
    let (again, processes) = scratch.run(&root, Mode::Build);
    let why = Why::Impure("its trace does not read: Is a directory (os error 21)".to_owned());
    assert_eq!(
        (processes, reasons(&again)),
        (vec!["build_script_build".to_owned()], vec![("build-script-build", why)])
    );
}

/// A build script checks an absent path of about 3,600 bytes 80,000 times: about 290 MB of events, past the bound of a
/// record (256 MiB).
const FULL: &[(&str, &str)] = &[
    ("subrosa.toml", "[package]\nname = \"full\"\n"),
    (
        "build.rs",
        "use std::path::Path;\n\nfn main() {\n    let part = \"x\".repeat(200);\n    \
         let path = format!(\"absent/{}\", vec![part.as_str(); 18].join(\"/\"));\n    for _ in 0..80_000 {\n        \
         assert!(!Path::new(&path).exists());\n    }\n}\n",
    ),
    ("src/lib.rs", "pub fn full() {}\n"),
];

/// Contract: a record that reaches its bound misses each later event. The run keeps no
/// result, and the next build runs it again and states why. Catches a reservation past the bound, which writes past
/// the view of the record, and a full record that drops its events and still looks whole. Oracle: the fixture, by
/// hand: its events take more bytes than the bound of a record.
#[test]
fn a_record_that_reaches_its_bound_keeps_no_result() {
    use events::Why;
    let scratch = Scratch::new();
    let root = scratch.write("full", FULL);
    scratch.plan(&root);
    scratch.build(&root);
    let (again, processes) = scratch.run(&root, Mode::Build);
    let program = format!("build_script_build{}", std::env::consts::EXE_SUFFIX);
    let why = Why::Impure(format!("the record of `{program}` misses an event"));
    assert_eq!(
        (processes, reasons(&again)),
        (vec![program], vec![("build-script-build", why)])
    );
}

/// The project of a build script that starts itself as a child, which reads `input.txt`, and does then what `mode`
/// says (`tests/fixtures/tracer/lingered.rs`).
fn lingered(scratch: &Scratch, mode: &str) -> PathBuf {
    let files = [
        ("subrosa.toml", "[package]\nname = \"lingered\"\n"),
        ("build.rs", include_str!("../../tests/fixtures/tracer/lingered.rs")),
        ("src/lib.rs", ""),
        ("input.txt", "one"),
        ("mode", mode),
    ];
    let root = scratch.write("lingered", &files);
    scratch.plan(&root);
    root
}

/// Contract: a process that the tree kills at the end
/// of the linger, after its first process ended, keeps the run tracked: its record holds each of its events. The next
/// build runs nothing, and a change of a file that only that process read runs the script again. Catches events that a
/// kill loses, such as those of a buffer of the process, and a record of a killed process taken as one that ended
/// before its record, which keeps no result. Oracle: the fixture, by hand: the child reads `input.txt`, and waits past
/// the linger.
#[test]
fn a_process_that_the_tree_kills_after_the_linger_keeps_the_run_tracked() {
    use events::Why;
    let scratch = Scratch::new();
    let root = lingered(&scratch, "linger");
    let (first, _) = scratch.build(&root);
    let script = first.done().find(|done| done.run).unwrap();
    assert_eq!(script.impure, None);
    let (warm, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(processes, Vec::<String>::new(), "{:?}", reasons(&warm));
    warm.outcome.unwrap();
    fs::write(root.join("input.txt"), "two").unwrap();
    let (changed, _) = scratch.run(&root, Mode::Build);
    assert_eq!(
        reasons(&changed),
        [
            ("build-script-build", Why::File("input.txt".to_owned())),
            ("lingered", Why::Output("build-script-build".to_owned())),
        ]
    );
}

/// Contract: `VCTIP.EXE`, which `cl.exe` or `link.exe` starts to send telemetry to Microsoft, is no part of the run. A
/// change of a file that only it read runs nothing. Catches a link that keys the cache of the telemetry service: another
/// helper wrote that cache during a build, and the build failed with SR5032 (CI on Windows, 2026-12-23). Oracle: the
/// fixture, by hand: only the helper reads `input.txt`.
#[test]
fn the_telemetry_helper_of_microsoft_is_no_part_of_a_run() {
    let scratch = Scratch::new();
    let root = lingered(&scratch, "telemetry");
    scratch.build(&root);
    fs::write(root.join("input.txt"), "two").unwrap();
    let (changed, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(processes, Vec::<String>::new(), "{:?}", reasons(&changed));
}

/// Contract: a call that can write a path has its event in the record before the call, and
/// its end after it. So a kill inside such a call, also the kill at the end of the linger, keeps the write: the run
/// keeps a local result whose reason names the path, and the next build runs nothing. Catches an event of a write that
/// the tracer adds after the call: a kill between the two loses the write. Also catches a cut write that loses the
/// result: the linker of Microsoft leaves a telemetry helper, and each link whose helper met the kill in a write ran
/// again in the next build. Oracle: the fixture, by hand: the child opens `../cut` to write, and that open waits until
/// the kill. No other process of the run writes `../cut`.
#[test]
fn a_kill_inside_a_call_that_can_write_keeps_the_write_and_the_result() {
    let scratch = Scratch::new();
    // The top of a checkout, so each host names `../cut` relative to the root.
    fs::create_dir(scratch.dir.join(".git")).unwrap();
    let root = lingered(&scratch, "cut");
    let cut = scratch.dir.join("cut");
    match cfg!(windows) {
        true => fs::write(&cut, "").unwrap(),
        false => assert!(
            std::process::Command::new("mkfifo")
                .arg(&cut)
                .status()
                .unwrap()
                .success()
        ),
    }
    let (first, _) = scratch.build(&root);
    let script = first.done().find(|done| done.run).unwrap();
    let key = store::local(
        &store::key(&script.invocation, &script.observed),
        &store::workspace(&root),
    );
    let program = format!("build_script_build{}", std::env::consts::EXE_SUFFIX);
    let wrote = store::Purity::Local(format!("`{program}` wrote `../cut`"));
    assert_eq!(scratch.store().result(&key).map(|result| result.purity), Some(wrote));
    let (warm, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(processes, Vec::<String>::new(), "{:?}", reasons(&warm));
}

/// Contract: a record with no end, of a process that the tree did not kill at the end of the
/// linger, keeps no result: the process crashed. Catches a reader that takes each record with no end as whole once its
/// events are in it. Oracle: the fixture, by hand: the child ends at once after its read, through a call that the
/// tracer does not see, and the script waits for it.
#[test]
fn a_process_that_crashes_keeps_no_result() {
    let scratch = Scratch::new();
    let root = lingered(&scratch, "crash");
    let (first, _) = scratch.build(&root);
    let script = first.done().find(|done| done.run).unwrap();
    let program = format!("build_script_build{}", std::env::consts::EXE_SUFFIX);
    assert_eq!(script.impure, Some(format!("`{program}` ended before its record")));
}

/// A build script checks a 300-byte name, longer than each host permits. It also checks a path through
/// self-referencing symlink `loop`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const NAMELESS: &[(&str, &str)] = &[
    ("subrosa.toml", "[package]\nname = \"nameless\"\n"),
    (
        "build.rs",
        "use std::path::Path;\n\nfn main() {\n    assert!(!Path::new(&\"n\".repeat(300)).exists());\n    \
         assert!(!Path::new(\"loop/x\").exists());\n}\n",
    ),
    ("src/lib.rs", "pub fn nameless() {}\n"),
];

/// Contract: unsuccessful lookups key absent paths. This includes
/// overlong names and symlink loops. The run keeps its result, and the next build runs nothing. Catches unsuccessful
/// lookups recorded as existing paths, which fail kind reads with SR0012. Also catches tracer-engine disagreement
/// that causes drift and prevents result records. Oracle: the fixture, by hand. Linux and macOS allow at most 255
/// bytes in a name, and a lookup through a symlink to itself fails with ELOOP.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_lookup_that_names_no_entry_keys_an_absent_path() {
    let scratch = Scratch::new();
    let root = scratch.write("nameless", NAMELESS);
    std::os::unix::fs::symlink("loop", root.join("loop")).unwrap();
    scratch.plan(&root);
    scratch.build(&root);
    let (_, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(processes, Vec::<String>::new());
}

/// Contract: a lookup that the host refused keys the class of the refusal, which the stat of
/// subrosa gives again: no access below a parent with no search right, and the kind, the mode, and the change time of a
/// path whose own rights refused the process. The run keeps its result, the next build runs nothing, and a change of
/// either right runs the script again. Catches a refusal recorded as a path that exists, whose kind read fails the
/// build with SR0012, a refusal recorded as no entry, which a later search right does not change, and a refusal of the
/// rights of a path recorded as its kind, which a later read right does not change. Oracle: the fixture, by hand.
/// `../closed` has no search right (mode 600), and `../unreadable` has the mode 000. So a user that is not root gets
/// `EACCES` for a lookup of `../closed/x` and for an open of `../unreadable`, which the test checks first. A kept
/// fixture can be removed, because the directory can be listed.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_lookup_that_the_host_refused_keys_the_class_of_the_refusal() {
    use events::Why;
    use std::os::unix::fs::PermissionsExt as _;
    let scratch = Scratch::new();
    let script = "fn main() {\n    assert!(!std::path::Path::new(\"../closed/x\").exists());\n    \
                  let _readable = std::fs::read(\"../unreadable\").is_ok();\n}\n";
    let files = [
        ("subrosa.toml", "[package]\nname = \"closed\"\n"),
        ("build.rs", script),
        ("src/lib.rs", ""),
    ];
    let root = scratch.write("lookup", &files);
    let (closed, unreadable) = (scratch.dir.join("closed"), scratch.dir.join("unreadable"));
    fs::create_dir(&closed).unwrap();
    fs::write(&unreadable, "").unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    let refused = [
        fs::metadata(closed.join("x")).unwrap_err().kind(),
        fs::File::open(&unreadable).unwrap_err().kind(),
    ];
    assert_eq!(
        refused,
        [std::io::ErrorKind::PermissionDenied; 2],
        "the test runs as a user that is not root"
    );
    scratch.plan(&root);
    let (first, _) = scratch.build(&root);
    let script = first.done().find(|done| done.run).unwrap();
    assert_eq!(script.impure, None);
    let (_, warm) = scratch.build(&root);
    assert_eq!(warm, Vec::<String>::new());
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).unwrap();
    let (readable, _) = scratch.run(&root, Mode::Build);
    assert_eq!(
        reasons(&readable),
        [("build-script-build", Why::File("../unreadable".into()))]
    );
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    let (opened, _) = scratch.run(&root, Mode::Build);
    assert_eq!(
        reasons(&opened),
        [("build-script-build", Why::File("../closed/x".into()))]
    );
}

/// Contract: on Windows, an open that the rights of a path refuse keys the kind, the attributes, and the change time of
/// the path (`Metadata::changed`), which a change of those rights moves. The run keeps its result, the next build
/// runs nothing, and the removal of the refusal runs the script again. Catches a refusal taken as a gap, which made
/// each such run impure, and a key that a change of the rights does not move. Oracle: the fixture, by hand. `icacls`
/// gives `../unreadable` an ACE that denies everyone (`*S-1-1-0`) the read of its data (`RD`), so its open fails with
/// `PermissionDenied`, which the test checks first, and its attributes stay readable.
#[cfg(windows)]
#[test]
fn an_open_that_the_rights_of_a_path_refuse_keys_its_change_time() {
    use events::Why;
    let scratch = Scratch::new();
    let files = [
        ("subrosa.toml", "[package]\nname = \"rights\"\n"),
        (
            "build.rs",
            "fn main() {\n    let _readable = std::fs::read(\"../unreadable\").is_ok();\n}\n",
        ),
        ("src/lib.rs", ""),
    ];
    let root = scratch.write("rights", &files);
    let unreadable = scratch.dir.join("unreadable");
    fs::write(&unreadable, "").unwrap();
    let icacls = |args: &[&str]| {
        let output = std::process::Command::new("icacls")
            .arg(&unreadable)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    icacls(&["/deny", "*S-1-1-0:(RD)"]);
    assert_eq!(
        fs::File::open(&unreadable).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    scratch.plan(&root);
    let (first, _) = scratch.build(&root);
    let script = first.done().find(|done| done.run).unwrap();
    assert_eq!(script.impure, None);
    let (_, warm) = scratch.build(&root);
    assert_eq!(warm, Vec::<String>::new());
    icacls(&["/remove:d", "*S-1-1-0"]);
    let (readable, _) = scratch.run(&root, Mode::Build);
    // The tracer of Windows names the path that the kernel opened: absolute, with the long name of each part, as
    // `canonicalize` gives it after its prefix `\\?\`. `TEMP` can hold a short name, such as `ADMINI~1`.
    let opened = fs::canonicalize(&unreadable).unwrap();
    let opened = opened.to_str().unwrap().strip_prefix(r"\\?\").unwrap().to_owned();
    assert_eq!(reasons(&readable), [("build-script-build", Why::File(opened))]);
}

/// Contract: on Windows, a lookup of a name that Windows refuses as invalid keys no entry, as the stat of subrosa takes
/// it. CMake looks up such names, as `GNUInstallDirs.cmake:532:EVAL`, which Windows reads as a stream of a file. The
/// run keeps its result, and the next build runs nothing. Catches the status of the refusal taken as a gap, which makes
/// each run of CMake impure. Oracle: the fixture, by hand, with a name of the form that CMake looks up.
#[cfg(windows)]
#[test]
fn a_lookup_of_a_name_that_windows_refuses_keys_no_entry() {
    let scratch = Scratch::new();
    let files = [
        ("subrosa.toml", "[package]\nname = \"refused\"\n"),
        (
            "build.rs",
            "fn main() {\n    assert!(!std::path::Path::new(\"build.rs:532:EVAL\").exists());\n}\n",
        ),
        ("src/lib.rs", ""),
    ];
    let root = scratch.write("refused", &files);
    scratch.plan(&root);
    let (first, _) = scratch.build(&root);
    let script = first.done().find(|done| done.run).unwrap();
    assert_eq!(script.impure, None);
    let (_, warm) = scratch.build(&root);
    assert_eq!(warm, Vec::<String>::new());
}

/// A build-script thread checks absent paths `probe/0`, `probe/1`, and so on. After each lookup, it writes the number
/// to `report`. Then it starts itself in its own place, while the thread runs.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const RACE: &[(&str, &str)] = &[
    ("subrosa.toml", "[package]\nname = \"race\"\n"),
    (
        "build.rs",
        "use std::{env, fs, io::Write, os::unix::process::CommandExt, path::Path, process::Command, thread};\n\n\
         fn main() {\n    if env::args().len() > 1 {\n        return;\n    }\n    \
         let mut report = fs::File::create(\"report\").unwrap();\n    \
         let (ready, started) = std::sync::mpsc::sync_channel(0);\n    thread::spawn(move || {\n        \
         for n in 0.. {\n            assert!(!Path::new(&format!(\"probe/{n}\")).exists());\n            \
         writeln!(report, \"{n}\").unwrap();\n            if n == 0 { ready.send(()).unwrap(); }\n        }\n    });\n    \
         started.recv().unwrap();\n    \
         thread::sleep(std::time::Duration::from_millis(5));\n    \
         panic!(\"{}\", Command::new(env::current_exe().unwrap()).arg(\"after\").exec());\n}\n",
    ),
    ("src/lib.rs", "pub fn race() {}\n"),
];

/// Contract: records include every thread's events. This includes events
/// during another thread's image replacement. The worker reports its first lookup before image replacement can start.
/// Each event is in the record once its writer stores it, also while another thread starts a program in the place of
/// the image. Catches events that a thread loses while the image starts a program, and a record that ends at the
/// start and omits them. Oracle: the fixture, by hand. The thread reports each number after its lookup. The last number
/// therefore identifies a path examined during self-start. The start takes about a millisecond, in which the thread
/// looks for many paths.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn an_event_while_the_image_starts_another_program_is_in_the_trace() {
    use events::Why;
    let scratch = Scratch::new();
    let root = scratch.write("race", RACE);
    scratch.plan(&root);
    scratch.build(&root);
    let report = fs::read_to_string(root.join("report")).unwrap();
    let last = format!("probe/{}", report.lines().last().unwrap());
    fs::create_dir(root.join("probe")).unwrap();
    fs::write(root.join(&last), "").unwrap();
    let (again, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(processes, ["build_script_build"]);
    let reasons = reasons(&again);
    assert!(
        matches!(&reasons[..], [("build-script-build", Why::File(name))] if name.ends_with(&last)),
        "{last}: {reasons:?}"
    );
}

/// Contract (`tracer/src/lib.rs`, the module `blake3`): the BLAKE3 text that `build.rs` compiles into the tracer is the
/// text of rscrypto, the one source of the cryptography of subrosa. Catches a move of rscrypto that changes the text
/// while the copy of the tracer keeps the old one. Oracle: rscrypto.
#[test]
fn the_tracer_copy_of_the_blake3_text_is_that_of_rscrypto() {
    assert!(
        include_str!("../../tracer/src/blake3.rs") == rscrypto::hashes::expert::BLAKE3_PORTABLE_SOURCE,
        "copy `rscrypto::hashes::expert::BLAKE3_PORTABLE_SOURCE` into tracer/src/blake3.rs"
    );
}

/// Contract: failed exec calls preserve the process environment across threads.
/// Catches temporary process-wide replacement with a child environment whose storage can expire.
/// Oracle: both missing programs return ENOENT. No trace token appears during or after either call.
/// Successful calls keep child variables, native PATH search, shell fallback, and the trace of each child read.
/// A linker inherits user loader settings (`execvp`). Inheriting private settings (`execv`) causes spurious warnings.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn failed_exec_calls_preserve_the_environment_for_other_threads() {
    use std::os::unix::fs::PermissionsExt as _;

    let scratch = Scratch::new();
    let root = scratch.write(
        "exec-environment",
        &[
            ("subrosa.toml", "[package]\nname = \"exec-environment\"\n"),
            (
                "build.rs",
                include_str!("../../tests/fixtures/tracer/exec_environment.rs"),
            ),
            ("src/lib.rs", "pub const VALUE: u32 = 1;\n"),
        ],
    );
    fs::write(root.parent().unwrap().join("exec-value"), b"stable").unwrap();
    for mode in ["execv", "execvp"] {
        fs::write(root.parent().unwrap().join(format!("{mode}-child")), b"child").unwrap();
    }
    scratch.plan(&root);
    let (built, _) = scratch.build(&root);
    let script = built.done().find(|action| action.run).unwrap();
    let observed = record(&scratch.store(), script).observed;
    let mut paths: Vec<&str> = observed
        .paths
        .iter()
        .filter(|(_, look, _)| *look == Look::Content)
        .map(|(path, ..)| path.to_str().unwrap())
        .filter(|path| path.ends_with("exec-value") || path.ends_with("-child"))
        .collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        ["../exec-value", "../execv-child", "../execvp-child"],
        "{:?}",
        script.impure
    );

    // The native shell starts after its file appears. A protected shell cannot supply a cache record on macOS.
    let fallback = root.join("fallback");
    fs::write(&fallback, "printf '%s\\n' \"$EXEC_KEEP:$1\" > \"$EXEC_OUT\"\nexit 17\n").unwrap();
    fs::set_permissions(&fallback, fs::Permissions::from_mode(0o755)).unwrap();
    let (built, _) = scratch.run(&root, Mode::Build);
    assert!(built.outcome.is_ok(), "{:?}", built.report.rendered);
    assert!(reasons(&built).iter().any(|(name, _)| *name == "build-script-build"));
}

/// Contract: variadic exec calls accept the same argument count as native exec.
/// Catches a tracer limit of 1,023 arguments before the native byte limit applies.
/// Oracle: each child checks 1,024 arguments and returns 42. The explicit environment keeps its sentinel.
#[cfg(target_os = "linux")]
#[test]
fn variadic_exec_lists_can_exceed_the_stack_buffer() {
    let script = include_str!("../../tests/fixtures/tracer/variadic.rs").replace("/* rest */", &"arg,".repeat(1023));
    let scratch = Scratch::new();
    let root = scratch.write(
        "variadic",
        &[
            ("subrosa.toml", "[package]\nname = \"variadic\"\n"),
            ("build.rs", &script),
            ("src/lib.rs", "pub const VALUE: u32 = 1;\n"),
        ],
    );
    scratch.plan(&root);
    scratch.build(&root);
    assert_eq!(
        fs::read(root.join("variadic-report")).unwrap(),
        b"execl 42\nexeclp 42\nexecle 42\n"
    );
}

/// A build-script thread alternates between the two directories of [`deep`]. In each directory, it waits for the
/// script to check relative path `x`. Then the thread changes between them with no end, while the script looks for
/// `x` for 50 ms.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MOVES: &[(&str, &str)] = &[
    ("subrosa.toml", "[package]\nname = \"moves\"\n"),
    (
        "build.rs",
        "use std::{env, path::Path, sync::Barrier, thread, time::{Duration, Instant}};\n\n\
         static TURN: Barrier = Barrier::new(2);\n\nfn main() {\n    \
         let root = env::current_dir().unwrap();\n    \
         let one = root.join(format!(\"one/{}/{}\", \"d\".repeat(200), \"e\".repeat(200)));\n    \
         let two = root.join(format!(\"two/{}/{}\", \"f\".repeat(150), \"g\".repeat(240)));\n    \
         thread::spawn(move || {\n        for dir in [&one, &two] {\n            \
         env::set_current_dir(dir).unwrap();\n            TURN.wait();\n            TURN.wait();\n        }\n        \
         loop {\n            env::set_current_dir(&one).unwrap();\n            \
         env::set_current_dir(&two).unwrap();\n        }\n    });\n    \
         for _ in 0..2 {\n        TURN.wait();\n        assert!(!Path::new(\"x\").exists());\n        TURN.wait();\n    }\n    \
         let end = Instant::now() + Duration::from_millis(50);\n    while Instant::now() < end {\n        \
         assert!(!Path::new(\"x\").exists());\n    }\n}\n",
    ),
    ("src/lib.rs", "pub fn moves() {}\n"),
];

/// The two directories of [`MOVES`]. Their lengths differ, and after the first `/` no byte of one is in the other, so a
/// part of each names neither.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn deep() -> [String; 2] {
    [
        format!("one/{}/{}", "d".repeat(200), "e".repeat(200)),
        format!("two/{}/{}", "f".repeat(150), "g".repeat(240)),
    ]
}

/// Contract: relative paths use the working directory before or after
/// another thread's change. They never combine both directories. Catches directory reads overlapping another thread's
/// writes. Such races can record unexamined paths, omit examined inputs, or produce unreadable records. Also catches
/// a change of another thread that a later look does not see. Oracle: the fixture, by hand. The script checks `x`
/// while the thread waits in each directory. Both directories therefore appear in the trace even under host load.
/// Each later look resolves in one of the two directories, where `x` does not exist. A run with no gap keeps its
/// result, so the next build runs nothing.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_relative_path_names_one_working_directory_while_another_thread_moves() {
    let scratch = Scratch::new();
    let root = scratch.write("moves", MOVES);
    for dir in deep() {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    scratch.plan(&root);
    let (built, _) = scratch.build(&root);
    let store = scratch.store();
    let script = built.done().find(|done| done.run).unwrap();
    let observed = record(&store, script).observed;
    let mut probes: Vec<&str> = (observed.paths.iter())
        .map(|(path, _, _)| path.to_str().unwrap())
        .filter(|path| path.ends_with("/x"))
        .collect();
    probes.sort_unstable();
    assert_eq!(probes, deep().map(|dir| dir + "/x"));
    let (_, processes) = scratch.run(&root, Mode::Build);
    assert_eq!(processes, Vec::<String>::new());
}

/// A build script reads the temporary directory and attempts `sr-maybe` by name. It also searches `PATH` directories
/// for `sr-which`, as the `which` crate does. `PATH` finds each or does not find it. It also looks for `sr-maybe` and
/// `sr-near` in its package directory, which is no directory of `PATH`.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
const SEARCH: &[(&str, &str)] = &[
    ("subrosa.toml", "[package]\nname = \"probe\"\n"),
    (
        "build.rs",
        "fn main() {\n    let _ = std::env::temp_dir();\n    let _ = std::path::Path::new(\"sr-maybe\").exists();\n    \
         let _ = std::process::Command::new(\"sr-maybe\").status();\n    \
         let name = format!(\"sr-which{}\", std::env::consts::EXE_SUFFIX);\n    \
         let path = std::env::var_os(\"PATH\").unwrap_or_default();\n    \
         let _ = std::env::split_paths(&path).any(|dir| dir.join(&name).is_file());\n    \
         let _ = std::path::Path::new(&name.replace(\"which\", \"near\")).is_file();\n}\n",
    ),
    ("src/lib.rs", "pub fn probe() {}\n"),
];

/// Contract: program searches key the name's resolution, including
/// absence. They do not key `PATH` itself. No trace keys `PATH` or the temporary directory, which rustc and build
/// scripts read. A `PATH` that moves no program, and another temporary directory of the host, start nothing again. A
/// newly found program of that name reruns the build script. Covers starts by name and explicit searches through
/// `PATH` directories. A path that a run examined outside `PATH` keys no search, and a search keys apart from a path
/// of the same name. Catches keys containing `PATH` or `TMPDIR`, which cause rebuilds between shells. Catches unkeyed
/// searches retaining stale results after tools appear, including searches hidden by same-name path observations.
/// Also catches paths outside `PATH` incorrectly keyed as searches, which rerun scripts when matching programs appear
/// on `PATH`. Oracle: the fixture, by hand. After the first builds, the test builds `sr-near`, `sr-maybe`, then
/// `sr-which`, each a program that exits 0, into a new directory first on `PATH`. No run examined that directory, so
/// only a search finds it, and no run searched for `sr-near`. On Unix, `sr-maybe` first has no right to run. The search
/// passes over it, and the right changes the answer.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn a_search_keys_where_a_name_leads_and_not_the_value_of_path() {
    use events::Why;
    let mut scratch = Scratch::new();
    let variable = if cfg!(windows) { "TMP" } else { "TMPDIR" };
    scratch.env.vars.remove(variable);
    let temporary = scratch.dir.join("tmp");
    fs::create_dir(&temporary).unwrap();
    let first = |scratch: &mut Scratch, dir: PathBuf| {
        let dirs = std::iter::once(dir).chain(std::env::split_paths(&scratch.env.vars["PATH"]).collect::<Vec<_>>());
        let path = std::env::join_paths(dirs).unwrap().into_string().unwrap();
        scratch.env.vars.insert("PATH".to_owned(), path);
    };
    let root = scratch.write("search", SEARCH);
    scratch.plan(&root);
    scratch.build(&root);
    let (_, processes) = scratch.build(&root);
    assert_eq!(processes, Vec::<String>::new());
    let nothing = scratch.dir.join("nothing-here");
    first(&mut scratch, nothing);
    scratch
        .env
        .vars
        .insert(variable.to_owned(), temporary.display().to_string());
    let (_, processes) = scratch.build(&root);
    assert_eq!(processes, Vec::<String>::new());
    let (source, rustc) = (scratch.dir.join("maybe.rs"), scratch.toolchain().rustc);
    fs::write(&source, "fn main() {}\n").unwrap();
    for program in ["sr-near", "sr-maybe", "sr-which"] {
        let dir = scratch.dir.join(program);
        fs::create_dir(&dir).unwrap();
        let file = dir.join(format!("{program}{}", std::env::consts::EXE_SUFFIX));
        let built = Command::new(&rustc).arg("-o").args([&file, &source]).output().unwrap();
        assert!(built.status.success(), "{built:?}");
        first(&mut scratch, dir);
        let modes = match program {
            "sr-maybe" if cfg!(unix) => &[0o644, 0o755][..],
            _ => &[0o755],
        };
        for mode in modes {
            #[cfg(unix)]
            fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(*mode)).unwrap();
            let (found, processes) = scratch.run(&root, Mode::Build);
            let why = ("build-script-build", Why::Variable("PATH".to_owned()));
            let expected = match program {
                "sr-near" => (vec![], vec![]),
                _ => (
                    vec![format!("build_script_build{}", std::env::consts::EXE_SUFFIX)],
                    vec![why],
                ),
            };
            assert_eq!((processes, reasons(&found)), expected, "{program} {mode:o}");
        }
    }
}

/// Artifact entries supply complete store files in check and build mode. Build scripts can run binary artifacts, and
/// only the run of a script waits for them, as in Cargo.
/// Named kinds select a crate. `lib = true` adds its ordinary library, including host expansion macros.
/// Catches omitted file edges or digests, metadata-only producers, host/target collapse, and missing run variables.
/// Equal bytes reuse the consumer when a missing result forces its producer to run again.
/// Oracle: the generator prints seven, then nine after its helper changes. The other inputs keep literal values.
#[test]
fn artifact_files_reach_compiles_and_build_scripts() {
    use crate::project::CrateKind;
    let helper = "pub fn number() -> u32 { 7 }\n";
    let files = [
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"helper\", \"maker\", \"native\", \"mac\", \"app\"]\n\n[profile.dev]\ndebug = \"none\"\n",
        ),
        ("helper/subrosa.toml", "[package]\nname = \"helper\"\n"),
        ("helper/src/lib.rs", helper),
        (
            "maker/subrosa.toml",
            "[package]\nname = \"maker\"\n\n[deps]\nhelper = true\n",
        ),
        (
            "maker/src/main.rs",
            "fn main() { println!(\"{}\", helper::number()); }\n",
        ),
        (
            "native/subrosa.toml",
            "[package]\nname = \"native\"\n\n[crates.native]\nkind = [\"lib\", \"cdylib\", \"staticlib\"]\n\n[crates.extra]\nkind = \"cdylib\"\npath = \"extra.rs\"\n\n[deps]\nhelper = true\n",
        ),
        ("native/src/lib.rs", "pub fn number() -> u32 { 11 }\n"),
        ("native/extra.rs", "pub fn other() -> u32 { helper::number() }\n"),
        (
            "mac/subrosa.toml",
            "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
        ),
        (
            "mac/src/lib.rs",
            "extern crate proc_macro;\n#[proc_macro]\npub fn answer(_: proc_macro::TokenStream) -> proc_macro::TokenStream { \"const ANSWER: u32 = 13;\".parse().unwrap() }\n",
        ),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nnative = { artifact = [\"cdylib:native\", \"staticlib:native\"], target = \"host\", lib = true }\nplugin = { package = \"native\", artifact = \"cdylib:extra\" }\nmac = { artifact = \"proc-macro:mac\", lib = true }\n\n[build-deps]\ngenerate = { package = \"maker\", artifact = \"bin:maker\" }\n",
        ),
        (
            "app/build.rs",
            r#"fn main() {
    let path = std::env::var("CARGO_BIN_FILE_GENERATE_maker").unwrap();
    let output = std::process::Command::new(path).output().unwrap();
    assert!(output.status.success());
    let value = String::from_utf8(output.stdout).unwrap();
    println!("cargo::rustc-env=GENERATED={}", value.trim());
}
"#,
        ),
        (
            "app/src/main.rs",
            r#"mac::answer!();
fn main() {
    assert!(include_bytes!(env!("CARGO_CDYLIB_FILE_NATIVE")).len() > 4);
    assert!(include_bytes!(env!("CARGO_CDYLIB_FILE_PLUGIN_extra")).len() > 4);
    for path in [env!("CARGO_STATICLIB_FILE_NATIVE"), env!("CARGO_PROC_MACRO_FILE_MAC")] {
        assert!(std::fs::metadata(path).unwrap().permissions().readonly());
    }
    println!("{}:{}:{}", env!("GENERATED"), native::number(), ANSWER);
}
"#,
        ),
    ];
    let mut scratch = Scratch::new();
    scratch.request.packages = vec!["app".to_owned()];
    let root = scratch.write("artifacts", &files);
    let (set, counts) = scratch.set();
    let request = scratch.request(&root, &set, &counts);
    let planned = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| query::plan(runtime, &request, &scratch.request, Mode::Check).await)
        .result
        .unwrap();
    let names = planned.names.read();
    let units = &planned.units.units;
    let index = |name: &str, kind, role| {
        units
            .iter()
            .position(|unit| names.text(unit.krate) == name && unit.kind == kind && unit.role == role)
            .unwrap()
    };
    let app = index("app", CrateKind::Bin, plan::Role::Target);
    let build = index("build-script-build", CrateKind::Build, plan::Role::Host);
    let staticlib = index("native", CrateKind::Staticlib, plan::Role::Host);
    let maker = index("maker", CrateKind::Bin, plan::Role::Host);
    let expansion = index("mac", CrateKind::ProcMacro, plan::Role::Host);
    let artifact = index("mac", CrateKind::ProcMacro, plan::Role::Target);
    assert_ne!(units[expansion].id, units[artifact].id);
    let selected: Vec<_> = units[app]
        .inputs
        .iter()
        .filter_map(|input| match *input {
            plan::Input::File { name, unit } => {
                Some((names.text(name), units[unit.index()].kind, units[unit.index()].role))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        selected,
        [
            ("mac", CrateKind::ProcMacro, plan::Role::Target),
            ("native", CrateKind::Cdylib, plan::Role::Host),
            ("native", CrateKind::Staticlib, plan::Role::Host),
            ("plugin", CrateKind::Cdylib, plan::Role::Target),
        ]
    );
    let run = planned.actions.run_of[app].unwrap() as usize;
    let file = plan::Need {
        action: u32::try_from(maker).unwrap(),
        artifact: plan::Artifact::File,
    };
    let waits = [build, run].map(|action| planned.actions.needs(&planned.units, action).contains(&file));
    assert_eq!(waits, [false, true]);
    drop(names);
    let (checked, _) = scratch.run(&root, Mode::Check);
    let checked = checked.outcome.unwrap();
    let store = scratch.store();
    let read = record(&store, checked.actions[app].as_ref().unwrap()).observed.env;
    for input in &units[app].inputs {
        if let plan::Input::File { unit, .. } = *input {
            let extension = match units[unit.index()].kind {
                CrateKind::Staticlib if cfg!(windows) => ".lib",
                CrateKind::Staticlib => ".a",
                _ => std::env::consts::DLL_SUFFIX,
            };
            let digest = Scratch::artifact(&checked, unit.index(), extension).hex();
            let value = B3::of(digest.digits(64).as_bytes());
            assert!(read.iter().any(|(_, held)| *held == Some(value)));
        }
    }
    let (cold, _) = scratch.build(&root);
    let run_app = |outcome: &Outcome| {
        let done = outcome.actions[app].as_ref().unwrap();
        let (file, _) = done
            .artifacts
            .iter()
            .find(|(name, _)| *name == format!("app{}", std::env::consts::EXE_SUFFIX))
            .unwrap();
        let output = Command::new(store.path(&done.dir).join(file)).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        output.stdout
    };
    assert_eq!(run_app(&cold), b"7:11:13\n");
    let snapshot = scratch.snapshot();
    let (warm, processes) = scratch.build(&root);
    assert_eq!((processes.len(), &*warm), (0, &*cold), "{processes:?}");
    assert!(scratch.snapshot() == snapshot);
    let done = cold.actions[staticlib].as_ref().unwrap();
    fs::remove_file(store.result_path(&store::key(&done.invocation, &done.observed))).unwrap();
    scratch.plan(&root);
    let (equal, processes) = scratch.build(&root);
    assert_eq!(processes, [format!("rustc{}", std::env::consts::EXE_SUFFIX)]);
    assert_eq!(equal.actions[app], cold.actions[app]);
    assert_eq!(equal.actions[staticlib].as_ref().unwrap().artifacts, done.artifacts);
    fs::write(root.join("helper/src/lib.rs"), helper.replace('7', "9")).unwrap();
    let (edited, _) = scratch.build(&root);
    assert_eq!(run_app(&edited), b"9:11:13\n");
    // The build script of `app` gets the path of its worktree, so the copy runs it once. It prints the same value, so
    // the copy reuses each compile.
    let copy = scratch.write("artifacts-copy", &files);
    scratch.plan(&copy);
    let (reused, processes) = scratch.build(&copy);
    assert_eq!(
        processes,
        [format!("build_script_build{}", std::env::consts::EXE_SUFFIX)]
    );
    let own: Vec<bool> = (reused.done().zip(equal.done()))
        .filter(|(copied, first)| copied != first)
        .map(|(copied, _)| copied.run)
        .collect();
    assert_eq!(own, [true]);
}

/// Artifact selection is explicit across members and own crates. Disabled features do not redirect a selector.
/// An ambiguous kind is an error, also when one crate has the package name. So are two aliases that share a variable.
/// Catches package-name preference, ignored selectors, missing feature checks, and overwritten artifact variables.
/// The wasm target rejects proc-macro files even without an installed standard library. No host fallback is valid.
#[test]
fn artifact_selection_rejects_ambiguity_and_unavailable_files() {
    let mut scratch = Scratch::new();
    scratch.request.packages = vec!["app".to_owned()];
    let root = scratch.write(
        "selection",
        &[
            (
                "subrosa.toml",
                "[workspace]\nmembers = [\"plugins\", \"mac\", \"kit\", \"app\"]\n",
            ),
            (
                "plugins/subrosa.toml",
                "[package]\nname = \"plugins\"\ndiscover = []\n\n[features]\ngated = []\nother = []\ndefault = [\"other\"]\n\n[crates.plugins]\nkind = \"cdylib\"\npath = \"one.rs\"\n\n[crates.extra]\nkind = \"cdylib\"\npath = \"two.rs\"\nrequires = [\"gated\", \"other\"]\n",
            ),
            ("plugins/one.rs", ""),
            ("plugins/two.rs", ""),
            (
                "mac/subrosa.toml",
                "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
            ),
            ("mac/src/lib.rs", ""),
            (
                "kit/subrosa.toml",
                "[package]\nname = \"kit\"\n\n[crates.cat]\nkind = \"bin\"\npath = \"cat.rs\"\n\n[crates.kit-cat]\nkind = \"bin\"\npath = \"kit-cat.rs\"\n",
            ),
            ("kit/cat.rs", "fn main() {}\n"),
            ("kit/kit-cat.rs", "fn main() {}\n"),
            ("app/subrosa.toml", "[package]\nname = \"app\"\n"),
            ("app/src/main.rs", "fn main() {}\n"),
            ("app/local.rs", ""),
            ("app/other.rs", ""),
            ("app/tool.rs", "fn main() {}\n"),
        ],
    );
    let (set, counts) = scratch.set();
    let request = scratch.request(&root, &set, &counts);
    let cases = [
        (
            "plugins = { artifact = \"cdylib\" }",
            "SR1006",
            "`plugins` has more than one `cdylib` artifact",
        ),
        (
            "plugins = { artifact = \"cdylib:absent\" }",
            "SR1006",
            "`plugins` has no `cdylib:absent` artifact",
        ),
        (
            "plugins = { artifact = \"bin:plugins\" }",
            "SR1006",
            "`plugins` has no `bin:plugins` artifact",
        ),
        (
            "plugins = { artifact = \"bin:7tool\" }",
            "SR1006",
            "`plugins` has no `bin:7tool` artifact",
        ),
        (
            "plugins = { artifact = \"cdylib:extra\" }",
            "SR1006",
            "artifact `extra` requires features: gated",
        ),
        (
            "plug-in = { package = \"plugins\", artifact = \"cdylib:plugins\" }\nplug_in = { package = \"plugins\", artifact = \"cdylib:extra\", features = [\"gated\"] }",
            "SR1006",
            "artifact files share the variable `CARGO_CDYLIB_DIR_PLUG_IN`",
        ),
        // Windows compares the names of variables without case, so this name is also `CARGO_BIN_FILE_KIT_CAT`.
        #[cfg(windows)]
        (
            "kit = { artifact = \"bin:cat\" }\nkit-cat = { package = \"kit\", artifact = \"bin:kit-cat\" }",
            "SR1006",
            "artifact files share the variable `CARGO_BIN_FILE_KIT_cat`",
        ),
        (
            "plugins = { artifact = \"cdylib:plugins\", lib = true }",
            "SR4003",
            "`plugins` has no library to link",
        ),
        (
            "mac = { artifact = \"proc-macro\", target = \"wasm32-unknown-unknown\" }",
            "SR2003",
            "target `wasm32-unknown-unknown` does not support `proc-macro` artifacts",
        ),
        (
            "own = { package = \"app\", artifact = \"bin:tool\" }\n\n[crates.tool]\nkind = \"bin\"\npath = \"tool.rs\"",
            "SR1006",
            "`app` has no `bin:tool` artifact",
        ),
    ];
    for (entry, code, message) in cases {
        fs::write(
            root.join("app/subrosa.toml"),
            format!("[package]\nname = \"app\"\n\n[deps]\n{entry}\n"),
        )
        .unwrap();
        let errors = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| query::plan(runtime, &request, &scratch.request, Mode::Build).await)
            .result
            .unwrap_err();
        let actual: Vec<_> = errors
            .iter()
            .map(|error| (error.code, error.message.as_str()))
            .collect();
        assert_eq!(actual, [(code, message)], "{entry}");
        if entry == cases[0].0 {
            assert_eq!(errors[0].help, ["select one: cdylib:plugins, cdylib:extra"]);
        }
        if entry.starts_with("own") {
            assert_eq!(errors[0].help, ["name the crate: `tool = { artifact = \"bin\" }`"]);
        }
        if message.contains("_PLUG_IN") {
            assert_eq!(
                errors[0].notes,
                ["`app` takes `cdylib:plugins` of `plugins` and `cdylib:extra` of `plugins`"]
            );
        }
    }
    fs::write(
        root.join("app/subrosa.toml"),
        "[package]\nname = \"app\"\n\n[features]\nextra = []\n\n[cfg]\nselected = []\n\n[crates.other]\nkind = \"cdylib\"\npath = \"other.rs\"\n\n[crates.local]\nkind = [\"cdylib\", \"lib\"]\npath = \"local.rs\"\n\n[crates.tool]\nkind = \"bin\"\npath = \"tool.rs\"\n\n[crates.app.deps]\nlocal = { artifact = \"cdylib\", target = \"host\", lib = true, cfg = [\"selected\"] }\ntool = { artifact = \"bin:tool\", target = \"host\", cfg = [\"selected\"] }\n",
    )
    .unwrap();
    scratch.request.features = crate::plan::Listed::new(vec!["extra".to_owned()]);
    let request = scratch.request(&root, &set, &counts);
    let planned = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| query::plan(runtime, &request, &scratch.request, Mode::Build).await)
        .result
        .unwrap();
    let units = &planned.units.units;
    let names = planned.names.read();
    let app = units.iter().find(|unit| names.text(unit.krate) == "app").unwrap();
    let inputs: Vec<_> = app
        .inputs
        .iter()
        .map(|input| {
            let unit = &units[input.unit().index()];
            (
                names.text(unit.krate),
                unit.kind,
                unit.role,
                matches!(input, plan::Input::File { .. }),
                unit.cfg.iter().map(|&cfg| names.text(cfg)).collect::<Vec<_>>(),
                unit.features
                    .iter()
                    .map(|&(name, _)| names.text(name))
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(
        inputs,
        [
            (
                "local",
                crate::project::CrateKind::Lib,
                plan::Role::Target,
                false,
                vec!["selected"],
                vec!["extra"]
            ),
            (
                "local",
                crate::project::CrateKind::Cdylib,
                plan::Role::Host,
                true,
                vec!["selected"],
                vec!["extra"]
            ),
            (
                "tool",
                crate::project::CrateKind::Bin,
                plan::Role::Host,
                true,
                vec!["selected"],
                vec!["extra"]
            ),
        ]
    );
}

/// A package with `links` and a build script that writes a source file and discovers each part kind. Consumers
/// include a library with `cdylib`, two binaries, a test, a bench, and an example. A package that links it and a proc
/// macro, whose build script reads the metadata of the first. The build script of the proc macro adds a search path.
/// The project denies warnings.
const SCRIPTS: &[(&str, &str)] = &[
    (
        "subrosa.toml",
        "[workspace]\nmembers = [\"native\", \"user\", \"derive\"]\n\n[lints]\nwarnings = \"deny\"\n",
    ),
    (
        "native/subrosa.toml",
        "[package]\nname = \"native\"\nlinks = \"alpha\"\n\n[crates.native]\nkind = [\"lib\", \"cdylib\"]\n",
    ),
    (
        "native/build.rs",
        "use std::{env, fs, path::Path};\n\nfn main() {\n    \
         assert_eq!(env::args().count(), 1, \"a build script takes no argument\");\n    \
         let out = env::var(\"OUT_DIR\").unwrap();\n    let dir = env::var(\"CARGO_MANIFEST_DIR\").unwrap();\n    \
         fs::create_dir_all(Path::new(&out).join(\"lib\")).unwrap();\n    \
         let beside = Path::new(&out).ancestors().nth(3).unwrap().join(\"gn_out\");\n    \
         fs::create_dir_all(&beside).unwrap();\n    \
         fs::write(Path::new(&out).join(\"seven.rs\"), \"pub const SEVEN: u32 = 7;\\n\").unwrap();\n    \
         println!(\"cargo::rustc-link-search={dir}\");\n    \
         println!(\"cargo::rustc-link-search=native={}\", beside.display());\n    \
         println!(\"cargo::rustc-link-search=native={out}/lib\");\n    \
         println!(\"cargo::rustc-link-lib=dylib=seven\");\n    \
         let scopes = [(\"\", 'A'), (\"-bins\", 'N'), (\"-bin=tool\", 'O'), (\"-tests\", 'T'), (\"-benches\", 'B')];\n    \
         for (scope, arg) in scopes.into_iter().chain([(\"-examples\", 'E'), (\"-cdylib\", 'C')]) {\n        \
         println!(\"cargo::rustc-link-arg{scope}=-{arg}\");\n    }\n    \
         println!(\"cargo::rustc-cfg=has_seven\");\n    \
         println!(\"cargo::rustc-check-cfg=cfg(has_seven)\");\n    \
         println!(\"cargo::rustc-env=SEVEN_DIR={out}\");\n    \
         println!(\"cargo:include={out}/include\");\n    \
         println!(\"cargo::metadata=version=0\");\n    \
         println!(\"cargo::metadata=version=1\");\n    \
         println!(\"cargo::warning=seven is ready\");\n}\n",
    ),
    (
        "native/src/lib.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/seven.rs\"));\n\n#[cfg(has_seven)]\npub fn seven() -> u32 {\n    \
         assert!(!env!(\"SEVEN_DIR\").is_empty());\n    SEVEN\n}\n",
    ),
    ("native/src/main.rs", "fn main() {}\n"),
    ("native/src/bin/tool.rs", "fn main() {}\n"),
    ("native/tests/main.rs", "#[test]\nfn it() {}\n"),
    ("native/benches/b.rs", "fn main() {}\n"),
    ("native/examples/ex.rs", "fn main() {}\n"),
    (
        "user/subrosa.toml",
        "[package]\nname = \"user\"\n\n[deps]\nnative = true\nderive = true\n",
    ),
    (
        "user/build.rs",
        "fn main() {\n    println!(\"cargo::rustc-env=INCLUDE={}\", std::env::var(\"DEP_ALPHA_INCLUDE\").unwrap());\n}\n",
    ),
    (
        "user/src/lib.rs",
        "derive::nothing!();\n\npub fn seven() -> u32 {\n    assert!(env!(\"INCLUDE\").ends_with(\"include\"));\n    \
         native::seven()\n}\n",
    ),
    (
        "derive/subrosa.toml",
        "[package]\nname = \"derive\"\n\n[crates.derive]\nkind = \"proc-macro\"\n",
    ),
    (
        "derive/build.rs",
        "fn main() {\n    println!(\"cargo::rustc-link-search=native={}\", std::env::var(\"OUT_DIR\").unwrap());\n}\n",
    ),
    (
        "derive/src/lib.rs",
        "extern crate proc_macro;\n\n#[proc_macro]\npub fn nothing(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
         proc_macro::TokenStream::new()\n}\n",
    ),
];

/// The invocation of each action of `outcome`, as the text of its invocation record.
fn texts(store: &Store, outcome: &Outcome) -> Vec<Vec<String>> {
    (outcome.done())
        .map(|done| store.invocation(&done.invocation).unwrap().0)
        .collect()
}

/// The text of the one invocation in `texts` that holds each of `lines`.
fn text_with<'t>(texts: &'t [Vec<String>], lines: &[&str]) -> &'t [String] {
    let holds = |text: &&Vec<String>| lines.iter().all(|line| text.iter().any(|known| known == line));
    let mut found = texts.iter().filter(holds);
    let text = found.next().unwrap();
    assert!(found.next().is_none(), "two invocations hold {lines:?}");
    text
}

/// The lines of `text` after the line `after`, up to the first variable.
fn after<'t>(text: &'t [String], after: &str) -> Vec<&'t str> {
    let start = text.iter().position(|line| line == after).unwrap() + 1;
    (text[start..].iter())
        .map(String::as_str)
        .take_while(|line| !line.starts_with('$'))
        .collect()
}

/// Contract: discovered arguments follow planned arguments in Cargo order.
/// First come linked runs' `-L` paths, excluding proc macros and putting the paths at or below `OUT_DIR` first. A path
/// beside `OUT_DIR` in the output directory of the run keeps its place among the other paths. Next come
/// package-run `-l` arguments for its library alone. Then come package-run `-C link-arg=` arguments for each scope.
/// Finally come that run's `--cfg` and `--check-cfg` arguments. Its variables follow the planned ones. A run receives
/// `DEP_<LINKS>_<KEY>` metadata from required runs with `links`. The last value wins. Names sort between `DEBUG` and
/// `HOST`. A run takes no argument. A value that holds the output directory or the root keeps a symbol, so a second
/// worktree reuses each compile whose inputs are equal. Each compile of a package with a run names each file of the
/// output directory of that run below `target`. The run of the build script of a member gets the path of its
/// worktree, so each workspace runs it once, with the same key. A compile that takes a path into the result of the run
/// of another package, as `user` takes `INCLUDE`, then compiles again: each workspace has its own directory for that
/// result. A warning of a run keeps its level and message, also when the project denies
/// warnings, and prints again on a warm no-op. The state keeps each scope. Catches output-order paths, a path beside
/// `OUT_DIR` that goes first, `-l` arguments for binaries or other packages, and link arguments for incorrect kinds or
/// packages. Catches proc macros in link closures, other runs' cfgs, and lost, repeated, or misplaced `DEP_*` values.
/// Also catches run argument files and records containing worktree paths. Catches lost warnings, missing warning
/// levels or messages, compile lint severity applied to runs, and scopes that fail to decode. Oracle:
/// `add_native_deps`, `add_custom_flags`, `LibraryPath::new`, `LinkArgTarget::applies_to`, and `build_work` of the
/// pinned Cargo (3d7cf6e93), by hand. Cargo gives `[lints]` to rustc alone. The libraries use the source file, the
/// cfg, and each variable, so they check only when each one arrives.
#[test]
fn a_build_script_gives_its_discoveries_to_the_compiles_that_cargo_gives_them() {
    use crate::project::CrateKind;
    let mut scratch = Scratch::new();
    scratch.request.kinds = vec![
        CrateKind::Lib,
        CrateKind::Cdylib,
        CrateKind::Bin,
        CrateKind::Test,
        CrateKind::Bench,
        CrateKind::Example,
    ];
    let scripts = scratch.write("scripts", SCRIPTS);
    scratch.plan(&scripts);
    let (cold, _) = scratch.run(&scripts, Mode::Check);
    let warnings: Vec<(String, &str, bool)> = (cold.report.rendered.iter())
        .map(|warning| {
            let text = crate::cli::render::compiler(&warning.reported.rendered(), false);
            (text, warning.reported.json(), warning.denied)
        })
        .collect();
    let message = "native@0.0.0: seven is ready";
    // A warning of a build script is a diagnostic in the shape of rustc, so each output reads one shape. The lint
    // severity of the compiles does not deny it.
    let json = format!(
        r#"{{"$message_type":"diagnostic","message":"{message}","code":null,"level":"warning","spans":[],"children":[],"rendered":"\u001b[1m\u001b[33mwarning\u001b[0m\u001b[1m:\u001b[0m {message}\n"}}"#
    );
    assert_eq!(warnings, [(format!("warning: {message}\n"), json.as_str(), false)]);
    let cold = cold.outcome.unwrap();
    let texts = texts(&scratch.store(), &cold);
    // `OUT_DIR` of the run of `native`, below its output directory. The hash is the `-C metadata` of its build script.
    let script = text_with(&texts, &["--crate-name build_script_build", "$CARGO_PKG_NAME=native"]);
    let hash = (script.iter().find_map(|line| line.strip_prefix("-C metadata="))).unwrap();
    let out_dir = format!("{{output}}/debug/build/native-{hash}/out");
    // Local incremental builds name generated sources below `sr-generated`.
    const RUN_REMAP: &str = "--remap-path-prefix={store}/out=sr-generated";
    // Cargo puts only a path at or below `OUT_DIR` first. `gn_out` is beside it, in the profile directory.
    let search = [
        format!("-L native={out_dir}/lib"),
        "-L {root}/native".to_owned(),
        "-L native={output}/debug/gn_out".to_owned(),
    ];
    let cfgs = ["--cfg has_seven", "--check-cfg cfg(has_seven)"];
    let link = |args: &str| -> Vec<String> { args.split(' ').map(|arg| format!("-C link-arg=-{arg}")).collect() };
    let parts = |lib: bool, args: &str| -> Vec<String> {
        let lib = lib.then(|| "-l dylib=seven".to_owned());
        (search.iter().cloned())
            .chain(lib)
            .chain(link(args))
            .chain(cfgs.iter().map(|part| (*part).to_owned()))
            .collect()
    };
    // A relative crate root takes the separator of the host, as Cargo gives it.
    let test = "native/tests/main.rs".replace('/', std::path::MAIN_SEPARATOR_STR);
    for (lines, lib, args) in [
        (&["--crate-name native", "--crate-type lib"][..], true, "A"),
        (&["--crate-name native", "--crate-type cdylib"], true, "A C"),
        (&["--crate-name native", "--crate-type bin"], false, "A N"),
        (&["--crate-name tool", "--crate-type bin"], false, "A N O"),
        (&["--crate-name native", &test], false, "A T"),
        (&["--crate-name b"], false, "A B"),
        (&["--crate-name ex"], false, "A E"),
    ] {
        assert_eq!(
            after(text_with(&texts, lines), RUN_REMAP),
            parts(lib, args),
            "{lines:?}"
        );
    }
    let native = text_with(&texts, &["--crate-name native", "--crate-type lib"]);
    assert!(native.ends_with(&[format!("$OUT_DIR={out_dir}"), format!("$SEVEN_DIR={out_dir}")]));
    assert_eq!(
        after(text_with(&texts, &["--crate-name user", "--crate-type lib"]), RUN_REMAP),
        search
    );
    let run = text_with(&texts, &["$DEBUG=true", "$CARGO_PKG_NAME=user"]);
    let debug = run.iter().position(|line| line == "$DEBUG=true").unwrap();
    assert_eq!(
        run[debug + 1..debug + 3],
        [
            format!("$DEP_ALPHA_INCLUDE={out_dir}/include"),
            "$DEP_ALPHA_VERSION=1".to_owned()
        ]
    );
    assert!(run[debug + 3].starts_with("$HOST="));

    let (warm, processes) = scratch.run(&scripts, Mode::Check);
    assert_eq!(processes, Vec::<String>::new(), "{:?}", reasons(&warm));
    assert_eq!(warm.report.rendered.len(), 1);
    let two = scratch.write("copy", SCRIPTS);
    scratch.plan(&two);
    let (copy, mut processes) = scratch.run(&two, Mode::Check);
    let copy = copy.outcome.unwrap();
    // Each action whose result the copy does not share, by its package and by whether it is a run.
    let own: Vec<(bool, &str)> = (cold.done().zip(copy.done()).zip(&texts))
        .filter(|((first, second), _)| first != second)
        .map(|((first, _), text)| {
            let package = text.iter().find_map(|line| line.strip_prefix("$CARGO_PKG_NAME="));
            (first.run, package.unwrap())
        })
        .collect();
    let runs = ["derive", "derive", "native", "user"].map(|package| (true, package));
    assert_eq!(own, [&[(false, "user"); 2][..], &runs].concat());
    processes.sort_unstable();
    let [script, rustc] = ["build_script_build", "rustc"].map(|name| format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(processes, [vec![script; 4], vec![rustc; 2]].concat());
    // Each run keeps its key: only the workspace of its record differs.
    assert!(
        cold.done()
            .zip(copy.done())
            .all(|(first, second)| !first.run || first.invocation == second.invocation)
    );
}

/// A package whose build script walks up from `OUT_DIR`, as two crates of the corpus do. `rusty_v8` puts its lock two
/// levels up, and its library in `gn_out/obj` three levels up, which it names as a search directory. `cxx-build`
/// writes below the nearest directory that holds a cache directory tag. `MADE` is a static library that the test made.
const WALK: &[(&str, &str)] = &[
    ("subrosa.toml", "[workspace]\nmembers = [\"walk\", \"app\"]\n"),
    ("walk/subrosa.toml", "[package]\nname = \"walk\"\n"),
    (
        "walk/build.rs",
        "use std::{env, fs, path::PathBuf};\n\nfn main() {\n    \
         let out = PathBuf::from(env::var_os(\"OUT_DIR\").unwrap());\n    \
         assert!(out.is_dir(), \"`OUT_DIR` exists before the script runs\");\n    \
         let build = out.parent().unwrap().parent().unwrap();\n    \
         fs::write(build.join(\"walk.lock\"), \"\").unwrap();\n    \
         let profile = build.parent().unwrap();\n    \
         let obj = profile.join(\"gn_out\").join(\"obj\");\n    \
         fs::create_dir_all(&obj).unwrap();\n    \
         let made = PathBuf::from(MADE);\n    \
         fs::copy(&made, obj.join(made.file_name().unwrap())).unwrap();\n    \
         println!(\"cargo::rustc-link-search=native={}\", obj.display());\n    \
         println!(\"cargo::rustc-env=WALKED={}\", profile.file_name().unwrap().to_str().unwrap());\n    \
         let tagged = out.ancestors().find(|dir| dir.join(\"CACHEDIR.TAG\").exists()).unwrap();\n    \
         fs::create_dir_all(tagged.join(\"cxxbridge\")).unwrap();\n    \
         fs::write(tagged.join(\"cxxbridge\").join(\"marker\"), \"\").unwrap();\n}\n",
    ),
    (
        "walk/src/lib.rs",
        "#[link(name = \"value\", kind = \"static\")]\nunsafe extern \"C\" {\n    fn value() -> u32;\n}\n\n\
         pub fn get() -> (u32, &'static str) {\n    (unsafe { value() }, env!(\"WALKED\"))\n}\n",
    ),
    ("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nwalk = true\n"),
    (
        "app/src/main.rs",
        "fn main() {\n    let (value, walked) = walk::get();\n    println!(\"{value} {walked}\");\n}\n",
    ),
];

/// Contract (`v8` of wasmtime): `OUT_DIR` has the depth of Cargo's
/// `target/<profile>/build/<package>-<hash>/out` below the output directory of its run, which holds a cache directory
/// tag as `target` does. So a build script that walks up from `OUT_DIR` writes inside the result of its run. The seal
/// makes each such file read-only, and the tree of the record holds it. A later link finds a library there through a
/// search directory that keeps a symbol. Catches an `OUT_DIR` whose parents are the store and the parent of the
/// store, where no GC removes a file and each project shares it. Also catches a result that seals only `OUT_DIR`, and
/// a record that holds the path of a store. Oracle: the layout of Cargo, by hand. The third parent of `OUT_DIR` has
/// the name of the profile, `debug`, and the nearest tag is in the fourth. The tag starts with the 43 bytes that the
/// specification of the tag gives (<https://bford.info/cachedir/>). The hash is the `-C metadata` of the compile of
/// the build script, from its invocation record. The native function returns seven.
#[test]
fn a_build_script_that_walks_up_from_its_output_directory_stays_in_its_result() {
    let scratch = Scratch::new();
    let name = if cfg!(windows) { "value.lib" } else { "libvalue.a" };
    let made = scratch.dir.join(name);
    scratch.staticlib(&scratch.toolchain().rustc, &made, 7);
    let files: Vec<(&str, String)> = (WALK.iter())
        .map(|&(path, text)| (path, text.replace("MADE", &format!("{:?}", made.display().to_string()))))
        .collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (*path, text.as_str())).collect();
    let root = scratch.write("walks", &files);
    scratch.plan(&root);
    let (outcome, _) = scratch.build(&root);
    let store = scratch.store();
    assert_eq!(printed(&store, &outcome), b"7 debug\n");

    let texts = texts(&store, &outcome);
    let script = text_with(&texts, &["--crate-name build_script_build"]);
    let hash = (script.iter().find_map(|line| line.strip_prefix("-C metadata="))).unwrap();
    assert_eq!(hash.len(), 16, "{hash}");
    let run = (outcome.done()).find(|done| done.run).unwrap();
    let dir = store.path(&run.dir);
    let mut held = Vec::new();
    let mut dirs = vec![dir.clone()];
    while let Some(next) = dirs.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => dirs.push(path),
                false => held.push(crate::sys::fs::slashed(path.strip_prefix(&dir).unwrap())),
            }
        }
    }
    held.sort();
    assert_eq!(
        held,
        [
            "CACHEDIR.TAG".to_owned(),
            "cxxbridge/marker".to_owned(),
            "debug/build/walk.lock".to_owned(),
            format!("debug/gn_out/obj/{name}"),
        ]
    );
    assert!(dir.join(format!("debug/build/walk-{hash}/out")).is_dir());
    let tag = fs::read(dir.join("CACHEDIR.TAG")).unwrap();
    assert_eq!(tag.get(..43), Some(&b"Signature: 8a477f597d28d172789f06886806bc55"[..]));
    // What a walk reaches from `<store>/out/<name>`: the store, and its parent.
    let outside = [
        store.root().join("walk.lock"),
        store.root().join("cxxbridge"),
        scratch.dir.join("gn_out"),
    ];
    assert_eq!(outside.map(|path| path.exists()), [false; 3]);

    // A write outside the result gives its own reason, which comes first.
    let recorded = record(&store, run);
    let member = store::Purity::Local("the process can observe its workspace path".to_owned());
    assert_eq!(recorded.purity, member);
    assert_eq!(recorded.tree, store.tree(&run.dir).unwrap());
    for file in &held {
        let sealed = fs::metadata(dir.join(file)).unwrap().permissions().readonly();
        assert!(sealed, "{file}");
    }
    let out_dir = format!("$OUT_DIR={{out}}/debug/build/walk-{hash}/out");
    assert!(text_with(&texts, &["$PROFILE=debug"]).contains(&out_dir));
    let walk = text_with(&texts, &["--crate-name walk", "--crate-type lib"]);
    assert!(
        walk.contains(&"-L native={output}/debug/gn_out/obj".to_owned()),
        "{walk:?}"
    );
    assert!(walk.contains(&format!("$OUT_DIR={{output}}/debug/build/walk-{hash}/out")));
}

/// A workspace in the directory `ws` of its checkout, with three inputs in the checkout above the root. The build
/// script of `canon` reads the file `VERSION` by its canonical absolute path. The binary `app` includes that file by a
/// relative path. The build script of `stamp` asks git for the commit of the repository. The build script of `outer`
/// reads `SHARED`, a file outside each checkout. `GIT` is the git that the script starts.
const ABOVE: &[(&str, &str)] = &[
    (
        "subrosa.toml",
        "[workspace]\nmembers = [\"canon\", \"stamp\", \"outer\", \"app\"]\n",
    ),
    ("canon/subrosa.toml", "[package]\nname = \"canon\"\n"),
    (
        "canon/build.rs",
        "use std::fs;\n\nfn main() {\n    let top = fs::canonicalize(\"../..\").unwrap();\n    \
         let version = fs::read_to_string(top.join(\"VERSION\")).unwrap();\n    \
         println!(\"cargo::rustc-env=CANON={}\", version.trim());\n}\n",
    ),
    ("canon/src/lib.rs", "pub const VERSION: &str = env!(\"CANON\");\n"),
    ("stamp/subrosa.toml", "[package]\nname = \"stamp\"\n"),
    (
        "stamp/build.rs",
        "use std::process::Command;\n\nfn main() {\n    \
         let out = Command::new(GIT).args([\"rev-parse\", \"HEAD\"]).output().unwrap();\n    \
         assert!(out.status.success(), \"{out:?}\");\n    \
         println!(\"cargo::rustc-env=HEAD={}\", String::from_utf8(out.stdout).unwrap().trim());\n}\n",
    ),
    ("stamp/src/lib.rs", "pub const HEAD: &str = env!(\"HEAD\");\n"),
    ("outer/subrosa.toml", "[package]\nname = \"outer\"\n"),
    (
        "outer/build.rs",
        "fn main() {\n    let shared = std::fs::read_to_string(SHARED).unwrap();\n    \
         println!(\"cargo::rustc-env=OUTER={}\", shared.trim());\n}\n",
    ),
    ("outer/src/lib.rs", "pub const OUTER: &str = env!(\"OUTER\");\n"),
    (
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\ncanon = true\nstamp = true\nouter = true\n",
    ),
    (
        "app/src/main.rs",
        "fn main() {\n    let included = include_str!(\"../../../VERSION\").trim();\n    \
         println!(\"{} {included} {} {}\", canon::VERSION, stamp::HEAD, outer::OUTER);\n}\n",
    ),
];

/// Contract: a path outside the root and below the top of the checkout of the root has
/// a name relative to the root. So each checkout of a repository checks its own file, with one store. A linked
/// worktree and a second clone at another content build their own content. A checkout with equal content at another
/// depth takes each compile of the first, and a path outside each checkout keeps its absolute name. It runs the three
/// build scripts again: the script of a member gets the path of its worktree.
/// Catches an absolute name for a file of the checkout above the root, with which a second checkout checks the file
/// of the first and takes its result. Also catches a relative name for each outside path, with which two checkouts of
/// two depths share no result that read a file of the machine. Oracle: the content of each checkout that the test writes: its
/// `VERSION`, and the commit of its `HEAD` as 40 equal digits. git reads each repository, which the test writes by
/// hand in the layout that git documents.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn each_checkout_reads_its_own_files_above_the_root() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let shared = scratch.dir.join("shared.txt");
    fs::write(&shared, "all\n").unwrap();
    // On macOS, `/usr/bin/git` and the git of Xcode that it starts write no record. Each other git writes its record.
    let programs: &[&str] = match cfg!(target_os = "macos") {
        true => &["/usr/bin/git", "git"],
        false => &["git"],
    };
    for (at, program) in programs.iter().enumerate() {
        let files: Vec<(&str, String)> = (ABOVE.iter())
            .map(|&(path, text)| {
                let text = text.replace("GIT", &format!("{program:?}"));
                (
                    path,
                    text.replace("SHARED", &format!("{:?}", shared.display().to_string())),
                )
            })
            .collect();
        let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (*path, text.as_str())).collect();
        let commit = |digit: &str| digit.repeat(40);
        let checkout = |name: &str, above: &[(&str, String)]| {
            let top = scratch.dir.join(format!("{at}/{name}"));
            let root = scratch.write(&format!("{at}/{name}/ws"), &files);
            for (path, text) in above {
                fs::create_dir_all(top.join(path).parent().unwrap()).unwrap();
                fs::write(top.join(path), text).unwrap();
            }
            // git takes a directory as a repository only with its object directory.
            if top.join(".git").is_dir() {
                fs::create_dir(top.join(".git/objects")).unwrap();
            }
            age(&top);
            root
        };
        let branch = |name: &str| format!("ref: refs/heads/{name}\n");
        // The repository of `first` holds the linked worktree `linked`, on the branch `side`.
        let repository = |version: &str, digit: &str| {
            vec![
                ("VERSION", format!("{version}\n")),
                (".git/HEAD", branch("main")),
                (".git/refs/heads/main", format!("{}\n", commit(digit))),
                (".git/refs/heads/side", format!("{}\n", commit("2"))),
                (".git/worktrees/linked/HEAD", branch("side")),
                (".git/worktrees/linked/commondir", "../..\n".to_owned()),
            ]
        };
        let first = checkout("first", &repository("one", "1"));
        let linked = [
            ("VERSION", "two\n".to_owned()),
            (".git", "gitdir: ../first/.git/worktrees/linked\n".to_owned()),
        ];
        let linked = checkout("linked", &linked);
        let clone = checkout("clone", &repository("three", "3"));
        let equal = checkout("deep/er/equal", &repository("one", "1"));
        let built = |root: &Path| {
            scratch.plan(root);
            let (outcome, processes) = scratch.build(root);
            (String::from_utf8(printed(&store, &outcome)).unwrap(), processes)
        };
        let prints = |version: &str, digit: &str| format!("{version} {version} {} all\n", commit(digit));
        assert_eq!(built(&first).0, prints("one", "1"), "{program}");
        assert_eq!(built(&linked).0, prints("two", "2"), "{program}");
        assert_eq!(built(&clone).0, prints("three", "3"), "{program}");
        let script = format!("build_script_build{}", std::env::consts::EXE_SUFFIX);
        assert_eq!(built(&equal), (prints("one", "1"), vec![script; 3]), "{program}");
    }
}

/// Contract: a `Cargo.toml` above the root is a file of the checkout, which
/// subrosa serves to no process. A run that reads it observes its bytes, so a change of it runs the script again.
/// Catches a `..` that leaves the root and is dropped. The name then becomes the `Cargo.toml` of the root, the run
/// observes the answer of subrosa in place of the file, and a change of the file runs nothing. Oracle: the text that
/// the test writes into the file above the root. The tracer gives no served file for a path above the root
/// (`record::served`).
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn a_cargo_file_above_the_root_is_no_served_file() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"reads\", \"app\"]\n"),
        ("../Cargo.toml", "# one\n"),
        ("reads/subrosa.toml", "[package]\nname = \"reads\"\n"),
        (
            "reads/build.rs",
            "fn main() {\n    let text = std::fs::read_to_string(\"../../Cargo.toml\").unwrap();\n    \
             println!(\"cargo::rustc-env=ABOVE={}\", text.trim());\n}\n",
        ),
        ("reads/src/lib.rs", "pub const ABOVE: &str = env!(\"ABOVE\");\n"),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nreads = true\n",
        ),
        (
            "app/src/main.rs",
            "fn main() {\n    println!(\"{}\", reads::ABOVE);\n}\n",
        ),
    ];
    let root = scratch.write("above/ws", &files);
    // The directory above the root is the top of a checkout, so each host names the file relative to the root.
    fs::create_dir(scratch.dir.join("above/.git")).unwrap();
    scratch.plan(&root);
    let printed = || String::from_utf8(printed(&store, &scratch.build(&root).0)).unwrap();
    assert_eq!(printed(), "# one\n");
    fs::write(scratch.dir.join("above/Cargo.toml"), "# two\n").unwrap();
    assert_eq!(printed(), "# two\n");
}

/// A warm build embeds a new tag from both a build script and a procedural macro in an independent library.
/// The fixture tags supply the output of both consumers. A cache keyed only by the commit keeps the previous
/// tag.
#[test]
fn a_build_script_observes_a_new_git_tag() {
    let scratch = Scratch::new();
    let git = crate::vcs::tests::Scratch::new();
    let program = if cfg!(target_os = "macos") {
        "/usr/bin/git"
    } else {
        "git"
    };
    let checkout = scratch.dir.join("tag");
    let read = format!(
        r#"fn tag() -> String {{
        let out = std::process::Command::new({program:?}).args(["-C", {checkout:?}, "describe", "--tags", "--always"]).output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }}"#
    );
    let script = format!(
        r#"{read}
fn main() {{ println!("cargo::rustc-env=VERSION={{}}", tag()); }}"#
    );
    let expand = format!(
        r#"{read}
extern crate proc_macro;
#[proc_macro]
pub fn version(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{ format!("{{:?}}", tag()).parse().unwrap() }}"#
    );
    let root = scratch.write(
        "tag",
        &[
            (
                "subrosa.toml",
                "[workspace]\nmembers = [\"app\", \"value\", \"stamp\"]\n",
            ),
            ("app/subrosa.toml", "[package]\nname = \"app\"\n[deps]\nvalue = true\n"),
            ("app/build.rs", &script),
            (
                "app/src/main.rs",
                r#"fn main() { println!("{} {}", env!("VERSION"), value::TAG); }"#,
            ),
            (
                "value/subrosa.toml",
                "[package]\nname = \"value\"\n[deps]\nstamp = true\n",
            ),
            ("value/src/lib.rs", "pub const TAG: &str = stamp::version!();"),
            (
                "stamp/subrosa.toml",
                "[package]\nname = \"stamp\"\n[crates.stamp]\nkind = \"proc-macro\"\n",
            ),
            ("stamp/src/lib.rs", &expand),
        ],
    );
    git.run(&root, &["init"], &[]);
    git.run(&root, &["commit", "--allow-empty", "-m", "first"], &[]);
    scratch.plan(&root);
    let version = || String::from_utf8(printed(&scratch.store(), &scratch.build(&root).0)).unwrap();
    let first = git.run(&root, &["rev-parse", "--short", "HEAD"], &[]);
    assert_eq!(version(), format!("{first} {first}\n"));
    git.run(&root, &["tag", "v1.0"], &[]);
    assert_eq!(version(), "v1.0 v1.0\n");
}

/// A build script can update Git configuration while reading its commit. An unrelated change must not cause SR5032.
/// The fixture's unchanged commit supplies the expected output. A snapshot of all Git metadata would reject the
/// unrelated write.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn a_write_in_the_repository_while_a_script_runs_does_not_stop_the_build() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let programs: &[&str] = match cfg!(target_os = "macos") {
        true => &["/usr/bin/git", "git"],
        false => &["git"],
    };
    for (at, program) in programs.iter().enumerate() {
        let script = format!(
            "use std::process::Command;\n\nfn main() {{\n    \
             let out = Command::new({program:?}).args([\"rev-parse\", \"HEAD\"]).output().unwrap();\n    \
             assert!(out.status.success(), \"{{out:?}}\");\n    \
             let config = [\"config\", \"--local\", \"probe.wrote\", \"1\"];\n    \
             let wrote = Command::new({program:?}).args(config).status().unwrap();\n    \
             assert!(wrote.success(), \"{{wrote:?}}\");\n    \
             println!(\"cargo::rustc-env=HEAD={{}}\", String::from_utf8(out.stdout).unwrap().trim());\n}}\n"
        );
        let files = [
            ("subrosa.toml", "[workspace]\nmembers = [\"stamp\", \"app\"]\n"),
            (".git/HEAD", "ref: refs/heads/main\n"),
            (".git/refs/heads/main", "1111111111111111111111111111111111111111\n"),
            ("stamp/subrosa.toml", "[package]\nname = \"stamp\"\n"),
            ("stamp/build.rs", script.as_str()),
            ("stamp/src/lib.rs", "pub const HEAD: &str = env!(\"HEAD\");\n"),
            (
                "app/subrosa.toml",
                "[package]\nname = \"app\"\n\n[deps]\nstamp = true\n",
            ),
            (
                "app/src/main.rs",
                "fn main() {\n    println!(\"{}\", stamp::HEAD);\n}\n",
            ),
        ];
        let root = scratch.write(&format!("locked-{at}"), &files);
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        scratch.plan(&root);
        let (build, _) = scratch.run(&root, Mode::Build);
        // A drift of the run is the warning SR5012, and the command then fails with SR5032.
        let warnings: Vec<String> = (build.warnings.iter())
            .map(|warning| format!("{} {}", warning.code, warning.message))
            .collect();
        let head = String::from_utf8(printed(&store, &build.outcome.unwrap())).unwrap();
        assert_eq!(
            (head, warnings),
            (format!("{}\n", "1".repeat(40)), Vec::new()),
            "{program}"
        );
    }
}

/// Contract: a program that leaves the job of its build script writes with no record. The script can examine the file
/// before and after that write, as when it asks a server that it started. The build passes, and the next build runs the
/// script again. Catches the two states taken for the write of another program (SR5012). Oracle: the two lengths of the
/// file, which the script compares.
#[cfg(windows)]
#[test]
fn a_write_outside_the_job_of_a_script_does_not_stop_the_build() {
    let scratch = Scratch::new();
    let script = r#"use std::{fs, os::windows::process::CommandExt, process::Command};

fn main() {
    let state = || fs::metadata("state.txt").unwrap().len();
    let before = state();
    // CREATE_BREAKAWAY_FROM_JOB
    let wrote = Command::new("cmd").args(["/c", "echo two>> state.txt"]).creation_flags(0x0100_0000).status();
    assert!(wrote.unwrap().success());
    assert_ne!(state(), before);
}
"#;
    let files = [
        ("subrosa.toml", "[package]\nname = \"outside\"\n"),
        ("state.txt", "one"),
        ("build.rs", script),
        ("src/lib.rs", ""),
    ];
    let root = scratch.write("outside", &files);
    scratch.plan(&root);
    for _ in 0..2 {
        let (build, processes) = scratch.run(&root, Mode::Build);
        let errors = build.outcome.err().into_iter().flatten();
        let codes: Vec<&str> = errors.chain(build.warnings).map(|error| error.code).collect();
        assert_eq!(codes, Vec::<&str>::new());
        assert!(
            processes.contains(&"build_script_build.exe".to_owned()),
            "{processes:?}"
        );
    }
}

/// A build script that names two files, one that names a variable, and one that names neither. The first writes the
/// bytes of `data.txt` into a source file of its output directory, and names `extra.txt`, which it never reads. The second passes the declared variable `SUBROSA_TEST_DECLARED`
/// to its library, and on Unix also `tmp`, which is not the temporary directory there. The third copies `marker.txt` into a library directory of its output, which `linked` searches.
const OBSERVED: &[(&str, &str)] = &[
    (
        "subrosa.toml",
        "[workspace]\nmembers = [\"listed\", \"declares\", \"whole\", \"linked\"]\n",
    ),
    ("listed/subrosa.toml", "[package]\nname = \"listed\"\n"),
    ("listed/data.txt", "one"),
    ("listed/extra.txt", "one"),
    (
        "listed/build.rs",
        "use std::{env, fs, path::Path};\n\nfn main() {\n    let data = fs::read_to_string(\"data.txt\").unwrap();\n    \
         let out = env::var(\"OUT_DIR\").unwrap();\n    \
         fs::write(Path::new(&out).join(\"data.rs\"), format!(\"pub const DATA: &str = {data:?};\\n\")).unwrap();\n    \
         println!(\"cargo::rerun-if-changed=data.txt\");\n    println!(\"cargo::rerun-if-changed=extra.txt\");\n}\n",
    ),
    (
        "listed/src/lib.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/data.rs\"));\n",
    ),
    ("declares/subrosa.toml", "[package]\nname = \"declares\"\n"),
    (
        "declares/build.rs",
        "fn main() {\n    println!(\"cargo::rerun-if-env-changed=SUBROSA_TEST_DECLARED\");\n    \
         println!(\"cargo::rerun-if-env-changed=PATH\");\n    \
         let tmp = if cfg!(unix) {\n        println!(\"cargo::rerun-if-env-changed=tmp\");\n        \
         std::env::var(\"tmp\").map(|tmp| format!(\"+{tmp}\")).unwrap_or_default()\n    } else {\n        \
         String::new()\n    };\n    \
         println!(\"cargo::rustc-env=GOT={}{tmp}\", std::env::var(\"SUBROSA_TEST_DECLARED\").unwrap_or_default());\n    \
         for name in [\"CARGO_MANIFEST_DIR\", \"CARGO_MANIFEST_PATH\"] {\n        \
         let path = std::env::var(name).unwrap();\n        \
         assert!(cfg!(not(windows)) || !path.contains('/'), \"{name}={path}\");\n    }\n}\n",
    ),
    ("declares/src/lib.rs", "pub const GOT: &str = env!(\"GOT\");\n"),
    ("whole/subrosa.toml", "[package]\nname = \"whole\"\n"),
    ("whole/sys/marker.txt", "one"),
    (
        "whole/build.rs",
        "use std::{env, fs, path::Path};\n\nfn main() {\n    \
         let lib = Path::new(&env::var(\"OUT_DIR\").unwrap()).join(\"lib\");\n    \
         fs::create_dir_all(&lib).unwrap();\n    fs::copy(\"sys/marker.txt\", lib.join(\"marker\")).unwrap();\n    \
         println!(\"cargo::rustc-link-search=native={}\", lib.display());\n}\n",
    ),
    ("whole/src/lib.rs", "pub fn whole() {}\n"),
    (
        "linked/subrosa.toml",
        "[package]\nname = \"linked\"\n\n[deps]\nwhole = true\n",
    ),
    ("linked/src/lib.rs", "pub fn linked() {\n    whole::whole();\n}\n"),
];

/// Contract: build scripts get Cargo-compatible `CARGO_MAKEFLAGS`. It names
/// two inherited jobserver descriptors in `--jobserver-fds` and `--jobserver-auth`. GNU make before 4.4 takes only
/// that form, so the make of a build script such as that of tikv-jemalloc-sys runs. Catches a jobserver that a child
/// opens by path (`fifo:`), and descriptors that the child does not inherit. Oracle: the jobserver protocol of GNU
/// make: a child reads one byte from R to take a token and writes it to W.
#[cfg(unix)]
#[test]
fn a_build_script_gets_the_jobserver_as_make_takes_it() {
    let script = "use std::{io::{Read, Write}, os::fd::FromRawFd};\n\nfn main() {\n    \
                  let flags = std::env::var(\"CARGO_MAKEFLAGS\").unwrap();\n    \
                  let fds = flags.split_once(\"--jobserver-fds=\").unwrap().1.split(' ').next().unwrap().to_owned();\n    \
                  assert!(flags.contains(&format!(\"--jobserver-auth={fds}\")), \"{flags}\");\n    \
                  let (read, write) = fds.split_once(',').unwrap();\n    \
                  let mut read = unsafe { std::fs::File::from_raw_fd(read.parse().unwrap()) };\n    \
                  let mut write = unsafe { std::fs::File::from_raw_fd(write.parse().unwrap()) };\n    \
                  let mut token = [0];\n    read.read_exact(&mut token).unwrap();\n    \
                  write.write_all(&token).unwrap();\n    \
                  println!(\"cargo::rustc-env=TOKEN={}\", char::from(token[0]));\n}\n";
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"jobs\"]\n"),
        ("jobs/subrosa.toml", "[package]\nname = \"jobs\"\n"),
        ("jobs/build.rs", script),
        ("jobs/src/lib.rs", "pub const TOKEN: &str = env!(\"TOKEN\");\n"),
    ];
    let scratch = Scratch::new();
    let root = scratch.write("jobs", &files);
    scratch.plan(&root);
    let (build, _) = scratch.limited(&root, Mode::Build, Some(2), false);
    let built = build.outcome.unwrap();
    let found = (built.done()).find(|done| done.run).unwrap().found.as_ref().unwrap();
    let env: Vec<(&str, &str)> = (found.env.iter())
        .map(|(name, value)| (name.as_str(), value.text.as_str()))
        .collect();
    assert_eq!(env, [("TOKEN", "|")]);
}

/// Contract: a failed run immediately retries with missing declared variables that
/// subrosa has. Successful runs follow the same rule. The second run starts in an emptied output directory. Cargo gives
/// each script each variable of its environment, so such a script succeeds with Cargo, as the script of openssl-sys
/// does with `OPENSSL_DIR`. Catches a failed run that reports SR5009 with no second run with its declared variable.
/// Catches a second run that finds the files of the first. Oracle: the script declares `SUBROSA_TEST_NEEDED` and fails
/// when its output directory holds a file. It writes a file there, then panics without the variable, and else gives
/// its value to its library.
#[test]
fn a_run_that_fails_without_a_declared_variable_runs_again_with_it() {
    let script = "fn main() {\n    println!(\"cargo::rerun-if-env-changed=SUBROSA_TEST_NEEDED\");\n    \
                  let out = std::path::PathBuf::from(std::env::var(\"OUT_DIR\").unwrap());\n    \
                  assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, \"a file of the first run stays\");\n    \
                  std::fs::write(out.join(\"ran\"), \"\").unwrap();\n    \
                  let value = std::env::var(\"SUBROSA_TEST_NEEDED\").unwrap();\n    \
                  println!(\"cargo::rustc-env=NEEDED={value}\");\n}\n";
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"needs\"]\n"),
        ("needs/subrosa.toml", "[package]\nname = \"needs\"\n"),
        ("needs/build.rs", script),
        ("needs/src/lib.rs", "pub const NEEDED: &str = env!(\"NEEDED\");\n"),
    ];
    let mut scratch = Scratch::new();
    scratch
        .env
        .vars
        .insert("SUBROSA_TEST_NEEDED".to_owned(), "here".to_owned());
    let root = scratch.write("needs", &files);
    scratch.plan(&root);
    let (built, processes) = scratch.build(&root);
    let runs = (processes.iter())
        .filter(|name| name.starts_with("build_script_build"))
        .count();
    assert_eq!(runs, 2, "{processes:?}");
    let found = (built.done()).find(|done| done.run).unwrap().found.as_ref().unwrap();
    let env: Vec<(&str, &str)> = (found.env.iter())
        .map(|(name, value)| (name.as_str(), value.text.as_str()))
        .collect();
    assert_eq!(env, [("NEEDED", "here")]);
}

/// Contract: a declared Windows variable uses native case rules and keys each supplied value.
/// Catches a non-ASCII case pair that appears absent, so changed host input keeps the old result.
/// Oracle: the script emits each native value as GOT. The compiler receives one, then two.
#[cfg(windows)]
#[test]
fn a_declared_non_ascii_variable_changes_the_build() {
    let mut scratch = Scratch::new();
    let root = scratch.write(
        "declared-case",
        &[
            ("subrosa.toml", "[package]\nname = \"declared-case\"\n"),
            (
                "build.rs",
                "fn main() {\n    println!(\"cargo::rerun-if-env-changed=SUBROSA_Ä\");\n    \
                 println!(\"cargo::rustc-env=GOT={}\", std::env::var(\"SUBROSA_Ä\").unwrap_or_default());\n}\n",
            ),
            ("src/lib.rs", "pub const GOT: &str = env!(\"GOT\");\n"),
        ],
    );
    scratch.plan(&root);
    for value in ["one", "two"] {
        scratch.env.vars.insert("SUBROSA_ä".to_owned(), value.to_owned());
        let (built, _) = scratch.build(&root);
        let texts = texts(&scratch.store(), &built);
        let compile = text_with(&texts, &["--crate-name declared_case"]);
        assert!(compile.ends_with(&[format!("$GOT={value}")]), "{compile:?}");
    }
}

/// Contract: runs observe package-relative
/// `rerun-if-changed` paths, including unread paths. They also observe `rerun-if-env-changed` variables. Each other
/// file leaves it alone, also when it names only one of them. Without either directive, a run observes its traced
/// reads. `whole` reads `sys/marker.txt`, so editing its library does not rerun the script. `/sys/` inside a path is
/// no file system of the kernel, so the trace keeps that read. Without a tracer, the run observes its package tree.
/// Excludes dot-prefixed names, `target`, and nested packages. The tree holds only files and directories, and subrosa
/// opens no other entry, such as a socket. Runs get each declared variable that subrosa has. The first build retries
/// immediately with missing variables. Changed values rerun the script. Each run gets `PATH`, so a run that declares
/// it runs once. On Unix the variable `tmp` is not the temporary directory, which subrosa gives each traced run, so a run
/// gets it as declared. A consumer keys the tree of a run output that it searches. New libraries there rebuild the
/// consumer even if an intermediate library's bytes stay equal. Catches root-relative paths, unkeyed declared paths,
/// irrelevant reruns, and missing traced reads. Catches trees containing hidden names, `target`, or nested packages.
/// Also catches sockets read as files and missing package trees without tracing. Catches missing declared variables,
/// ignored value changes, and retries for host variables already received. Catches blanket `/sys/` exclusions and
/// search paths keyed by text instead of the run's tree. Oracle: the fixture, by hand. `listed` builds its library
/// from the bytes of `data.txt` and from `GOT`. `linked` reads `whole` only through its library and the search path
/// of its run.
#[test]
fn a_run_observes_what_it_names_or_else_its_package() {
    let mut scratch = Scratch::new();
    scratch
        .env
        .vars
        .insert("SUBROSA_TEST_DECLARED".to_owned(), "yes".to_owned());
    if cfg!(unix) {
        scratch.env.vars.insert("tmp".to_owned(), "lower".to_owned());
    }
    let root = scratch.write("observed", OBSERVED);
    scratch.plan(&root);
    let runs = |processes: &[String]| -> usize {
        processes
            .iter()
            .filter(|name| name.starts_with("build_script_build"))
            .count()
    };
    let (cold, processes) = scratch.build(&root);
    assert_eq!((processes.len(), runs(&processes)), (11, 4), "{processes:?}");
    let texts = texts(&scratch.store(), &cold);
    let declares = text_with(&texts, &["--crate-name declares"]);
    let got = if cfg!(unix) { "$GOT=yes+lower" } else { "$GOT=yes" };
    assert!(declares.ends_with(&[got.to_owned()]), "{declares:?}");

    let edit = |path: &str, text: &str| fs::write(root.join(path), text).unwrap();
    for lib in ["listed/src/lib.rs", "declares/src/lib.rs"] {
        let text = fs::read_to_string(root.join(lib)).unwrap();
        edit(lib, &format!("{text}// edit\n"));
        assert_eq!(scratch.build(&root).1.len(), 1, "{lib}");
    }
    edit("listed/data.txt", "two");
    let (_, processes) = scratch.build(&root);
    assert_eq!((processes.len(), runs(&processes)), (2, 1), "{processes:?}");
    // The run gives the same output, so its library keeps its result.
    edit("listed/extra.txt", "two");
    let (_, processes) = scratch.build(&root);
    assert_eq!((processes.len(), runs(&processes)), (1, 1), "{processes:?}");
    scratch
        .env
        .vars
        .insert("SUBROSA_TEST_DECLARED".to_owned(), "no".to_owned());
    let (_, processes) = scratch.build(&root);
    assert_eq!((processes.len(), runs(&processes)), (2, 1), "{processes:?}");
    // A new item changes the metadata of `whole`, so `linked` runs again. The run of `whole` reads no library.
    edit("whole/src/lib.rs", "pub fn whole() {}\npub fn edit() {}\n");
    let (_, processes) = scratch.build(&root);
    let untraced = usize::from(!super::TRACED);
    assert_eq!(
        (processes.len(), runs(&processes)),
        (2 + untraced, untraced),
        "{processes:?}"
    );
    edit("whole/sys/marker.txt", "two");
    let (_, processes) = scratch.build(&root);
    assert_eq!((processes.len(), runs(&processes)), (3, 1), "{processes:?}");
    for dir in ["whole/target", "whole/nested"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    edit("whole/nested/subrosa.toml", "[package]\nname = \"nested\"\n");
    for path in ["whole/.hidden", "whole/target/x", "whole/nested/x"] {
        edit(path, "x");
    }
    #[cfg(unix)]
    std::os::unix::net::UnixListener::bind(root.join("whole/socket")).unwrap();
    assert_eq!(scratch.build(&root).1.len(), 0);
}

/// Four build scripts that fail in four ways, a library after the first, and a library that needs none of them.
const SCRIPT_FAILURES: &[(&str, &str)] = &[
    (
        "subrosa.toml",
        "[workspace]\nmembers = [\"exits\", \"errs\", \"nobins\", \"unknown\", \"after\", \"fine\", \"cfgs\"]\n",
    ),
    ("exits/subrosa.toml", "[package]\nname = \"exits\"\n"),
    (
        "exits/build.rs",
        "fn main() {\n    println!(\"cargo::warning=half done\");\n    eprintln!(\"boom\");\n    \
         std::process::exit(3);\n}\n",
    ),
    ("exits/src/lib.rs", "pub fn exits() {}\n"),
    ("errs/subrosa.toml", "[package]\nname = \"errs\"\n"),
    (
        "errs/build.rs",
        "fn main() {\n    println!(\"cargo::error=no zlib\");\n    \
         for scope in [\"bin=errs\", \"tests\", \"benches\", \"examples\"] {\n        \
         println!(\"cargo::rustc-link-arg-{scope}=-v\");\n    }\n}\n",
    ),
    ("errs/src/lib.rs", "pub fn errs() {}\n"),
    ("errs/src/bin/other.rs", "fn main() {}\n"),
    ("nobins/subrosa.toml", "[package]\nname = \"nobins\"\n"),
    (
        "nobins/build.rs",
        "fn main() {\n    println!(\"cargo::rustc-link-arg-bins=-v\");\n}\n",
    ),
    ("nobins/src/lib.rs", "pub fn nobins() {}\n"),
    ("unknown/subrosa.toml", "[package]\nname = \"unknown\"\n"),
    (
        "unknown/build.rs",
        "fn main() {\n    println!(\"cargo::nonsense=1\");\n}\n",
    ),
    ("unknown/src/lib.rs", "pub fn unknown() {}\n"),
    (
        "after/subrosa.toml",
        "[package]\nname = \"after\"\n\n[deps]\nexits = true\n",
    ),
    ("after/src/lib.rs", "pub fn after() {\n    exits::exits();\n}\n"),
    ("fine/subrosa.toml", "[package]\nname = \"fine\"\n"),
    ("fine/src/lib.rs", "pub fn fine() {}\n"),
    (
        "cfgs/subrosa.toml",
        "[package]\nname = \"cfgs\"\n\n[deps]\nquiet = { path = \"../vendor/quiet\", cfg = [\"fast\"] }\n\
         loud = { path = \"../vendor/loud\", cfg = [\"fast\", 'mode=\"a\"'] }\n",
    ),
    ("cfgs/src/lib.rs", ""),
    (
        "vendor/quiet/Cargo.toml",
        "[package]\nname = \"quiet\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    ),
    ("vendor/quiet/build.rs", "fn main() {}\n"),
    ("vendor/quiet/src/lib.rs", ""),
    (
        "vendor/loud/Cargo.toml",
        "[package]\nname = \"loud\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    ),
    (
        "vendor/loud/build.rs",
        "fn main() {\n    println!(\"cargo::rustc-check-cfg=cfg(fast)\");\n    \
         println!(\"cargo::rustc-check-cfg=cfg(mode, values(\\\"a\\\"))\");\n}\n",
    ),
    (
        "vendor/loud/src/lib.rs",
        "#[cfg(not(all(fast, mode = \"a\")))]\ncompile_error!(\"a cfg is lost\");\n",
    ),
];

/// Contract: nonzero exits report SR5009 with stdout and stderr heads. `cargo::error` reports
/// SR5009 with each message. Cargo-rejected directives and non-directive lines also fail. A member's cfg for an
/// external package requires a manifest or run declaration. Otherwise, it reports SR1014 after the run.
/// `rustc-check-cfg` declarations satisfy this check. A failure stops only the crates after it: an independent
/// library still publishes. Catches failures without script output, lost `error` messages, and link arguments for
/// absent crates. A binary with another name or a same-name crate of another kind does not satisfy the target. Also
/// catches accepted unknown keys and run failures reported as compile failures. Catches accepted undeclared cfgs and
/// rejected run-declared cfgs. Oracle: the build script rules, the solver, and `BuildOutput::parse` of the pinned
/// Cargo, by hand from the fixture.
#[test]
fn a_failing_build_script_fails_with_its_messages_and_stops_only_its_dependents() {
    let scratch = Scratch::new();
    let root = scratch.write("failing", SCRIPT_FAILURES);
    scratch.plan(&root);
    let (build, _) = scratch.run(&root, Mode::Build);
    assert_eq!(build.report.failed, Vec::<String>::new());
    let mut errors: Vec<(&str, String, Vec<String>)> = Vec::new();
    let failed = build.outcome.unwrap_err();
    for error in &failed {
        errors.push((error.code, error.message.clone(), error.notes.clone()));
    }
    errors.sort();
    let note = |text: &str| text.to_owned();
    assert_eq!(
        errors,
        [
            (
                "SR1014",
                note("`quiet` declares no cfg `fast`"),
                vec![note("neither its manifest nor its build script declares it")]
            ),
            (
                "SR5009",
                note("the build script of `errs` failed: it wrote errors"),
                ["no zlib", "a binary of that name", "a test", "a bench", "an example"]
                    .iter()
                    .enumerate()
                    .map(|(at, what)| match at {
                        0 => note(what),
                        _ => format!("a link argument applies to {what}, and the package has none"),
                    })
                    .collect()
            ),
            (
                "SR5009",
                note("the build script of `exits` failed: it exited with code 3"),
                vec![
                    note("its standard output begins:\ncargo::warning=half done"),
                    note("its standard error begins:\nboom"),
                ]
            ),
            (
                "SR5009",
                note("the build script of `nobins` failed: it wrote errors"),
                vec![note("a link argument applies to a binary, and the package has none")]
            ),
            (
                "SR5009",
                note("the build script of `unknown` failed: it wrote a line that is no directive"),
                vec![note("`cargo::nonsense=1`: Cargo does not know its key")]
            ),
        ]
    );
    let published = fs::read_dir(scratch.dir.join("store/results-v15")).unwrap().count();
    assert_eq!(
        published,
        10 + TRACER,
        "the compiles of six scripts, the run of `loud` and its tree, `fine`, `loud`, and the tracer"
    );
}

/// Contract (SR5002 in `cli/surface/codes.rs`): failed store effects report the path before the host error. The user can
/// identify the failed file. Catches a store error that names no path, as before, or that names the parent of the
/// path that failed. Oracle: the fixture, by hand. A file takes the place of the directory `tmp` of the store, which
/// holds the operations that a crash can have cut. So the first action cannot list it before its operation begins.
/// std gives the error of the host for the same listing.
#[test]
fn a_store_effect_that_fails_names_its_path() {
    let scratch = Scratch::new();
    let one = scratch.dir.join("one");
    scratch.plan(&one);
    let private = scratch.store().root().join("tmp");
    fs::remove_dir_all(&private).unwrap_or_default();
    fs::write(&private, "").unwrap();
    let (build, _) = scratch.run(&one, Mode::Build);
    let errors = build.outcome.unwrap_err();
    let host = fs::read_dir(&private).unwrap_err();
    let expected = format!("the store failed: {}: {host}", private.display());
    assert!(!errors.is_empty());
    for error in &errors {
        assert_eq!((error.code, error.message.as_str()), ("SR5002", expected.as_str()));
    }
}

/// Contract: under `--fail-fast`, a store error that fails an action stops the build, as a failed compile does: no
/// action starts after it. Catches a store error of a readied action that fails its node and lets each other action
/// start and fail in turn. Oracle: the fixture, by hand. A file takes the place of the area `incr-v1` of the store, so
/// each of the three independent crates fails with SR5002 when its token readies it: it cannot take its incremental
/// slot. With one token, one action runs at a time. So the build that keeps going fails each crate, and the build that
/// fails fast fails one, and skips the two others.
#[test]
fn a_store_error_stops_a_build_that_fails_fast() {
    let files = [
        ("subrosa.toml", "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n"),
        ("a/subrosa.toml", "[package]\nname = \"a\"\n"),
        ("a/src/lib.rs", "pub fn a() {}\n"),
        ("b/subrosa.toml", "[package]\nname = \"b\"\n"),
        ("b/src/lib.rs", "pub fn b() {}\n"),
        ("c/subrosa.toml", "[package]\nname = \"c\"\n"),
        ("c/src/lib.rs", "pub fn c() {}\n"),
    ];
    let scratch = Scratch::new();
    let root = scratch.write("apart", &files);
    scratch.plan(&root);
    let slots = scratch.store().root().join("incr-v1");
    fs::remove_dir_all(&slots).unwrap_or_default();
    fs::write(&slots, "").unwrap();
    for (fail_fast, failed) in [(false, 3), (true, 1)] {
        let (build, _) = scratch.limited(&root, Mode::Build, Some(1), fail_fast);
        let codes: Vec<&str> = (build.outcome.as_ref().unwrap_err().iter())
            .map(|error| error.code)
            .collect();
        assert_eq!(codes, vec!["SR5002"; failed], "--fail-fast {fail_fast}");
        let ends = |end: End| {
            (build.report.log.events.iter())
                .filter(|event| matches!(event.kind, Kind::End(held, _) if held == end))
                .count()
        };
        assert_eq!(
            (ends(End::Failed), ends(End::Skipped)),
            (failed, 3 - failed),
            "--fail-fast {fail_fast}"
        );
    }
}

/// Contract: a campaign reads each line of libFuzzer as it comes. A status line gives the runs, the coverage, the
/// corpus, and the runs each second, also after output of the target on its line. A line that only starts with `#`,
/// such as the recommended dictionary, a frame of a stack, or the bytes of an input, gives none. The counters come from
/// the final stats and the seed line. The first line that starts with `SUMMARY:` stays. A line of 1 MiB of `#` with no
/// tab, as a target prints its input, reads in one scan. Catches a lost or a false progress, a summary that a later one
/// replaces or that the output of a target gives, counters that the status lines change, and a read that scans from
/// each `#`. Oracle: the lines of libFuzzer (libfuzzer-sys 0.4.13, ASan) for a campaign of `-runs=200000 -seed=1`, one
/// of `-max_total_time=4`, a planted panic, and a planted heap overflow, by hand.
#[test]
fn a_campaign_reads_the_lines_of_libfuzzer() {
    let lines = [
        ("INFO: Seed: 1", None),
        (
            "#2\tINITED cov: 28 ft: 28 corp: 1/7b exec/s: 0 rss: 33Mb",
            Some("2 runs · cov 28 · corp 1/7b · 0/s"),
        ),
        (
            "#3\tNEW    cov: 28 ft: 29 corp: 2/14b lim: 7 exec/s: 0 rss: 34Mb L: 7/7 MS: 1 ChangeBinInt-",
            Some("3 runs · cov 28 · corp 2/14b · 0/s"),
        ),
        (
            "#15\tREDUCE cov: 29 ft: 33 corp: 5/29b lim: 7 exec/s: 0 rss: 35Mb L: 6/7 MS: 3 ChangeBinInt-ChangeBinInt-\
             EraseBytes-",
            Some("15 runs · cov 29 · corp 5/29b · 0/s"),
        ),
        (
            "input of 7 bytes#1048576\tpulse  cov: 35 ft: 132 corp: 96/2858b lim: 4096 exec/s: 524288 rss: 160Mb",
            Some("1048576 runs · cov 35 · corp 96/2858b · 524288/s"),
        ),
        ("###### Recommended dictionary. ######", None),
        ("\"\\377\\377\" # Uses: 1184", None),
        (
            "    #0 0x5a439cd32011  (/tmp/probe/target/x86_64-unknown-linux-gnu/release/status+0x128011) (BuildId: \
             6ef9af95b411f43920d2080dfc2c20bdaf1390ce)",
            None,
        ),
        ("TEST SUMMARY: 3 inputs", None),
        (
            "SUMMARY: AddressSanitizer: heap-buffer-overflow (/tmp/probe/target/x86_64-unknown-linux-gnu/release/\
             status+0x14fd96) (BuildId: 6ef9af95b411f43920d2080dfc2c20bdaf1390ce) ",
            None,
        ),
        ("#", None),
        ("SUMMARY: libFuzzer: deadly signal", None),
        (
            "#200000\tDONE   cov: 35 ft: 132 corp: 95/3004b lim: 1445 exec/s: 0 rss: 68Mb",
            Some("200000 runs · cov 35 · corp 95/3004b · 0/s"),
        ),
        ("stat::number_of_executed_units: 200000", None),
        ("stat::new_units_added:          258", None),
    ];
    let mut campaign = super::Campaign::default();
    for (line, progress) in lines {
        assert_eq!(campaign.read(line.as_bytes()).as_deref(), progress, "{line}");
    }
    let summary = "SUMMARY: AddressSanitizer: heap-buffer-overflow (/tmp/probe/target/x86_64-unknown-linux-gnu/release/\
                   status+0x14fd96) (BuildId: 6ef9af95b411f43920d2080dfc2c20bdaf1390ce)";
    assert_eq!(
        (campaign.runs, campaign.new, campaign.seed, campaign.summary.as_deref()),
        (Some(200_000), Some(258), Some(1), Some(summary))
    );
    let line = "#".repeat(1 << 20);
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || send.send(super::Campaign::default().read(line.as_bytes())));
    assert_eq!(receive.recv_timeout(std::time::Duration::from_secs(5)), Ok(None));
}

/// Contract: the starts of the test runs of one command hold at most the action capacity of
/// expected peaks. A start takes its recorded peak, rounded up to 8 MiB, plus 25 percent, or with no record the share of
/// a token for each of its tokens, and at most the whole capacity. So two starts whose peaks pass the capacity do not
/// run at once, starts that fit run at once, and a start above the capacity waits for each other start, then runs
/// alone. Catches a sum with no bound, a start above the capacity that never starts, a start with no record that takes
/// no bytes, and a peak rounded down. Oracle: the written rule, by hand, with a capacity of 64 MiB (8 units of 8 MiB)
/// and 4 jobs (a share of 2 units). A peak of 20 MiB rounds up to 3 units, and its quarter gives 4.
#[test]
fn the_starts_of_a_command_hold_at_most_its_memory() {
    use std::{future::poll_fn, pin::Pin, pin::pin, task::Poll};

    /// Whether `take` waits: one poll of it.
    async fn waits<F: Future>(take: &mut Pin<&mut F>) -> bool {
        poll_fn(|cx| Poll::Ready(take.as_mut().poll(cx).is_pending())).await
    }
    const MIB: u64 = 1024 * 1024;
    // Under host pressure each start beside another takes the whole room, which the oracle leaves out.
    assert!(
        !rt::memory().unwrap().1,
        "the test needs a host with no memory pressure"
    );
    rt::Runtime::new().unwrap().run(async |runtime| {
        let room = super::runner::Room::new(64 * MIB);
        let take = |peak: Option<u64>, tokens| room.take(runtime, (peak, false), (tokens, 4));
        let (first, second) = (take(Some(20 * MIB), 1).await, take(Some(20 * MIB), 1).await);
        let mut third = pin!(take(Some(1), 1));
        assert!(waits(&mut third).await, "a third start fits beside two of 4 units");
        drop(first);
        let third = third.await;
        let mut large = pin!(take(Some(1 << 40), 1));
        assert!(
            waits(&mut large).await,
            "a start above the capacity runs beside another"
        );
        drop((second, third));
        let large = large.await;
        let mut share = pin!(take(None, 1));
        assert!(
            waits(&mut share).await,
            "a start runs beside a start above the capacity"
        );
        drop(large);
        let mut shares = vec![share.await];
        for _ in 0..3 {
            shares.push(take(None, 1).await);
        }
        let mut fifth = pin!(take(None, 1));
        assert!(waits(&mut fifth).await, "five shares of a token fit four tokens");
        drop(shares);
        drop(fifth.await);
        let mut wide = pin!(take(None, 4));
        assert!(
            !waits(&mut wide).await,
            "a start of four tokens with no record waits in an empty room"
        );
    });
}
