//! The tokens, slots, and claims of the actions of a build.

use super::Scratch;
#[cfg(target_os = "linux")]
use super::age;
use super::flushed;
use super::json::Json;
use super::manifest;
use super::pinned;
use super::reaped;
use super::records;
use super::summary;
use super::summary_of;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;

/// Contract: no child of a build or a test sees a token variable of Cargo or the OIDC
/// variables of GitHub Actions. With `CARGO_REGISTRY_TOKEN`, `CARGO_REGISTRIES_MY_CORP_TOKEN`, and
/// `ACTIONS_ID_TOKEN_REQUEST_TOKEN` set, a build script that declares each reads each as absent, a proc macro sees
/// none, and a test sees none: each counts the variables that it sees. No file of the
/// scratch, so none of the store, the state, or `target/`, holds the bytes of the token. Catches a token in the
/// environment of a build script, a compile, or a test, and a declared token in a key, the state, or a result record.
/// Oracle: the design, and a scan of each file for the bytes of the token.
#[test]
fn no_child_sees_a_token() {
    let scratch = Scratch::new("token");
    let root = manifest(&["util", "mac"], "");
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
    );
    let seen = "[\"CARGO_REGISTRY_TOKEN\", \"CARGO_REGISTRIES_MY_CORP_TOKEN\", \"ACTIONS_ID_TOKEN_REQUEST_TOKEN\"]\n        \
                .iter()\n        \
                .filter(|name| std::env::var_os(name).is_some())\n        .count()";
    scratch.write(
        "mac/src/lib.rs",
        &format!(
            "#[proc_macro]\npub fn seen(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    \
             let seen = {seen};\n    format!(\"pub const MACRO: usize = {{seen}};\").parse().unwrap()\n}}\n"
        ),
    );
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[deps]\nmac = true\n",
    );
    scratch.write(
        "util/build.rs",
        &format!(
            "fn main() {{\n    println!(\"cargo::rerun-if-env-changed=CARGO_REGISTRY_TOKEN\");\n    \
             println!(\"cargo::rerun-if-env-changed=CARGO_REGISTRIES_MY_CORP_TOKEN\");\n    \
             println!(\"cargo::rerun-if-env-changed=ACTIONS_ID_TOKEN_REQUEST_TOKEN\");\n    \
             let seen = {seen};\n    println!(\"cargo::rustc-env=SCRIPT={{seen}}\");\n}}\n"
        ),
    );
    scratch.write(
        "util/src/lib.rs",
        &format!(
            "mac::seen!();\n\npub const SCRIPT: &str = env!(\"SCRIPT\");\n\n#[test]\nfn sees_no_token() {{\n    \
             let seen = {seen};\n    assert_eq!((MACRO, SCRIPT, seen), (0, \"0\", 0));\n}}\n"
        ),
    );
    let token = "sr-token-5e1f0c9a";
    let mut command = scratch.command(&["test", "-p", "util"]);
    command.env("CARGO_REGISTRY_TOKEN", token);
    command.env("CARGO_REGISTRIES_MY_CORP_TOKEN", token);
    command.env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", token);
    let tested = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&tested.stderr);
    assert_eq!(tested.status.code(), Some(0), "{stderr}");
    assert_eq!(
        summary_of(&stderr),
        "profile=test · 5 compiled, 0 reused · 1 test passed\n",
        "{stderr}"
    );
    // The flush of the operation holds the lock of its mark until it ends, and Windows refuses to read a locked file.
    flushed::flushed(&scratch.0.join("store"));
    let mut dirs = vec![scratch.0.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            match entry.file_type().unwrap() {
                kind if kind.is_dir() => dirs.push(path),
                kind if kind.is_file() => {
                    let bytes = fs::read(&path).unwrap();
                    let held = bytes.windows(token.len()).any(|window| window == token.as_bytes());
                    assert!(!held, "{} holds the token", path.display());
                }
                _ => {}
            }
        }
    }
}

/// Contract: a compile takes the lock of its incremental slot with its token, and gives it back when its process ends.
/// So the open files of a build follow its tokens, not the width of its graph. Catches a lock for each ready action: a
/// build of 10,000 members then passes the limit of 1,024 descriptors of Linux. Oracle: 60 independent members and 2
/// tokens, under a limit of 64 descriptors. A lock for each ready member needs more than 64.
#[cfg(unix)]
#[test]
fn a_wide_build_holds_a_slot_only_for_each_running_compile() {
    let scratch = Scratch::new("wide");
    let members: Vec<String> = (0..60).map(|index| format!("\"m{index}\"")).collect();
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"util\", \"app\"", &members.join(", ")));
    for index in 0..60 {
        scratch.write(
            &format!("m{index}/subrosa.toml"),
            &format!("[package]\nname = \"m{index}\"\n"),
        );
        scratch.write(&format!("m{index}/src/lib.rs"), "pub fn f() {}\n");
    }
    let limited = scratch.limited(&["build", "--set", "jobs=2"], 64);
    assert_eq!(
        (limited.status.code(), summary(&limited)),
        (Some(0), "profile=dev · 60 compiled, 0 reused\n".to_owned()),
        "{}",
        String::from_utf8_lossy(&limited.stderr)
    );
}

