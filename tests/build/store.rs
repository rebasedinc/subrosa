//! The store under builds: its sweeps, its operations, its evictor, its floor, and its recovery after a crash.

use super::CFG_IF;
use super::CFG_IF_ARCHIVE;
use super::Gate;
use super::Scratch;
use super::age;
use super::editor_scratch;
use super::file_identity;
use super::flushed;
use super::git;
use super::json::Json;
use super::origin;
use super::packaged;
use super::pinned;
use super::reaped;
use super::records;
use super::required;
use super::summary;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;

/// Contract: `sr store gc` keeps each item that a live root of the store holds: each output
/// that the state of a workspace where a command runs reads, its tracer, and each output that its last editor project
/// file names. It removes what only a workspace that is gone held: its outputs, its state, and its slots. Catches a gone
/// workspace that counts as live, a state that roots nothing, a tracer that no state holds (the next build writes it
/// again), and an editor file that roots nothing. Oracle: the fixture, by hand: workspace `two` edits `util`, so its
/// `util` and `app` are its own, and the build of `one` runs six actions: the build script of `util` and its run,
/// `util`, `derive`, `testkit`, and `app`. The test holds the activity lock of `one`, as a command that runs there.
#[test]
fn a_sweep_keeps_each_root_and_removes_the_rest() {
    let scratch = editor_scratch("sweep");
    let main = scratch.0.join("app/src/main.rs").display().to_string();
    let argument = format!(r#"{{"path":"{}"}}"#, main.replace('\\', r"\\"));
    for args in [&["build"][..], &["editor", "project", &argument]] {
        assert_eq!(scratch.sr(args).status.code(), Some(0));
    }
    let kept = scratch.outputs();
    let two = scratch.0.join("two");
    for file in [
        "subrosa.toml",
        "util/subrosa.toml",
        "util/build.rs",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
        "testkit/subrosa.toml",
        "testkit/src/lib.rs",
        "derive/subrosa.toml",
        "derive/src/lib.rs",
    ] {
        let to = file.split('/').fold(two.clone(), |path, part| path.join(part));
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), to).unwrap();
    }
    let util = fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap();
    fs::write(
        two.join("util").join("src").join("lib.rs"),
        format!("{util}pub const TWO: u8 = 2;\n"),
    )
    .unwrap();
    let built = scratch.command(&["build"]).current_dir(&two).output().unwrap();
    assert_eq!(
        built.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert!(scratch.outputs().len() > kept.len());
    let store = scratch.0.join("store");
    let listed = |area: &str| -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = (fs::read_dir(store.join(area)).unwrap().flatten())
            .map(|entry| entry.file_name())
            .collect();
        names.sort();
        names
    };
    // The workspace `two` by its ID, which its `root` file names.
    let named = |id: &std::ffi::OsString| fs::read_to_string(store.join("state").join(id).join("root")).unwrap();
    let others = |area: &str| -> Vec<std::ffi::OsString> {
        (listed(area).into_iter())
            .filter(|id| !named(id).ends_with("two"))
            .collect()
    };
    let (states, slots) = (others("state"), others("incr-v1"));
    assert!(states.len() < listed("state").len());
    // A removal that fails leaves `two` a root, which can keep its outputs. So a failure names that cause here.
    subrosa::sys::fs::remove_protected(&two).unwrap();
    assert!(!two.exists(), "the removal of `two` left it");
    let _live = live(&scratch, &scratch.0);
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    // What the store holds after the sweep: each extra output with its time and its files, the root of each state,
    // the listing of `incr-v1` with whether a process holds each lock (as `sys::fs::held` tests it), and each mark of
    // `tmp`.
    let evidence = || {
        let names = |dir: &Path| -> Vec<String> {
            let mut names: Vec<String> = (fs::read_dir(dir).into_iter().flatten().flatten())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let extra: Vec<String> = (scratch.outputs().into_iter())
            .filter(|dir| !kept.contains(dir))
            .map(|dir| {
                format!(
                    "{dir:?} {:?} {:?}",
                    fs::metadata(&dir).and_then(|m| m.modified()),
                    names(&dir)
                )
            })
            .collect();
        let roots: Vec<String> = (names(&store.join("state")).into_iter())
            .map(|id| {
                format!(
                    "{id} {:?}",
                    fs::read_to_string(store.join("state").join(&id).join("root"))
                )
            })
            .collect();
        let mut slots = Vec::new();
        for workspace in names(&store.join("incr-v1")) {
            let dir = store.join("incr-v1").join(&workspace);
            for entry in names(&dir) {
                let held = entry.ends_with(".lock")
                    && fs::File::open(dir.join(&entry))
                        .is_ok_and(|lock| matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
                slots.push(format!("{workspace}/{entry}{}", if held { " held" } else { "" }));
            }
        }
        let marks: Vec<String> = (names(&store.join("tmp")).into_iter())
            .map(|id| format!("{id} {:?}", names(&store.join("tmp").join(&id))))
            .collect();
        format!("extra {extra:#?}\nstates {roots:#?}\nincr-v1 {slots:#?}\nmarks {marks:#?}")
    };
    assert_eq!(scratch.outputs(), kept, "after the sweep:\n{}", evidence());
    // The state and the slots of `one` stay, and those of `two` go.
    assert_eq!((listed("state"), listed("incr-v1")), (states, slots));
    // No lock holds a slot of `one`, so each goes with its links and its libraries, and its lock stays.
    for entry in fs::read_dir(store.join("incr-v1").join(&listed("incr-v1")[0]))
        .unwrap()
        .flatten()
    {
        assert!(entry.file_name().to_string_lossy().ends_with(".lock"), "{entry:?}");
    }
    // A warm build starts no process.
    let trace = scratch.0.with_extension("trace.json");
    let warm = scratch.sr(&["--trace", trace.to_str().unwrap(), "build"]);
    let text = fs::read_to_string(&trace).unwrap();
    let spans =
        text.matches("\"cat\":\"process\"").count() - text.matches("\"name\":\"env\",\"cat\":\"process\"").count();
    assert_eq!(
        (summary(&warm), spans),
        ("profile=dev · 0 compiled, 6 reused\n".to_owned(), 0)
    );
    let app = scratch
        .0
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(Command::new(app).output().unwrap().stdout, b"hi\n");
    // With no state of this build of subrosa, the editor file alone holds the library of the proc macro.
    let derive = format!("{}derive", std::env::consts::DLL_PREFIX);
    let library = || {
        let holds = |dir: &PathBuf| {
            (fs::read_dir(dir).unwrap().flatten())
                .map(|file| file.file_name().to_string_lossy().into_owned())
                .any(|name| name.starts_with(&derive) && name.ends_with(std::env::consts::DLL_SUFFIX))
        };
        scratch.outputs().into_iter().find(holds)
    };
    let held = library().unwrap();
    for dir in fs::read_dir(store.join("state")).unwrap().flatten() {
        for file in fs::read_dir(dir.path()).unwrap().flatten() {
            if file.file_name().to_string_lossy().starts_with("state-") {
                fs::remove_file(file.path()).unwrap();
            }
        }
    }
    assert_eq!(
        scratch.sr(&["store", "gc", "--set", "store-size=0"]).status.code(),
        Some(0)
    );
    assert_eq!(library(), Some(held));
}

/// The ID of an operation of the boot `deadbeefdeadbeef`, which no host gives this run, that began now. Its time is the
/// second part, in hexadecimal nanoseconds since the epoch, as `sys::fs::operation_id` writes it.
fn begun_now() -> String {
    begun_in("deadbeefdeadbeef")
}

/// The ID of an operation of the boot `boot` that began now, of the process of the test, as [`begun_now`] gives it.
fn begun_in(boot: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    format!("{boot}-{:x}-{:x}-0", now.as_nanos(), std::process::id())
}

pub(super) const GATE_FILES: &[&str] = &["app/src/main.rs", "gate/subrosa.toml", "gate/src/lib.rs"];

/// Copy the workspace manifests, the library, and the selected sources into a second worktree.
pub(super) fn copy_workspace(scratch: &Scratch, to: &Path, extra: &[&str]) {
    for file in [
        "subrosa.toml",
        "util/subrosa.toml",
        "util/src/lib.rs",
        "app/subrosa.toml",
    ]
    .iter()
    .chain(extra)
    {
        let target = to.join(file);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), target).unwrap();
    }
}

fn edit_util(two: &Path) {
    use std::io::Write as _;
    fs::OpenOptions::new()
        .append(true)
        .open(two.join("util/src/lib.rs"))
        .unwrap()
        .write_all(b"pub const TWO: u8 = 2;\n")
        .unwrap();
}

/// The output directory of `scratch` that holds a library whose file name starts with `name`, as a proc macro gives it.
fn library(scratch: &Scratch, name: &str) -> Option<PathBuf> {
    let prefix = format!("{}{name}", std::env::consts::DLL_PREFIX);
    let holds = |dir: &PathBuf| {
        (fs::read_dir(dir).unwrap().flatten())
            .map(|file| file.file_name().to_string_lossy().into_owned())
            .any(|file| file.starts_with(&prefix) && file.ends_with(std::env::consts::DLL_SUFFIX))
    };
    scratch.outputs().into_iter().find(holds)
}

/// Contract: a sweep removes the items of a batch only once each operation whose lock
/// was held when the batch was written has ended. So an operation that began before a batch uses each item that it
/// found. Catches a batch that does not wait for its operations, which removes the library of a proc macro that a
/// running compile loaded. Oracle: workspace `two` edits `util`, so it compiles `util` with the library of `gate` that
/// workspace `one` built, and waits at the [`Gate`]. Then the test removes the manifest of `one`, so no root holds it.
#[test]
fn an_operation_that_began_before_a_batch_keeps_what_it_read() {
    let scratch = Scratch::new("batch");
    let mut gate = Gate::new(&scratch);
    gate.open();
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let two = scratch.0.join("two");
    copy_workspace(&scratch, &two, GATE_FILES);
    edit_util(&two);
    gate.close();
    let piped = std::process::Stdio::piped;
    let running = scratch
        .command(&["build"])
        .current_dir(&two)
        .stdout(piped())
        .stderr(piped())
        .spawn();
    let mut running = reaped::Reaped(Some(running.unwrap()));
    gate.reached();
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let held = library(&scratch, "gate").unwrap();
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    let stderr = String::from_utf8_lossy(&swept.stderr);
    assert_eq!(swept.status.code(), Some(0), "{stderr}");
    assert!(stderr.ends_with(" wait for operations that run\n"), "{stderr}");
    assert_eq!(library(&scratch, "gate"), Some(held));
    gate.open();
    let ended = running.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(
        ended.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ended.stderr)
    );
    let app = two
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(Command::new(app).output().unwrap().stdout, b"hi\n");
}

/// Contract: a result record goes in the batch of its output directory. So an operation that read the record before the
/// batch reads it again while the operation lives. Catches a record that a sweep removes at once, which gives a false
/// SR4016 when `sr check --all-contexts` reads the facts of its compiles after the build. Oracle: workspace `two` edits
/// `util`, waits at the [`Gate`] in its compile, and reuses the other checks of workspace `one`. Then the test removes
/// the manifest of `one`, so no root holds them, and sweeps with `store-size=0`. Both plants fail with SR4016: a result
/// record, or an invocation record, that goes at once.
#[test]
fn a_result_record_stays_while_an_operation_that_read_it_lives() {
    let scratch = Scratch::new("reread");
    let mut gate = Gate::new(&scratch);
    gate.open();
    let checked = scratch.sr(&["check", "--all-contexts"]);
    assert_eq!(checked.status.code(), Some(0));
    let two = scratch.0.join("two");
    copy_workspace(&scratch, &two, GATE_FILES);
    edit_util(&two);
    gate.close();
    let piped = std::process::Stdio::piped;
    let running = scratch
        .command(&["check", "--all-contexts"])
        .current_dir(&two)
        .stdout(piped())
        .stderr(piped())
        .spawn();
    let mut running = reaped::Reaped(Some(running.unwrap()));
    gate.reached();
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    let stderr = String::from_utf8_lossy(&swept.stderr);
    assert_eq!(swept.status.code(), Some(0), "{stderr}");
    assert!(stderr.ends_with(" wait for operations that run\n"), "{stderr}");
    // The sweep removes the files of the gate, and the compile of the tests of `util` opens them.
    gate.open();
    let ended = running.0.take().unwrap().wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(ended.status.code(), Some(0), "{stderr}");
    assert!(!stderr.contains("SR4016"), "{stderr}");
}

/// Contract: an operation that began after a batch takes back each item of it that it
/// looks up by name, before it uses the item. So a sweep that removes the batch once its operations ended keeps the
/// item while the later operation runs. Catches a lookup by name that leaves the name in its batch, which removes a tree
/// that a running build reads. Oracle: workspace `one` downloads `cfg-if` from a test origin, then goes. A first sweep
/// puts its tree in a batch that waits for an operation lock of this boot that the test holds. Workspace `two` needs the
/// tree, and waits at the [`Gate`]. Then the test lets its lock go and sweeps again. The origin served the archive once.
/// The operation is of this boot, as a live operation is: the free lock of a mark of another boot names a crash, whose
/// recovery removes each tree of the last 2 s on Windows (`Store::recover`, CI run 44988144121).
#[test]
fn an_operation_after_a_batch_takes_back_what_it_reads() {
    let scratch = Scratch::new("takeback");
    let mut gate = Gate::new(&scratch);
    gate.open();
    let (url, log) = origin::origin(|asked| match asked.path.as_str() {
        "/dl/cfg-if-1.0.4.crate" => (200, Vec::new(), CFG_IF_ARCHIVE.to_vec()),
        _ => (404, Vec::new(), Vec::new()),
    });
    scratch.write(
        "registry/config.json",
        &format!("{{\"dl\":\"{url}/dl/{{crate}}-{{version}}.crate\"}}"),
    );
    scratch.write("registry/cf/g-/cfg-if", CFG_IF);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\ncfg-if = \"1\"\n",
    );
    let index = format!("index={}", scratch.0.join("registry").display());
    assert_eq!(scratch.sr(&["build", "--set", &index]).status.code(), Some(0));
    assert_eq!(origin::taken(&log), ["/dl/cfg-if-1.0.4.crate 200"]);
    let two = scratch.0.join("two");
    copy_workspace(&scratch, &two, GATE_FILES);
    // `two` compiles `util`, so its build waits at the gate.
    edit_util(&two);
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let tree = (fs::read_dir(scratch.0.join("store/src-v1")).unwrap().flatten())
        .map(|entry| entry.path())
        .find(|path| path.is_dir())
        .unwrap();
    // A live operation of this boot. The flush of the build removed its own mark.
    let boot = subrosa::sys::fs::boot().expect("each host of the tests gives its boot");
    let mark = scratch.0.join("store/tmp").join(begun_in(boot));
    fs::create_dir_all(&mark).unwrap();
    let held = fs::File::create(mark.join("operation.lock")).unwrap();
    held.lock().unwrap();
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    let stderr = String::from_utf8_lossy(&swept.stderr);
    assert_eq!(swept.status.code(), Some(0), "{stderr}");
    assert!(stderr.ends_with(" wait for operations that run\n"), "{stderr}");
    assert!(tree.is_dir());
    gate.close();
    let piped = std::process::Stdio::piped;
    let running = scratch
        .command(&["build", "--set", &index])
        .current_dir(&two)
        .stdout(piped())
        .stderr(piped())
        .spawn();
    let mut running = reaped::Reaped(Some(running.unwrap()));
    gate.reached();
    drop(held);
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    assert!(tree.is_dir(), "the sweep removed a tree that a running build took back");
    gate.open();
    let ended = running.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(
        ended.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ended.stderr)
    );
    assert_eq!(origin::taken(&log), Vec::<String>::new());
}

/// Contract: a sweep holds each item that a root can hold while the state of a workspace that a command used lately does
/// not read, because a reader cannot show such an item free. A busy process can lack the bytes to read a large state.
/// Catches a state that does not read and so roots nothing, which removes each output of its workspace, and the next
/// command builds each one again. Oracle: a build, then its state file overwritten with bytes that no build of subrosa
/// reads, then a sweep with `store-size=0`.
#[test]
fn a_state_that_does_not_read_keeps_each_output() {
    let scratch = Scratch::new("unread");
    let built = scratch.sr(&["build"]);
    assert_eq!(built.status.code(), Some(0));
    let outputs = scratch.outputs();
    let states = (fs::read_dir(scratch.0.join("store/state")).unwrap().flatten())
        .flat_map(|workspace| fs::read_dir(workspace.path()).unwrap().flatten())
        .map(|entry| entry.path())
        .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("state-"));
    for state in states {
        fs::write(state, "no state").unwrap();
    }
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    assert_eq!(scratch.outputs(), outputs);
}

/// Contract: the evictor of a command frees space while the command works. Past 95% of the budget, it removes an output
/// of a worktree where no command runs, before the build ends, and the build succeeds. It first demotes that worktree,
/// so the test binaries of its `deps/` go too (disk spec D7). Catches a store that only a sweep at the close of a
/// command bounds, and a worktree that keeps its outputs while no command runs. Oracle: worktree `one` tests, which
/// places the test binaries of `util`, `app`, and `gate`, each with its PDB on Windows, then idles. Worktree `two`,
/// beside it, edits `util`, so it takes no output of `util` of `one`, and its build waits at the [`Gate`] with
/// `store-size=1KiB`. The library of `util` of `one` and the test binaries of `one` go while the gate holds that build.
#[test]
fn the_evictor_frees_space_while_a_command_works() {
    let scratch = Scratch::new("evictor");
    let mut gate = Gate::new(&scratch);
    gate.open();
    let tested = scratch.sr(&["test"]);
    assert_eq!(tested.status.code(), Some(0));
    assert_eq!(deps(&scratch.0).len(), 3 * PLACED);
    let rlib = |dir: &PathBuf| {
        (fs::read_dir(dir).unwrap().flatten())
            .map(|file| file.file_name().to_string_lossy().into_owned())
            .any(|file| file.starts_with("libutil-") && file.ends_with(".rlib"))
    };
    let old = scratch.outputs().into_iter().find(rlib).unwrap();
    // A command below `one` would hold the activity lock of `one` too, so `two` is beside it.
    let two = scratch.0.with_file_name("two");
    copy_workspace(&scratch, &two, GATE_FILES);
    edit_util(&two);
    gate.close();
    let piped = std::process::Stdio::piped;
    let running = (scratch
        .command(&["build", "--set", "store-size=1KiB"])
        .current_dir(&two))
    .stdout(piped())
    .stderr(piped())
    .spawn();
    let mut running = reaped::Reaped(Some(running.unwrap()));
    gate.reached();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while old.is_dir() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let gone = (!old.is_dir(), deps(&scratch.0));
    gate.open();
    let ended = running.0.take().unwrap().wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert_eq!((gone, ended.status.code()), ((true, Vec::new()), Some(0)), "{stderr}");
}

/// Contract: a build that dies leaves its mark of this boot and an output directory with no
/// seal. A sweep removes the directory, because no operation that began before it lives, and keeps the mark, because
/// a crash of the host can still cut the records of its operation. The next build compiles. Catches a directory with
/// no seal that stays forever, and a mark of this boot that goes. Oracle: the test kills the build while the [`Gate`]
/// holds its compile of `util`, whose directory has no seal then.
#[test]
fn a_dead_operation_leaves_nothing_that_a_sweep_keeps() {
    let scratch = Scratch::new("dead");
    let mut gate = Gate::new(&scratch);
    let piped = std::process::Stdio::piped;
    let running = scratch.command(&["build"]).stdout(piped()).stderr(piped()).spawn();
    let mut running = reaped::Reaped(Some(running.unwrap()));
    gate.reached();
    let sealed = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
    let unsealed: Vec<PathBuf> = (scratch.outputs().into_iter())
        .filter(|dir| fs::metadata(dir).unwrap().modified().unwrap() != sealed)
        .collect();
    assert_eq!(unsealed.len(), 1, "{unsealed:?}");
    let mut child = running.0.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    gate.gone();
    gate.open();
    let tmp = scratch.0.join("store/tmp");
    let marks: Vec<PathBuf> = fs::read_dir(&tmp).unwrap().map(|mark| mark.unwrap().path()).collect();
    assert_eq!(marks.len(), 1, "{marks:?}");
    // A child of the build can hold a copy of the lock of its operation for a moment after the build dies.
    let lock = fs::File::open(marks[0].join("operation.lock")).unwrap();
    while lock.try_lock().is_err() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    lock.unlock().unwrap();
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    assert!(!unsealed[0].exists());
    let kept: Vec<PathBuf> = fs::read_dir(&tmp).unwrap().map(|mark| mark.unwrap().path()).collect();
    assert_eq!(kept, marks);
    let built = scratch.sr(&["build"]);
    assert_eq!(summary(&built), "profile=dev · 3 compiled, 0 reused\n");
}

/// Contract: a check of an import that dies leaves its private directory `import/` in
/// its mark of this boot. The next sweep removes `import/`, because no record of the store names a path in it, and
/// keeps the mark, as it keeps each mark of this boot. A sweep while the check runs keeps `import/`. `sr store stats`
/// counts the bytes of `import/` once. Catches an `import/` that a sweep keeps as staging of this boot, a mark of this
/// boot that goes with it, an `import/` of a check that runs that goes, and the bytes of `import/` counted again in its
/// mark. Oracle: the test kills the check while the [`Gate`] holds the compile of `util` in its cold build, so
/// `import/` holds the private copy then. A walk of `tmp/` in the test gives the logical bytes of staging.
#[test]
fn a_sweep_removes_the_private_directory_of_a_dead_check() {
    let scratch = Scratch::new("dead-check");
    let mut gate = Gate::closed(&scratch);
    let toolchain = format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel());
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n")
    };
    for (path, text) in [
        (
            "ws/Cargo.toml",
            "[workspace]\nmembers = [\"gate\", \"util\"]\nresolver = \"2\"\n".to_owned(),
        ),
        ("ws/rust-toolchain.toml", toolchain),
        ("ws/gate/Cargo.toml", package("gate") + "\n[lib]\nproc-macro = true\n"),
        ("ws/gate/src/lib.rs", gate.pause(&scratch)),
        (
            "ws/util/Cargo.toml",
            package("util") + "\n[dependencies]\ngate = { path = \"../gate\" }\n",
        ),
        ("ws/util/src/lib.rs", "gate::pause!();\n".to_owned()),
    ] {
        scratch.write(path, &text);
    }
    let piped = std::process::Stdio::piped;
    let mut check = scratch.command(&["import", "--check"]);
    let running = check
        .current_dir(scratch.0.join("ws"))
        .stdout(piped())
        .stderr(piped())
        .spawn();
    let mut running = reaped::Reaped(Some(running.unwrap()));
    gate.reached();
    let tmp = scratch.0.join("store/tmp");
    let marks: Vec<_> = fs::read_dir(&tmp)
        .unwrap()
        .map(|mark| mark.unwrap().path())
        .filter(|path| path.join("import").is_dir())
        .collect();
    assert_eq!(marks.len(), 1, "{marks:?}");
    let private = marks[0].join("import");
    // A sweep while the check runs keeps its private directory: the check holds the lock of its mark.
    let sweep = || scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    let swept = sweep();
    assert_eq!(
        swept.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&swept.stderr)
    );
    assert!(private.join("tree").is_dir(), "{}", private.display());
    let mut child = running.0.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    gate.gone();
    gate.open();
    // The nested build of the check outlives it for a moment, and removes files of its own operation until it releases
    // the lock. A child can also hold a copy of a lock. So each operation must end before the test counts `tmp/`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    for mark in fs::read_dir(&tmp).unwrap() {
        let mark = mark.unwrap().path();
        let lock = fs::File::open(mark.join("operation.lock")).unwrap();
        while lock.try_lock().is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the operation {} still holds its lock",
                mark.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    // The length of each file at or below `path`, as a scan of the store counts the logical bytes of an item.
    fn length(path: &Path) -> u64 {
        let metadata = fs::symlink_metadata(path).unwrap();
        match metadata.is_dir() {
            true => (fs::read_dir(path).unwrap().flatten())
                .map(|entry| length(&entry.path()))
                .sum(),
            false => metadata.len(),
        }
    }
    let stats = scratch.sr(&["store", "stats", "--format", "json"]);
    let logical = length(&tmp);
    let record = format!("{{\"type\":\"class\",\"name\":\"staging\",\"logical\":{logical},");
    let stdout = String::from_utf8_lossy(&stats.stdout);
    assert!(stdout.contains(&record), "{record}\n{stdout}");
    let swept = sweep();
    assert_eq!(
        swept.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&swept.stderr)
    );
    assert!(marks[0].is_dir());
    assert!(!private.exists());
}

/// Contract: a sweep that an interrupt reaches stops at its next item, and `sr store gc` then ends by the signal. So a
/// service manager that stops a unit with SIGTERM waits for no sweep that a build of the unit started. Catches a sweep
/// that runs to its end after SIGTERM and exits 0: the units of Bevy and Zed waited 90 s for it, and then killed it.
/// Oracle: the store holds 5,000 abandoned entries, which a sweep to `store-size=0` removes one at a time, far longer
/// than the delivery of a signal. The test sends SIGTERM once the first entries are gone, so the sweep runs. The command
/// ends by SIGTERM within 10 s, entries are left, and `sr store verify` passes. Unix only: Windows has no SIGTERM.
#[cfg(unix)]
#[test]
fn a_sweep_ends_by_sigterm_at_its_next_item() {
    let scratch = Scratch::new("sweep-term");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let store = scratch.0.join("store");
    for index in 0..5000 {
        let entry = store.join(format!("abandoned-{index:04}"));
        fs::create_dir(&entry).unwrap();
        fs::write(entry.join("file"), "x").unwrap();
    }
    let left = || {
        (fs::read_dir(&store).unwrap().flatten())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("abandoned-"))
            .count()
    };
    let sweep = scratch.command(&["store", "gc", "--set", "store-size=0"]).spawn();
    let mut sweep = reaped::Reaped(Some(sweep.unwrap()));
    let child = sweep.0.as_mut().unwrap();
    let start = std::time::Instant::now();
    while left() == 5000 {
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "the sweep ends before it removes an entry"
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(60),
            "the sweep removes nothing"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    super::signal(child.id(), "TERM");
    let signalled = std::time::Instant::now();
    let ended = loop {
        if let Some(ended) = child.try_wait().unwrap() {
            break ended;
        }
        assert!(
            signalled.elapsed() < std::time::Duration::from_secs(10),
            "the sweep outlives SIGTERM"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&ended),
        Some(libc::SIGTERM)
    );
    assert!(left() > 0, "the sweep removed each entry after SIGTERM");
    assert_eq!(scratch.sr(&["store", "verify"]).status.code(), Some(0));
}

/// Contract: each entry of the root `[env]` reaches each action, each run unit, and the program of
/// `sr run`, a path entry as the absolute path of the worktree. No invocation holds an entry, so only an action that reads
/// an entry keys it: a change of `GREETING` runs the build script of `util` again, which declares it, and compiles `util`
/// and `app` again, which read what it gives through `env!`, and `tool` compiles nothing. A second worktree reuses each
/// compile except that of `app`, which embeds `DATA` and the workspace root through `env!`. It runs the build script
/// of `util` again: the script of a member gets the path of its worktree.
/// Both project-defined workspace variables keep the final separator in each worktree. Catches an entry
/// in each invocation (the change compiles `tool` again), an entry that no observed set holds (the change compiles
/// nothing), and a run unit or a program of `sr run` with no entry. Oracle: the fixture, by hand: each process prints or
/// asserts the values that the root gives.
#[test]
fn env_entries_reach_each_action_and_key_only_their_readers() {
    let scratch = Scratch::new("env");
    let pin = pinned::channel();
    let root = |greeting: &str| {
        format!(
            "[workspace]\nmembers = [\"util\", \"app\", \"tool\"]\n\n[toolchain]\nchannel = \"{pin}\"\n\n\
             [env]\nGREETING = \"{greeting}\"\nDATA = {{ path = \"data\" }}\nCARGO_WORKSPACE_ROOT_DIR = {{ path = \"\" }}\n\
             CARGO_WORKSPACE_DIR = {{ path = \"\" }}\n"
        )
    };
    scratch.write("subrosa.toml", &root("hi"));
    scratch.write("data/x.txt", "the data\n");
    scratch.write(
        "util/build.rs",
        "fn main() {\n    println!(\"cargo::rerun-if-env-changed=GREETING\");\n    \
         println!(\"cargo::rustc-env=SEEN={}\", std::env::var(\"GREETING\").unwrap());\n}\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "pub fn seen() -> &'static str {\n    env!(\"SEEN\")\n}\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    let var = |name| std::env::var(name).unwrap();\n    \
         println!(\"{} {} {} {}\", env!(\"GREETING\"), util::seen(), var(\"GREETING\"), env!(\"DATA\"));\n    \
         println!(\"{}\", var(\"DATA\"));\n    println!(\"{}\", env!(\"CARGO_WORKSPACE_ROOT_DIR\"));\n    \
         println!(\"{}\", env!(\"CARGO_WORKSPACE_DIR\"));\n}\n",
    );
    scratch.write(
        "app/tests/main.rs",
        "#[test]\nfn reads_data() {\n    let data = std::path::PathBuf::from(std::env::var(\"DATA\").unwrap());\n    \
         assert_eq!(std::fs::read_to_string(data.join(\"x.txt\")).unwrap(), \"the data\\n\");\n}\n",
    );
    scratch.write("tool/subrosa.toml", "[package]\nname = \"tool\"\n");
    scratch.write("tool/src/main.rs", "fn main() {\n    println!(\"tool\");\n}\n");
    let built = scratch.sr(&["build"]);
    assert_eq!(summary(&built), "profile=dev · 5 compiled, 0 reused\n");
    let data = |root: &Path| {
        let root = fs::canonicalize(root).unwrap();
        // The fixture uses a local Windows drive, whose canonical path has this prefix.
        #[cfg(windows)]
        let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        root.join("data").display().to_string()
    };
    let run = scratch.sr(&["run", "-p", "app"]);
    let printed = |greeting: &str, data: &str| {
        let root = data.strip_suffix("data").unwrap();
        format!("{greeting} {greeting} {greeting} {data}\n{data}\n{root}\n{root}\n")
    };
    assert_eq!(String::from_utf8_lossy(&run.stdout), printed("hi", &data(&scratch.0)));
    let tested = scratch.sr(&["test", "-p", "app"]);
    assert_eq!(tested.status.code(), Some(0));
    scratch.write("subrosa.toml", &root("hello"));
    let changed = scratch.sr(&["build"]);
    assert_eq!(summary(&changed), "profile=dev · 3 compiled, 2 reused\n");
    let run = scratch.sr(&["run", "-p", "app"]);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        printed("hello", &data(&scratch.0))
    );
    // A second worktree of the same files.
    let other = scratch.0.join("other");
    for file in [
        "subrosa.toml",
        "data/x.txt",
        "util/subrosa.toml",
        "util/build.rs",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
        "app/tests/main.rs",
        "tool/subrosa.toml",
        "tool/src/main.rs",
    ] {
        fs::create_dir_all(other.join(file).parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), other.join(file)).unwrap();
    }
    age(&other);
    let copied = scratch.command(&["build"]).current_dir(&other).output().unwrap();
    assert_eq!(summary(&copied), "profile=dev · 2 compiled, 3 reused\n");
    let run = scratch
        .command(&["run", "-p", "app"])
        .current_dir(&other)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), printed("hello", &data(&other)));
    // rustc reads the deployment target of macOS with no record in dep-info, so each compile for macOS keys it.
    #[cfg(target_os = "macos")]
    {
        scratch.write(
            "subrosa.toml",
            &(root("hello") + "MACOSX_DEPLOYMENT_TARGET = \"12.0\"\n"),
        );
        let deployed = scratch.sr(&["build"]);
        assert_eq!(summary(&deployed), "profile=dev · 5 compiled, 0 reused\n");
    }
}

/// Contract: an entry `{ git = "revision" }` of the root `[env]` is the commit of `HEAD`, and only a compile gets it. So
/// a commit compiles again only the crate that reads the entry. Catches an entry that a build script gets, which each
/// commit runs again, a value that a commit leaves stale, and a branch in `packed-refs` that reads as no commit.
/// Oracle: `git rev-parse HEAD`, and the fixture by hand: `app` prints the entry and whether its build script got it.
#[test]
fn a_revision_entry_keys_only_the_compiles_that_read_it() {
    let scratch = Scratch::new("env-revision");
    scratch.root(&["util", "app"], "\n[env]\nREV = { git = \"revision\" }\n");
    scratch.write(".gitignore", "/store/\n/target/\n");
    scratch.write(
        "app/build.rs",
        "fn main() {\n    println!(\"cargo::rustc-env=SCRIPT={}\", std::env::var(\"REV\").is_ok());\n}\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {}\", option_env!(\"REV\").unwrap_or(\"none\"), env!(\"SCRIPT\"));\n}\n",
    );
    let printed = || String::from_utf8_lossy(&scratch.sr(&["run", "-p", "app"]).stdout).into_owned();
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 4 compiled, 0 reused\n");
    assert_eq!(printed(), "none false\n");
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    for message in ["first", "second"] {
        git::run(&scratch.0, &["commit", "-q", "--allow-empty", "-m", message]);
        let head = git::run(&scratch.0, &["rev-parse", "HEAD"]);
        assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 1 compiled, 3 reused\n");
        assert_eq!(printed(), format!("{} false\n", head.trim_end()));
    }
    git::run(&scratch.0, &["pack-refs", "--all"]);
    assert_eq!(summary(&scratch.sr(&["build"])), "profile=dev · 0 compiled, 4 reused\n");
}