/// A build script can use every spare job slot while other compilers start and finish. A recall for one compiler
/// must let the script keep its other slots. The gate holds one compile while the script takes every spare token.
/// Another build then takes the one token that the script gives back. The next compile marks its start.
/// When both end, the script can take their slots without returning any other token.
/// The machine has two active actions before the gate opens and one after the last compile ends.
/// The fixture uses the jobserver that the build script receives. Catches a recall that lasts until each slot is back:
/// the children of a script that take each token again at once then keep to their end the few that they had, five of 15
/// for `spirv-tools-sys` (2026-12-28).
#[test]
fn own_machine_a_build_script_takes_each_free_slot_beside_a_compile() {
    let scratch = Scratch::new("script-slots");
    let mut gate = Gate::new(&scratch);
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"util\"", "\"slots\", \"util\""));
    // A trace leaves out each path of the store, so the script keys neither file.
    let gates = scratch.0.join("store/logs-v1/gate");
    let (go, held) = (gates.join("go"), gates.join("held"));
    let (started, ack) = (gates.join("started"), gates.join("ack"));
    for file in [&started, &ack] {
        fs::write(file, []).unwrap();
    }
    let app = fs::read_to_string(scratch.0.join("app/subrosa.toml")).unwrap();
    scratch.write("app/subrosa.toml", &format!("{app}gate = true\n"));
    let mac = fs::read_to_string(scratch.0.join("gate/src/lib.rs")).unwrap();
    scratch.write(
        "gate/src/lib.rs",
        &format!(
            "{mac}\n#[proc_macro]\npub fn started(input: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    \
             let mark = std::fs::File::open({started:?}).unwrap();\n    mark.lock().unwrap();\n    \
             std::fs::File::open({ack:?}).unwrap().lock_shared().unwrap();\n    input\n}}\n"
        ),
    );
    let app = fs::read_to_string(scratch.0.join("app/src/main.rs")).unwrap();
    scratch.write("app/src/main.rs", &format!("gate::started!();\n{app}"));
    #[cfg(unix)]
    let pool = r#"use std::{io::{ErrorKind, Read, Write}, os::fd::{AsRawFd, FromRawFd}};
    let fds = flags.split_once("--jobserver-fds=").unwrap().1.split(' ').next().unwrap();
    let (read, write) = fds.split_once(',').unwrap();
    let mut read = unsafe { std::fs::File::from_raw_fd(read.parse().unwrap()) };
    let mut write = unsafe { std::fs::File::from_raw_fd(write.parse().unwrap()) };
    unsafe extern "C" { fn fcntl(fd: i32, op: i32, ...) -> i32; }
    let fd = read.as_raw_fd();
    let flags = unsafe { fcntl(fd, @GET@) };
    assert!(flags >= 0);
    assert_eq!(unsafe { fcntl(fd, @SET@, flags | @NONBLOCK@) }, 0);
    let mut take = || {
        let mut token = [0];
        match read.read_exact(&mut token) {
            Ok(()) => Some(token[0]),
            Err(error) if error.kind() == ErrorKind::WouldBlock => None,
            Err(error) => panic!("{error}"),
        }
    };
    let mut give = |held: &[u8]| write.write_all(held).unwrap();"#
        .replace("@GET@", &libc::F_GETFL.to_string())
        .replace("@SET@", &libc::F_SETFL.to_string())
        .replace("@NONBLOCK@", &libc::O_NONBLOCK.to_string());
    #[cfg(windows)]
    let pool = r#"use std::{ffi::c_void, os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle}};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenSemaphoreW(access: u32, inherit: i32, name: *const u16) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, timeout: u32) -> u32;
        fn ReleaseSemaphore(handle: *mut c_void, count: i32, previous: *mut i32) -> i32;
    }
    let auth = flags.split_once("--jobserver-auth=").unwrap().1.split(' ').next().unwrap();
    let name: Vec<u16> = auth.encode_utf16().chain([0]).collect();
    let raw = unsafe { OpenSemaphoreW(0x0010_0002, 0, name.as_ptr()) };
    assert!(!raw.is_null());
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let take = || match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
        0 => Some(0_u8),
        258 => None,
        code => panic!("semaphore wait returned {code}"),
    };
    let give = |held: &[u8]| {
        if !held.is_empty() {
            assert_ne!(unsafe { ReleaseSemaphore(handle.as_raw_handle(), held.len().try_into().unwrap(), std::ptr::null_mut()) }, 0);
        }
    };"#
    .to_owned();
    let script = r#"use std::{path::Path, time::{Duration, Instant}};

fn main() {
    let flags = std::env::var("CARGO_MAKEFLAGS").unwrap();
    @POOL@
    let deadline = Instant::now() + Duration::from_secs(60);
    let pause = || {
        assert!(Instant::now() < deadline, "the next job slot did not arrive");
        std::thread::sleep(Duration::from_millis(10));
    };
    while !Path::new(@GO@).exists() { pause(); }
    let mut held = Vec::new();
    let mut last = Instant::now();
    while last.elapsed() < Duration::from_secs(1) {
        if let Some(token) = take() { held.push(token); last = Instant::now(); } else { pause(); }
    }
    let ack = std::fs::File::open(@ACK@).unwrap();
    ack.lock().unwrap();
    std::fs::write(@HELD@, held.len().to_string()).unwrap();
    // The recall for the other build takes the token.
    let mut offered = held.pop();
    while let Some(token) = offered { give(&[token]); pause(); offered = take(); }
    // On one CPU, the next compile starts after this script ends.
    if @ALONE@ == 0 { assert!(held.is_empty()); return; }
    let mark = std::fs::File::open(@STARTED@).unwrap();
    loop {
        match mark.try_lock() {
            Ok(()) => { mark.unlock().unwrap(); pause(); }
            Err(std::fs::TryLockError::WouldBlock) => break,
            Err(error) => panic!("{error}"),
        }
    }
    ack.unlock().unwrap();
    while held.len() < @ALONE@ {
        if let Some(token) = take() { held.push(token); } else { pause(); }
    }
    give(&held);
}
"#;
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let script = script
        .replace("@GO@", &format!("{go:?}"))
        .replace("@HELD@", &format!("{held:?}"))
        .replace("@STARTED@", &format!("{started:?}"))
        .replace("@ACK@", &format!("{ack:?}"))
        .replace("@ALONE@", &cores.saturating_sub(1).to_string())
        .replace("@POOL@", &pool);
    scratch.write("slots/subrosa.toml", "[package]\nname = \"slots\"\n");
    scratch.write("slots/build.rs", &script);
    scratch.write("slots/src/lib.rs", "");
    let piped = std::process::Stdio::piped;
    let build = scratch.command(&["build"]).stdout(piped()).stderr(piped()).spawn();
    let mut build = reaped::Reaped(Some(build.unwrap()));
    if cores > 1 {
        gate.reached();
    } else {
        gate.open();
    }
    fs::write(&go, "").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !held.exists() {
        assert_eq!(
            build.0.as_mut().unwrap().try_wait().unwrap(),
            None,
            "the build ends before the count"
        );
        assert!(std::time::Instant::now() < deadline, "the build script gives no count");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // With two slots or fewer, the script has no token to give back.
    if cores > 2 {
        scratch.write("other/subrosa.toml", &manifest(&["one"], ""));
        scratch.write("other/one/subrosa.toml", "[package]\nname = \"one\"\n");
        scratch.write("other/one/src/lib.rs", "");
        let other = (scratch.command(&["build"]).current_dir(scratch.0.join("other"))).output();
        let other = other.unwrap();
        let stderr = String::from_utf8_lossy(&other.stderr);
        assert_eq!(other.status.code(), Some(0), "{stderr}");
    }
    gate.open();
    let output = build.0.take().unwrap().wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (output.status.code(), fs::read_to_string(&held).unwrap()),
        (Some(0), cores.saturating_sub(2).to_string()),
        "{stderr}"
    );
}

/// Contract: operations on one store run at once and leave no corrupt or partial result. A build waits for another
/// operation only at a compile of the same unit with the same inputs, and then takes its result, so each unit compiles
/// once, also in two worktrees. `sr check` has its own slot and its own claim, so it waits for no build, and `sr query`
/// answers. A build of other inputs waits for no compile: while the compile of `util` of one worktree waits, the build
/// of a worktree with another text of `util` ends. Each final file runs, and the next build compiles nothing. A sweep
/// removes each claim file that no process holds, so the files of the predictions do not grow with each edit. Catches a
/// second compile of a unit that another build compiles with the same inputs, a claim that makes worktrees with other
/// inputs wait for each other, and waiting for another operation's slot, operation, or state. Catches lost records
/// failing builds, incremental findings, broken final files, and keys recording ancestor directory kinds absent from
/// the second worktree. Oracle: the [`Gate`] holds the first compile of `util` until the test opens it, and lets each
/// later compile go at once. The store lies in the first worktree. No ancestor kind enters keys.
/// The first compile of `util` holds one CPU slot at the gate, and `sr check` needs another. Its own machine keeps
/// both slots available.
#[test]
fn own_machine_a_build_waits_only_for_a_compile_of_equal_inputs() {
    let scratch = Scratch::new("concurrent");
    let mut gate = Gate::new(&scratch);
    let two = scratch.0.join("two");
    let files = "subrosa.toml gate/subrosa.toml gate/src/lib.rs util/subrosa.toml util/src/lib.rs app/subrosa.toml app/src/main.rs";
    for file in files.split(' ') {
        scratch.write(
            &format!("two/{file}"),
            &fs::read_to_string(scratch.0.join(file)).unwrap(),
        );
    }
    let piped = std::process::Stdio::piped;
    let json = &["build", "--format", "json"];
    let first = (scratch.command(json).stdout(piped()).stderr(piped())).spawn().unwrap();
    let mut first = reaped::Reaped(Some(first));
    gate.reached();
    let check = scratch.sr(&["check"]);
    let compiled = (Some(0), "profile=dev · 2 compiled, 1 reused\n".to_owned());
    assert_eq!((check.status.code(), summary(&check)), compiled);
    assert_eq!(scratch.sr(&["query", "toolchain"]).status.code(), Some(0));
    // A build of the same worktree, and one of a worktree with the same files, each wait for the claim of `util`.
    let second = Waiting::start(scratch.command(json), "util");
    let mut worktree = scratch.command(json);
    worktree.current_dir(&two);
    let worktree = Waiting::start(worktree, "util");
    gate.open();
    let first = first.0.take().unwrap().wait_with_output().unwrap();
    let (second, second_records) = second.end();
    let (worktree, worktree_records) = worktree.end();
    assert_eq!(
        [&first, &second, &worktree].map(|output| output.status.code()),
        [Some(0); 3]
    );
    let first = action_ends(&String::from_utf8(first.stdout).unwrap());
    let waited = [second_records, worktree_records].map(|records| action_ends(&records.join("\n")));
    // The first build compiles the proc macro and `util`, and each other build takes both results.
    assert_eq!(
        (outcome(&first, "gate"), outcome(&first, "util")),
        (vec!["ran".to_owned()], vec!["ran".to_owned()])
    );
    for records in &waited {
        assert_eq!(
            (outcome(records, "gate"), outcome(records, "util")),
            (vec!["reused".to_owned()], vec!["reused".to_owned()])
        );
    }
    // One of the three builds links `app`.
    let mut apps = [
        outcome(&first, "app"),
        outcome(&waited[0], "app"),
        outcome(&waited[1], "app"),
    ]
    .concat();
    apps.sort();
    assert_eq!(apps, ["ran", "reused", "reused"]);
    // The directories of the slots of each workspace, by the mode of each: `<unit>-<mode>`. The libraries of a link lie
    // beside its slot.
    let slots = || {
        let mut slots: Vec<String> = (fs::read_dir(scratch.0.join("store/incr-v1")).unwrap())
            .flat_map(|workspace| fs::read_dir(workspace.unwrap().path()).unwrap().map(Result::unwrap))
            .filter(|entry| entry.file_type().unwrap().is_dir())
            .map(|entry| entry.file_name().into_string().unwrap())
            .filter(|name| !name.ends_with(".libraries"))
            .map(|name| name.split_once('-').unwrap().1.to_owned())
            .collect();
        slots.sort();
        slots
    };
    // No compile took a second slot or a second output directory of its unit.
    assert_eq!(slots(), ["build", "build", "check", "check"]);
    let outputs = scratch.outputs();
    let lost = (outputs.iter())
        .filter(|dir| dir.to_string_lossy().ends_with("-1"))
        .count();
    assert_eq!((outputs.len(), lost), (5, 0), "{outputs:?}");
    let run = |dir: &Path| {
        let app = dir
            .join("target/debug")
            .join(format!("app{}", std::env::consts::EXE_SUFFIX));
        Command::new(app).output().unwrap().stdout
    };
    assert_eq!((run(&scratch.0), run(&two)), (b"hi\n".to_vec(), b"hi\n".to_vec()));

    // Each worktree takes another text of `util`. The compile of the first worktree waits at the gate, and the build of
    // the second worktree ends: it has another prediction, so it waits for no claim.
    gate.close();
    let util = fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap();
    scratch.write("util/src/lib.rs", &util.replace("\"hi\"", "\"hey\""));
    scratch.write("two/util/src/lib.rs", &util.replace("\"hi\"", "\"yo\""));
    let first = (scratch.command(&["build"]).stdout(piped()).stderr(piped()))
        .spawn()
        .unwrap();
    let mut first = reaped::Reaped(Some(first));
    gate.reached();
    let other = (scratch
        .command(&["build"])
        .current_dir(&two)
        .stdout(piped())
        .stderr(piped()))
    .spawn()
    .unwrap();
    let mut other = reaped::Reaped(Some(other));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while other.0.as_mut().unwrap().try_wait().unwrap().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "a build of other inputs waits for the compile at the gate"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let other = other.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!((other.status.code(), summary(&other)), compiled);
    gate.open();
    let first = first.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!((first.status.code(), summary(&first)), compiled);
    assert_eq!((run(&scratch.0), run(&two)), (b"hey\n".to_vec(), b"yo\n".to_vec()));
    // The second worktree compiled in slots of its own.
    assert_eq!(slots(), ["build", "build", "build", "build", "check", "check"]);
    let next = scratch.sr(&["build"]);
    assert_eq!(
        (next.status.code(), summary(&next)),
        (Some(0), "profile=dev · 0 compiled, 3 reused\n".to_owned())
    );
    // Each compile claimed its prediction, so each text of `util` took a claim file. A sweep removes each one, which no
    // process holds now, and the area with its last file.
    let claims = || {
        (fs::read_dir(scratch.0.join("store/locks-v1")).into_iter().flatten())
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("claim-")
            })
            .count()
    };
    assert_ne!(claims(), 0);
    fs::remove_dir_all(scratch.0.join("store/logs-v1/gate")).unwrap();
    assert_eq!(
        scratch.sr(&["store", "gc", "--set", "store-size=0"]).status.code(),
        Some(0)
    );
    assert_eq!(claims(), 0);
}