/// Contract: a save drops the records of a build of a selection that shares a root with a
/// newer build of its request. The shards of one plan share no root, so the state keeps the builds of its last run,
/// which a plan of `sr ci` weighs. Catches a state that keeps each selection for 256 revisions, so that the state of the
/// store of one CI shard grows with each run, and a state that keeps only the newest selection. Oracle: the
/// rule. With no recorded build, a plan gives each shard that `--shards` allows, so each shard of 4 holds one root: a
/// crate, or its unit tests. A selection whose records the state keeps builds again with no `Built` query in its trace.
/// One whose records went computes `Built` again, and finds each action in the store.
#[test]
fn a_selection_that_a_newer_build_overlaps_leaves_the_state() {
    let scratch = required("overlap", r#"["check"]"#);
    scratch.write(".gitignore", "/store/\n/target/\n");
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    assert_eq!(scratch.sr(&["ci"]).status.code(), Some(0));
    let outside = scratch.0.parent().unwrap();
    // Runs the shard of `shards` that checks `unit`. Returns its compiled and reused counts and whether it computed
    // its build.
    let shard = |shards: &str, unit: &str| {
        let (code, plan) = scratch.sr_in("plans", &["ci", "--plan", "--shards", shards, "--format", "json"]);
        assert_eq!(code, Some(0), "{plan}");
        let k = (records(&plan, "assignment").into_iter().map(Json::parse))
            .find(|item| item.get("unit").get("crate").text() == unit)
            .and_then(|item| match item.get("shard") {
                Json::Number(k) => Some(*k),
                _ => None,
            })
            .unwrap();
        let file = outside.join(format!("plan-{shards}.jsonl"));
        fs::write(&file, &plan).unwrap();
        let (partition, trace) = (format!("{k}/{shards}"), outside.join("shard.json"));
        let (file, traced) = (file.to_str().unwrap(), trace.to_str().unwrap());
        let output = scratch.sr(&[
            "--trace",
            traced,
            "ci",
            "--partition",
            &partition,
            "--plan-file",
            file,
            "--format",
            "json",
        ]);
        assert_eq!(output.status.code(), Some(0));
        let built = fs::read_to_string(&trace)
            .unwrap()
            .contains("\"name\":\"Built\",\"cat\":\"query\"");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let builds = records(&stdout, "build");
        assert_eq!(builds.len(), 1, "{stdout}");
        let row = Json::parse(builds[0]);
        let counts = ["compiled", "reused"].map(|name| match row.get(name) {
            Json::Number(count) => *count,
            value => panic!("invalid build count `{name}`: {value:?}"),
        });
        (counts, built)
    };
    let reused = [0, 2];
    assert_eq!(shard("4", "app"), (reused, true));
    assert!(shard("4", "util").1);
    assert_eq!(
        shard("4", "app"),
        (reused, false),
        "a newer shard of the plan holds no root of it"
    );
    assert!(shard("1", "app").1);
    assert_eq!(
        shard("4", "app"),
        (reused, true),
        "the shard of each root holds `app` too"
    );
}

/// Contract: a save keeps each record that a run verified in the last 256 revisions, and
/// each record of `Materialized`, with what it reads. So a request that no run reads in 256 saved runs leaves the
/// state, and its outputs stop being roots, but the outputs of the last build that wrote `target/` stay. Catches a
/// save that keeps each record, and a save window that drops the final files of a build, whose debug maps name their
/// outputs. Oracle: the fixture: `sr check -p util` gives one output directory of its own, and each run of
/// `sr query toolchain` after an edit of a comment of the root manifest reads it again, so it saves.
#[test]
fn a_request_that_no_run_reads_leaves_the_state() {
    let scratch = Scratch::new("window");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let built = scratch.outputs();
    assert_eq!(scratch.sr(&["check", "-p", "util"]).status.code(), Some(0));
    assert_eq!(scratch.outputs().len(), built.len() + 1);
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    for run in 0..256 {
        scratch.write("subrosa.toml", &format!("{root}# run {run}\n"));
        let query = scratch.command(&["query", "toolchain"]).output().unwrap();
        assert_eq!(
            query.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&query.stderr)
        );
    }
    // A sweep keeps the roots of the state while a command runs in the workspace.
    let _live = live(&scratch, &scratch.0);
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    assert_eq!(scratch.outputs(), built);
}

/// Contract: `sr store verify` reads each record, tree, and file of the
/// store, and stops at the first that does not verify, with SR5021, which names it, and exit 1. A store that verifies
/// gives a `verify` record. The receipt of an archive of `sr package` names its blob, and SR5021 for a damaged blob
/// names the receipt and both SHA-256 digests. SR5021 for a source tree names its repair, because the next build
/// acquires a tree that is gone. Catches a result record whose tree no check reads, a blob checked by no
/// digest, a receipt whose tree no check reads, and a package receipt whose blob no check reads. A file in place of
/// a record directory also fails with SR5021. Oracle: the fixture,
/// damaged by hand one file at a time: five output directories (`cfg-if`, `util`, `app`, the tracer, and the check of
/// `util` by `sr package`). The build seals snapshots for `app` and `util`. Packaging seals the `util` check snapshot.
/// Unix also verifies the `cfg-if` source tree. The two blobs hold the formatting diff and the `util` archive.
#[test]
fn sr_store_verify_finds_each_damaged_file() {
    let scratch = Scratch::new("verify");
    scratch.root(&["util", "app"], super::RUSTFMT);
    let registry = scratch.0.join("registry");
    scratch.write("registry/config.json", "{\"dl\":\"crates/{crate}-{version}.crate\"}");
    scratch.write("registry/cf/g-/cfg-if", CFG_IF);
    fs::create_dir_all(registry.join("crates")).unwrap();
    fs::write(registry.join("crates").join("cfg-if-1.0.4.crate"), CFG_IF_ARCHIVE).unwrap();
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\ncfg-if = \"1\"\n",
    );
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndescription = \"Greets.\"\n\
         publish = [\"crates-io\"]\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "pub fn greet() -> &'static str {\n    \"hi\"\n}\npub fn   off() {}\n",
    );
    let index = format!("index={}", registry.display());
    assert_eq!(
        scratch.sr(&["build", "--offline", "--set", &index]).status.code(),
        Some(0)
    );
    assert_eq!(scratch.sr(&["fmt", "--check"]).status.code(), Some(1));
    let package = scratch.sr(&[
        "package",
        "-p",
        "util",
        "--no-verify",
        "--offline",
        "--set",
        &index,
        "--format",
        "json",
    ]);
    assert_eq!(package.status.code(), Some(0));
    let sha256 = packaged(&package.stdout, "sha256");
    let store = scratch.0.join("store");
    let verify = || scratch.sr(&["store", "verify", "--format", "json"]);
    let sound = verify();
    let stdout = String::from_utf8(sound.stdout).unwrap();
    assert_eq!(
        sound.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&sound.stderr)
    );
    let trees = 5 + 3 + usize::from(cfg!(unix));
    assert!(stdout.contains(&format!("\"trees\":{trees},\"files\":2}}")), "{stdout}");
    let archive = fs::read(scratch.0.join("target/package/util-0.1.0.crate")).unwrap();
    let blob = (store.join("blobs-v1")).join(subrosa::digest::B3::of(&archive).hex().digits(32));
    let diff = (fs::read_dir(store.join("blobs-v1")).unwrap().flatten())
        .map(|entry| entry.path())
        .find(|path| *path != blob)
        .unwrap();
    let library = (scratch.outputs().into_iter())
        .flat_map(|dir| fs::read_dir(dir).unwrap().map(|file| file.unwrap().path()))
        .find(|file| file.to_string_lossy().contains("libutil-") && file.extension().is_some_and(|ext| ext == "rlib"))
        .unwrap();
    let tree = (fs::read_dir(store.join("src-v1")).unwrap().flatten())
        .map(|entry| entry.path())
        .find(|path| path.is_dir())
        .unwrap();
    let named = |path: &Path| {
        let relative = path.strip_prefix(&store).unwrap();
        (relative.iter().map(|part| part.to_string_lossy().into_owned()))
            .collect::<Vec<_>>()
            .join("/")
    };
    // A file, how it is damaged, and the path that SR5021 names.
    type Damage = (PathBuf, fn(&mut Vec<u8>), String);
    let mut damages: Vec<Damage> = vec![
        (library.clone(), |bytes| bytes[0] ^= 1, named(library.parent().unwrap())),
        (diff.clone(), |bytes| bytes.push(b'x'), named(&diff)),
    ];
    let record = (fs::read_dir(store.join("results-v15")).unwrap().flatten())
        .next()
        .unwrap()
        .path();
    damages.push((record.clone(), |bytes| bytes.truncate(bytes.len() / 2), named(&record)));
    // A receipt holds the modes of its archive, which Windows does not keep, so only Unix computes its tree again.
    if cfg!(unix) {
        let file = tree.join("src").join("lib.rs");
        damages.push((file, |bytes| bytes.fill(0), named(&tree)));
    }
    for (file, damage, named) in damages {
        let bytes = fs::read(&file).unwrap();
        let mut damaged = bytes.clone();
        damage(&mut damaged);
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        #[expect(clippy::permissions_set_readonly_false, reason = "the test restores the file")]
        permissions.set_readonly(false);
        fs::set_permissions(&file, permissions).unwrap();
        fs::write(&file, damaged).unwrap();
        let found = verify();
        let stdout = String::from_utf8(found.stdout).unwrap();
        let message = format!("\"code\":\"SR5021\",\"message\":\"`{named}` in the store does not verify\"");
        assert_eq!(found.status.code(), Some(1), "{named}: {stdout}");
        assert!(stdout.contains(&message), "{named}: {stdout}");
        // Only a source tree names its repair: the next build acquires a tree that is gone.
        let repair = format!("remove the tree `{named}` from the store, and the next build acquires it again");
        assert_eq!(
            stdout.contains(&repair),
            named.starts_with("src-v1/"),
            "{named}: {stdout}"
        );
        fs::write(&file, bytes).unwrap();
    }
    // The receipt names the blob of the archive, which a flipped byte damages.
    let mut damaged = archive.clone();
    damaged[0] ^= 1;
    let mut permissions = fs::metadata(&blob).unwrap().permissions();
    #[expect(clippy::permissions_set_readonly_false, reason = "the test restores the file")]
    permissions.set_readonly(false);
    fs::set_permissions(&blob, permissions).unwrap();
    fs::write(&blob, &damaged).unwrap();
    let found = verify();
    let stdout = String::from_utf8(found.stdout).unwrap();
    assert_eq!(found.status.code(), Some(1), "{stdout}");
    let found = subrosa::digest::Sha256::of(&damaged).hex().digits(64).to_owned();
    for part in [
        format!("`{}` in the store does not verify", named(&blob)),
        format!(
            "the record `receipts-v1/package/util-0.1.0-{}` names it",
            sha256.get(..32).unwrap()
        ),
        format!("it has `sha256:{found}`, and `sha256:{sha256}` is expected"),
    ] {
        assert!(stdout.contains(&part), "{part}: {stdout}");
    }
    fs::write(&blob, &archive).unwrap();
    assert_eq!(verify().status.code(), Some(0));
    let results = store.join("results-v15");
    let original = scratch.0.join("saved-results");
    fs::rename(&results, &original).unwrap();
    fs::write(&results, b"a file instead of a directory").unwrap();
    let found = verify();
    let stdout = String::from_utf8(found.stdout).unwrap();
    assert_eq!(found.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("\"code\":\"SR5021\",\"message\":\"`results-v15` in the store does not verify\""),
        "{stdout}"
    );
    fs::remove_file(&results).unwrap();
    fs::rename(original, results).unwrap();
}

/// The length of each file at or below `path`, and its allocated bytes once by its volume and file ID, as
/// the store counts logical and physical bytes. `seen` holds each file that an earlier call counted. A directory
/// named `*.libraries` holds links, so it counts nothing.
fn sizes(path: &Path, seen: &mut subrosa::model::hash::FastSet<(u64, u128)>) -> (u64, u64) {
    let metadata = fs::symlink_metadata(path).unwrap();
    if metadata.is_dir() {
        if path.extension().is_some_and(|extension| extension == "libraries") {
            return (0, 0);
        }
        return (fs::read_dir(path).unwrap().flatten())
            .map(|entry| sizes(&entry.path(), seen))
            .fold((0, 0), |(a, b), (c, d)| (a + c, b + d));
    }
    #[cfg(unix)]
    let physical = {
        use std::os::unix::fs::MetadataExt;
        match seen.insert((metadata.dev(), u128::from(metadata.ino()))) {
            true => metadata.blocks() * 512,
            false => 0,
        }
    };
    #[cfg(windows)]
    let physical = {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
            FILE_STANDARD_INFO, FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx,
        };
        let file = fs::File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .unwrap();
        let mut id = FILE_ID_INFO::default();
        let mut disk = FILE_STANDARD_INFO::default();
        #[expect(
            unsafe_code,
            reason = "the native filesystem supplies the independent store-size oracle"
        )]
        // SAFETY: Each query receives its matching writable record. The file keeps the handle open for both queries.
        unsafe {
            assert_ne!(
                GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileIdInfo,
                    (&raw mut id).cast(),
                    u32::try_from(size_of::<FILE_ID_INFO>()).unwrap()
                ),
                0
            );
            assert_ne!(
                GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileStandardInfo,
                    (&raw mut disk).cast(),
                    u32::try_from(size_of::<FILE_STANDARD_INFO>()).unwrap()
                ),
                0
            );
        }
        if seen.insert((id.VolumeSerialNumber, u128::from_le_bytes(id.FileId.Identifier))) {
            u64::try_from(disk.AllocationSize).unwrap()
        } else {
            0
        }
    };
    (metadata.len(), physical)
}

/// The allocated bytes of each file at or below `path` whose blocks `held` does not hold, which then holds them. A
/// clone of APFS shares the blocks of its source, and `stat` gives those blocks to each of the two files. So a count
/// by inode ([`sizes`]) gives more bytes than the files take from the volume. `F_LOG2PHYS_EXT` gives each extent of a
/// file by its place on the device, in blocks of 4 KiB. The extents of a file of a store hold each allocated byte of
/// it, and a symbolic link holds none. A directory named `*.libraries` counts nothing, as in [`sizes`].
#[cfg(target_os = "macos")]
fn blocks(path: &Path, held: &mut subrosa::model::hash::FastSet<(u64, i64)>) -> u64 {
    use std::os::{fd::AsRawFd as _, unix::fs::MetadataExt as _};
    let metadata = fs::symlink_metadata(path).unwrap();
    if metadata.is_dir() {
        let links = path.extension().is_some_and(|extension| extension == "libraries");
        let entries = fs::read_dir(path).unwrap().flatten().filter(|_| !links);
        return entries.map(|entry| blocks(&entry.path(), held)).sum();
    }
    let allocated = metadata.blocks() * 512;
    if !metadata.is_file() {
        assert_eq!(allocated, 0, "{}", path.display());
        return 0;
    }
    let file = fs::File::open(path).unwrap();
    let (mut offset, mut mapped, mut new) = (0, 0, 0);
    while mapped < allocated {
        let mut extent = libc::log2phys {
            l2p_flags: 0,
            l2p_contigbytes: i64::MAX - offset,
            l2p_devoffset: offset,
        };
        #[expect(
            unsafe_code,
            reason = "the native filesystem supplies the independent store-size oracle"
        )]
        // SAFETY: The file keeps the descriptor open, and the record has the layout of `F_LOG2PHYS_EXT`.
        let status = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_LOG2PHYS_EXT, &raw mut extent) };
        let (start, length) = (extent.l2p_devoffset, extent.l2p_contigbytes);
        assert!(status == 0 && length > 0 && length % 4096 == 0, "{}", path.display());
        offset += length;
        // A hole has no place on the device.
        if start < 0 {
            continue;
        }
        assert_eq!(start % 4096, 0, "{}", path.display());
        for block in (start..start + length).step_by(4096) {
            mapped += 4096;
            new += 4096 * u64::from(held.insert((metadata.dev(), block)));
        }
    }
    assert_eq!(mapped, allocated, "{}", path.display());
    new
}