/// Contract (the lost event of `cmake`): an action gets no `io_uring` ring. A ring makes each call of a file with no
/// hook, so the record of a process with a ring misses an event, and its action runs in each build. `cmake` and `node`
/// ask for a ring when their loop starts (libuv). A build script that asks for a ring through the C library gets
/// `ENOSYS`, as from a kernel with no ring, and its run keeps its result: the next build runs nothing. Catches a ring
/// in an action, and a record that the request alone marks. Oracle: `io_uring_setup` is call 425 on each Linux
/// architecture, and `ENOSYS` is 38 (the headers of the kernel). The fixture has four actions: `util`, the build script
/// of `app`, its run, and `app`.
#[cfg(target_os = "linux")]
#[test]
fn an_action_gets_no_ring_so_its_record_misses_no_event() {
    let scratch = Scratch::new("ring");
    let script = "use std::ffi::{c_long, c_void};\n\nunsafe extern \"C\" {\n    fn syscall(number: c_long, ...) -> c_long;\n    \
                  fn close(fd: i32) -> i32;\n}\n\nfn main() {\n    let mut params = [0u8; 120];\n    \
                  let ring = unsafe { syscall(425, 2 as c_long, params.as_mut_ptr().cast::<c_void>()) };\n    \
                  let error = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);\n    \
                  if ring >= 0 {\n        unsafe { close(ring as i32) };\n    }\n    \
                  println!(\"cargo:rustc-env=RING={ring} {error}\");\n}\n";
    scratch.write("app/build.rs", script);
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {}\", util::greet(), env!(\"RING\"));\n}\n",
    );
    age(&scratch.0);
    let built = scratch.sr(&["build"]);
    assert_eq!(
        (built.status.code(), summary(&built)),
        (Some(0), "profile=dev · 4 compiled, 0 reused\n".to_owned())
    );
    let app = Command::new(scratch.0.join("target/debug/app")).output().unwrap();
    assert_eq!(app.stdout, b"hi -1 38\n");
    let again = scratch.sr(&["build"]);
    assert_eq!(
        (again.status.code(), summary(&again)),
        (Some(0), "profile=dev · 0 compiled, 4 reused\n".to_owned())
    );
}

/// A build with a JSON stream that waits for a claim that another build holds.
struct Waiting {
    child: reaped::Reaped,
    /// Each line of its stream up to the record of the wait.
    records: Vec<String>,
    /// Each later line, which `reader` reads.
    lines: std::sync::mpsc::Receiver<String>,
    reader: std::thread::JoinHandle<()>,
}

impl Waiting {
    /// Wait for the last action of this crate. A script and its earlier compile have the same name.
    fn start(mut command: Command, krate: &str) -> Self {
        use std::io::BufRead;
        let piped = std::process::Stdio::piped;
        let mut child = reaped::Reaped(Some(command.stdout(piped()).stderr(piped()).spawn().unwrap()));
        let output = child.0.as_mut().unwrap().stdout.take().unwrap();
        let (send, lines) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in std::io::BufReader::new(output).lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut records = Vec::new();
        let mut action = Json::Null;
        loop {
            let line = lines.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
            let record = Json::parse(&line);
            if record.get("type").text() == "actions" {
                let crates = record.get("crates").items();
                let index = crates.iter().rposition(|name| name.text() == krate).unwrap();
                action = Json::Number(index as u64);
            }
            let waiting = record.get("event").text() == "wait"
                && *record.get("action") == action
                && record.get("reason").text() == "claim";
            records.push(line);
            if waiting {
                break;
            }
        }
        Self {
            child,
            records,
            lines,
            reader,
        }
    }

    /// Waits for the end of the build, and gives its output and each line of its stream.
    fn end(mut self) -> (Output, Vec<String>) {
        self.records.extend(self.lines);
        self.reader.join().unwrap();
        (self.child.0.take().unwrap().wait_with_output().unwrap(), self.records)
    }
}

/// Each `end` record of the JSON Lines `text` of a build: its crate and its reason.
fn action_ends(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(Json::parse)
        .filter(|record| record.get("event").text() == "end")
        .map(|record| {
            (
                record.get("crate").text().to_owned(),
                record.get("reason").text().to_owned(),
            )
        })
        .collect()
}

/// The reason of each record of `records` ([`action_ends`]) of the crate `name`.
fn outcome(records: &[(String, String)], name: &str) -> Vec<String> {
    (records.iter())
        .filter(|(krate, _)| krate == name)
        .map(|(_, end)| end.clone())
        .collect()
}