/// Contract: `sr store stats` gives the logical bytes of each class of the store. It gives the physical bytes of the
/// store with each allocation once, and the physical bytes of the items that no root holds (reclaimable). The bound of
/// the store compares its physical bytes with the free bytes of the volume (the disk promise "A bound at each
/// moment"). A hard link takes no byte from the volume, and neither does a clone of APFS. `two` seeds its slots from
/// the first worktree as clones, and its compile of `app` takes each object from that seed. An output of a root keeps
/// each block that it shares, so such a block is no reclaimable byte. Catches a hard link or a clone that counts
/// twice, and pinned and reclaimable bytes swapped. Oracle: a walk of the store in the test by the class table of the
/// design. On macOS the walk counts each block of the device once ([`blocks`]), and each other host counts each file
/// once ([`sizes`]). The reclaimable outputs are the entries that the build of a worktree `two` added to `out/`,
/// `results-v15/`, `invocations-v4/`, and `views-v1/`, which no root holds once `two` goes.
/// Each digest or final-file note is reclaimable output metadata.
/// An old index directory counts as abandoned. The current one holds individual source records.
#[test]
fn sr_store_stats_counts_each_class() {
    let scratch = Scratch::new("stats");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let store = scratch.0.join("store");
    let areas = ["out", "results-v15", "invocations-v4", "views-v1"];
    let listed = || -> Vec<PathBuf> {
        let entries = areas
            .iter()
            .flat_map(|area| fs::read_dir(store.join(area)).unwrap().flatten());
        entries.map(|entry| entry.path()).collect()
    };
    let before = listed();
    // `two` edits `util`, so its `util` and `app` are its own.
    let two = scratch.0.join("two");
    copy_workspace(&scratch, &two, &["app/src/main.rs"]);
    edit_util(&two);
    let built = scratch.command(&["build"]).current_dir(&two).output().unwrap();
    assert_eq!(built.status.code(), Some(0));
    let added: Vec<PathBuf> = (listed().into_iter()).filter(|path| !before.contains(path)).collect();
    let id = |path: &Path| fs::read_to_string(path.join("root")).unwrap_or_default();
    let gone = (fs::read_dir(store.join("state")).unwrap().flatten())
        .map(|entry| entry.path())
        .find(|dir| id(dir).ends_with("two"))
        .unwrap();
    subrosa::sys::fs::remove_protected(&two).unwrap();
    // A mark goes once the flush of its operation ends.
    flushed::flushed(&store);
    // A hard link in the store counts its blocks once. The library is an output of the first worktree, so a root
    // keeps its blocks. A library of `two` shares its blocks with the link as one reclaimable item with another, and
    // the newer use of the two then decides which class counts them.
    let rlib = (before.iter().filter(|path| path.is_dir()))
        .flat_map(|dir| fs::read_dir(dir).unwrap().flatten().map(|file| file.path()))
        .find(|file| file.extension().is_some_and(|extension| extension == "rlib"))
        .unwrap();
    fs::create_dir_all(store.join("blobs-v1")).unwrap();
    fs::hard_link(&rlib, store.join("blobs-v1").join("0".repeat(32))).unwrap();
    scratch.write("store/index-v1/package", "old");
    scratch.write("store/index-v2/package", "current");
    let stats = scratch.sr(&["store", "stats", "--format", "json"]);
    assert_eq!(stats.status.code(), Some(0));
    let stdout = String::from_utf8(stats.stdout).unwrap();
    // The class of each file by the table of the design. `CACHEDIR.TAG`, `empty-v1/`, and `gc-v2/` are of none.
    let class = |path: &Path| -> Option<&str> {
        let relative: Vec<String> = (path.strip_prefix(&store).unwrap().iter())
            .map(|part| part.to_string_lossy().into_owned())
            .collect();
        Some(match relative[0].as_str() {
            "out" | "results-v15" | "invocations-v4" | "formats-v1" | "digests-v1" | "materialized-v1" | "views-v1" => {
                "outputs"
            }
            // A claim file is a lock, which a sweep removes as staging data.
            "locks-v1" if path.extension().is_some_and(|extension| extension == "lock") => "staging",
            "src-v1" | "receipts-v1" | "git-v1" | "index-v2" | "fetches-v1" | "locks-v1" => "sources",
            "index-v1" => "abandoned",
            "blobs-v1" => "blobs",
            "state" if store.join("state").join(&relative[1]) == gone => "abandoned",
            "state" | "logs-v1" => "logs",
            "incr-v1" => "incremental",
            "tmp" => "staging",
            "toolchains-v1" | "probes-v1" => "toolchains",
            _ => return None,
        })
    };
    let mut logical = std::collections::BTreeMap::new();
    let mut files = vec![store.clone()];
    while let Some(dir) = files.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() && path.extension().is_none_or(|extension| extension != "libraries")
            {
                files.push(path);
                continue;
            }
            if let Some(class) = class(&path) {
                *logical.entry(class).or_insert(0) += sizes(&path, &mut subrosa::model::hash::FastSet::default()).0;
            }
        }
    }
    for (name, bytes) in &logical {
        let record = format!("{{\"type\":\"class\",\"name\":\"{name}\",\"logical\":{bytes},");
        assert!(stdout.contains(&record), "{record}\n{stdout}");
    }
    #[cfg(target_os = "macos")]
    let physical = blocks(&store, &mut subrosa::model::hash::FastSet::default());
    #[cfg(not(target_os = "macos"))]
    let physical = sizes(&store, &mut subrosa::model::hash::FastSet::default()).1;
    assert!(
        stdout.contains(&format!(",\"physical\":{physical},\"size\":")),
        "{physical}\n{stdout}"
    );
    // The outputs of `two` and the expendable file notes are the reclaimable outputs.
    let notes = ["digests-v1", "materialized-v1"].map(|area| store.join(area));
    let notes = (notes.iter()).flat_map(|area| fs::read_dir(area).into_iter().flatten().flatten());
    let reclaimable: Vec<PathBuf> = added.into_iter().chain(notes.map(|note| note.path())).collect();
    #[cfg(target_os = "macos")]
    let reclaimable: u64 = {
        // Each output of the first worktree has a root, which keeps each block that an output of `two` shares.
        let mut held = subrosa::model::hash::FastSet::default();
        for path in &before {
            blocks(path, &mut held);
        }
        reclaimable.iter().map(|path| blocks(path, &mut held)).sum()
    };
    #[cfg(not(target_os = "macos"))]
    let reclaimable: u64 = {
        let mut held = subrosa::model::hash::FastSet::default();
        for path in &before {
            sizes(path, &mut held);
        }
        reclaimable.iter().map(|path| sizes(path, &mut held).1).sum()
    };
    let outputs = stdout
        .lines()
        .find(|line| line.contains("\"name\":\"outputs\""))
        .unwrap();
    assert!(
        outputs.contains(&format!(",\"reclaimable\":{reclaimable},")),
        "{reclaimable}\n{outputs}"
    );
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    assert!(!store.join("index-v1").exists());
    assert!(fs::read_dir(store.join("index-v2")).unwrap().next().is_none());
}

/// Contract: below `store-free` free bytes, a command sweeps the store in its process first, and
/// below a quarter of `store-free` it fails with SR5020, which names the store and its floor, and exits 1. The filesystem
/// of the workspace, which holds `target/`, has the same floor. Catches a command with no check of headroom, a state that
/// roots the outputs of an earlier edit, a SR5020 that names another path than the store, and no check of the workspace.
/// Oracle: `store-free=1000TiB`, more than the filesystem of a test host has, so its floor is 250 TiB, and an edit of
/// `util` that the next build takes back, so no build of the state reads its outputs.
#[test]
fn a_command_below_the_floor_names_the_filesystem() {
    let scratch = Scratch::new("floor");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let kept = scratch.outputs();
    let util = scratch.0.join("util/src/lib.rs");
    let source = fs::read(&util).unwrap();
    edit_util(&scratch.0);
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    assert!(scratch.outputs().len() > kept.len());
    fs::write(&util, source).unwrap();
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let failed = scratch.sr(&["build", "--set", "store-free=1000TiB"]);
    let stderr = String::from_utf8_lossy(&failed.stderr).replace("\r\n", "\n");
    let head = format!(
        "error[SR5020]: the filesystem of the store `{}` has ",
        scratch.0.join("store").display()
    );
    assert_eq!(
        (failed.status.code(), stderr.starts_with(&head)),
        (Some(1), true),
        "{stderr}"
    );
    assert!(stderr.contains(" free, below its floor of 250.0 TiB\n"), "{stderr}");
    // The sweep ran first: the outputs of the edit are gone, and those of the last build stay.
    assert_eq!(scratch.outputs(), kept);
    // With no store, the filesystem of the workspace, which holds `target/`, has its floor too.
    let failed = scratch.sr(&["build", "--set", "store=", "--set", "store-free=1000TiB"]);
    let stderr = String::from_utf8_lossy(&failed.stderr).replace("\r\n", "\n");
    let name = scratch.0.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(
        (
            failed.status.code(),
            stderr.starts_with("error[SR5020]: the filesystem of the workspace `")
        ),
        (Some(1), true),
        "{stderr}"
    );
    assert!(stderr.contains(&format!("{name}` has ")), "{stderr}");
}

/// Contract: below `store-free`, the sweep before a command keeps the incremental slots of its workspace, because the
/// next compile writes them again. Below the floor it removes them too, also just after such a sweep. Catches a sweep
/// that removes them above the floor, so each edit on a nearly full volume compiles from nothing, and a SR5020 while
/// they still hold space. Oracle: the slots of the first build, for `store-free` at 3/2 of the free bytes of the volume
/// and at 1000 TiB.
#[test]
fn headroom_keeps_the_slots_of_its_workspace_above_the_floor() {
    let scratch = Scratch::new("headroom");
    let slots = || -> Vec<PathBuf> {
        let workspaces = super::entries(&scratch.0.join("store/incr-v1"));
        let entries = workspaces.iter().flat_map(|workspace| super::entries(workspace));
        entries
            .filter(|entry| entry.is_dir() && entry.extension().is_none())
            .collect()
    };
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let kept = slots();
    assert!(!kept.is_empty());
    let (_, free) = subrosa::sys::fs::free(&scratch.0).unwrap();
    for (free, code, left) in [
        (format!("store-free={}KiB", free / 2048 * 3), 0, kept),
        ("store-free=1000TiB".to_owned(), 1, Vec::new()),
    ] {
        let built = scratch.sr(&["build", "--set", &free]);
        assert_eq!((built.status.code(), slots()), (Some(code), left), "{free}");
    }
}

/// The project `name` in `scratch`: a library whose build script writes `mib` MiB that no filesystem compresses into
/// `<name>.bin` of its `OUT_DIR`, and the root of its workspace.
fn sized(scratch: &Scratch, name: &str, mib: u32) -> PathBuf {
    let pin = pinned::channel();
    scratch.write(
        &format!("{name}/subrosa.toml"),
        &format!("[package]\nname = \"{name}\"\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    scratch.write(&format!("{name}/src/lib.rs"), "pub const ONE: u8 = 1;\n");
    let script = format!(
        "use std::io::Write;\n\nfn main() {{\n    let out = std::path::PathBuf::from(std::env::var_os(\"OUT_DIR\").unwrap());\n    \
         let mut file = std::io::BufWriter::new(std::fs::File::create(out.join(\"{name}.bin\")).unwrap());\n    \
         let mut state = 0x9e37_79b9_7f4a_7c15u64;\n    for _ in 0..({mib}u32 << 17) {{\n        state ^= state << 13;\n        \
         state ^= state >> 7;\n        state ^= state << 17;\n        file.write_all(&state.to_le_bytes()).unwrap();\n    }}\n}}\n"
    );
    scratch.write(&format!("{name}/build.rs"), &script);
    scratch.0.join(name)
}

/// The state directory of the workspace at `root` in the store of `scratch`. Its `root` file names the real path of the
/// root, so the last name of the path finds it.
fn state_of(scratch: &Scratch, root: &Path) -> PathBuf {
    let state = scratch.0.join("store").join("state");
    (fs::read_dir(&state).unwrap().flatten())
        .map(|dir| dir.path())
        .find(|dir| {
            fs::read_to_string(dir.join("root")).is_ok_and(|named| Path::new(&named).file_name() == root.file_name())
        })
        .unwrap()
}

/// Sets the time of the `root` file of the workspace at `root` in the store of `scratch` to `age` ago, as the last use
/// of a workspace that no command used since.
fn unused_for(scratch: &Scratch, root: &Path, age: std::time::Duration) {
    fs::File::options()
        .write(true)
        .open(state_of(scratch, root).join("root"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - age)
        .unwrap();
}

/// Holds the activity lock of the workspace at `root` in the store of `scratch`, shared, as each command that runs there
/// holds it. While the file lives, a sweep finds the workspace live and keeps each item of its roots (disk spec D7).
pub(super) fn live(scratch: &Scratch, root: &Path) -> fs::File {
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_of(scratch, root).join("active.lock"))
        .unwrap();
    lock.lock_shared().unwrap();
    lock
}

/// Whether an output directory in the store of `scratch` holds the file `name` in the `OUT_DIR` of its run. `OUT_DIR`
/// is `<profile>/build/<package>-<hash>/out` below that directory.
fn holds(scratch: &Scratch, name: &str) -> bool {
    let runs = |dir: &PathBuf| fs::read_dir(dir.join("debug/build")).into_iter().flatten().flatten();
    let mut outs = scratch
        .outputs()
        .into_iter()
        .flat_map(|dir| runs(&dir).collect::<Vec<_>>());
    outs.any(|run| run.path().join("out").join(name).is_file())
}

/// A flush keeps its private link files until the disk accepts the output.
/// Charge their shared blocks to the published output during and after that flush.
/// Darwin's extent map supplies the expected classes and total.
#[cfg(target_os = "macos")]
#[test]
fn a_flush_keeps_shared_blocks_charged_to_the_output() {
    let scratch = Scratch::new("flush-blocks");
    let store = scratch.0.join("store");
    let out = store.join("out").join("0".repeat(32));
    fs::create_dir_all(&out).unwrap();
    let product = out.join("product");
    fs::write(&product, vec![42; 131_072]).unwrap();
    let mark = store.join("tmp").join(begun_in(subrosa::sys::fs::boot().unwrap()));
    fs::create_dir_all(&mark).unwrap();
    let flushing = fs::File::create(mark.join("operation.lock")).unwrap();
    flushing.lock().unwrap();
    fs::write(mark.join("ended"), []).unwrap();
    let alias = mark.join("link");
    fs::copy(&product, &alias).unwrap();
    let mut seen = Default::default();
    let physical = blocks(&product, &mut seen);
    assert_eq!((physical, blocks(&alias, &mut seen)), (131_072, 0));
    let check = || {
        let stats = scratch.sr(&["store", "stats", "--format", "json"]);
        assert_eq!(stats.status.code(), Some(0));
        let records: Vec<_> = std::str::from_utf8(&stats.stdout)
            .unwrap()
            .lines()
            .map(Json::parse)
            .collect();
        let outputs = records
            .iter()
            .find(|record| record.get("name") == &Json::Text("outputs".into()))
            .unwrap();
        let staging = records
            .iter()
            .find(|record| record.get("name") == &Json::Text("staging".into()))
            .unwrap();
        let total = records
            .iter()
            .find(|record| record.get("type").text() == "store")
            .unwrap();
        assert_eq!(outputs.get("physical"), &Json::Number(physical), "{records:?}");
        assert_eq!(staging.get("physical"), &Json::Number(0), "{records:?}");
        assert_eq!(
            total.get("physical"),
            &Json::Number(blocks(&store, &mut Default::default())),
            "{records:?}"
        );
    };
    check();
    drop(flushing);
    fs::remove_dir_all(mark).unwrap();
    check();
}

/// Contract: `sr store stats` measures a store file whose allocation passes its end, which APFS can keep after a write.
/// The scan charges the blocks that no offset maps to that file. Catches a scan that refused such a file with SR5002,
/// so that no sweep and no evictor ran on its store. Oracle: `stat` gives the allocation of the file, its only copy in
/// the store: the 64 KiB that a clone outside the store shares, and the 160 KiB that `F_PREALLOCATE` puts past its end.
#[cfg(target_os = "macos")]
#[test]
fn a_store_file_with_blocks_past_its_end_counts_them() {
    use std::os::{fd::AsRawFd as _, unix::fs::MetadataExt as _};
    let scratch = Scratch::new("tail");
    let out = scratch.0.join("store").join("out").join("0".repeat(32));
    fs::create_dir_all(&out).unwrap();
    let (source, file) = (scratch.0.join("source.bin"), out.join("tail.bin"));
    fs::write(&source, vec![42; 65_536]).unwrap();
    // A copy on APFS is a clone, which shares the blocks of its source, so the scan maps its extents.
    fs::copy(&source, &file).unwrap();
    let mut tail = libc::fstore_t {
        fst_flags: libc::F_ALLOCATEALL,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: 163_840,
        fst_bytesalloc: 0,
    };
    let opened = fs::File::options().write(true).open(&file).unwrap();
    #[expect(
        unsafe_code,
        reason = "the native filesystem allocates the blocks past the end of the file"
    )]
    // SAFETY: The file keeps the descriptor open, and the record has the layout of `F_PREALLOCATE`.
    let status = unsafe { libc::fcntl(opened.as_raw_fd(), libc::F_PREALLOCATE, &raw mut tail) };
    assert_eq!(status, 0, "{}", std::io::Error::last_os_error());
    drop(opened);
    let allocated = fs::metadata(&file).unwrap().blocks() * 512;
    assert_eq!(allocated, 65_536 + 163_840);
    let stats = scratch.sr(&["store", "stats", "--format", "json"]);
    assert_eq!(stats.status.code(), Some(0));
    let stdout = String::from_utf8(stats.stdout).unwrap();
    let outputs = (stdout.lines().map(Json::parse))
        .find(|record| record.get("name") == &Json::Text("outputs".into()))
        .unwrap();
    assert_eq!(outputs.get("physical"), &Json::Number(allocated), "{stdout}");
}

/// Before the first sweep, the budget equals the ceiling. The stats used to report twice the current working set.
/// After a sweep, the budget takes the largest day's use from its scan. A sweep removes the items of the oldest use
/// first, and a root gives each item that it holds the last use of its workspace. A close starts a sweep once the store
/// passes that budget by a fifth of it. Catches a sweep that removes the newest use first, the change time as the use
/// of an item that a root holds, which makes each item an item of today, and a close that compares `store-size` alone.
/// Also catches a working set that the stats and a sweep measure in two ways. An output directory and the slot of its
/// unit share the metadata file of a library, and each scan charged that file to one of the two items.
/// Oracle: the workspaces `oldest`, `old`, and `new` write 8, 16, and 16 MiB, and the test moves the last uses of
/// `oldest` and `old` 3 and 2 days back. The working set is that of `new`, at least 16 MiB and less than 32 MiB, so
/// the store passes twice it, and `oldest` goes first. Only the newest use first removes `old` alone. Then `newer`
/// writes 32 MiB more. The sweep leaves at least `new`, so the store then holds at least 48 MiB: past the budget, which
/// is twice `new` and about 34 MiB, by more than a fifth of it. The sweep stops at its reclaim target inside the items
/// of `old`, in an order that their names give, so the fixture depends on no item of `old` that stays. Also catches a
/// close that finds the lock of the sweep held by the evictor pass of its own build, so it starts no sweep.
#[test]
fn a_sweep_removes_the_oldest_use_first_past_twice_the_working_set() {
    let scratch = Scratch::new("working");
    // Each project is a workspace of its own.
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let roots = [("oldest", 8), ("old", 16), ("new", 16)].map(|(name, mib)| (name, sized(&scratch, name, mib)));
    for (_, root) in &roots {
        let built = scratch.command(&["build"]).current_dir(root).output().unwrap();
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
    }
    flushed::flushed(&scratch.0.join("store"));
    unused_for(&scratch, &roots[0].1, std::time::Duration::from_hours(3 * 24));
    unused_for(&scratch, &roots[1].1, std::time::Duration::from_hours(2 * 24));
    let stats = || {
        let output = scratch.sr(&["store", "stats", "--set", "store-size=1GiB", "--format", "json"]);
        assert_eq!(output.status.code(), Some(0));
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(Json::parse)
            .find(|record| record.get("type").text() == "store")
            .unwrap()
    };
    let before = stats();
    let Json::Number(working) = before.get("working") else {
        panic!("{before:?}")
    };
    assert!((16 << 20..32 << 20).contains(working), "{before:?}");
    assert_eq!(before.get("size"), &Json::Number(1 << 30));
    let swept = scratch.sr(&["store", "gc"]);
    assert_eq!(swept.status.code(), Some(0));
    assert_eq!(stats().get("size"), &Json::Number(2 * working));
    assert_eq!(
        (holds(&scratch, "oldest.bin"), holds(&scratch, "new.bin")),
        (false, true)
    );
    let newer = sized(&scratch, "newer", 32);
    let trace = scratch.0.with_extension("trace.json");
    let built = scratch
        .command(&["--trace", trace.to_str().unwrap(), "build"])
        .current_dir(&newer)
        .output()
        .unwrap();
    assert_eq!(built.status.code(), Some(0));
    assert!(
        fs::read_to_string(&trace)
            .unwrap()
            .contains("\"name\":\"gc\",\"cat\":\"store\"")
    );
}

/// A command that runs nothing is also a use of its workspace, and the store keeps the last use to the minute. So a full
/// store loses the results of the other workspace first. Catches a last use to the hour, with which a sweep took what a
/// command used seconds before, and the next build ran its script again.
/// Oracle: the times that the test gives. The last use of `one` is 10 minutes ago, and that of `two` is 5 minutes ago.
/// Then a build in `one` runs nothing. Each workspace holds a file of 16 MiB, and the target of the sweep is 8 MiB below
/// the size of the store, so one of the two files goes and the other one stays.
#[test]
fn a_sweep_keeps_what_the_last_command_used() {
    let scratch = Scratch::new("last-use");
    // Each project is a workspace of its own.
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let [one, two] = ["one", "two"].map(|name| sized(&scratch, name, 16));
    let build = |root: &Path| {
        let built = scratch.command(&["build"]).current_dir(root).output().unwrap();
        assert_eq!(
            built.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
    };
    build(&one);
    build(&two);
    unused_for(&scratch, &one, std::time::Duration::from_mins(10));
    unused_for(&scratch, &two, std::time::Duration::from_mins(5));
    build(&one);
    flushed::flushed(&scratch.0.join("store"));
    let stats = String::from_utf8(scratch.sr(&["store", "stats", "--format", "json"]).stdout).unwrap();
    let store = (stats.lines().map(Json::parse)).find(|record| record.get("type").text() == "store");
    let &Json::Number(physical) = store.unwrap().get("physical") else {
        panic!("{stats}");
    };
    // A sweep stops at four fifths of the budget.
    let size = format!("store-size={}KiB", (physical - (8 << 20)) / 4 * 5 / 1024);
    let swept = scratch.sr(&["store", "gc", "--set", &size]);
    assert_eq!(swept.status.code(), Some(0));
    assert_eq!((holds(&scratch, "one.bin"), holds(&scratch, "two.bin")), (true, false));
}

/// Contract: a workspace that no command used for 7 days is no root. Its state stays, and its next
/// command refreshes its last use. A build after a sweep of its outputs places the program that it links. Catches a root
/// that holds forever, a state that goes with the root, a last use that no command refreshes, and an old program in
/// `target/` whose debug information names files that the sweep removed. Oracle: `sr store stats` gives the outputs that a
/// root holds as pinned. Only the root of the fixture pins outputs, so a last use of 6 days ago pins what one of now
/// pins, and one of 8 days ago pins none. The program in `target/` has the bytes of the only program in the store.
#[test]
fn a_workspace_that_no_command_used_for_7_days_holds_nothing() {
    let scratch = Scratch::new("idle");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let pinned = || {
        let stats = String::from_utf8(scratch.sr(&["store", "stats", "--format", "json"]).stdout).unwrap();
        let outputs =
            (stats.lines().map(Json::parse)).find(|record| record.get("name") == &Json::Text("outputs".to_owned()));
        let outputs = outputs.unwrap();
        let &Json::Number(pinned) = outputs.get("pinned") else {
            panic!("{stats}");
        };
        pinned
    };
    let now = pinned();
    unused_for(&scratch, &scratch.0, std::time::Duration::from_hours(6 * 24));
    assert_eq!(pinned(), now);
    unused_for(&scratch, &scratch.0, std::time::Duration::from_hours(8 * 24));
    assert_eq!(pinned(), 0);
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    assert_eq!(scratch.outputs(), Vec::<PathBuf>::new());
    assert_eq!(states(&scratch).len(), 1);
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let program = format!("app{}", std::env::consts::EXE_SUFFIX);
    let linked: Vec<_> = (scratch.outputs().iter())
        .filter_map(|dir| fs::read(dir.join(&program)).ok())
        .collect();
    let placed = fs::read(scratch.0.join("target/debug").join(&program)).unwrap();
    assert!(linked == [placed], "`target/` keeps the program of the removed outputs");
    let root = state_of(&scratch, &scratch.0).join("root");
    let age = fs::metadata(root).unwrap().modified().unwrap().elapsed().unwrap();
    assert!(age < std::time::Duration::from_secs(3_600), "{age:?}");
}

/// The state file of each workspace of the store, without its lock.
fn states(scratch: &Scratch) -> Vec<PathBuf> {
    (fs::read_dir(scratch.0.join("store/state")).unwrap().flatten())
        .flat_map(|dir| fs::read_dir(dir.path()).unwrap().flatten())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_none())
        .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("state-"))
        .collect()
}

/// Runs `sr store gc --ci`, as a CI job does before it saves the store.
fn ci_sweep(scratch: &Scratch) {
    assert_eq!(scratch.sr(&["store", "gc", "--ci"]).status.code(), Some(0));
}

/// Contract: `sr store gc --ci` keeps what the last builds of a workspace used, and removes each other output and record
/// at any age. So the store that a CI job saves does not grow with each push, and the next job runs nothing again.
/// Catches a sweep that keeps the outputs, the records, or the passes of earlier pushes, and a sweep that removes one
/// that the last build used. It also catches a second workspace of the job that keeps them: one below the first that
/// builds nothing, and whose first run starts from the state of the first. Oracle: the fixture, by hand. Each job tests
/// and builds after an edit of `util`, so each one leaves the same number of outputs, results, and invocations as the
/// first job. A second run of the last job compiles nothing, and it reuses the pass of each of the two cases.
#[test]
fn a_ci_sweep_keeps_only_what_the_last_builds_used() {
    let scratch = Scratch::new("ci-sweep");
    let push = |greeting: &str| {
        let tests = "#[test]\nfn greets() {\n    assert!(!greet().is_empty());\n}\n\n#[test]\nfn adds() {\n    \
                     assert_eq!(1 + 1, 2);\n}\n";
        let text = format!("pub fn greet() -> &'static str {{\n    \"{greeting}\"\n}}\n\n{tests}");
        scratch.write("util/src/lib.rs", &text);
        age(&scratch.0.join("util"));
    };
    let two = worktree_two(&scratch);
    let job = || {
        let tested = scratch.sr(&["test", "--format", "json"]);
        assert_eq!(tested.status.code(), Some(0));
        let built = scratch.sr(&["build", "--format", "json"]);
        assert_eq!(built.status.code(), Some(0));
        let queried = scratch
            .command(&["query", "toolchain"])
            .current_dir(&two)
            .output()
            .unwrap();
        assert_eq!(queried.status.code(), Some(0));
        ci_sweep(&scratch);
        String::from_utf8([tested.stdout, built.stdout].concat()).unwrap()
    };
    let held = || {
        let mut held: Vec<(String, usize)> = (fs::read_dir(scratch.0.join("store")).unwrap().flatten())
            .map(|area| (area.file_name().to_string_lossy().into_owned(), area.path()))
            .filter(|(name, _)| ["out", "results", "invocations"].contains(&name.split('-').next().unwrap()))
            .map(|(name, path)| (name, fs::read_dir(path).unwrap().count()))
            .collect();
        held.sort();
        held
    };
    push("one");
    job();
    let first = held();
    assert_eq!(first.len(), 3, "{first:?}");
    for greeting in ["two", "three"] {
        push(greeting);
        job();
        assert_eq!(held(), first, "after the push of `{greeting}`");
    }
    let again = job();
    let ran = |record: &&str| Json::parse(record).get("compiled") != &Json::Number(0);
    let builds = records(&again, "build");
    assert_eq!(
        (builds.len(), builds.iter().filter(|build| ran(build)).count()),
        (2, 0),
        "{again}"
    );
    let cases = records(&again, "case");
    let reused = |case: &&str| Json::parse(case).get("reused") != &Json::Null;
    assert_eq!(
        (cases.len(), cases.iter().filter(|case| reused(case)).count()),
        (2, 2),
        "{again}"
    );
}

/// Contract: `sr store gc --ci` removes a test program when the next CI job can reuse the pass of each of its tests. That
/// job then compiles nothing and reuses each pass, and `sr store verify` accepts the store. A program stays when a test
/// of it has no such pass: an ignored test, or on Linux each test of a job that a variable names, because its pass keys
/// the whole environment. A test whose input changed links its program again and gives the outcome of now. That program
/// then stays, so no later job links it again. Catches a saved store that holds each test program, a run that links a
/// program only to reuse its passes, a pass that stands for a changed input, and a program that each job links again.
/// Oracle: the fixture, by hand. `util` has one test that reads a file, and `app` has an ignored test.
#[test]
fn a_ci_sweep_removes_a_test_program_whose_passes_stand() {
    let scratch = Scratch::new("ci-programs");
    let data = |text: &str| {
        scratch.write("util/data.txt", text);
        age(&scratch.0.join("util"));
    };
    let reads = "#[test]\nfn reads() {\n    assert_eq!(std::fs::read_to_string(\"data.txt\").unwrap(), \"one\");\n}\n";
    scratch.write("util/src/lib.rs", &format!("pub fn greet() {{}}\n\n{reads}"));
    let tests = "#[test]\nfn passes() {}\n\n#[test]\n#[ignore]\nfn ignored() {}\n";
    scratch.write(
        "app/src/main.rs",
        &format!("fn main() {{\n    util::greet();\n}}\n\n{tests}"),
    );
    data("one");
    // The exit code, the count of the compiled units, and each case with its outcome, or `reused` for a reused pass.
    let test = |job: Option<&str>| {
        let mut command = scratch.command(&["test", "--format", "json"]);
        command.envs(job.map(|job| ("GITHUB_RUN_ID", job)));
        let output = command.output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let Json::Number(compiled) = *Json::parse(records(&text, "build")[0]).get("compiled") else {
            panic!("{text}");
        };
        let mut cases: Vec<String> = (records(&text, "case").into_iter().map(Json::parse))
            .map(|case| match case.get("reused") {
                Json::Null => format!("{} {}", case.get("name").text(), case.get("outcome").text()),
                _ => format!("{} reused", case.get("name").text()),
            })
            .collect();
        cases.sort();
        (output.status.code(), compiled, cases.join(", "))
    };
    let after = |code, compiled, cases: &str| (Some(code), compiled, cases.to_owned());
    let programs = |krate: &str| {
        let program = |file: fs::DirEntry| {
            let name = file.file_name().into_string().unwrap();
            let name = name.strip_suffix(std::env::consts::EXE_SUFFIX);
            // The 16 digits of the unit follow the name of the crate.
            name.and_then(|name| name.strip_prefix(krate))
                .is_some_and(|id| id.starts_with('-') && id.len() == 17)
        };
        let holds = |dir: &&PathBuf| fs::read_dir(dir).unwrap().flatten().any(program);
        scratch.outputs().iter().filter(holds).count()
    };
    assert_eq!(test(Some("1")).0, Some(0));
    let named = scratch
        .command(&["store", "gc", "--ci"])
        .env("GITHUB_RUN_ID", "1")
        .status();
    assert_eq!(named.unwrap().code(), Some(0));
    assert_eq!(test(Some("2")).1, 0, "the job after a named job");

    assert_eq!(test(None).0, Some(0));
    ci_sweep(&scratch);
    assert_eq!((programs("util"), programs("app")), (0, 1));
    assert_eq!(scratch.sr(&["store", "verify"]).status.code(), Some(0));
    let reused = after(0, 0, "ignored ignored, passes reused, reads reused");
    assert_eq!(test(None), reused);

    data("two");
    assert_eq!(test(None), after(1, 1, "ignored ignored, passes reused, reads failed"));
    data("one");
    assert_eq!(test(None), after(0, 0, "ignored ignored, passes reused, reads passed"));
    ci_sweep(&scratch);
    assert_eq!((programs("util"), programs("app")), (1, 1));
    assert_eq!(test(None), reused);
}

/// `sr test --no-run` builds the selected binary even when a CI sweep kept its passes.
/// A pass alone leaves the caller without a program. The fixture declares only the case `reads`.
#[test]
fn no_run_rebuilds_the_test_program_after_a_ci_sweep() {
    let scratch = Scratch::new("ci-no-run");
    scratch.write("app/src/main.rs", "fn main() {}\n#[test] fn reads() {}\n");
    age(&scratch.0);
    assert_eq!(scratch.sr(&["test", "-p", "app"]).status.code(), Some(0));
    let name = deps(&scratch.0)
        .into_iter()
        .find(|name| name.starts_with("app-") && name.ends_with(std::env::consts::EXE_SUFFIX))
        .unwrap();
    let program = || {
        scratch
            .outputs()
            .into_iter()
            .map(|dir| dir.join(&name))
            .find(|path| path.is_file())
    };
    ci_sweep(&scratch);
    assert_eq!(program(), None);
    let built = scratch.sr(&["test", "--offline", "-p", "app", "--no-run"]);
    assert_eq!(built.status.code(), Some(0));
    assert_eq!(summary(&built), "profile=test · 1 compiled, 1 reused\n");
    let listed = super::bounded(Command::new(program().unwrap()).arg("--list"));
    assert_eq!(listed.status.code(), Some(0));
    assert_eq!(listed.stdout, b"reads: test\n\n1 test, 0 benchmarks\n");
}

/// Contract: `sr store gc --ci` returns after the flush of each command before it, so nothing changes the store while the
/// job saves it. Catches a sweep that returns first: the flush then removes its mark, and `tar` fails on a file that is
/// gone. Oracle: the test holds the lock of an operation that ended, as its flush does, and then removes its mark.
#[test]
fn a_ci_sweep_waits_for_each_flush() {
    let scratch = Scratch::new("ci-flush");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    ci_sweep(&scratch);
    let mark = scratch.0.join("store/tmp/flush");
    fs::create_dir_all(&mark).unwrap();
    let lock = fs::File::create(mark.join("operation.lock")).unwrap();
    lock.lock().unwrap();
    fs::write(mark.join("ended"), "").unwrap();
    let mut sweep = scratch.command(&["store", "gc", "--ci"]).spawn().unwrap();
    // A sweep of this store takes a few milliseconds.
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(sweep.try_wait().unwrap(), None, "the sweep ended before the flush");
    fs::remove_dir_all(&mark).unwrap();
    drop(lock);
    assert_eq!(sweep.wait().unwrap().code(), Some(0));
}