/// Gets the only claim that a running compile holds at the gate.
fn held_claim(scratch: &Scratch) -> PathBuf {
    let held: Vec<PathBuf> = fs::read_dir(scratch.0.join("store/locks-v1"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("claim-"))
        .filter(|path| {
            let probe = fs::File::options().read(true).write(true).open(path).unwrap();
            match probe.try_lock() {
                Ok(()) => false,
                Err(fs::TryLockError::WouldBlock) => true,
                Err(error) => panic!("cannot probe {}: {error}", path.display()),
            }
        })
        .collect();
    let [claim] = held.try_into().expect("the running util holds one claim");
    claim
}

/// Contract: builds of equal inputs share one compile through publication. A release compile, which takes no
/// incremental slot, claims its invocation. A `dev` compile, which takes a slot, claims its prediction. A failed or
/// killed holder leaves no reusable result. Catches duplicate compilation, also of a unit with a slot, and a claim
/// retained after death. Oracle: the gate stops the first `util`. The second reuses success or compiles failure. A
/// repaired build prints `hi`.
#[test]
fn compiles_of_equal_inputs_share_success_and_retry_a_failed_holder() {
    let cases = ["claim-success", "claim-failure", "claim-killed"];
    for (case, release) in cases.into_iter().flat_map(|case| [(case, true), (case, false)]) {
        let (failed, killed) = (case == "claim-failure", case == "claim-killed");
        let profile = if release { "release" } else { "dev" };
        let scratch = Scratch::new(&format!("{case}-{profile}"));
        let mut gate = Gate::new(&scratch);
        let util = fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap();
        if failed {
            scratch.write(
                "util/src/lib.rs",
                &format!("{util}\ncompile_error!(\"failed holder\");\n"),
            );
        }
        let piped = std::process::Stdio::piped;
        let build: &[&str] = if release { &["build", "--release"] } else { &["build"] };
        let args = &[build, &["--format", "json", "--set", "jobs=2"]].concat();
        let mut first = reaped::Reaped(Some(
            scratch.command(args).stdout(piped()).stderr(piped()).spawn().unwrap(),
        ));
        gate.reached();
        held_claim(&scratch);
        let second = Waiting::start(scratch.command(args), "util");
        if killed {
            first.0.as_mut().unwrap().kill().unwrap();
        } else {
            gate.open();
        }
        let (second, records) = second.end();
        let first = first.0.take().unwrap().wait_with_output().unwrap();
        assert_eq!(
            (first.status.success(), second.status.success()),
            (!failed && !killed, !failed)
        );
        if killed {
            assert_eq!(first.status.code(), if cfg!(windows) { Some(1) } else { None });
            gate.gone();
        }
        let first = if killed {
            Vec::new()
        } else {
            action_ends(&String::from_utf8(first.stdout).unwrap())
        };
        let second = action_ends(&records.join("\n"));
        if !killed {
            assert_eq!(outcome(&first, "gate"), ["ran"]);
            assert_eq!(outcome(&first, "util"), [if failed { "failed" } else { "ran" }]);
        }
        assert_eq!(outcome(&second, "gate"), ["reused"]);
        assert_eq!(
            outcome(&second, "util"),
            [if failed {
                "failed"
            } else if killed {
                "ran"
            } else {
                "reused"
            }]
        );
        let mut apps = [outcome(&first, "app"), outcome(&second, "app")].concat();
        apps.sort();
        let expected = if failed {
            vec!["skipped", "skipped"]
        } else if killed {
            vec!["ran"]
        } else {
            vec!["ran", "reused"]
        };
        assert_eq!(apps, expected);
        if failed {
            scratch.write("util/src/lib.rs", &util);
            let repaired = scratch.sr(build);
            assert_eq!(
                (repaired.status.code(), summary(&repaired)),
                (Some(0), format!("profile={profile} · 2 compiled, 1 reused\n"))
            );
        }
        let app = scratch
            .0
            .join("target")
            .join(if release { "release" } else { "debug" })
            .join(format!("app{}", std::env::consts::EXE_SUFFIX));
        assert_eq!(Command::new(app).output().unwrap().stdout, b"hi\n");
        assert_eq!(scratch.sr(&["store", "verify"]).status.code(), Some(0));
    }
}

/// Contract: `sr build` runs in one process unless a build script starts. Then a worker process takes the build, and the
/// command still gives one report. A script that is not tracked runs in each build and serves that build only, so it
/// needs no worker. Catches a second process for an unchanged build, for a checkout with no state, for a leaf edit or
/// for such a script, a script result from before an edit of its input, and a diagnostic that the two processes give
/// twice or not at all.
/// Oracle: the operation ID, whose third part is the process that built, and the units and values of each edit, by hand.
#[test]
fn a_build_takes_a_worker_only_to_start_a_build_script() {
    let scratch = Scratch::new("worker");
    let script = "fn main() {\n    let unused = 0;\n    println!(\"cargo::rerun-if-changed=value\");\n    \
                  println!(\"cargo::warning=given\");\n    \
                  println!(\"cargo::rustc-env=VALUE={}\", std::fs::read_to_string(\"value\").unwrap());\n}\n";
    scratch.write("util/build.rs", script);
    scratch.write(
        "util/src/lib.rs",
        "pub fn greet() -> &'static str {\n    env!(\"VALUE\")\n}\n",
    );
    // Whether the process of the command built, then the compiled and the reused units, and what the program prints.
    let build = || {
        let piped = std::process::Stdio::piped;
        let mut command = scratch.untraced(&["build", "--format", "json"]);
        command.env("RUSTFLAGS", "-Cdebuginfo=0");
        let child = command.stdout(piped()).stderr(piped()).spawn().unwrap();
        let process = format!("{:x}", child.id());
        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        // A diagnostic of a tool holds its text one level deeper than one of subrosa.
        let mut given: Vec<_> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .map(|record| record.get("message").text().to_owned() + record.get("message").get("message").text())
            .collect();
        given.sort_unstable();
        let ignored = "this run ignores `RUSTFLAGS`";
        assert_eq!(
            given,
            [ignored, "unused variable: `unused`", "util@0.0.0: given"],
            "{stdout}"
        );
        let one = |kind: &str| match records(&stdout, kind).as_slice() {
            [record] => Json::parse(record),
            _ => panic!("one `{kind}` record\n{stdout}"),
        };
        let (operation, built) = (one("actions").get("operation").text().to_owned(), one("build"));
        let app = format!("target/debug/app{}", std::env::consts::EXE_SUFFIX);
        let printed = Command::new(scratch.0.join(app)).output().unwrap().stdout;
        let units = ["compiled", "reused"].map(|key| match built.get(key) {
            Json::Number(units) => *units,
            other => panic!("{other:?}"),
        });
        let own = operation.split('-').nth(2) == Some(&process);
        (own, units, String::from_utf8(printed).unwrap())
    };
    scratch.write("util/value", "one");
    assert_eq!(build(), (false, [4, 0], "one\n".to_owned()));
    assert_eq!(build(), (true, [0, 4], "one\n".to_owned()));
    // The store keeps each result, and the checkout loses its state.
    assert_eq!(scratch.sr(&["clean"]).status.code(), Some(0));
    assert_eq!(build(), (true, [0, 4], "one\n".to_owned()));
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"leaf {}\", util::greet());\n}\n",
    );
    assert_eq!(build(), (true, [1, 3], "leaf one\n".to_owned()));
    scratch.write("util/value", "two");
    assert_eq!(build(), (false, [3, 1], "leaf two\n".to_owned()));
    // The body of `untracked` comes after that of `main`.
    let (_, untracked) = super::UNTRACKED.split_once("\n}\n").unwrap();
    let script = script.replace("let unused", "untracked();\n    let unused");
    scratch.write("util/build.rs", &(script + untracked));
    assert_eq!(build(), (false, [2, 2], "leaf two\n".to_owned()));
    assert_eq!(build(), (true, [1, 3], "leaf two\n".to_owned()));
    scratch.write("util/value", "three");
    assert_eq!(build(), (true, [3, 1], "leaf three\n".to_owned()));
}

/// Contract: a command and its worker build one state of the project. The worker takes the lock that its command wrote
/// as no edit. It reports a file that changed after its command read it (SR5032), also when another command read the
/// new text and saved its state. It makes again each output that a sweep takes after its command found it. Catches a
/// false SR5032 on the first build of a project, a build that mixes one file from before an edit with another from after
/// it, and a build that fails because its script is gone. Oracle: the texts of each case, by hand.
#[test]
fn a_command_and_its_worker_build_one_state_of_the_project() {
    use subrosa::{
        ops::query::{self, Request, Worker},
        sys::rt,
    };

    let scratch = Scratch::new("moved-state");
    // The lock and the package share one directory, as in most projects.
    scratch.root(&[], "\n[package]\nname = \"one\"\n");
    scratch.write(
        "build.rs",
        "fn main() {\n    println!(\"cargo::rerun-if-changed=value\");\n}\n",
    );
    let word = |word: &str| scratch.write("src/lib.rs", &format!("pub const WORD: &str = {word};\n"));
    let mut set = pinned::keys(pinned::channel(), pinned::sysroot()).to_vec();
    set.push(("store".to_owned(), scratch.0.join("store").display().to_string()));
    let env = subrosa::engine::inputs::Variables::of_process();
    // Each program keeps its own state file, so one process runs each command of the test.
    let check = |worker| {
        let request = Request {
            start: &scratch.0,
            env: &env,
            set: &set,
            explain: false,
            counts: &Default::default(),
            locked: false,
            held: None,
            worker,
            verify_reuse: false,
        };
        let (plan, mode) = (subrosa::plan::Request::default(), subrosa::toolchain::Mode::Check);
        rt::Runtime::new()
            .unwrap()
            .run(async |runtime| query::execute(runtime, &request, (&plan, None), mode, false, None).await)
    };
    // What the worker gives when `edit` comes after its command. The new `value` starts the script.
    let moved = |value: &str, edit: &dyn Fn()| {
        scratch.write("value", value);
        let first = check(Worker::Offered);
        assert!(first.result.unwrap().handed);
        edit();
        let moved = Box::leak(Box::new(first.run.moved.unwrap()));
        let build = check(Worker::Continues(moved)).result.unwrap();
        let codes =
            |errors: Vec<subrosa::diagnostic::Diagnostic>| Vec::from_iter(errors.iter().map(|error| error.code));
        (
            build.outcome.map(drop).map_err(codes),
            build.stale.map(|stale| stale.code),
        )
    };
    word("\"one\"");
    // No command read `value` before the worker, so this edit moves no input.
    assert_eq!(moved("1", &|| scratch.write("value", "one")), (Ok(()), None));
    let sweep = || {
        let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
        assert_eq!(swept.status.code(), Some(0));
        assert_eq!(fs::read_dir(scratch.0.join("store/out")).unwrap().count(), 0);
    };
    assert_eq!(moved("3", &sweep), (Ok(()), None));
    let edited = moved("2", &|| {
        word("\"two\"");
        assert_eq!(check(Worker::Never).result.unwrap().report.failed, [""; 0]);
    });
    assert_eq!(edited.1, Some("SR5032"));
}

/// Both waiters must reuse the script after its caller leaves. The first script reaches the gate before
/// the test sets the mark. A replacement sees the mark and fails. Its own machine covers the blocked script.
#[test]
fn own_machine_canceling_the_publisher_preserves_the_shared_script() {
    let scratch = Scratch::new("shared-script");
    let mut gate = Gate::closed(&scratch);
    scratch.write(
        "util/build.rs",
        &format!(
            r#"fn main() {{
    assert_eq!(std::env::var("NUM_JOBS").unwrap(), "1");
    {pause}
    println!("cargo::rustc-env=MESSAGE=first");
}}
"#,
            pause = gate.one_start()
        ),
    );
    scratch.write(
        "util/src/lib.rs",
        "pub fn greet() -> &'static str { env!(\"MESSAGE\") }\n",
    );
    let build = ["build", "-j", "1"];
    let command = || {
        let mut command = scratch.command(&build);
        command.args(["--format", "json"]);
        command
    };
    let mut owner = reaped::Reaped(Some(command().stdout(std::process::Stdio::null()).spawn().unwrap()));
    gate.reached();
    let readers = [(); 2].map(|()| Waiting::start(command(), "build-script-build"));
    super::stop(owner.0.take().unwrap());
    gate.open();
    for reader in readers {
        let (output, records) = reader.end();
        assert_eq!(output.status.code(), Some(0), "{output:?}\n{}", records.join("\n"));
        assert_eq!(
            outcome(&action_ends(&records.join("\n")), "build-script-build"),
            ["reused", "reused"]
        );
    }
    let app = scratch
        .0
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(super::bounded(&mut Command::new(app)).stdout, b"first\n");
    assert_eq!(summary(&scratch.sr(&build)), "profile=dev · 0 compiled, 4 reused\n");
}

/// A peer can publish a shared task result before the original client saves its graph.
/// Both clients must accept the same file. A second execution after the gate fails the generator.
#[test]
fn own_machine_two_builds_share_one_generated_product() {
    let scratch = Scratch::new("shared-product");
    let mut gate = Gate::closed(&scratch);
    scratch.root(
        &["emit"],
        "\n[tasks.idl]\nrun = [\"emit\"]\noutputs = [\"target/idl.json\"]\n",
    );
    scratch.write("emit/subrosa.toml", "[package]\nname = \"emit\"\n");
    scratch.write(
        "emit/src/main.rs",
        &format!(
            r#"fn main() {{
    {pause}
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::create_dir_all(out.join("target")).unwrap();
    std::fs::write(out.join("target/idl.json"), "[41]").unwrap();
}}
"#,
            pause = gate.one_start()
        ),
    );
    let command = || scratch.command(&["build", "--workspace", "-j", "1", "--format", "json"]);
    let mut owner = reaped::Reaped(Some(command().stdout(std::process::Stdio::null()).spawn().unwrap()));
    gate.reached();
    let peer = Waiting::start(command(), "emit");
    let product = scratch.0.join("target/idl.json");
    assert!(!product.try_exists().unwrap());
    gate.open();
    let (output, records) = peer.end();
    assert_eq!(output.status.code(), Some(0), "{output:?}\n{}", records.join("\n"));
    // The host and target binaries precede the generator.
    assert_eq!(outcome(&action_ends(&records.join("\n")), "emit"), ["reused"; 3]);
    assert_eq!(super::exit_of(owner.0.take().unwrap(), "generator").code(), Some(0));
    assert_eq!(fs::read(product).unwrap(), b"[41]");
}