/// Contract: after a build that fails, `sr store gc --ci` keeps what that build used or made, and what the last build
/// that passed used. So the job that corrects the error compiles only the crate with the error. A next build that
/// passes ends the claim of the failed one. Catches a sweep that removes the library that a failed build compiled, one
/// that removes the outputs of the last build that passed, and a failed build that holds its outputs for good. Oracle:
/// the fixture: `app` has the error, and `util` compiles before it.
#[test]
fn a_ci_sweep_after_a_failed_build_keeps_its_work() {
    let scratch = Scratch::new("ci-failed");
    let build = || {
        let built = scratch.sr(&["check"]);
        ci_sweep(&scratch);
        (built.status.code(), summary(&built))
    };
    let counts = |ran, reused| (Some(0), format!("profile=dev · {ran} compiled, {reused} reused\n"));
    let util = fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap();
    let app = fs::read_to_string(scratch.0.join("app/src/main.rs")).unwrap();
    let edit = |count: u8, app: &str| {
        scratch.write("util/src/lib.rs", &format!("{util}pub const EDIT: u8 = {count};\n"));
        scratch.write("app/src/main.rs", app);
    };
    let wrong = "fn main() {\n    let _: u8 = util::greet();\n}\n";
    edit(1, &app);
    assert_eq!(build(), counts(2, 0));
    let passed = scratch.outputs();
    edit(2, wrong);
    assert_eq!(build().0, Some(1));
    edit(2, &app);
    assert_eq!(build(), counts(1, 1), "the correction of `app`");
    assert_eq!(
        scratch.outputs().len(),
        passed.len(),
        "a build that passed holds only its own outputs"
    );
    edit(3, wrong);
    assert_eq!(build().0, Some(1));
    edit(2, &app);
    assert_eq!(build(), counts(0, 2), "the last build that passed");
}

/// Contract: `sr store gc --ci` removes no output while the state of the workspace does not show the last build: the
/// state of that build is lost, because another command saved its own first, or only another build of subrosa built
/// there. The next build then compiles nothing. Such a loss holds for one sweep. Catches a sweep that removes the work of
/// one of two commands that ran at one time, a sweep before the first build of an updated subrosa that empties the store,
/// and a store that keeps each item for good after one lost state. Oracle: the test holds the lock of the state file, as
/// a command that saves at that moment. It then names the state after another build of subrosa.
#[test]
fn a_ci_sweep_keeps_each_output_that_no_state_shows() {
    let scratch = Scratch::new("ci-unsaved");
    let build = || summary(&scratch.sr(&["build"]));
    let none = "profile=dev · 0 compiled, 2 reused\n";
    assert_eq!(build(), "profile=dev · 2 compiled, 0 reused\n");
    let first = scratch.outputs();
    let state = states(&scratch).pop().unwrap();
    edit_util(&scratch.0);
    {
        let lock = fs::File::open(state.with_extension("lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(build(), "profile=dev · 2 compiled, 0 reused\n");
    }
    ci_sweep(&scratch);
    assert_eq!(build(), none, "after a lost state");
    ci_sweep(&scratch);
    let second = scratch.outputs();
    assert_eq!(second.len(), first.len());
    assert!(
        second.iter().all(|dir| !first.contains(dir)),
        "the first outputs stay: {second:?}"
    );
    fs::rename(&state, state.with_file_name("state-0000000000000000")).unwrap();
    assert_eq!(scratch.sr(&["query", "toolchain"]).status.code(), Some(0));
    ci_sweep(&scratch);
    assert_eq!(scratch.outputs(), second);
    assert_eq!(build(), none, "after an update of subrosa");
}

/// Contract: the estimate of the store at a close is the bytes of the last sweep and the
/// bytes that commands wrote since, from the growth record. So a close starts a sweep once the store passes its budget
/// by a fifth of it, also when another program frees disk space meanwhile. Catches an estimate from the free bytes of
/// the filesystem, which the bytes that another program frees hide (corpus D9: 21.5 GiB of a 9.4 GiB budget). Oracle:
/// the test writes 64 MiB beside the store before a sweep, and removes them after it. That gives back more than the
/// next build writes. That build edits `util`, so it writes more than a fifth of the budget of 1 KiB.
#[test]
fn the_growth_of_the_store_starts_a_sweep_that_freed_bytes_hide() {
    let scratch = Scratch::new("growth");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let ballast = scratch.0.join("ballast");
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let bytes: Vec<u8> = (0..8 << 20)
        .flat_map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()
        })
        .collect();
    fs::write(&ballast, &bytes).unwrap();
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=1000TiB"]);
    assert_eq!(swept.status.code(), Some(0));
    fs::remove_file(&ballast).unwrap();
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hey\"\n}\n");
    let trace = scratch.0.with_extension("trace.json");
    let built = scratch.sr(&["--trace", trace.to_str().unwrap(), "build", "--set", "store-size=1KiB"]);
    assert_eq!(built.status.code(), Some(0));
    let text = fs::read_to_string(&trace).unwrap();
    assert!(text.contains("\"name\":\"gc\",\"cat\":\"store\""), "no sweep started");
}

/// Contract: a command that writes more bytes into the store than `store-size` says so at its close with the warning
/// SR5049. It names the budget, the bytes that the command wrote, and the class of the largest part of them. Catches a
/// budget that a command passes in silence. Oracle: a warm build writes nothing. A build after an edit of `app` links
/// it again, which writes more than 1 KiB, nearly all of it outputs.
#[test]
fn a_command_that_writes_more_than_store_size_says_so() {
    let scratch = Scratch::new("over");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let warm = scratch.sr(&["build", "--set", "store-size=1KiB"]);
    assert_eq!(warm.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&warm.stderr).contains("SR5049"));
    let main = fs::read_to_string(scratch.0.join("app/src/main.rs")).unwrap();
    scratch.write("app/src/main.rs", &format!("{main}\nconst _: u8 = 1;\n"));
    let built = scratch.sr(&["build", "--set", "store-size=1KiB"]);
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(0), "{stderr}");
    let warning = "warning[SR5049]: the command wrote ";
    let budget = " into the store, more than its budget of 1.0 KiB (`store-size`)\n  = note: outputs hold ";
    let help = "  = help: raise `store-size`, or write less, such as less debug information (`debug` in a profile)\n";
    assert!(
        stderr.contains(warning) && stderr.contains(budget) && stderr.contains(help),
        "{stderr}"
    );
}

/// Contract: at its close, a command starts one sweep in a process of its own when the
/// store passes its budget, or when a batch waits for no operation that runs, and its trace names the start. A command
/// under its budget with no such batch starts none. Catches a close that starts no sweep, one that starts a sweep under
/// the budget, and one that leaves a batch whose operations ended. Oracle: `store-size=0`, which a store that a sweep
/// counted passes, `store-size=1000TiB`, which no store passes, an operation lock that the test holds, and the outputs
/// of worktrees that went, which only a sweep removes.
#[test]
fn a_close_starts_a_sweep_that_is_due() {
    let scratch = Scratch::new("auto");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    // A sweep keeps the outputs of the workspace while a command runs there.
    let _live = live(&scratch, &scratch.0);
    let (kept, store) = (scratch.outputs(), scratch.0.join("store"));
    // The names in `out/`, with the tracer: a sweep in another process moves directories out while the test lists them.
    let names = || -> Vec<PathBuf> {
        let mut names: Vec<PathBuf> = (fs::read_dir(store.join("out")).unwrap().flatten())
            .map(|entry| entry.path())
            .collect();
        names.sort();
        names
    };
    let settled = names();
    // A worktree whose `util` and `app` are its own, which goes after its build.
    let worktree = |name: &str| {
        let dir = scratch.0.join(name);
        for file in [
            "subrosa.toml",
            "util/subrosa.toml",
            "util/src/lib.rs",
            "app/subrosa.toml",
            "app/src/main.rs",
        ] {
            let text = fs::read_to_string(scratch.0.join(file)).unwrap();
            scratch.write(&format!("{name}/{file}"), &text);
        }
        let util = fs::read_to_string(dir.join("util").join("src").join("lib.rs")).unwrap();
        scratch.write(
            &format!("{name}/util/src/lib.rs"),
            &format!("{util}pub const N: &str = {name:?};\n"),
        );
        let built = scratch.command(&["build"]).current_dir(&dir).output().unwrap();
        assert_eq!(built.status.code(), Some(0));
        drop(subrosa::sys::fs::remove_protected(&dir));
        assert!(scratch.outputs().len() > kept.len());
    };
    // Whether the close of a warm build with the budget `size` started a sweep, as its trace names it.
    let starts = |size: &str| {
        let trace = scratch.0.with_extension("trace.json");
        let set = format!("store-size={size}");
        let built = scratch.sr(&["--trace", trace.to_str().unwrap(), "build", "--set", &set]);
        assert_eq!(built.status.code(), Some(0));
        fs::read_to_string(&trace)
            .unwrap()
            .contains("\"name\":\"gc\",\"cat\":\"store\"")
    };
    // Waits until the sweep that a close started removed each output that only a worktree that went held, and ended.
    let swept = || {
        let started = std::time::Instant::now();
        while names() != settled {
            assert!(
                started.elapsed().as_secs() < 30,
                "no sweep removed the outputs of a worktree that went"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        fs::File::open(store.join("gc-v2").join("run.lock"))
            .unwrap()
            .lock()
            .unwrap();
        assert_eq!(scratch.outputs(), kept);
    };
    worktree("two");
    // A sweep counts the bytes of the store.
    assert_eq!(
        scratch
            .sr(&["store", "gc", "--set", "store-size=1000TiB"])
            .status
            .code(),
        Some(0)
    );
    assert!(!starts("1000TiB"));
    assert!(starts("0"));
    swept();
    // A batch waits for an operation of another boot that has not ended, then for none.
    worktree("three");
    let mark = store.join("tmp").join(begun_now());
    fs::create_dir_all(&mark).unwrap();
    let held = fs::File::create(mark.join("operation.lock")).unwrap();
    held.lock().unwrap();
    assert_eq!(
        scratch.sr(&["store", "gc", "--set", "store-size=0"]).status.code(),
        Some(0)
    );
    assert!(scratch.outputs().len() > kept.len());
    assert!(!starts("1000TiB"));
    drop(held);
    assert!(starts("1000TiB"));
    swept();
}

/// Contract: subrosa runs under each file name that an installer gives it, such as `sr-0.1.0`, and starts
/// itself again as subrosa does. Catches a check of the file name, which failed each build with SR5023 when no machine
/// admission ran, and started no sweep (corpus D10). Oracle: `store-size=0`, which a store that a sweep counted passes,
/// so the close of the build starts a sweep, and its trace names that start.
#[test]
fn a_renamed_sr_starts_itself_again() {
    let scratch = Scratch::new("renamed");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let counted = scratch.sr(&["store", "gc", "--set", "store-size=1000TiB"]);
    assert_eq!(counted.status.code(), Some(0));
    let renamed = scratch.0.join(format!("sr-0.1.0{}", std::env::consts::EXE_SUFFIX));
    fs::copy(crate::support::executable(), &renamed).unwrap();
    let trace = scratch.0.with_extension("trace.json");
    let sr = scratch.command(&["--trace", trace.to_str().unwrap(), "build", "--set", "store-size=0"]);
    let mut command = Command::new(&renamed);
    command.args(sr.get_args()).current_dir(&scratch.0).env_clear();
    command.envs(sr.get_envs().filter_map(|(name, value)| Some((name, value?))));
    let output = command.output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let traced = fs::read_to_string(&trace).unwrap();
    assert!(traced.contains("\"name\":\"gc\",\"cat\":\"store\""), "{traced}");
}

/// Cleanup counts the allocation of the last hard link. A file retained outside the target must contribute zero bytes.
/// The filesystem reports the unshared allocation. The file with a remaining name contributes zero bytes to the
/// removal.
#[test]
fn clean_counts_only_the_last_hard_link() {
    let scratch = Scratch::new("linked-clean");
    let target = scratch.0.join("target");
    let kept = scratch.0.join("retained");
    fs::create_dir(&target).unwrap();
    let private = target.join("private");
    let data = vec![0x5a; 64 * 1024];
    fs::write(&private, &data).unwrap();
    fs::hard_link(&private, target.join("alias")).unwrap();
    fs::write(&kept, &data).unwrap();
    fs::hard_link(&kept, target.join("shared")).unwrap();
    let bytes = sizes(&private, &mut subrosa::model::hash::FastSet::default()).1;
    assert!(bytes > 0);
    let clean = scratch.sr(&["clean", "--format", "json"]);
    let stdout = String::from_utf8(clean.stdout).unwrap();
    assert_eq!(clean.status.code(), Some(0), "{stdout}");
    assert!(
        stdout
            .trim_end()
            .ends_with(&format!(",\"removed\":{bytes},\"slots\":0,\"left\":[]}}")),
        "{stdout}"
    );
    assert_eq!(fs::read(kept).unwrap(), data);
    assert!(!target.exists());
}

/// Cleaning measured worktrees must release their saved state before the next compiler snapshot requests space.
/// Native allocation by inode bounds the remaining store, even when APFS shares blocks between different inodes.
/// The filesystem supplies the post-clean allocation. Keeping the old reservation denies the next check its
/// snapshot.
#[cfg(target_os = "macos")]
#[test]
fn clean_releases_measured_workspace_state_for_the_next_snapshot() {
    use subrosa::format::{record, slot::Snapshot, state::Decoder};

    let scratch = Scratch::new("clean-budget");
    let store = scratch.0.join("store");
    let allocated = |path: &Path| sizes(path, &mut subrosa::model::hash::FastSet::default()).1;
    assert_eq!(scratch.sr(&["check"]).status.code(), Some(0));
    flushed::flushed(&store);
    assert_eq!(
        scratch.sr(&["store", "gc", "--set", "store-size=1GiB"]).status.code(),
        Some(0)
    );
    let index = store.join("gc-v2/slot-credits-v1");
    assert!(allocated(&index) > 0);
    let key = fs::read_dir(store.join("state"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    let slots = store.join("incr-v1").join(key);
    let seals = || {
        fs::read_dir(&slots)
            .unwrap()
            .map(Result::unwrap)
            .filter_map(|entry| {
                if entry.path().extension()?.to_str()? != "lock" {
                    return None;
                }
                let bytes = fs::read(entry.path()).unwrap();
                Snapshot::read(&bytes).map(|seal| seal.bytes)
            })
            .collect::<Vec<_>>()
    };
    let initial = seals();
    assert!(!initial.is_empty(), "the initial check must publish its snapshot");
    let outputs = store.join("out");
    let saved = scratch.0.join("saved-outputs");
    fs::rename(&outputs, &saved).unwrap();
    fs::write(&outputs, "interrupted directory replacement").unwrap();
    let failed = scratch.sr(&["clean", "--format", "json"]);
    fs::remove_file(&outputs).unwrap();
    fs::rename(saved, outputs).unwrap();
    assert_eq!(failed.status.code(), Some(1));
    assert_eq!(
        Json::parse(&String::from_utf8(failed.stdout).unwrap())
            .get("code")
            .text(),
        "SR5002"
    );
    assert!(!scratch.0.join("target").exists());
    assert_eq!(scratch.sr(&["clean"]).status.code(), Some(0));
    let upper = allocated(&store);
    let frame = fs::read(store.join("gc-v2/written")).unwrap();
    let mut account = Decoder::new(record::open(&frame, (record::Kind::Growth, 2)).unwrap());
    let [_, written, _, measured] = std::array::from_fn(|_| account.u64().unwrap());
    let stats = scratch.sr(&["store", "stats", "--format", "json"]);
    assert_eq!(stats.status.code(), Some(0));
    let store_bytes = String::from_utf8(stats.stdout)
        .unwrap()
        .lines()
        .map(Json::parse)
        .find(|row| row.get("type").text() == "store")
        .unwrap();
    assert_eq!(store_bytes.get("physical"), &Json::Number(measured));
    assert!(measured <= upper, "{measured} > {upper}");
    assert_eq!((written, allocated(&index)), (0, 0));
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str { \"edited\" }\n");
    let ceiling = upper + initial.into_iter().sum::<u64>() + 256 * 1024;
    let budget = format!("store-size={}KiB", ceiling.div_ceil(1024));
    assert_eq!(
        scratch.sr(&["check", "-p", "util", "--set", &budget]).status.code(),
        Some(0)
    );
    assert!(
        matches!(&seals()[..], [bytes] if *bytes > 0),
        "the new check needs one verified seal"
    );
}

/// Cleanup releases the appended blocks when the last clone under the target goes.
/// Counting each file's allocated blocks also charges the prefix that the saved file still owns.
/// The filesystem measures the appended blocks. Reporting the retained prefix would inflate the removal count.
#[cfg(target_os = "macos")]
#[test]
fn clean_counts_the_last_owner_of_partially_shared_data() {
    use std::io::Write as _;

    let scratch = Scratch::new("clone-clean");
    let target = scratch.0.join("target");
    fs::create_dir(&target).unwrap();
    let saved = scratch.0.join("saved");
    let first = target.join("first");
    let second = target.join("second");
    let mib = 1024 * 1024;
    let prefix = vec![0x5a; mib];
    fs::write(&saved, &prefix).unwrap();
    fs::copy(&saved, &first).unwrap();
    {
        let mut file = fs::OpenOptions::new().append(true).open(&first).unwrap();
        file.write_all(&vec![0xa5; mib]).unwrap();
        file.sync_all().unwrap();
    }
    fs::copy(&first, &second).unwrap();
    let expected = if super::clones(&scratch.0) { mib } else { 4 * mib };
    let clean = scratch.sr(&["clean", "--format", "json"]);
    let stdout = String::from_utf8(clean.stdout).unwrap();
    assert_eq!(clean.status.code(), Some(0), "{stdout}");
    assert_eq!(
        Json::parse(&stdout).get("removed"),
        &Json::Number(u64::try_from(expected).unwrap()),
        "{stdout}"
    );
    assert_eq!(fs::read(saved).unwrap(), prefix);
    assert!(!target.exists());
}

/// A sweep charges a shared prefix once and keeps its outputs below the physical budget.
/// Under pressure it removes all three names. An external owner retains the prefix allocation.
/// The native extent map supplies the expected charge. Reporting the shared prefix repeatedly would collect
/// valid outputs too soon.
#[cfg(target_os = "macos")]
#[test]
fn a_sweep_charges_partially_shared_outputs_once() {
    use std::io::Write as _;

    let scratch = Scratch::new("extent-budget");
    let mib = 1024 * 1024;
    let saved = scratch.0.join("saved");
    let prefix = vec![0x5a; mib];
    fs::write(&saved, &prefix).unwrap();
    let [first, second, third] = ["first", "second", "third"].map(|name| {
        let dir = scratch.0.join("store/out").join(name);
        fs::create_dir_all(&dir).unwrap();
        dir.join("data")
    });
    fs::copy(&saved, &first).unwrap();
    fs::copy(&first, &second).unwrap();
    {
        let mut file = fs::OpenOptions::new().append(true).open(&second).unwrap();
        file.write_all(&vec![0xa5; mib]).unwrap();
        file.sync_all().unwrap();
    }
    fs::copy(&second, &third).unwrap();
    let cloned = super::clones(&scratch.0);
    let used = if cloned { 2 } else { 5 } << 20;
    let stats = scratch.sr(&["store", "stats", "--format", "json"]);
    let stdout = String::from_utf8(stats.stdout).unwrap();
    assert_eq!(stats.status.code(), Some(0), "{stdout}");
    let class = stdout
        .lines()
        .map(Json::parse)
        .find(|row| row.get("name") == &Json::Text("outputs".to_owned()))
        .unwrap();
    assert_eq!(class.get("physical"), &Json::Number(used), "{stdout}");
    let sweep = |size| {
        let result = scratch.sr(&["store", "gc", "--set", size, "--format", "json"]);
        let stdout = String::from_utf8(result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(0), "{stdout}");
        stdout
            .lines()
            .map(Json::parse)
            .find(|row| row.get("type").text() == "gc")
            .unwrap()
    };
    let retained = sweep(if cloned { "store-size=4MiB" } else { "store-size=8MiB" });
    assert_eq!(retained.get("removed"), &Json::Number(0));
    assert_eq!([&first, &second, &third].map(|path| path.is_file()), [true; 3]);
    let collected = sweep("store-size=0");
    assert_eq!(
        collected.get("removed"),
        &Json::Number(if cloned { 1 << 20 } else { used })
    );
    assert_eq!([first, second, third].map(|path| path.exists()), [false; 3]);
    assert_eq!(fs::read(&saved).unwrap(), prefix);
}

/// Pruning split debug objects updates the collection receipt and its retained charge.
/// A hard link keeps its pool name. An open reader keeps its allocation after the last name goes.
/// The native allocation and the open file descriptor determine what the sweep can release.
#[cfg(target_os = "macos")]
#[test]
fn a_sweep_counts_the_last_owner_of_split_debug_objects() {
    use std::{io::Read as _, os::unix::fs::MetadataExt as _};

    let scratch = Scratch::new("split-space");
    let gc = || {
        let result = scratch.sr(&["store", "gc", "--set", "store-size=0", "--format", "json"]);
        assert_eq!(result.status.code(), Some(0));
        Json::parse(&String::from_utf8(result.stdout).unwrap())
    };
    gc();
    let pool = scratch.0.join("store/dwo-v1/example");
    fs::create_dir_all(&pool).unwrap();
    let [orphan, opened, linked] =
        ["orphan", "reader", "linked"].map(|name| pool.join(name).with_extension("rcgu.dwo"));
    scratch.write("debug.c", "int value(void) { return 37; }\n");
    let compiled = Command::new("/usr/bin/xcrun")
        .args(["clang", "-g", "-c"])
        .arg(scratch.0.join("debug.c"))
        .arg("-o")
        .arg(&orphan)
        .output()
        .unwrap();
    assert_eq!(
        compiled.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let bytes = fs::read(&orphan).unwrap();
    fs::write(&opened, &bytes).unwrap();
    fs::write(&linked, &bytes).unwrap();
    let owner = scratch.0.join("result.o");
    fs::hard_link(&linked, &owner).unwrap();
    let mut reader = fs::File::open(&opened).unwrap();
    let block = fs::metadata(&orphan).unwrap().blocks() * 512;
    assert!(block > 0);
    let check = |items, drop_bytes, freed| {
        let receipt = gc();
        let (Json::Number(before), Json::Number(after)) = (receipt.get("before"), receipt.get("after")) else {
            panic!("{receipt:?}")
        };
        assert_eq!(
            (before - after, receipt.get("items"), receipt.get("removed")),
            (drop_bytes, &Json::Number(items), &Json::Number(freed))
        );
    };
    check(2, 2 * block, block);
    assert!(!orphan.exists() && !opened.exists());
    assert_eq!(
        fs::metadata(&owner).unwrap().ino(),
        fs::metadata(&linked).unwrap().ino()
    );
    fs::remove_file(owner).unwrap();
    check(1, block, block);
    assert!(!pool.exists());
    let mut retained = Vec::new();
    reader.read_to_end(&mut retained).unwrap();
    assert_eq!(retained, bytes);
}

/// Compressed outputs occupy their native allocation. A second APFS name can share the compressed resource fork.
/// The filesystem reports the compressed allocation. Charging the logical size or both names overstates
/// physical use.
#[cfg(target_os = "macos")]
#[test]
fn compressed_outputs_charge_their_native_allocation() {
    use std::os::unix::fs::MetadataExt as _;

    let scratch = Scratch::new("compressed-budget");
    let source = scratch.0.join("source");
    let dir = scratch.0.join("store/out/code");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&source, (0..=255u8).cycle().take(2 << 20).collect::<Vec<_>>()).unwrap();
    let first = dir.join("first");
    let copied = Command::new("/usr/bin/ditto")
        .args(["--noclone", "--hfsCompression"])
        .arg(&source)
        .arg(&first)
        .output()
        .unwrap();
    assert_eq!(
        copied.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&copied.stderr)
    );
    fs::copy(&first, dir.join("second")).unwrap();
    let disk = fs::metadata(&first).unwrap().blocks() * 512;
    assert!((1..(2 << 20)).contains(&disk), "{disk}");
    let expected = if super::clones(&scratch.0) {
        disk
    } else {
        disk + fs::metadata(dir.join("second")).unwrap().blocks() * 512
    };
    let stats = scratch.sr(&["store", "stats", "--format", "json"]);
    let stdout = String::from_utf8(stats.stdout).unwrap();
    assert_eq!(stats.status.code(), Some(0), "{stdout}");
    let class = stdout
        .lines()
        .map(Json::parse)
        .find(|row| row.get("name") == &Json::Text("outputs".to_owned()))
        .unwrap();
    assert_eq!(class.get("physical"), &Json::Number(expected), "{stdout}");
}

/// An unreadable item list cannot replace a verified disk account. A complete scan can follow the failure.
/// The first complete scan supplies the saved account. A failed scan must preserve those exact receipt bytes.
#[test]
fn an_incomplete_store_scan_keeps_the_verified_account() {
    let scratch = Scratch::new("scan-error");
    let symbols = "debug information\n".repeat(8192);
    scratch.write("store/out/product/symbols", &symbols);
    let store = scratch.0.join("store");
    let gc = ["store", "gc", "--set", "store-size=1GiB", "--format", "json"];
    assert_eq!(scratch.sr(&gc).status.code(), Some(0));
    let account =
        || ["written", "sweep", "slot-credits-v1"].map(|name| fs::read(store.join("gc-v2").join(name)).unwrap());
    let verified = account();
    let area = store.join("out");
    let saved = scratch.0.join("saved");
    fs::rename(&area, &saved).unwrap();
    fs::write(&area, "interrupted directory replacement").unwrap();
    for args in [&["store", "stats", "--format", "json"][..], &gc] {
        let failed = scratch.sr(args);
        let stdout = String::from_utf8(failed.stdout).unwrap();
        assert_eq!(failed.status.code(), Some(1), "{stdout}");
        assert!(
            stdout
                .lines()
                .map(Json::parse)
                .any(|row| row.get("code") == &Json::Text("SR5002".to_owned())),
            "{stdout}"
        );
        assert_eq!(account(), verified);
    }
    fs::remove_file(&area).unwrap();
    fs::rename(saved, &area).unwrap();
    assert_eq!(scratch.sr(&gc).status.code(), Some(0));
    assert_eq!(fs::read_to_string(area.join("product/symbols")).unwrap(), symbols);
}

/// Cleanup removes an open file from the target. Its reader retains the data and its allocated bytes.
/// The open descriptor retains the fixture contents. Counting the unlinked file would report bytes the
/// filesystem never released.
#[cfg(target_os = "macos")]
#[test]
fn clean_excludes_an_allocation_held_by_a_reader() {
    use std::io::Read as _;

    let scratch = Scratch::new("reader-clean");
    let target = scratch.0.join("target");
    fs::create_dir(&target).unwrap();
    let output = target.join("output");
    let contents = vec![0x27; 64 * 1024];
    fs::write(&output, &contents).unwrap();
    let mut reader = fs::File::open(output).unwrap();
    let clean = scratch.sr(&["clean", "--format", "json"]);
    let stdout = String::from_utf8(clean.stdout).unwrap();
    assert_eq!(clean.status.code(), Some(0), "{stdout}");
    assert_eq!(Json::parse(&stdout).get("removed"), &Json::Number(0), "{stdout}");
    assert!(!target.exists());
    let mut retained = Vec::new();
    reader.read_to_end(&mut retained).unwrap();
    assert_eq!(retained, contents);
}

/// Contract: `sr clean` removes the roots of its workspace: its state, each slot whose lock is
/// free, its `.last` file, and its `target/`, and exits 0. Each output directory stays. A slot whose lock is held stays,
/// with SR5022, and the `clean` record counts each other slot. A sweep then removes the output that only this workspace
/// held, and keeps those of a second worktree where a command runs.
/// Catches a clean that removes an output, and one that removes a held slot. Oracle: worktree `two` copies the project
/// and reuses each output, then the workspace edits `app`, so its new `app` is its own. The test holds the lock of one
/// slot of the workspace.
#[test]
fn sr_clean_drops_the_roots_of_its_workspace() {
    let scratch = Scratch::new("clean");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let two = scratch.0.join("two");
    copy_workspace(&scratch, &two, &["app/src/main.rs"]);
    let built = scratch.command(&["build"]).current_dir(&two).output().unwrap();
    assert_eq!(summary(&built), "profile=dev · 0 compiled, 2 reused\n");
    let shared = scratch.outputs();
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"bye {}\", util::greet());\n}\n",
    );
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let outputs = scratch.outputs();
    assert_eq!(outputs.len(), shared.len() + 1);
    let store = scratch.0.join("store");
    let id = (fs::read_dir(store.join("state")).unwrap().flatten())
        .find(|dir| !fs::read_to_string(dir.path().join("root")).unwrap().ends_with("two"))
        .unwrap()
        .file_name();
    let slots = store.join("incr-v1").join(&id);
    let names = || -> Vec<String> {
        let mut names: Vec<String> = (fs::read_dir(&slots).unwrap().flatten())
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let before = names();
    let slot = before
        .iter()
        .find_map(|name| name.strip_suffix(".lock"))
        .unwrap()
        .to_owned();
    let held = fs::File::open(slots.join(format!("{slot}.lock"))).unwrap();
    held.lock().unwrap();
    let cleaned = scratch.sr(&["clean", "--format", "json"]);
    let stdout = String::from_utf8(cleaned.stdout).unwrap();
    assert_eq!(cleaned.status.code(), Some(0), "{stdout}");
    let left = "\"code\":\"SR5022\",\"message\":\"cleanup left `";
    assert!(
        stdout.starts_with("{\"type\":\"diagnostic\",\"severity\":\"warning\","),
        "{stdout}"
    );
    assert!(
        stdout.contains(left) && stdout.contains(&format!("{slot}`\",")),
        "{stdout}"
    );
    // Each slot goes but the held one.
    let slots = before.iter().filter(|name| name.ends_with(".lock")).count() - 1;
    let record = stdout.lines().last().unwrap();
    assert!(record.starts_with("{\"type\":\"clean\",\"root\":"), "{record}");
    assert!(record.contains(&format!(",\"slots\":{slots},\"left\":[")), "{record}");
    assert!(!store.join("state").join(&id).exists());
    assert!(!scratch.0.join("target").exists());
    // The held slot stays whole. Each other slot goes, and its lock stays.
    let kept: Vec<String> = (before.iter())
        .filter(|name| name.ends_with(".lock") || name.starts_with(&slot))
        .cloned()
        .collect();
    assert_eq!(names(), kept);
    assert_eq!(scratch.outputs(), outputs);
    drop(held);
    let _live = live(&scratch, &two);
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    assert_eq!(scratch.outputs(), shared);
}

/// The entries that each test binary places in `deps/`: the binary, and on Windows its PDB beside it.
const PLACED: usize = if cfg!(windows) { 2 } else { 1 };

/// The entries of `target/debug/deps/` of the workspace at `root`, where a test binary runs, by name.
pub(super) fn deps(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = (fs::read_dir(root.join("target/debug/deps"))
        .into_iter()
        .flatten()
        .flatten())
    .map(|entry| entry.file_name().to_string_lossy().into_owned())
    .collect();
    names.sort();
    names
}

/// The worktree `two` of `scratch`: a copy of the project whose `app` prints `bye`, so its `app` is its own and its
/// `util` is the `util` of the first worktree.
fn worktree_two(scratch: &Scratch) -> PathBuf {
    let two = scratch.0.join("two");
    copy_workspace(scratch, &two, &[]);
    scratch.write(
        "two/app/src/main.rs",
        "fn main() {\n    println!(\"bye {}\", util::greet());\n}\n",
    );
    two
}

/// Contract: past its budget, a sweep demotes a worktree where no command runs, and keeps a worktree where one runs
/// (disk spec D7). The demotion empties `deps/` of its `target/`, where only the runs of subrosa read, so the blocks go
/// with the outputs. The final file of the user stays. The next command there places each file that the store holds,
/// and compiles only what went. Catches a root that pins its outputs while no command runs, a removal that leaves the
/// blocks in `target/`, and a demotion of a worktree where a command runs. Oracle: the fixture, by hand: `two` edits
/// `app` alone. `sr test` builds `util`, the test of `util`, and the test of `app`, so `two` holds one of them alone,
/// and `sr build` adds its `app`. Each test binary runs from `deps/`, with its PDB beside it on Windows.
#[test]
fn a_sweep_demotes_an_idle_worktree_and_keeps_a_live_one() {
    let scratch = Scratch::new("demote");
    assert_eq!(scratch.sr(&["test"]).status.code(), Some(0));
    let (kept, placed) = (scratch.outputs(), deps(&scratch.0));
    assert_eq!(placed.len(), 2 * PLACED, "{placed:?}");
    let two = worktree_two(&scratch);
    for args in [&["test"][..], &["build"]] {
        assert_eq!(
            scratch.command(args).current_dir(&two).output().unwrap().status.code(),
            Some(0)
        );
    }
    assert_eq!(deps(&two).len(), 2 * PLACED);
    let _live = live(&scratch, &scratch.0);
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    assert_eq!((deps(&scratch.0), deps(&two)), (placed, Vec::<String>::new()));
    assert_eq!(scratch.outputs(), kept);
    let app = two
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(Command::new(app).output().unwrap().stdout, b"bye hi\n");
    let tested = scratch.command(&["test"]).current_dir(&two).output().unwrap();
    assert_eq!(
        summary(&tested),
        "profile=test · 1 compiled, 2 reused · 0 tests passed\n"
    );
    assert_eq!(deps(&two).len(), 2 * PLACED);
}

/// A running test keeps its executable when a second store collects or cleans the same target.
/// The test checks its own executable. After it exits, a collection can reclaim every idle placement.
#[test]
fn cleanup_keeps_a_target_in_use_by_another_store() {
    let scratch = Scratch::new("two-store-cleanup");
    scratch.root(&["util"], "");
    scratch.write(
        "util/src/lib.rs",
        r#"#[test]
fn running_executable_stays_present() {
    let control = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let exe = std::env::current_exe().unwrap();
    std::fs::write(control.join("ready"), []).unwrap();
    let start = std::time::Instant::now();
    while !control.join("release").exists() {
        assert!(start.elapsed().as_secs() < 60);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(exe.is_file(), "cleanup removed the running executable");
}
"#,
    );
    assert_eq!(scratch.sr(&["test", "--no-run"]).status.code(), Some(0));
    let second = format!("store={}", scratch.0.with_file_name("second-store").display());
    let log = scratch.0.with_file_name("case.log");
    let mut command = scratch.command(&["--set", &second, "test"]);
    #[cfg(unix)]
    {
        // A link to the manifest places binaries beside the real manifest.
        let alias = scratch.0.with_file_name("alias");
        fs::create_dir(&alias).unwrap();
        for name in ["subrosa.toml", "util"] {
            std::os::unix::fs::symlink(scratch.0.join(name), alias.join(name)).unwrap();
        }
        command.current_dir(alias);
    }
    let child = command.stderr(fs::File::create(&log).unwrap()).spawn().unwrap();
    let mut running = reaped::Reaped(Some(child));
    super::await_file(&scratch.0.with_file_name("ready"), running.0.as_mut().unwrap(), &log);

    let placed = deps(&scratch.0);
    assert_eq!(placed.len(), PLACED);
    let gc = ["store", "gc", "--set", "store-size=0"];
    assert_eq!(scratch.sr(&gc).status.code(), Some(0));
    assert_eq!(deps(&scratch.0), placed);
    let clean = scratch.sr(&["clean", "--format", "json"]);
    assert_eq!(clean.status.code(), Some(0));
    let stdout = String::from_utf8(clean.stdout).unwrap();
    let clean = Json::parse(stdout.lines().last().unwrap());
    let paths: Vec<_> = clean
        .get("left")
        .texts()
        .into_iter()
        .map(|path| fs::canonicalize(path).unwrap())
        .collect();
    assert_eq!(paths, [fs::canonicalize(scratch.0.join("target")).unwrap()]);
    assert_eq!(deps(&scratch.0), placed);

    fs::write(scratch.0.with_file_name("release"), []).unwrap();
    assert_eq!(
        running.0.take().unwrap().wait().unwrap().code(),
        Some(0),
        "{}",
        fs::read_to_string(log).unwrap()
    );
    // Register the real workspace in this store before it collects its idle placements.
    #[cfg(unix)]
    assert_eq!(scratch.sr_in("second-store", &["test", "--no-run"]).0, Some(0));
    assert_eq!(scratch.sr_in("second-store", &gc).0, Some(0));
    assert_eq!(deps(&scratch.0), Vec::<String>::new());
}

/// Contract (disk spec D7): a worktree whose last command ran a bundle (`sr test --run-bundle`) is a root whose state a
/// sweep reads. Past its budget, the sweep demotes it while no command runs there. Catches a state that holds a kind of
/// query that no kind table names, such as the run of a bundle: no load reads it, so the sweep holds each item of the
/// store and demotes no root. Also catches a bundle that cannot replace the test binaries of an earlier `sr test`, which
/// are read-only on Windows. Oracle: the test of an idle and a live worktree above, by hand: `two` runs its tests, then
/// the tests of its bundle, which places its test binaries in `deps/`.
#[test]
fn a_sweep_reads_the_state_of_a_bundle_run_and_demotes_its_idle_worktree() {
    let scratch = Scratch::new("demote-bundle");
    assert_eq!(scratch.sr(&["test"]).status.code(), Some(0));
    let placed = deps(&scratch.0);
    let two = worktree_two(&scratch);
    scratch.write("two/.gitignore", "/target/\n");
    // A bundle runs the lock of its commit.
    assert_eq!(
        scratch
            .command(&["lock"])
            .current_dir(&two)
            .output()
            .unwrap()
            .status
            .code(),
        Some(0)
    );
    git::run(&two, &["init", "-q"]);
    git::run(&two, &["add", "-A"]);
    git::run(&two, &["commit", "-q", "-m", "two"]);
    let bundle = scratch.0.join("bundle.tar");
    let bundle = bundle.to_str().unwrap();
    let (build, run) = (["test", "--bundle", bundle], ["test", "--run-bundle", bundle]);
    for args in [&["test"][..], &build, &run] {
        let output = scratch.command(args).current_dir(&two).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_ne!(deps(&two), Vec::<String>::new());
    let _live = live(&scratch, &scratch.0);
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    assert_eq!((deps(&scratch.0), deps(&two)), (placed, Vec::<String>::new()));
}

/// Contract: a command that starts while a demotion holds the activity lock of its workspace waits for the lock, and then
/// places its files and passes (disk spec D7). Catches a command that runs beside a demotion, which removes the binaries
/// that its tests run. Oracle: the test holds the lock as a demotion does. A warm `sr test` ends in well under 2 s, so
/// one that still runs after 2 s waits, and it ends once the test lets the lock go.
#[test]
fn a_command_waits_for_the_demotion_of_its_workspace() {
    let scratch = Scratch::new("waits");
    assert_eq!(scratch.sr(&["test"]).status.code(), Some(0));
    let placed = deps(&scratch.0);
    let held = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_of(&scratch, &scratch.0).join("active.lock"))
        .unwrap();
    held.lock().unwrap();
    for entry in fs::read_dir(scratch.0.join("target/debug/deps")).unwrap().flatten() {
        subrosa::sys::fs::remove_protected(&entry.path()).unwrap();
    }
    let mut waiting = (scratch.command(&["test"]))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(waiting.try_wait().unwrap(), None, "the command ran beside the demotion");
    drop(held);
    let tested = waiting.wait_with_output().unwrap();
    assert_eq!(
        summary(&tested),
        "profile=test · 0 compiled, 3 reused · 0 tests passed\n"
    );
    assert_eq!(deps(&scratch.0), placed);
}

/// Contract: a sweep takes `gc-v2/run.lock` for its whole run, and a second sweep waits for
/// it, so two sweeps never remove one item twice. Catches a sweep that runs beside another one. Oracle: the test holds
/// the lock as the first sweep does, and a sweep that waits for it ends only once the test lets it go.
#[test]
fn a_sweep_waits_for_the_sweep_that_runs() {
    let scratch = Scratch::new("sweeps");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let gc = scratch.0.join("store").join("gc-v2");
    fs::create_dir_all(&gc).unwrap();
    let held = fs::File::create(gc.join("run.lock")).unwrap();
    held.lock().unwrap();
    let null = std::process::Stdio::null;
    let second = scratch.command(&["store", "gc"]).stdout(null()).stderr(null()).spawn();
    let mut second = reaped::Reaped(Some(second.unwrap()));
    std::thread::sleep(std::time::Duration::from_millis(500));
    let child = second.0.as_mut().unwrap();
    assert_eq!(child.try_wait().unwrap(), None, "the second sweep ran beside the first");
    drop(held);
    assert_eq!(second.0.take().unwrap().wait().unwrap().code(), Some(0));
}

/// Contract: a sweep moves each item of a batch out of its name in one rename into
/// `gc-v2/trash/`, and only then removes it, so a sweep that dies leaves each item whole at its name, or none. The
/// store verifies, and the next sweep empties the trash. Catches a removal in place, which leaves a part of a tree
/// that a later build would read. Oracle: a tree of 20,000 files in the store that only a workspace that is gone held,
/// and a kill of the sweep once the trash holds the tree. The trash holds other entries first: the directory of the
/// sweep, and each item before the tree in the batch.
#[test]
fn a_sweep_killed_while_it_removes_leaves_a_store_that_builds() {
    let scratch = Scratch::new("killed");
    let tree = format!("store/src-v1/big-1.0.0-{}", "3".repeat(32));
    scratch.write(
        &format!("{tree}/Cargo.toml"),
        "[package]\nname = \"big\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    scratch.write(&format!("{tree}/src/lib.rs"), "pub fn big() {}\n");
    let data = scratch.0.join(&tree).join("data");
    fs::create_dir_all(&data).unwrap();
    for file in 0..20_000 {
        fs::write(data.join(file.to_string()), "x").unwrap();
    }
    let line = format!(
        "{{\"name\":\"big\",\"vers\":\"1.0.0\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\
         \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
        "3".repeat(64)
    );
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write("registry/3/b/big", &line);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\nbig = \"1\"\n",
    );
    let index = format!("index={}", scratch.0.join("registry").display());
    let built = scratch.sr(&["build", "--offline", "--set", &index]);
    assert_eq!(built.status.code(), Some(0));
    // No root holds the tree once its workspace is gone.
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let null = std::process::Stdio::null;
    let sweep = scratch
        .command(&["store", "gc", "--set", "store-size=0"])
        .stdout(null())
        .stderr(null())
        .spawn();
    let mut sweep = reaped::Reaped(Some(sweep.unwrap()));
    let trash = scratch.0.join("store").join("gc-v2").join("trash");
    // Each item moves to `gc-v2/trash/<sweep>/<n>`. The test reads only the trash, because on Windows a handle inside
    // the tree makes its rename fail.
    let holds_tree = || {
        let sweeps = fs::read_dir(&trash).into_iter().flatten().flatten();
        (sweeps.flat_map(|sweep| fs::read_dir(sweep.path()).into_iter().flatten().flatten()))
            .any(|item| item.path().join("data").exists())
    };
    let started = std::time::Instant::now();
    while !holds_tree() {
        assert!(started.elapsed().as_secs() < 20, "the tree never reached the trash");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let mut child = sweep.0.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!scratch.0.join(&tree).exists(), "a part of the tree stayed at its name");
    assert_eq!(scratch.sr(&["store", "verify"]).status.code(), Some(0));
    assert_eq!(scratch.sr(&["store", "gc"]).status.code(), Some(0));
    assert!(!trash.exists());
}

/// Contract: an item that a sweep cannot move into the trash stays, the sweep warns with SR5022, which names it, and
/// exits 0. The next sweep tries it again. On Windows a move waits for a file below the item that another process holds
/// for a moment, as a flush does, in the bound of `sys::fs::Sharing`. Catches a sweep that drops such an item from its
/// warnings and its record, and a move that does not wait. Oracle: the outputs of a workspace that is gone. On Unix the
/// test makes `out/` read-only, so no rename out of it goes. On Windows the test holds a file of one output for the
/// whole sweep. Then it holds it again, and lets it go 100 ms after the next sweep starts to fill its trash.
#[test]
fn a_sweep_names_each_item_that_it_cannot_move() {
    let scratch = Scratch::new("unmoved");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    // No root holds an output once its workspace is gone.
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let out = scratch.0.join("store").join("out");
    let names = || -> Vec<String> {
        let mut names: Vec<String> = (fs::read_dir(&out).unwrap().flatten())
            .map(|entry| format!("out/{}", entry.file_name().to_string_lossy()))
            .collect();
        names.sort();
        names
    };
    // The warnings of a sweep that exits 0, and the outputs that stay.
    let swept = |swept: Output| -> (Vec<String>, Vec<String>) {
        let stderr = String::from_utf8_lossy(&swept.stderr);
        assert_eq!(swept.status.code(), Some(0), "{stderr}");
        let mut warned: Vec<String> = (stderr.lines())
            .filter(|line| line.starts_with("warning["))
            .map(str::to_owned)
            .collect();
        warned.sort();
        (warned, names())
    };
    let left = |names: &[String]| -> Vec<String> {
        (names.iter())
            .map(|name| format!("warning[SR5022]: cleanup left `{name}` in the store"))
            .collect()
    };
    let gc = ["store", "gc", "--set", "store-size=0"];
    let outputs = names();
    assert!(!outputs.is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&out, fs::Permissions::from_mode(0o555)).unwrap();
        let unmoved = scratch.sr(&gc);
        fs::set_permissions(&out, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(swept(unmoved), (left(&outputs), outputs.clone()));
    }
    #[cfg(windows)]
    {
        let item = &outputs[..1];
        let files = fs::read_dir(scratch.0.join("store").join(&item[0])).unwrap().flatten();
        let file = files.map(|entry| entry.path()).find(|path| path.is_file()).unwrap();
        let held = fs::File::open(&file).unwrap();
        assert_eq!(swept(scratch.sr(&gc)), (left(item), item.to_vec()));
        let piped = std::process::Stdio::piped;
        let mut sweep = scratch.command(&gc).stdout(piped()).stderr(piped()).spawn().unwrap();
        let trash = scratch.0.join("store").join("gc-v2").join("trash");
        let started = std::time::Instant::now();
        while fs::read_dir(&trash).into_iter().flatten().next().is_none() && sweep.try_wait().unwrap().is_none() {
            assert!(started.elapsed().as_secs() < 20, "the sweep never filled its trash");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(held);
        assert_eq!(swept(sweep.wait_with_output().unwrap()), (Vec::new(), Vec::new()));
    }
    assert_eq!(swept(scratch.sr(&gc)), (Vec::new(), Vec::new()));
}

/// Contract: a sweep removes a mark of an earlier boot whose lock is free, after each record
/// and output directory of its operation. While such a mark exists, each start discards a state of an earlier boot,
/// because a crash can have cut its outputs. Catches a dead mark that stays forever, and so
/// a cold build after each start. Oracle: a mark that the test writes with the boot ID `deadbeefdeadbeef`, which no
/// host gives this run, and no record of its operation.
#[test]
fn a_sweep_removes_the_mark_of_an_operation_of_an_earlier_boot() {
    let scratch = Scratch::new("boot");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let mark = scratch.0.join("store").join("tmp").join("deadbeefdeadbeef-1-1-0");
    fs::create_dir_all(&mark).unwrap();
    fs::write(mark.join("operation.lock"), "").unwrap();
    let swept = scratch.sr(&["store", "gc"]);
    assert_eq!(swept.status.code(), Some(0));
    assert!(!mark.exists());
}

/// Contract: the first operation of a boot recovers each tree that a crash can have cut (`Store::recover`). A mark of
/// an earlier boot names an operation whose flush did not end. Each source tree and each view that
/// changed after the begin of that operation, less 2 s, is checked: a source tree that matches its receipt stays, and
/// each other one goes, so the build acquires it again. Windows computes no tree again, so there each such tree goes.
/// A view has no receipt, and goes, and the next run that asks for it renders it again. Catches a tree that a crash
/// cut, which each later build reads, and a check that removes a sound tree. Catches a build that skips the recovery
/// because another command asks about the mark at that time: the test holds the lock of the mark as such a question
/// does. Oracle: the fixture, damaged by hand as a
/// crash leaves a file whose bytes never reached the disk: `src/lib.rs` of the tree of `cfg-if`, from a directory
/// index, zeroed at its size. The view is that of the build script. The mark has the boot `deadbeefdeadbeef`, which no
/// host gives this run, and began before the first build. The oracle compares the identity of each file before and after recovery.
#[test]
fn the_first_operation_after_a_crash_recovers_each_cut_tree() {
    for damaged in [false, true] {
        let scratch = Scratch::new(if damaged { "cut" } else { "sound" });
        let registry = scratch.0.join("registry");
        scratch.write("registry/config.json", "{\"dl\":\"crates/{crate}-{version}.crate\"}");
        scratch.write("registry/cf/g-/cfg-if", CFG_IF);
        fs::create_dir_all(registry.join("crates")).unwrap();
        fs::write(registry.join("crates").join("cfg-if-1.0.4.crate"), CFG_IF_ARCHIVE).unwrap();
        scratch.write(
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nutil = true\ncfg-if = \"1\"\n",
        );
        scratch.write("app/build.rs", "fn main() {}\n");
        let index = format!("index={}", registry.display());
        let build = || {
            let built = scratch.sr(&["build", "--offline", "--set", &index]);
            assert_eq!(built.status.code(), Some(0));
        };
        let mark = scratch.0.join("store/tmp").join(begun_now());
        build();
        let store = scratch.0.join("store");
        let dir = |area: &str| {
            (fs::read_dir(store.join(area)).unwrap().flatten())
                .map(|entry| entry.path())
                .find(|path| path.is_dir())
                .unwrap()
        };
        let (lib, view) = (dir("src-v1").join("src/lib.rs"), dir("views-v1"));
        let whole = fs::read(&lib).unwrap();
        // Keep the inode allocated while recovery can remove its last link.
        #[cfg(unix)]
        let _original = fs::File::open(&lib).unwrap();
        let first = file_identity(&fs::metadata(&lib).unwrap());
        if damaged {
            let mut permissions = fs::metadata(&lib).unwrap().permissions();
            #[expect(clippy::permissions_set_readonly_false, reason = "the test cuts the file")]
            permissions.set_readonly(false);
            fs::set_permissions(&lib, permissions).unwrap();
            fs::write(&lib, vec![0; whole.len()]).unwrap();
        }
        fs::create_dir_all(&mark).unwrap();
        let question = fs::File::create(mark.join("operation.lock")).unwrap();
        question.lock().unwrap();
        build();
        assert_eq!(fs::read(&lib).unwrap(), whole, "{damaged}");
        assert!(!view.exists(), "{damaged}");
        // A sound tree stays where its receipt holds it, and Windows writes each such tree again.
        assert_eq!(
            file_identity(&fs::metadata(&lib).unwrap()) == first,
            !damaged && cfg!(unix),
            "{damaged}"
        );
    }
}