/// Canceling the first editor must preserve the compile that another editor needs.
/// A workspace link gives the first editor another path. Keying interest by that spelling loses the reader.
/// A restart can give the correct fix and hide a lost compile. Only the first compiler holds the gate after it closes.
/// Each draft has one job, so the open claim identifies the compile at the gate.
/// Only macOS runs procedural macros in drafts. Its own machine covers the blocked compiler.
#[cfg(target_os = "macos")]
#[test]
fn own_machine_canceling_the_first_editor_preserves_the_shared_compile() {
    let scratch = Scratch::new("editor-cancel");
    let mut gate = Gate::new(&scratch);
    // The macro inspects the ancestors of the gate. Keep them outside the saved workspace.
    let project = scratch.0.with_extension("project");
    super::store::copy_workspace(&scratch, &project, super::store::GATE_FILES);
    let link = scratch.0.with_extension("link");
    std::os::unix::fs::symlink(&project, &link).unwrap();
    let path = Path::new("util/src/lib.rs");
    let file = fs::canonicalize(project.join(path)).unwrap();
    let saved = fs::read(&file).unwrap();
    let input = scratch.0.with_extension("rs");
    fs::write(&input, "gate::pause!();\npub fn value() -> u32 { let mut n = 1; n }\n").unwrap();
    let output = |version| scratch.0.with_extension(format!("{version}.out"));
    let trace = |version| scratch.0.with_extension(format!("{version}.trace"));
    let start = |version, document: &Path| {
        let request = format!(r#"{{"path":"{}","version":{version}}}"#, document.display());
        let child = scratch
            .command(&[
                "-j",
                "1",
                "--trace",
                trace(version).to_str().unwrap(),
                "editor",
                "check",
                &request,
            ])
            .env("SUBROSA_COORDINATOR", "1")
            .current_dir(&project)
            .stdin(fs::File::open(&input).unwrap())
            .stdout(fs::File::create(output(version)).unwrap())
            .spawn()
            .unwrap();
        reaped::Reaped(Some(child))
    };
    let mut first = start(1, &link.join(path));
    gate.reached();
    let claim = held_claim(&scratch);
    let mut reader = start(2, path);
    let waiting = reader.0.as_mut().unwrap();
    let owners = [first.0.as_ref().unwrap().id(), waiting.id()].map(|pid| format!("R{pid}"));
    // Both workers must open the claim. Each worker has its own caller as its parent.
    super::await_until(
        || {
            let open = super::bounded(Command::new("/usr/sbin/lsof").args(["-nP", "-FpR"]).arg(&claim));
            assert!(matches!(open.status.code(), Some(0 | 1)), "{open:?}");
            assert!(open.stderr.is_empty(), "{}", String::from_utf8_lossy(&open.stderr));
            let records = String::from_utf8(open.stdout).unwrap();
            owners.iter().all(|owner| records.lines().any(|line| line == owner))
        },
        waiting,
        &output(2),
    );
    super::stop(first.0.take().unwrap());
    assert_eq!(fs::read(output(1)).unwrap(), b"");
    let original = gate.reached.as_ref().unwrap().try_lock();
    gate.open();

    let answer = |mut client: reaped::Reaped, version| {
        let status = super::exit_of(client.0.take().unwrap(), "editor check");
        let text = fs::read_to_string(output(version)).unwrap();
        assert_eq!(status.code(), Some(0), "{text}");
        let records: Vec<_> = text.lines().map(Json::parse).collect();
        let [warning, end] = records.as_slice() else {
            panic!("{text}")
        };
        for record in &records {
            assert_eq!(Path::new(record.get("path").text()), file);
            assert_eq!(record.get("version"), &Json::Number(version));
            assert_eq!(
                record.get("digest").text(),
                "b3:de0f3d42a276a978fa21c0b2773a9760b8070543d01575f40d2075a249982235"
            );
        }
        assert_eq!(warning.get("type").text(), "rustc");
        assert_eq!(warning.get("message").get("code").get("code").text(), "unused_mut");
        let [group] = warning.get("suggestions").items() else {
            panic!("{text}")
        };
        let [edit] = group.get("edits").items() else {
            panic!("{text}")
        };
        let span = edit.get("span");
        assert_eq!(Path::new(span.get("file").text()), file);
        assert_eq!(
            (span.get("start"), span.get("end")),
            (&Json::Number(44), &Json::Number(48))
        );
        assert_eq!(edit.get("replacement"), &Json::Text(String::new()));
        assert_eq!(end.get("type").text(), "editor-check");
        assert_eq!(end.get("passed"), &Json::Bool(true));
        assert_eq!(fs::read(&file).unwrap(), saved);
    };
    answer(reader, 2);
    answer(start(3, path), 3);
    let mut starts = std::collections::BTreeMap::new();
    let mut completions = std::collections::BTreeMap::new();
    for version in 1..=3 {
        let text = fs::read_to_string(trace(version)).unwrap();
        for line in text.lines().filter(|line| line.contains(r#""cat":"execution""#)) {
            assert_ne!(version, 3, "the fresh editor compiled a verified draft: {line}");
            let events = if line.contains(r#""name":"attempt""#) {
                &mut starts
            } else {
                assert!(line.contains(r#""name":"executed""#), "{line}");
                &mut completions
            };
            let (_, args) = line.split_once(r#""args":"#).unwrap();
            let args = Json::parse(args.trim_end_matches(',').strip_suffix('}').unwrap());
            let Json::Number(action) = args.get("action") else {
                panic!("{line}")
            };
            let invocation = args.get("invocation").text();
            assert!(!invocation.is_empty(), "{line}");
            let previous = events.insert(invocation.to_owned(), *action);
            assert!(
                previous.is_none(),
                "repeated execution event for action {action}: {line}"
            );
        }
    }
    // Both the library and its macro have a normal compile and a test compile.
    let mut actions: Vec<_> = starts.values().copied().collect();
    actions.sort_unstable();
    assert_eq!(actions, [0, 1, 2, 3], "{starts:?}");
    assert_eq!(completions, starts);
    assert!(
        matches!(original, Err(fs::TryLockError::WouldBlock)),
        "the original compiler left the gate: {original:?}"
    );
}

/// A gate in the first compile of `util`: the proc macro `gate::pause!()` waits until the test opens the gate, and
/// each later compile goes at once. Each compile opens `turn`, `first`, `waits`, and `mark` to read, because its write
/// rule keeps the store read-only to it. The first takes the lock of `turn`, then the lock of `waits`, and waits for a
/// shared lock of `first` while `mark` was empty before it took the lock. So the test marks `mark` once the first
/// compile holds `waits` ([`Gate::reached`]), and no compile sees that mark before it waits. The probe of the test
/// takes `waits` for a moment, which only delays the compile. A probe of `turn` would make the compile skip the gate. The mark survives a
/// killed compiler, and a later compile skips the gate while it holds. `close` clears the mark. Each compile uses
/// private synchronization and opens no socket, with one key. The macro examines the ancestor directories of the gate,
/// as linkers examine output ancestors, and names its paths as text, so its compile reads no path of its worktree.
pub(super) struct Gate {
    turn: PathBuf,
    first: PathBuf,
    waits: PathBuf,
    mark: PathBuf,
    /// The exclusive lock of `first` while the gate is closed.
    held: Option<fs::File>,
    /// `turn` as `reached` opened it, so a test that removes the files of the gate keeps it.
    reached: Option<fs::File>,
}

impl Gate {
    /// Adds the member `gate` to the fixture of `scratch`, which `util` calls, with its files in the store
    /// ([`Gate::closed`]). The gate is closed.
    pub(super) fn new(scratch: &Scratch) -> Self {
        let gate = Self::closed(scratch);
        let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
        scratch.write("subrosa.toml", &root.replace("\"util\"", "\"gate\", \"util\""));
        let manifest = "[package]\nname = \"gate\"\n\n[crates.gate]\nkind = \"proc-macro\"\n";
        scratch.write("gate/subrosa.toml", manifest);
        scratch.write("gate/src/lib.rs", &gate.pause(scratch));
        scratch.write(
            "util/subrosa.toml",
            "[package]\nname = \"util\"\n\n[deps]\ngate = true\n",
        );
        let util = fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap();
        scratch.write("util/src/lib.rs", &format!("gate::pause!();\n\n{util}"));
        gate
    }

    /// The files of a closed gate in `store/logs-v1/gate` of `scratch`, which no member calls yet. A trace leaves out each
    /// path of the store, so no compile keys a file of the gate. A sweep keeps the area `logs-v1` whole. It removes an
    /// entry of the store root that it does not know, also the evictor of a build that the gate must hold: with the
    /// gate in such an entry, that evictor could remove it before the compile opened it, and the compile never reached
    /// the gate.
    pub(super) fn closed(scratch: &Scratch) -> Self {
        // The gate is private to the test. Windows locks prevent content reads, including reads of empty files.
        let gates = scratch.0.join("store/logs-v1/gate");
        fs::create_dir_all(&gates).unwrap();
        let [turn, first, waits, mark] = ["turn", "first", "waits", "mark"].map(|name| gates.join(name));
        for file in [&turn, &first, &waits, &mark] {
            fs::write(file, "").unwrap();
        }
        let mut gate = Self {
            turn,
            first,
            waits,
            mark,
            held: None,
            reached: None,
        };
        gate.close();
        gate
    }

    /// Only the first process can reach the gate. A second start after the mark fails the fixture.
    fn one_start(&self) -> String {
        format!(
            r#"assert_eq!(std::fs::metadata({:?}).unwrap().len(), 0);
    let waits = std::fs::File::open({:?}).unwrap();
    waits.lock().unwrap();
    std::fs::File::open({:?}).unwrap().lock_shared().unwrap();"#,
            self.mark, self.waits, self.first
        )
    }

    /// The source of the proc macro `pause!()` of the gate in the fixture of `scratch`.
    pub(super) fn pause(&self, scratch: &Scratch) -> String {
        let pause = "extern crate proc_macro;\n\n#[proc_macro]\npub fn pause(_: proc_macro::TokenStream) -> proc_macro::TokenStream \
                     {\n    let open = |path| std::fs::File::open(path).unwrap();\n    \
                     let (turn, first, waits) = (open(TURN), open(FIRST), open(WAITS));\n    \
                     if std::fs::metadata(MARK).unwrap().len() == 0 && turn.try_lock().is_ok() {\n        \
                     waits.lock().unwrap();\n        first.lock_shared().unwrap();\n    }\n    \
                     let root = std::path::Path::new(ROOT);\n    \
                     for dir in root.join(\"store\").join(\"logs-v1\").join(\"gate\").ancestors() {\n        let _ = dir.is_dir();\n    }\n    \
                     proc_macro::TokenStream::new()\n}\n";
        pause
            .replace("TURN", &format!("{:?}", self.turn))
            .replace("FIRST", &format!("{:?}", self.first))
            .replace("WAITS", &format!("{:?}", self.waits))
            .replace("MARK", &format!("{:?}", self.mark))
            .replace("ROOT", &format!("{:?}", scratch.0))
    }

    /// Holds the next compile of `util` at the gate.
    pub(super) fn close(&mut self) {
        fs::write(&self.mark, "").unwrap();
        let held = fs::File::open(&self.first).unwrap();
        held.lock().unwrap();
        self.held = Some(held);
    }

    /// Lets the compile that waits go, and each later one.
    pub(super) fn open(&mut self) {
        self.held = None;
    }

    /// Waits until the first compile waits at the gate: it holds `waits` then. Then it marks the gate for each later one.
    pub(super) fn reached(&mut self) {
        let (turn, probe) = (
            fs::File::open(&self.turn).unwrap(),
            fs::File::open(&self.waits).unwrap(),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while probe.try_lock().is_ok() {
            assert!(
                std::time::Instant::now() < deadline,
                "the first compile does not reach the gate"
            );
            probe.unlock().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        fs::write(&self.mark, "1").unwrap();
        self.reached = Some(turn);
    }

    /// Waits until the compile at the closed gate is gone: only its end lets `turn` go. A guardian kills the processes
    /// of a dead operation some time after its death, and a compile that the gate let go before then writes on.
    pub(super) fn gone(&mut self) {
        let probe = self.reached.take().unwrap();
        while probe.try_lock().is_err() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        probe.unlock().unwrap();
    }
}
