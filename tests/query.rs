//! `sr query` end to end: the real binary against `tests/fixtures/query`, with a clean environment and state in a
//! scratch directory.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use crate::support::scratch;
#[cfg(unix)]
use crate::support::{origin, reaped, terminal, unwaited};

fn fixture() -> PathBuf {
    std::path::absolute(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/query")).unwrap()
}

/// Contract: the contexts view gives exact policy requests without dependency resolution or a compiler.
/// The fixture has registry and unreachable Git dependencies, and the environment has no toolchain.
/// Catches accidental resolution, target probing, wrong defaults, package leakage, and ignored scope restrictions.
/// Oracle: the literal default requests of fixture packages `a` and `b`.
#[test]
fn feature_contexts_are_read_only_requests() {
    let scratch = Scratch::new("feature-contexts");
    let record = |package| {
        format!(
            "{{\"type\":\"context\",\"package\":\"{package}\",\"policy\":\"default\",\"mode\":\"check\",\"target\":\"thumbv7em-none-eabi\",\"msrv\":null,\"isolated\":false,\"default-features\":true,\"all-features\":false,\"features\":[]}}\n"
        )
    };
    let query = [
        "query",
        "--view",
        "contexts",
        "--target",
        "thumbv7em-none-eabi",
        "--format",
        "json",
    ];
    assert_eq!(scratch.query(&query), record("a") + &record("b"));
    assert_eq!(scratch.query(&[&query[..], &["--package", "b"]].concat()), record("b"));
    let invalid = scratch.sr(&[&query[..], &["--crate", "a"]].concat(), &[]);
    assert_eq!(invalid.status.code(), Some(2));
    assert_eq!(invalid.stderr, b"");
    assert_eq!(
        String::from_utf8(invalid.stdout).unwrap(),
        concat!(
            r#"{"type":"diagnostic","severity":"error","code":"SR0004","message":"crate and field restrictions do not apply to feature contexts","source":null,"labels":[],"notes":[],"help":["remove `--crate` and `--field`"]}"#,
            "\n"
        )
    );
}

/// A scratch directory for state and config, removed on drop.
struct Scratch(scratch::Scratch);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = scratch::Scratch::new(name).unwrap();
        Self(dir)
    }

    /// Runs `sr` in the fixture with only `env` set.
    fn sr(&self, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let mut command = crate::support::sr(fixture());
        command.args(args);
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().unwrap()
    }

    /// `sr --set store=<scratch> <args>`, as UTF-8, with the fixture's
    /// absolute path written `<root>` and the view identity `<identity>`.
    fn query(&self, args: &[&str]) -> String {
        let store = format!("store={}", self.0.join("store").display());
        let output = self.sr(&[&["--set", &store][..], args].concat(), &[]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let root = fixture().display().to_string().replace('\\', "\\\\");
        let stdout = stdout.replace(&root, "<root>");
        match stdout.split_once("\"identity\":\"b3:") {
            Some((before, after)) => {
                let (digest, rest) = after.split_at(64);
                assert!(
                    digest
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                );
                format!("{before}\"identity\":\"<identity>{rest}")
            }
            None => stdout,
        }
    }
}

/// Contract: `sr query --format json` prints a `view` record, then one `package` record for each package
/// with each field, then each domain. The `view` record has schema 1, the identity of the view, the root, and what
/// the declared view leaves out. `--package`, `--field`, and `--crate` narrow what is printed. The human view lists
/// the crates, dependencies, and features of each package. A warm run prints the same view from the state file. With
/// `--explain`, a `run` record ends the view. Catches dropped or misnamed fields, package-scope leaks, and incorrect
/// target or source forms, including git references. Catches missing or incorrect crate-scope output, state-file
/// package decoding errors, and incomplete `run` records. Oracle: the fixture, read by hand.
#[test]
fn query_prints_the_declared_facts() {
    let scratch = Scratch::new("declared");
    let a = concat!(
        r#"{"type":"package","name":"a","dir":"crates/a","domain":"default","version":"0.1.0","publish":[],"#,
        r#""edition":"2024","rust-version":null,"license":null,"description":null,"repository":null,"homepage":null,"#,
        r#""documentation":null,"keywords":[],"categories":[],"readme":null,"license-file":null,"include":[],"exclude":[],"metadata":null,"#,
        r#""links":null,"default-run":null,"#,
        r#""crates":[{"name":"a","kind":"lib","path":"src/lib.rs","edition":"2024","discovered":true,"harness":false,"requires":[],"#,
        r#""test":true,"doctest":true,"doc":true,"set":null}],"#,
        r#""deps":[{"name":"b","class":"normal","crate":null,"target":{"member":"b"},"features":["fast"],"#,
        r#""default-features":true,"optional":false,"public":false,"when":null,"cfg":[]},"#,
        r#"{"name":"serde","class":"normal","crate":null,"#,
        r#""target":{"external":{"name":"serde","version":"^1","source":{"registry":"crates-io"}}},"#,
        r#""features":[],"default-features":true,"optional":false,"public":false,"when":null,"cfg":[]}],"#,
        r#""features":[{"name":"default","enables":["x"]},{"name":"x","enables":[]}],"feature-groups":[],"cfgs":[],"lints":[],"#,
        r#""workspace-lints":true,"feature-policy":null,"test-feature-policy":null,"target-feature-policy":{},"replaced":[]}"#,
    );
    let b_crates = concat!(
        r#"[{"name":"b","kind":"lib","path":"src/lib.rs","edition":"2024","discovered":true,"harness":false,"requires":[],"#,
        r#""test":true,"doctest":true,"doc":true,"set":null},"#,
        r#"{"name":"b","kind":"test","path":"tests/main.rs","edition":"2024","discovered":true,"harness":true,"requires":[],"#,
        r#""test":true,"doctest":false,"doc":false,"set":null}]"#,
    );
    let b = format!(
        concat!(
            r#"{{"type":"package","name":"b","dir":"crates/b","domain":"default","version":null,"publish":[],"#,
            r#""edition":"2024","rust-version":null,"license":null,"description":null,"repository":null,"homepage":null,"#,
            r#""documentation":null,"keywords":[],"categories":[],"readme":null,"license-file":null,"include":[],"exclude":[],"metadata":null,"#,
            r#""links":null,"default-run":null,"#,
            r#""crates":{},"deps":[{{"name":"log","class":"normal","crate":null,"#,
            r#""target":{{"external":{{"name":"log","version":null,"#,
            r#""source":{{"git":"https://example.com/log","tag":"v1"}}}}}},"features":[],"default-features":true,"#,
            r#""optional":false,"public":false,"when":null,"cfg":[]}}],"features":[{{"name":"fast","enables":[]}}],"#,
            r#""feature-groups":[],"cfgs":[{{"name":"loom","values":[]}}],"lints":[],"workspace-lints":true,"feature-policy":null,"test-feature-policy":null,"#,
            r#""target-feature-policy":{{}},"replaced":[]}}"#,
        ),
        b_crates
    );
    let view = concat!(
        r#"{"type":"view","schema":1,"view":"declared","identity":"<identity>","root":"<root>","#,
        r#""missing":["resolution","compiler-facts"]}"#,
    );
    let domain = r#"{"type":"domain","name":"default","requirements":[{"name":"serde","version":"^1","source":{"registry":"crates-io"}}]}"#;
    let full = format!("{view}\n{a}\n{b}\n{domain}\n");
    assert_eq!(scratch.query(&["query", "--format", "json"]), full, "cold");
    assert_eq!(scratch.query(&["query", "--format", "json"]), full, "warm");
    // A warm run loads the state, computes nothing again, and stats each of the nine inputs with no read. The keys of
    // `--set` have no stamp, so each run reads them again. JSON escapes the text of their root once more.
    let state = state_file(&scratch.0.join("store"))
        .display()
        .to_string()
        .replace('\\', "\\\\");
    let set = format!("Overrides({:?})", fixture())
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(&fixture().display().to_string(), "<root>");
    let run = format!(
        r#"{{"type":"run","state":"loaded {state}","recomputed":[],"reread":["{set}"],"statted":9,"read":0,"parsed":0}}"#
    );
    assert_eq!(
        scratch.query(&["query", "--format", "json", "--explain"]),
        format!("{full}{run}\n"),
        "explained"
    );
    assert_eq!(
        scratch.query(&["query", "--format", "json", "--package", "b", "--field", "crates"]),
        format!("{view}\n{{\"type\":\"package\",\"name\":\"b\",\"crates\":{b_crates}}}\n")
    );
    assert_eq!(
        scratch.query(&["query", "--crate", "b"]),
        "b lib b (src/lib.rs)\nb test b (tests/main.rs)\n"
    );
    let crates = concat!(
        r#"{"type":"crate","package":"b","name":"b","kind":"lib","path":"src/lib.rs","edition":"2024","#,
        r#""discovered":true,"harness":false,"requires":[],"test":true,"doctest":true,"doc":true,"set":null}"#,
        "\n",
        r#"{"type":"crate","package":"b","name":"b","kind":"test","path":"tests/main.rs","edition":"2024","#,
        r#""discovered":true,"harness":true,"requires":[],"test":true,"doctest":false,"doc":false,"set":null}"#,
    );
    assert_eq!(
        scratch.query(&["query", "--format", "json", "--crate", "b"]),
        format!("{view}\n{crates}\n")
    );
    assert_eq!(
        scratch.query(&["query"]),
        concat!(
            "a  crates/a  edition 2024\n",
            "  lib a  src/lib.rs\n",
            "  dep b -> member b\n",
            "  dep serde -> serde ^1 (registry crates-io)\n",
            "  feature default = [x]\n",
            "  feature x = []\n",
            "b  crates/b  edition 2024\n",
            "  lib b  src/lib.rs\n",
            "  test b  tests/main.rs\n",
            "  dep log -> log  (git https://example.com/log tag v1)\n",
            "  feature fast = []\n",
        )
    );
}

/// Contract: the value of a key comes from its default, then the machine config file, then its environment
/// variable, then `--set`. `sr query config --explain` names the origin. The default store is `subrosa` under the
/// user cache directory. Empty user-directory variables provide no directory, so no default store exists. The default
/// index is the sparse index of crates.io, and the default dist is static.rust-lang.org.
/// The default release directory is the current directory.
/// `net-driver` defaults to Linux io_uring, macOS kqueue, or Windows IOCP. Linux `net-driver = "epoll"` retains its
/// configured origin. A table `[registries.<name>]` holds the keys of a registry. The table `[toolchains]` holds a key
/// `toolchains.<name>` for each name of ASCII letters, digits, `-`, `_`, and `.`. On Unix a variable name is exact.
/// An unknown key in the config file is SR1016, which points at it, and the command fails. Catches incorrect
/// precedence, origins, defaults, or driver names. Catches host defaults overriding keys and ignored unknown keys.
/// Catches a `[toolchains]` table read as one unknown key, and a toolchain name that the surface refuses taken.
/// Catches case-insensitive Unix names and empty `HOME` creating working-directory stores. Oracle: overview §12.5,
/// the store, the network stack, and the driver suite. Gate Linux hosts use io_uring.
#[test]
fn query_config_shows_each_value_and_its_origin() {
    let scratch = Scratch::new("config");
    let home = scratch.0.join("home");
    let user = [
        ("HOME", home.as_path()),
        ("XDG_CONFIG_HOME", home.as_path()),
        ("XDG_CACHE_HOME", home.as_path()),
        ("APPDATA", home.as_path()),
        ("LOCALAPPDATA", home.as_path()),
    ];
    let config_dir = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/subrosa")
    } else {
        home.join("subrosa")
    };
    let file = config_dir.join("config.toml");
    let from_file = scratch.0.join("from-file");
    let from_env = scratch.0.join("from-env");
    let explain = |extra: &[&str], env: &[(&str, &Path)]| {
        let output = scratch.sr(
            &[&["query", "config", "--explain"][..], extra].concat(),
            &[&user[..], env].concat(),
        );
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let line = |value: &Path, origin: &str| {
        format!(
            "store = {:?}  # {origin}\ngenerated-paths = \"versioned\"  # default\nindex = \"https://index.crates.io/\"  # default\n\
             dist = \"https://static.rust-lang.org/dist\"  # default\n\
             releases = \"https://github.com/rebasedinc/subrosa/releases\"  # default\n",
            value.display().to_string()
        )
    };
    let cache = if cfg!(target_os = "macos") {
        home.join("Library/Caches/subrosa")
    } else {
        home.join("subrosa")
    };
    let host = match () {
        () if cfg!(target_os = "linux") => "io_uring",
        () if cfg!(windows) => "iocp",
        () => "kqueue",
    };
    let driver = format!("net-driver = \"{host}\"  # default\n");
    let line = |value: &Path, origin: &str| line(value, origin) + &driver;
    assert_eq!(explain(&[], &[]), line(&cache, "default"));
    let empty = user.map(|(name, _)| (name, Path::new("")));
    let unset = line(&cache, "default").split_once('\n').unwrap().1.to_owned();
    assert_eq!(explain(&[], &empty), unset);
    #[cfg(target_os = "linux")]
    assert_eq!(
        explain(&["--set", "net-driver=epoll"], &[]),
        line(&cache, "default").replace(&driver, "net-driver = \"epoll\"  # --set\n")
    );
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(&file, format!("store = {:?}\n", from_file.display().to_string())).unwrap();
    assert_eq!(explain(&[], &[]), line(&from_file, &format!("file {}", file.display())));
    assert_eq!(
        explain(&[], &[("SUBROSA_STORE", &from_env)]),
        line(&from_env, "env SUBROSA_STORE")
    );
    // Unix compares the names of variables with case: `sr_store` sets no key.
    #[cfg(unix)]
    assert_eq!(
        explain(&[], &[("sr_store", &from_env)]),
        line(&from_file, &format!("file {}", file.display()))
    );
    let set = format!("store={}", scratch.0.join("from-set").display());
    assert_eq!(
        explain(&["--set", &set], &[("SUBROSA_STORE", &from_env)]),
        line(&scratch.0.join("from-set"), "--set")
    );
    // A key of the root manifest follows the machine keys, with its value as TOML.
    assert_eq!(
        explain(&["--set", "lints.warnings = \"deny\""], &[]),
        line(&from_file, &format!("file {}", file.display())) + "lints.warnings = \"deny\"  # --set\n"
    );
    // A table of a registry holds its keys, as `registries.<name>.<key>`.
    fs::write(
        &file,
        "[registries.corp]\nmirror = \"https://m.example\"\nmirrors = \"x\"\n",
    )
    .unwrap();
    let output = scratch.sr(&["query", "config"], &user);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("error[SR1016]: unknown key `registries.corp.mirrors`\n"),
        "{stderr}"
    );
    fs::write(&file, "[registries.corp]\nmirror = \"https://m.example\"\n").unwrap();
    let mirror = format!(
        "registries.corp.mirror = \"https://m.example\"  # file {}\n",
        file.display()
    );
    assert_eq!(
        explain(&[], &[]),
        line(&cache, "default").replace(&driver, &(mirror + &driver))
    );
    // The table `[toolchains]` holds the key `toolchains.<name>` of each name that it names.
    fs::write(&file, "[toolchains]\n\"1.94\" = \"/opt/rust\"\n").unwrap();
    let toolchain = format!("toolchains.1.94 = \"/opt/rust\"  # file {}\n", file.display());
    assert_eq!(
        explain(&[], &[]),
        line(&cache, "default").replace(&driver, &(toolchain + &driver))
    );
    fs::write(&file, "[toolchains]\n\"a/b\" = \"/opt/rust\"\n").unwrap();
    let output = scratch.sr(&["query", "config"], &user);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("error[SR1016]: unknown key `toolchains.a/b`\n"),
        "{stderr}"
    );
    fs::write(&file, "stor = \"/tmp\"\n").unwrap();
    let output = scratch.sr(&["query", "config"], &user);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("error[SR1016]: unknown key `stor`\n"), "{stderr}");
    assert!(stderr.contains("did you mean `store`?"), "{stderr}");
}

/// The one state file of the fixture in `store`: `state/<workspace ID>/state-<build>`.
fn state_file(store: &Path) -> PathBuf {
    let id = subrosa::digest::B3::of(fixture().as_os_str().as_encoded_bytes()).hex();
    let files: Vec<PathBuf> = (fs::read_dir(store.join("state").join(id.digits(32))).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_none() && path.file_name().unwrap().to_str().unwrap().starts_with("state-"))
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    files[0].clone()
}

/// The path of the state file of the next query in `store`, with no file there.
fn unsaved_state(scratch: &Scratch, store: &Path) -> PathBuf {
    let output = scratch.sr(&["query", "--set", &format!("store={}", store.display())], &[]);
    assert_eq!(output.status.code(), Some(0));
    let path = state_file(store);
    fs::remove_file(&path).unwrap();
    path
}

/// Waits up to ten seconds for an observable query event.
#[cfg(unix)]
fn query_ready<T>(event: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {event}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Opens a FIFO once the child has opened its read end.
#[cfg(unix)]
fn fifo_writer(path: &Path) -> fs::File {
    use std::os::unix::fs::OpenOptionsExt;

    query_ready("the child to open the FIFO", || {
        match fs::File::options()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => Some(file),
            Err(error) if error.raw_os_error() == Some(libc::ENXIO) => None,
            Err(error) => panic!("cannot open {}: {error}", path.display()),
        }
    })
}

/// Contract: the first interrupt stops the query, and `sr` ends by `SIGINT` when its blocked job returns.
/// A second interrupt ends it by a signal at once, while the job still blocks. A FIFO as the state file blocks
/// the session job, and the test controls that job. Catches an exit that skips a running job, an exit that
/// never comes while a job blocks, and an exit code that hides the signal. Oracle: the end by the signal in
/// the terminal output rules.
#[cfg(unix)]
#[test]
fn interrupts_stop_the_query_and_a_second_one_exits_at_once() {
    use std::{os::unix::process::ExitStatusExt, process::Stdio};

    for second in [false, true] {
        let scratch = Scratch::new(if second { "interrupt-twice" } else { "interrupt-once" });
        let store = scratch.0.join("store");
        let trace = scratch.0.join("trace.json");
        let fifo = unsaved_state(&scratch, &store);
        assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let mut child = reaped::Reaped(Some(crate::spawn_interruptible(
            crate::support::sr(fixture())
                .arg("--trace")
                .arg(&trace)
                .args(["query", "--set", &format!("store={}", store.display())])
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )));
        let child = child.0.as_mut().unwrap();
        let pid = child.id().to_string();
        let interrupt = |signal: &str| assert!(Command::new("kill").args([signal, &pid]).status().unwrap().success());
        let writer = fifo_writer(&fifo);
        interrupt("-INT");
        assert_eq!(child.try_wait().unwrap(), None);
        if second {
            // Distinct signals stay pending separately if the child has not received the first one yet.
            interrupt("-TERM");
        } else {
            // The header and state share one stream. Release that reader and prevent another open of the FIFO.
            fs::remove_file(&fifo).unwrap();
            drop(writer);
        }
        let status = query_ready("the interrupted command to exit", || child.try_wait().unwrap());
        if second {
            assert!(
                matches!(status.signal(), Some(libc::SIGINT | libc::SIGTERM)),
                "{status}"
            );
        } else {
            assert_eq!(status.signal(), Some(libc::SIGINT));
            assert!(
                fs::read(&trace).unwrap().ends_with(b"\n]\n"),
                "one interrupt closes the trace"
            );
        }
    }
}

/// Contract: a stopped terminal blocks only the thread of the live line. The query
/// does its work and saves its state while the terminal reads nothing. When the terminal reads again, `sr` prints its
/// results and exits 0. A FIFO holds the query until its first frame. The test then stops the terminal
/// ([`stop_terminal`]), so the live line cannot erase that frame. Catches a live line drawn on the root thread.
/// Oracle: the state file that the save writes, the exit code, and the fixture's two packages, `a` and `b`.
#[cfg(unix)]
#[test]
fn a_stopped_terminal_blocks_only_the_live_line() {
    use std::{io::Read, os::fd::AsRawFd, process::Stdio, thread};

    let scratch = Scratch::new("stopped-terminal");
    let home = scratch.0.join("home");
    let config_dir = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/subrosa")
    } else {
        home.join("subrosa")
    };
    fs::create_dir_all(&config_dir).unwrap();
    let config = config_dir.join("config.toml");
    assert!(Command::new("mkfifo").arg(&config).status().unwrap().success());
    let store = scratch.0.join("store");
    let state = unsaved_state(&scratch, &store);
    let (mut controller, terminal) = terminal::open();
    let mut child = reaped::Reaped(Some(
        crate::support::sr(fixture())
            .args(["query", "--set", &format!("store={}", store.display())])
            .envs(["HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"].map(|name| (name, &home)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(terminal.try_clone().unwrap())
            .spawn()
            .unwrap(),
    ));
    let mut readable = libc::pollfd {
        fd: controller.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll borrows one initialized entry for at most ten seconds.
    #[expect(unsafe_code, reason = "a foreign call")]
    let ready = unsafe { libc::poll(&raw mut readable, 1, 10_000) };
    assert_eq!(
        ready, 1,
        "the query draws its first live frame while it waits for its config"
    );
    assert_eq!(readable.revents & libc::POLLIN, libc::POLLIN);
    let mut frame = [0; 1024];
    let read = controller.read(&mut frame).unwrap();
    assert!(String::from_utf8_lossy(&frame[..read]).contains("Querying"));
    stop_terminal(&terminal);
    let writer = fifo_writer(&config);
    query_ready("the query to save its state with the terminal stopped", || {
        state.exists().then_some(())
    });
    assert_eq!(child.0.as_mut().unwrap().try_wait().unwrap(), None);
    let reader = thread::spawn(move || {
        // Linux reports EIO when the last terminal descriptor closes. The captured text is unused.
        if let Err(error) = std::io::copy(&mut controller, &mut std::io::sink()) {
            assert_eq!(error.raw_os_error(), Some(libc::EIO));
        }
    });
    flow(&terminal, libc::TCOON);
    drop(terminal);
    query_ready("the query to exit after the terminal resumes", || {
        child.0.as_mut().unwrap().try_wait().unwrap()
    });
    let output = child.0.take().unwrap().wait_with_output().unwrap();
    drop(writer);
    reader.join().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let packages: Vec<_> = stdout
        .lines()
        .filter(|line| !line.starts_with(' '))
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    assert_eq!(packages, ["a", "b"]);
}

/// Stops the output of `terminal`, as Ctrl-S does, and fills its output queue, so that the next write blocks until
/// `TCOON`. Linux takes no write on a stopped terminal. macOS queues writes up to a bound, which the fill reaches. A
/// full queue alone does not stay full on Linux: the kernel moves bytes to the reader side later, and makes room.
#[cfg(unix)]
fn stop_terminal(terminal: &fs::File) {
    use std::io::Write;

    flow(terminal, libc::TCOOFF);
    let blocking = |on: bool| {
        use std::os::fd::AsRawFd;
        // SAFETY: fcntl reads and sets the flags of an open descriptor that `terminal` owns.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            let flags = libc::fcntl(terminal.as_raw_fd(), libc::F_GETFL);
            assert_ne!(flags, -1);
            let flags = if on {
                flags & !libc::O_NONBLOCK
            } else {
                flags | libc::O_NONBLOCK
            };
            assert_eq!(libc::fcntl(terminal.as_raw_fd(), libc::F_SETFL, flags), 0);
        }
    };
    blocking(false);
    let mut length = 64;
    for _ in 0..16_384 {
        match (&*terminal).write(&[b'.'; 64][..length]) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && length > 1 => length = 1,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                blocking(true);
                return;
            }
            Err(error) => panic!("{error}"),
        }
    }
    panic!("the terminal accepted 1 MiB without a reader");
}

/// Stops (`TCOOFF`) or starts (`TCOON`) the output of `terminal`.
#[cfg(unix)]
fn flow(terminal: &fs::File, action: libc::c_int) {
    use std::os::fd::AsRawFd;

    // SAFETY: tcflow acts on an open descriptor that `terminal` owns.
    #[expect(unsafe_code, reason = "a foreign call")]
    let flowed = unsafe { libc::tcflow(terminal.as_raw_fd(), action) };
    assert_eq!(flowed, 0, "{}", std::io::Error::last_os_error());
}

/// Contract: an empty `store` keeps no state. The query answers, `--explain` reports `state: off`, and no
/// state file appears. Catches an empty value read as a path, which names the working directory and writes a state
/// file into the project. Oracle: the fixture's entries before and after the query.
#[test]
fn an_empty_state_keeps_no_state() {
    let scratch = Scratch::new("no-state");
    let entries = || {
        let mut names: Vec<_> = fs::read_dir(fixture())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = entries();
    let output = scratch.sr(&["query", "--explain", "--set", "store="], &[]);
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8(output.stdout).unwrap().contains("\nstate: off\n"));
    assert_eq!(entries(), before);
}

/// Contract: subrosa builds use separate state files. Coexisting builds never discard each
/// other's state. A copy of the binary with another time is another build, so its first run finds no state. Catches
/// one state file for each workspace, which a build discards when another build saved it last. Catches a build that
/// reads the state of another build. Oracle: the `run` record of `--explain`.
#[test]
fn each_build_of_sr_keeps_its_own_state() {
    let scratch = Scratch::new("builds");
    let other = scratch.0.join(format!("sr{}", std::env::consts::EXE_SUFFIX));
    fs::copy(env!("CARGO_BIN_EXE_sr"), &other).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    (fs::File::options().write(true).open(&other).unwrap())
        .set_modified(later)
        .unwrap();
    let store = scratch.0.join("store");
    let set = format!("store={}", store.display());
    let run = |program: &Path| {
        let mut command = Command::new(program);
        command.args(["--set", &set, "query", "--format", "json", "--explain"]);
        let output = command
            .current_dir(fixture())
            .env_clear()
            .envs([scratch::admission().unwrap()])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .to_owned()
    };
    run(Path::new(env!("CARGO_BIN_EXE_sr")));
    let state = state_file(&store).display().to_string().replace('\\', "\\\\");
    let first = run(&other);
    assert!(first.starts_with(r#"{"type":"run","state":"fresh","#), "{first}");
    let loaded = format!(r#"{{"type":"run","state":"loaded {state}","recomputed":[],"#);
    let again = run(Path::new(env!("CARGO_BIN_EXE_sr")));
    assert!(again.starts_with(&loaded), "{again}");
}

/// Contract: a successful query ends with one summary line on stderr. A cold run
/// reads each of the fixture's nine inputs. A warm run checks all nine and reads none. JSON mode has no summary.
/// Catches counts that never reach the summary, and a summary on stderr in JSON mode.
/// Oracle: the fixture's three manifests and six directories, counted by hand.
#[test]
fn queries_end_with_one_summary_line() {
    let scratch = Scratch::new("summary");
    let store = format!("store={}", scratch.0.join("store").display());
    let stderr = |args: &[&str]| {
        let output = scratch.sr(&[&["query", "--set", &store][..], args].concat(), &[]);
        assert_eq!(output.status.code(), Some(0));
        String::from_utf8(output.stderr).unwrap()
    };
    // The duration varies between runs. The rest of the line is exact.
    let without_duration = |line: String| {
        let (start, rest) = line.split_once(" in ").unwrap();
        let (_, counts) = rest.split_once(" · ").unwrap();
        format!("{start} · {counts}")
    };
    assert_eq!(without_duration(stderr(&[])), "Finished query · 9 checked, 9 read\n");
    assert_eq!(without_duration(stderr(&[])), "Finished query · 9 checked, 0 read\n");
    assert_eq!(stderr(&["--format", "json"]), "");
}

/// Contract: a state save that fails keeps the answer and exit code 0. It warns with
/// SR0014 before the summary line, and names a temporary file that remains. A busy writer skips its save
/// without a warning. Catches a lost save that goes unreported, an unreported temporary file, and a warning
/// for a busy lock. Oracle: the state I/O rules and the warnings written below.
#[test]
fn a_failed_state_save_warns_and_keeps_the_answer() {
    let scratch = Scratch::new("unsaved");
    let store = scratch.0.join("store");
    let path = unsaved_state(&scratch, &store);
    let set = format!("store={}", store.display());
    // The text before the summary line.
    let warning = || {
        let output = scratch.sr(&["query", "--set", &set], &[]);
        assert_eq!(output.status.code(), Some(0));
        let stderr = String::from_utf8(output.stderr).unwrap();
        stderr.split_once("Finished query").unwrap().0.to_owned()
    };
    let lock = subrosa::sys::fs::lock_file(&path.with_extension("lock")).unwrap();
    assert_eq!(warning(), "");
    drop(lock);
    assert!(!path.exists());

    // A directory at the destination makes the replacement fail on each supported host.
    fs::create_dir_all(path.join("kept")).unwrap();
    let blocked = warning();
    let message = format!("warning[SR0014]: cannot save `{}`: ", path.display());
    assert!(
        blocked.starts_with(&message) && blocked.lines().count() == 1,
        "{blocked}"
    );
    fs::remove_dir_all(&path).unwrap();

    // A temporary file that no one can delete remains.
    #[cfg(any(target_os = "macos", windows))]
    {
        let temporary = path.with_extension("tmp");
        let (kept, error) = undeletable(&temporary, warning);
        let note = format!("the temporary file `{}` remains", temporary.display());
        assert_eq!(
            kept,
            format!("{message}{error}\n  = note: {note} until a later save succeeds\n")
        );
    }
    assert_eq!(warning(), "");
    assert!(path.is_file() && !path.with_extension("tmp").exists());
}

/// Runs `run` while no one can delete `temporary`. Returns what it returned, and the error of a denied deletion.
/// An ACL denies each user the deletion of entries in the directory of `temporary`.
#[cfg(target_os = "macos")]
fn undeletable(temporary: &Path, run: impl FnOnce() -> String) -> (String, &'static str) {
    let acl = |flag| {
        let status = Command::new("/bin/chmod")
            .args([flag, "everyone deny delete_child"])
            .arg(temporary.parent().unwrap())
            .status();
        assert!(status.unwrap().success());
    };
    acl("+a");
    let output = run();
    acl("-a");
    (output, "Permission denied (os error 13)")
}

/// Runs `run` while no one can delete `temporary`. Returns what it returned, and the error of a denied deletion.
/// `temporary` exists, open with no shared access, so no removal or rename can delete it. An ACL cannot do this:
/// a process with the backup and restore privileges, such as an administrator over SSH, ignores ACLs.
#[cfg(windows)]
fn undeletable(temporary: &Path, run: impl FnOnce() -> String) -> (String, &'static str) {
    use std::os::windows::fs::OpenOptionsExt;
    let held = fs::File::options()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(temporary)
        .unwrap();
    let output = run();
    drop(held);
    (
        output,
        "The process cannot access the file because it is being used by another process. (os error 32)",
    )
}

/// Contract (bounded output): a trace that cannot be written stops with SR0015 after the summary line.
/// The query keeps its answer and exit code 0. Catches trace errors failing commands and missing warnings when trace
/// files cannot open or records cannot be written. Oracle: the runtime contracts, and the errors of a directory and of
/// a file size limit (`EFBIG`).
#[test]
fn a_trace_that_cannot_be_written_warns_and_keeps_the_answer() {
    let scratch = Scratch::new("trace");
    let answer = scratch.sr(&["query"], &[]).stdout;
    let warning = |output: Output, trace: &Path, reason: &str| {
        assert_eq!((output.status.code(), output.stdout), (Some(0), answer.clone()));
        let stderr = String::from_utf8(output.stderr).unwrap();
        let (summary, warning) = stderr.split_once('\n').unwrap();
        assert!(summary.starts_with("Finished query in "), "{summary}");
        assert_eq!(
            warning,
            format!(
                "warning[SR0015]: cannot write the trace `{}`: {reason}\n",
                trace.display()
            )
        );
    };
    let dir = scratch.0.join("traces");
    fs::create_dir(&dir).unwrap();
    let output = scratch.sr(&["--trace", dir.to_str().unwrap(), "query"], &[]);
    let reason = if cfg!(windows) {
        "Access is denied. (os error 5)"
    } else {
        "Is a directory (os error 21)"
    };
    warning(output, &dir, reason);

    // A file size limit fails the write of the records. The shell ignores the limit signal, and so does `sr`.
    #[cfg(unix)]
    {
        let trace = scratch.0.join("trace.json");
        let output = Command::new("/bin/sh")
            .args([
                "-c",
                "trap '' XFSZ; ulimit -f 0; exec \"$0\" \"$@\"",
                env!("CARGO_BIN_EXE_sr"),
                "--trace",
            ])
            .args([trace.as_os_str(), "query".as_ref()])
            .current_dir(fixture())
            .env_clear()
            .envs([scratch::admission().unwrap()])
            .output()
            .unwrap();
        warning(output, &trace, "File too large (os error 27)");
    }
}

/// Contract (SR0016): invalid-UTF-8 variables matter only when read. Reading them fails with SR0016 naming the
/// variable. Catches environment enumeration panicking at invalid UTF-8 (exit 101), lossy conversion merging distinct
/// values, and config variables treated as unset. Oracle: the answer of the same query with no such variable, and the
/// SR0016 report as `src/cli/surface/codes.rs` gives it.
#[cfg(unix)]
#[test]
fn a_variable_that_is_not_utf8_fails_only_when_sr_reads_it() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let scratch = Scratch::new("bytes");
    let store = format!("store={}", scratch.0.join("store").display());
    let args = ["--set", &store, "query", "--format", "json"];
    let bytes = Path::new(OsStr::from_bytes(b"\xff"));
    let plain = scratch.sr(&args, &[]);
    let unread = scratch.sr(&args, &[("SUBROSA_UNREAD", bytes)]);
    assert_eq!(
        (unread.status.code(), unread.stdout),
        (Some(0), plain.stdout),
        "{}",
        String::from_utf8_lossy(&unread.stderr)
    );
    // The configuration reads `HOME` before the engine starts. Each action gets `PATH` as its bytes, so a build reads
    // no such value.
    let report = |name: &str| {
        format!(
            "error[SR0016]: the value of `{name}` is not valid UTF-8\n  = help: set `{name}` to UTF-8 text, or unset it\n\
             Run `sr explain SR0016` for the explanation.\n"
        )
    };
    let failed = |output: Output| {
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    assert_eq!(
        failed(scratch.sr(&args[..3], &[("HOME", bytes)])),
        (Some(1), report("HOME"))
    );
}

/// Fixture dist's 1.99.1 channel manifest (`tests/fixtures/toolchain`). Includes fixture `rustc` and `rust-std-a` for
/// every dist host and `x86_64-unknown-test`, the fixture compiler's host. Adds xz archives when `xz` holds.
#[cfg(unix)]
fn manifest(xz: bool) -> String {
    use std::fmt::Write as _;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/toolchain");
    let archive = |file: &str, key: &str| {
        let bytes = fs::read(fixtures.join(file)).unwrap();
        let hash = subrosa::digest::Sha256::of(&bytes).hex();
        let hash = hash.digits(64);
        format!("{key}url = \"https://static.rust-lang.org/dist/2026-10-15/{file}\"\n{key}hash = \"{hash}\"\n")
    };
    let hosts = [
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-musl",
        "x86_64-unknown-linux-musl",
        "x86_64-unknown-test",
    ];
    let mut text = "manifest-version = \"2\"\ndate = \"2026-10-15\"\n".to_owned();
    for (package, file) in [("rustc", "rustc"), ("rust-std", "rust-std-a")] {
        writeln!(text, "\n[pkg.{package}]\nversion = \"1.99.1 (58cf8f9c3 2026-10-15)\"").unwrap();
        text.push_str("git_commit_hash = \"58cf8f9c35b355199727627d07ae34a4e2846d67\"\n");
        for host in hosts {
            writeln!(text, "\n[pkg.{package}.target.{host}]\navailable = true").unwrap();
            text.push_str(&archive(&format!("{file}.tar.gz"), ""));
            if xz {
                text.push_str(&archive(&format!("{file}.tar.xz"), "xz_"));
            }
        }
    }
    // The source of the standard library is one component for each target.
    text.push_str("\n[pkg.rust-src]\nversion = \"1.99.1 (58cf8f9c3 2026-10-15)\"\n\n[pkg.rust-src.target.\"*\"]\n");
    text.push_str("available = true\n");
    text.push_str(&archive("rust-src.tar.gz", ""));
    if xz {
        text.push_str(&archive("rust-src.tar.xz", "xz_"));
    }
    text
}

/// Contract: subrosa installs the toolchain that `subrosa.lock` records, with no rustup. `sr lock` records it from the
/// channel manifest of a dist at a URL, which its `.sha256` file names. Without a stored toolchain, a query reads the
/// dated manifest, verifies its locked SHA-256, and installs the `rustc` and host `rust-std` archives of the dist.
/// Two processes that need them at once download each archive once. The record of the toolchain names its origin,
/// its name, and its identity, and no path of a view. An install from the gzip archives gives the identity of an
/// install from the xz archives. Offline, an install sends no request: the manifest or the archive that the store
/// lacks is SR7007, and a store that holds the toolchain answers. `sr fetch` installs the `rustc` and the standard
/// library of the host and of each declared target, and each standard library and component of `[toolchain] std` and
/// `components`, which change no lock. A declared component that the manifest lacks is SR2001. For a declared target
/// whose `rust-std` the manifest lacks, it installs `rust-src`, from which a build makes that library. A library of
/// `[toolchain] std` that the manifest lacks is SR2003, and a channel with no `rustfmt` is SR2005 for `sr fmt`.
/// `sr editor project` installs `rust-src`, the component of the target `*`, and lists each crate of its library
/// whose root it holds. A warm query computes no selection, components, or toolchain. The `rust-std` of its target
/// keys a unit of an installed toolchain, also for a target other than the host.
/// Catches rustup-dependent toolchains, offline requests, omitted components, a `rust-src` of the host in place of
/// `*`, mismatching manifest bytes, static.rust-lang.org archives in place of configured dist URLs, and per-process
/// archive downloads. Catches view paths in records, format-dependent identities, and an identity from the archive of
/// another component. Catches SR2001 for a lacked standard library, a `rustfmt` that the manifest does not give, and
/// state records of the toolchain that do not decode. Catches unit IDs that leave out the `rust-std` archive or take
/// the one of the host, and a unit of the machine keyed by its installed `rustc`. Catches an MSRV toolchain that
/// `--locked` takes, that the lock does not record, or that a replay reads again, and a refusal that does not say how
/// to record it. Oracle: the log of each origin, the fields of the fixture `rustc -vV`, the identity of the other
/// format, and the identity rule of an installed toolchain over the SHA-256 of `rustc.tar.gz`, which keys the library.
/// An offline Cargo version query prints the fixture version with the flag on either side of `cargo`.
/// This catches a leading flag that returns command help instead.
#[cfg(unix)]
#[test]
fn sr_installs_the_toolchain_that_its_lock_records() {
    use std::{
        sync::{Arc, Mutex, mpsc},
        time::Duration,
    };

    let scratch = Scratch::new("install");
    let hold = Arc::new(Mutex::new(None::<mpsc::Sender<mpsc::Sender<()>>>));
    let dist = |manifest: String| {
        let digest = subrosa::digest::Sha256::of(manifest.as_bytes()).hex();
        let digest = format!("{}  channel-rust-1.99.1.toml\n", digest.digits(64));
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/toolchain");
        let hold = Arc::clone(&hold);
        origin::origin(move |asked| match asked.path.rsplit_once('/') {
            Some((_, "channel-rust-1.99.1.toml")) => (200, Vec::new(), manifest.clone().into_bytes()),
            Some((_, "channel-rust-1.99.1.toml.sha256")) => (200, Vec::new(), digest.clone().into_bytes()),
            Some(("/dist/2026-10-15", file)) => match fs::read(fixtures.join(file)) {
                Ok(bytes) => {
                    let begun = hold.lock().unwrap().take();
                    if let Some(begun) = begun {
                        let (release, held) = mpsc::channel();
                        begun.send(release).unwrap();
                        held.recv_timeout(Duration::from_secs(10)).unwrap();
                    }
                    (200, Vec::new(), bytes)
                }
                Err(_) => (404, Vec::new(), Vec::new()),
            },
            _ => (404, Vec::new(), Vec::new()),
        })
    };
    let sr = |project: &str, store: &str, url: &str, args: &[&str]| {
        let dir = scratch.0.join(project);
        // Once for each project: a write while a process of an earlier command reads the manifest would cut it.
        if !dir.join("subrosa.toml").is_file() {
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("subrosa.toml"),
                "[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"1.99.1\"\n",
            )
            .unwrap();
        }
        let store = format!("store={}", scratch.0.join(store).display());
        let mut command = crate::support::sr(dir);
        let dist = format!("dist={url}/dist");
        command.args(["--set", &store, "--set", &dist]).args(args);
        command
    };
    // A query in JSON mode writes its diagnostics to stdout.
    let text = |output: &Output| {
        let stdout = String::from_utf8(output.stdout.clone()).unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{stderr}{stdout}");
        stdout
    };
    let (url, log) = dist(manifest(true));
    text(&sr("xz", "locked", &url, &["lock"]).output().unwrap());
    // A compile runs the `rustc` of the view, which exits 1 for each compile, so the build fails with SR5003.
    fs::create_dir_all(scratch.0.join("built/src")).unwrap();
    fs::write(scratch.0.join("built/src/lib.rs"), "").unwrap();
    text(&sr("built", "built", &url, &["lock"]).output().unwrap());
    let built = sr("built", "built", &url, &["build"]).output().unwrap();
    let stderr = unwaited(&String::from_utf8_lossy(&built.stderr));
    let (progress, error) = stderr.split_once("error[SR5003]").expect(&stderr);
    // The fixture compiler selects x86_64-unknown-test. Its standard library joins the host compiler and library.
    assert_eq!(
        progress.lines().last(),
        Some("Installing Rust toolchain · 3/3 components installed")
    );
    assert_eq!(
        (built.status.code(), error),
        (
            Some(1),
            ": build failed · 1 crate had errors (c)\n  = note: `c` failed with no error diagnostic: \
             it exited with code 1\nRun `sr explain SR5003` for the explanation.\n"
        )
    );
    // The project file of an editor holds `rust-src`, which subrosa installs on demand: the crates of its
    // library whose roots it holds.
    let project = text(&sr("built", "built", &url, &["editor", "project"]).output().unwrap());
    let field = |rest: &str| rest.split('"').next().unwrap_or_default().to_owned();
    let source = field(project.split(r#""sysroot_src":""#).nth(1).unwrap_or_default());
    let names: Vec<String> = (project.split(r#""display_name":""#).skip(1)).map(field).collect();
    assert_eq!(
        (Path::new(&source).join("core/src/lib.rs").is_file(), &names[..]),
        (true, &["core".to_owned(), "std".to_owned(), "c".to_owned()][..]),
        "{project}"
    );
    // An option of `sr` before `cargo` must reach the Cargo interface, in its queries and in its builds. A help page
    // here conceals the toolchain version, and another store holds no toolchain.
    let store = format!("store={}", scratch.0.join("built").display());
    for args in [["--offline", "cargo", "version"], ["cargo", "version", "--offline"]] {
        let version = crate::support::sr(scratch.0.join("built"))
            .args(["--set", &store])
            .args(args)
            .env("SUBROSA_DIST", format!("{url}/dist"))
            .output()
            .unwrap();
        assert_eq!(text(&version), "cargo 1.99.1\n");
    }
    // Offline, an install sends no request: a store with no manifest names it, and one with no archive names that.
    let offline = |project: &str, store: &str| {
        origin::taken(&log);
        let output = sr(project, store, &url, &["query", "toolchain", "--offline"])
            .output()
            .unwrap();
        assert_eq!(origin::taken(&log), Vec::<String>::new());
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let manifest_url = format!("{url}/dist/2026-10-15/channel-rust-1.99.1.toml");
    let (_, missing) = offline("xz", "offline");
    let first =
        format!("error[SR7007]: cannot fetch `{manifest_url}`: subrosa runs offline, and the store does not hold it\n");
    assert!(missing.starts_with(&first), "{missing}");
    let (_, missing) = offline("xz", "locked");
    let first = format!("error[SR7007]: cannot fetch `{url}/dist/2026-10-15/r");
    assert!(missing.starts_with(&first), "{missing}");
    // `sr fetch` installs the `rustc` and the standard library of the host and of each declared target, so an offline
    // run after it answers. A lock domain can declare the target.
    fs::create_dir_all(scratch.0.join("domain/guest/src")).unwrap();
    fs::write(
        scratch.0.join("domain/guest/subrosa.toml"),
        "[package]\nname = \"guest\"\n",
    )
    .unwrap();
    fs::write(scratch.0.join("domain/guest/src/lib.rs"), "").unwrap();
    fs::create_dir_all(scratch.0.join("fetch")).unwrap();
    let domain = "\n[workspace]\nmembers = [\"guest\"]\n\n[domains.guest]\nmembers = [\"guest\"]\n\
                  target = \"aarch64-unknown-linux-musl\"\n";
    for (project, store, declared, locks) in [
        (
            "fetch",
            "fetched",
            "targets = [\"aarch64-unknown-linux-musl\"]\n",
            "1 lock",
        ),
        ("domain", "domain-fetched", domain, "2 locks"),
    ] {
        let manifest = format!("[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"1.99.1\"\n{declared}");
        fs::write(scratch.0.join(project).join("subrosa.toml"), manifest).unwrap();
        let fetched = sr(project, store, &url, &["fetch"]).output().unwrap();
        let stderr = String::from_utf8_lossy(&fetched.stderr);
        assert_eq!(fetched.status.code(), Some(0), "{stderr}");
        assert!(
            stderr.contains(&format!(" · {locks}, 0 sources, 3 toolchain components\n")),
            "{stderr}"
        );
        // The store records each installed component: `rustc`, and the `rust-std` of the host and of musl.
        let records = (fs::read_dir(scratch.0.join(store).join("toolchains-v1/components")).unwrap())
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.ends_with(".lock"))
            .count();
        assert_eq!(records, 3);
        let (code, stderr) = offline(project, store);
        assert_eq!(code, Some(0), "{stderr}");
    }
    // `[toolchain] std` and `components` add the standard library of musl and `rust-src` to each view, and `sr fetch`
    // installs them. They change no resolution: the lock equals the lock of a project that declares neither.
    fs::create_dir_all(scratch.0.join("declared")).unwrap();
    fs::write(
        scratch.0.join("declared/subrosa.toml"),
        "[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"1.99.1\"\nstd = [\"aarch64-unknown-linux-musl\"]\n\
         components = [\"rust-src\"]\n",
    )
    .unwrap();
    let fetched = sr("declared", "declared", &url, &["fetch"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&fetched.stderr);
    let lock = |project: &str| fs::read_to_string(scratch.0.join(project).join("subrosa.lock")).unwrap();
    assert_eq!(
        (
            fetched.status.code(),
            stderr.contains(" · 1 lock, 0 sources, 4 toolchain components\n"),
            lock("declared")
        ),
        (Some(0), true, lock("xz")),
        "{stderr}"
    );
    // A declared component that the channel manifest lacks is SR2001.
    fs::create_dir_all(scratch.0.join("unknown")).unwrap();
    fs::write(
        scratch.0.join("unknown/subrosa.toml"),
        "[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"1.99.1\"\ncomponents = [\"llvm-tools\"]\n",
    )
    .unwrap();
    let unknown = sr("unknown", "declared", &url, &["fetch"]).output().unwrap();
    let lacks = "error[SR2001]: the toolchain `1.99.1` has no `llvm-tools` for `x86_64-unknown-test`\n";
    assert_eq!(
        (
            unknown.status.code(),
            String::from_utf8_lossy(&unknown.stderr).starts_with(lacks)
        ),
        (Some(1), true),
        "{}",
        String::from_utf8_lossy(&unknown.stderr)
    );
    // A build makes the library of a declared target that the channel manifest lacks. The program of a build script
    // gets none, so its library is SR2003.
    let lacking = |key: &str| {
        let project = format!("lacking-{key}");
        fs::create_dir_all(scratch.0.join(&project)).unwrap();
        fs::write(
            scratch.0.join(&project).join("subrosa.toml"),
            format!(
                "[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"1.99.1\"\n{key} = [\"wasm32-unknown-unknown\"]\n"
            ),
        )
        .unwrap();
        let fetched = sr(&project, "fetched", &url, &["fetch"]).output().unwrap();
        (
            fetched.status.code(),
            String::from_utf8_lossy(&fetched.stderr).into_owned(),
        )
    };
    let (code, stderr) = lacking("targets");
    let sources = (fs::read_dir(scratch.0.join("fetched/toolchains-v1/components")).unwrap())
        .any(|entry| entry.unwrap().file_name().to_string_lossy().starts_with("rust-src-"));
    assert_eq!((code, sources), (Some(0), true), "{stderr}");
    let (code, stderr) = lacking("std");
    let lacks = "error[SR2003]: the toolchain `1.99.1` has no standard library for `wasm32-unknown-unknown`\n";
    assert_eq!((code, stderr.starts_with(lacks)), (Some(1), true), "{stderr}");
    // The downloads of these stores are no downloads of the store below.
    origin::taken(&log);
    // A channel with no `rustfmt` is SR2005 for `sr fmt` where `[format] engine` selects rustfmt.
    {
        let path = scratch.0.join("fetch/subrosa.toml");
        let root = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("{root}\n[format]\nengine = \"rustfmt\"\n")).unwrap();
    }
    let unformatted = sr("fetch", "fetched", &url, &["fmt", "--check"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&unformatted.stderr);
    let lacks = "error[SR2005]: the toolchain `1.99.1` has no `rustfmt`\n  = help: install its `rustfmt` component\n\
                 Run `sr explain SR2005` for the explanation.\n";
    assert_eq!((unformatted.status.code(), &*stderr), (Some(1), lacks));
    // A channel with no standard library for the host is SR2003 too, not a lacked `rustc`.
    let channel = manifest(true);
    let (rustc, std) = channel.split_at(channel.find("\n[pkg.rust-std]").unwrap());
    let (unstd, _) = dist(format!(
        "{rustc}{}",
        std.replace("available = true", "available = false")
    ));
    let lacked = sr("unstd", "unstd", &unstd, &["fetch"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&lacked.stderr);
    let lacks = "error[SR2003]: the toolchain `1.99.1` has no standard library for `";
    assert_eq!(
        (lacked.status.code(), stderr.starts_with(lacks)),
        (Some(1), true),
        "{stderr}"
    );
    let query = ["query", "toolchain", "--format", "json"];
    let spawn = |trace: Option<&Path>| {
        let mut command = sr("xz", "store", &url, &query);
        if let Some(trace) = trace {
            command.arg("--trace").arg(trace);
        }
        let piped = || std::process::Stdio::piped();
        reaped::Reaped(Some(command.stdout(piped()).stderr(piped()).spawn().unwrap()))
    };
    let (begun, requested) = mpsc::channel();
    *hold.lock().unwrap() = Some(begun);
    let first = spawn(None);
    let release = requested.recv_timeout(Duration::from_secs(10)).unwrap();
    let trace = scratch.0.join("second.json");
    let second = spawn(Some(&trace));
    query_ready("the second process to begin its query", || trace.exists().then_some(()));
    release.send(()).unwrap();
    let records = [first, second].map(|mut child| {
        query_ready("the toolchain query to finish", || {
            child.0.as_mut().unwrap().try_wait().unwrap()
        });
        text(&child.0.take().unwrap().wait_with_output().unwrap())
    });
    assert_eq!(records[0], records[1]);
    let archives: Vec<String> = (origin::taken(&log).into_iter())
        .filter(|line| !line.contains("channel-rust"))
        .collect();
    assert_eq!(
        archives,
        [
            "/dist/2026-10-15/rust-std-a.tar.xz 200",
            "/dist/2026-10-15/rustc.tar.xz 200"
        ]
    );
    let (identity, rest) = (records[0].split_once(r#","identity":""#).unwrap().1)
        .split_once('"')
        .unwrap();
    let head = r#"{"type":"toolchain","origin":"installed","name":"1.99.1","rustc":null,"sysroot":null,"identity":""#;
    assert!(records[0].starts_with(head), "{}", records[0]);
    let fields = r#","release":"1.99.1","commit-hash":"58cf8f9c35b355199727627d07ae34a4e2846d67","commit-date":"2026-10-15","llvm":"21.1.1","host":"x86_64-unknown-test","binary":null,"manifest":null,"#;
    assert!(rest.starts_with(fields), "{rest}");
    // The identity of an installed toolchain: the host and the commit that `rustc -vV` gives, and the `hash` of
    // `rustc`.
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/toolchain");
    let hash = subrosa::digest::Sha256::of(&fs::read(fixtures.join("rustc.tar.gz")).unwrap());
    let mut expected = subrosa::digest::Encoder::new(subrosa::digest::Domain::Toolchain);
    expected.str("x86_64-unknown-test");
    expected.str("58cf8f9c35b355199727627d07ae34a4e2846d67");
    expected.bytes(hash.as_bytes());
    assert_eq!(identity, expected.finish().to_string());
    let (code, stderr) = offline("xz", "store");
    assert_eq!(code, Some(0), "{stderr}");
    // A warm query reads the selection, the components, and the toolchain from the state file.
    let trace = scratch.0.join("warm.json");
    let traced = ["--trace", trace.to_str().unwrap(), "query", "toolchain", "--offline"];
    text(&sr("xz", "store", &url, &traced).output().unwrap());
    let spans = fs::read_to_string(&trace).unwrap();
    let computed: Vec<&str> = (["Selected", "Install", "Toolchain"].into_iter())
        .filter(|name| spans.contains(&format!(r#""name":"{name}","cat":"query""#)))
        .collect();
    assert_eq!(computed, Vec::<&str>::new());
    let mirror = url;
    let (url, log) = dist(manifest(false));
    text(&sr("gzip", "gzip", &url, &["lock"]).output().unwrap());
    let record = text(&sr("gzip", "gzip", &url, &query).output().unwrap());
    assert!(record.contains(&format!(r#","identity":"{identity}","#)), "{record}");
    let archives: Vec<String> = (origin::taken(&log).into_iter())
        .filter(|line| !line.contains("channel-rust"))
        .collect();
    assert_eq!(
        archives,
        [
            "/dist/2026-10-15/rust-std-a.tar.gz 200",
            "/dist/2026-10-15/rustc.tar.gz 200"
        ]
    );
    // A mirror that serves other bytes for the manifest of the record installs nothing, because the lock pins them.
    let refused = sr("gzip", "mirror", &mirror, &query[..2]).output().unwrap();
    let [served, pinned] = [true, false].map(|xz| subrosa::digest::Sha256::of(manifest(xz).as_bytes()));
    let message = format!(
        "error[SR2004]: the channel manifest `2026-10-15/channel-rust-1.99.1.toml` of the dist has the SHA-256 \
         {served}, and `subrosa.lock` records {pinned}\n"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(
        (refused.status.code(), stderr.starts_with(&message)),
        (Some(1), true),
        "{stderr}"
    );
    // A dist whose `rust-std` of the host is another archive gives each unit another ID.
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/toolchain");
    let sha = |file: &str| subrosa::digest::Sha256::of(&fs::read(fixtures.join(file)).unwrap()).hex();
    let [a, b] = ["rust-std-a.tar.gz", "rust-std-b.tar.gz"].map(sha);
    let other = (manifest(false).replace("rust-std-a.tar.gz", "rust-std-b.tar.gz")).replace(a.digits(64), b.digits(64));
    let (other, _) = dist(other);
    let unit = |project: &str, url: &str, target: &[&str]| {
        fs::create_dir_all(scratch.0.join(project).join("src")).unwrap();
        fs::write(scratch.0.join(project).join("src/lib.rs"), "").unwrap();
        text(&sr(project, project, url, &["lock"]).output().unwrap());
        let plan = [&["build", "--plan", "--format", "json"], target].concat();
        let plan = text(&sr(project, project, url, &plan).output().unwrap());
        let (_, id) = plan.split_once(r#""id":""#).unwrap();
        id.split_once('"').unwrap().0.to_owned()
    };
    // The `rust-std` of the machine is an installed component, so it keys a unit for that target.
    let arch = std::env::consts::ARCH;
    let hosts = if cfg!(target_os = "macos") {
        vec![format!("{arch}-apple-darwin")]
    } else {
        ["gnu", "musl"]
            .map(|env| format!("{arch}-unknown-linux-{env}"))
            .to_vec()
    };
    for host in &hosts {
        let target = ["--target", host.as_str()];
        assert_ne!(unit("std-a", &url, &target), unit("std-b", &other, &target), "{host}");
    }
    // A unit for another target takes the `rust-std` of that target, not the one of the host, which both dists share.
    let musl = "aarch64-unknown-linux-musl";
    let section = |file: &str, hash: &str| {
        format!(
            "[pkg.rust-std.target.{musl}]\navailable = true\n\
             url = \"https://static.rust-lang.org/dist/2026-10-15/{file}\"\nhash = \"{hash}\"\n"
        )
    };
    let held = section("rust-std-a.tar.gz", a.digits(64));
    assert!(manifest(false).contains(&held));
    let (cross, _) = dist(manifest(false).replace(&held, &section("rust-std-b.tar.gz", b.digits(64))));
    let target = ["--target", musl];
    assert_ne!(unit("musl-a", &url, &target), unit("musl-b", &cross, &target));
    // A Windows cross-link needs the import libraries even when the standard library is already in the store.
    let windows = "x86_64-pc-windows-gnu";
    let std = held.replace(musl, windows);
    let runtime = section("rust-std-b.tar.gz", b.digits(64))
        .replace(musl, windows)
        .replace("rust-std.target", "rust-mingw.target");
    let (win, requests) = dist(format!("{}\n{std}\n{runtime}", manifest(false)));
    fs::create_dir_all(scratch.0.join("win")).unwrap();
    fs::write(
        scratch.0.join("win/subrosa.toml"),
        format!("[package]\nname = \"c\"\n[toolchain]\nchannel = \"1.99.1\"\ntargets = [\"{windows}\"]\n"),
    )
    .unwrap();
    text(&sr("win", "win-store", &win, &["fetch"]).output().unwrap());
    assert!(
        origin::taken(&requests)
            .iter()
            .any(|r| r == "/dist/2026-10-15/rust-std-b.tar.gz 200")
    );
    // `sr check --msrv` records the toolchain of a `rust-version` from the channel manifest of the dist, and installs
    // it through the same owners. `--locked` refuses that change. A lock that holds it reads no manifest.
    fs::create_dir_all(scratch.0.join("minimum")).unwrap();
    fs::write(
        scratch.0.join("minimum/subrosa.toml"),
        "[package]\nname = \"c\"\nrust-version = \"1.99.1\"\n\n[toolchain]\nchannel = \"1.99.1\"\n",
    )
    .unwrap();
    text(&sr("minimum", "minimum", &url, &["lock"]).output().unwrap());
    let plan = ["check", "--msrv", "--plan"];
    let locked = [&plan[..], &["--locked"]].concat();
    let refused = sr("minimum", "minimum", &url, &locked).output().unwrap();
    let stderr = String::from_utf8_lossy(&refused.stderr);
    // `sr lock` reads no dist for it, so the error says how to add it.
    let note = "  = note: changed: the toolchain of `rust-version` 1.99.1\n";
    let help = "  = help: run `sr check --msrv` once without `--locked`, then commit `subrosa.lock`\n";
    assert_eq!(
        (refused.status.code(), stderr.contains(note), stderr.contains(help)),
        (Some(1), true, true),
        "{stderr}"
    );
    let acquired = sr("minimum", "minimum", &url, &plan).output().unwrap();
    let stderr = String::from_utf8_lossy(&acquired.stderr);
    assert_eq!(
        (
            text(&acquired),
            stderr
                .lines()
                .filter(|line| line.contains("toolchain msrv"))
                .collect::<Vec<_>>()
        ),
        (
            "c: default (msrv 1.99.1)\n".to_owned(),
            vec!["Locked subrosa.lock: added toolchain msrv 1.99.1"]
        ),
        "{stderr}"
    );
    let record = format!(
        "\n[msrv.\"1.99.1\"]\nchannel = \"1.99.1\"\nrelease = \"1.99.1\"\ndate = \"2026-10-15\"\n\
         commit = \"58cf8f9c35b355199727627d07ae34a4e2846d67\"\nmanifest = \"{pinned}\"\n"
    );
    let lock = fs::read_to_string(scratch.0.join("minimum/subrosa.lock")).unwrap();
    assert!(lock.contains(&record), "{lock}");
    origin::taken(&log);
    text(&sr("minimum", "minimum", &url, &locked).output().unwrap());
    let manifests: Vec<String> = (origin::taken(&log).into_iter())
        .filter(|line| line.contains("channel-rust"))
        .collect();
    assert_eq!(manifests, Vec::<String>::new());
}

/// Contract (first-use spec, "The toolchain on the machine"): when rustup installed the release that `subrosa.lock`
/// records, subrosa uses that sysroot, installs no toolchain, and sends no request. The sysroot serves only when its
/// `rustc -vV` names the release, the commit, and the host of the record, and when it holds the distribution manifest of
/// rustup. It also serves a root `[toolchain] std` target and a requested target whose standard library it lacks. A
/// sysroot of the minimal profile of rustup, with no `rustfmt` and no `clippy`, serves with no download, also where the
/// manifest of rustup offers both. `sr fmt` then stops with SR2005, and its help gives the command of rustup that adds
/// `rustfmt`. Otherwise subrosa installs the toolchain. subrosa writes nothing below `RUSTUP_HOME`. `sr lock` keeps the
/// record of the dist, and `sr update` moves it to a newer release. Catches a match by the directory name, a discovery
/// cached by the path of the sysroot, a second toolchain for one standard library, a download for a tool that the build
/// does not run, a missing tool with no code or no command, an unreadable list of components that fails the command, and
/// a write into rustup. Also catches a discovery that joins `has_local`, so `sr update` keeps the release that rustup
/// holds. Oracle: the paths of the fixture home, the fields of the fixture `rustc -vV`, the fixture manifests of rustup
/// and their tables of `rustfmt` and `clippy`, the command of rustup, the SHA-256 of the fixture manifest of the dist,
/// the newer release that the test writes into the dist, and the log of the dist.
#[cfg(unix)]
#[test]
fn sr_uses_the_sysroot_that_rustup_installed_for_the_locked_release() {
    use std::os::unix::fs::PermissionsExt as _;
    let scratch = Scratch::new("rustup");
    let host = &*crate::support::host();
    let manifest = manifest(false);
    let digest = subrosa::digest::Sha256::of(manifest.as_bytes()).hex();
    let digest = digest.digits(64).to_owned();
    let listing = format!("{digest}  channel-rust-1.99.1.toml\n");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/toolchain");
    // The dist also serves `stable`, which a later step moves to a newer release.
    let newer = (manifest.replace("1.99.1 (58cf8f9c3", "1.100.0 (012345678")).replace(
        "58cf8f9c35b355199727627d07ae34a4e2846d67",
        "0123456789abcdef0123456789abcdef01234567",
    );
    let stable = std::sync::Arc::new(std::sync::Mutex::new(manifest.clone()));
    let served = std::sync::Arc::clone(&stable);
    let (url, log) = origin::origin(move |asked| {
        let stable = served.lock().unwrap().clone();
        let listed = format!(
            "{}  channel-rust-stable.toml\n",
            subrosa::digest::Sha256::of(stable.as_bytes()).hex().digits(64)
        );
        match asked.path.rsplit_once('/') {
            Some((_, "channel-rust-1.99.1.toml")) => (200, Vec::new(), manifest.clone().into_bytes()),
            Some((_, "channel-rust-1.99.1.toml.sha256")) => (200, Vec::new(), listing.clone().into_bytes()),
            Some((_, "channel-rust-stable.toml")) => (200, Vec::new(), stable.into_bytes()),
            Some((_, "channel-rust-stable.toml.sha256")) => (200, Vec::new(), listed.into_bytes()),
            Some(("/dist/2026-10-15", file)) => match fs::read(fixtures.join(file)) {
                Ok(bytes) => (200, Vec::new(), bytes),
                Err(_) => (404, Vec::new(), Vec::new()),
            },
            _ => (404, Vec::new(), Vec::new()),
        }
    });
    // A sysroot that rustup installed: `rustc`, its manifest, and its list of components. Its `rustc` writes each of its
    // command lines to `ran`, outside the home.
    let ran = scratch.0.join("ran");
    let home = scratch.0.join("rustup");
    let sysroot = home.join("toolchains").join(format!("1.99.1-{host}"));
    let rustlib = sysroot.join("lib/rustlib");
    fs::create_dir_all(&rustlib).unwrap();
    fs::create_dir_all(sysroot.join("bin")).unwrap();
    let rustc = |commit: &str| {
        let path = sysroot.join("bin/rustc");
        let verbose = format!(
            "rustc 1.99.1 (58cf8f9c3 2026-10-15)\nbinary: rustc\ncommit-hash: {commit}\ncommit-date: 2026-10-15\nhost: \
             {host}\nrelease: 1.99.1\nLLVM version: 21.1.1\n"
        );
        let cfg = "debug_assertions\npanic=\"unwind\"\ntarget_arch=\"x86_64\"\ntarget_endian=\"little\"\ntarget_os=\"none\"\n";
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nif [ \"$1\" = -vV ]; then printf '%s' '{verbose}'; elif [ \"$1 $2\" = \
             '--print cfg' ]; then printf '%s' '{cfg}___\noff\n'; else exit 1; fi\n",
            ran.display()
        );
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    rustc("58cf8f9c35b355199727627d07ae34a4e2846d67");
    // A manifest of rustup lists the library of each target that Rust publishes, also when the sysroot lacks it.
    let published = format!(
        "manifest-version = \"2\"\n\n[pkg.rust-std.target.x86_64-unknown-test]\navailable = true\nurl = \
         \"https://static.rust-lang.org/dist/rust-std.tar.gz\"\nhash = \"{digest}\"\n"
    );
    fs::write(rustlib.join("multirust-channel-manifest.toml"), &published).unwrap();
    let components =
        format!("rustc-{host}\ncargo-{host}\nrustfmt-preview-{host}\nclippy-preview-{host}\nrust-std-{host}\n");
    fs::write(rustlib.join("components"), &components).unwrap();
    // Each file below the home of rustup with its bytes.
    let held = || -> Vec<(PathBuf, Vec<u8>)> {
        let mut held = Vec::new();
        let mut dirs = vec![home.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => dirs.push(path),
                    false => held.push((path.clone(), fs::read(&path).unwrap())),
                }
            }
        }
        held.sort();
        held
    };
    let before = held();
    let project = scratch.0.join("project");
    fs::create_dir_all(&project).unwrap();
    let write = |channel: &str, toolchain: &str| {
        let text = format!("[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"{channel}\"\n{toolchain}");
        fs::write(project.join("subrosa.toml"), text).unwrap();
    };
    write("1.99.1", "");
    let sr = |args: &[&str]| {
        let store = format!("store={}", scratch.0.join("store").display());
        let dist = format!("dist={url}/dist");
        let output = crate::support::sr(&project)
            .args(["--set", &store, "--set", &dist])
            .args(args)
            .env("RUSTUP_HOME", &home)
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}{stdout}",
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
    };
    sr(&["lock"]);
    let lock = fs::read_to_string(project.join("subrosa.lock")).unwrap();
    assert!(lock.contains(&format!("manifest = \"sha256:{digest}\"\n")), "{lock}");
    origin::taken(&log);
    let head = |origin: &str, name: &str, paths: Option<&Path>| {
        let path =
            |path: Option<PathBuf>| path.map_or_else(|| "null".to_owned(), |path| format!("\"{}\"", path.display()));
        format!(
            r#"{{"type":"toolchain","origin":"{origin}","name":"{name}","rustc":{},"sysroot":{},"#,
            path(paths.map(|sysroot| sysroot.join("bin/rustc"))),
            path(paths.map(Path::to_path_buf)),
        )
    };
    let found = sr(&["--format", "json", "--offline", "query", "toolchain"]);
    assert!(found.starts_with(&head("local", "1.99.1", Some(&sysroot))), "{found}");
    assert_eq!(origin::taken(&log), Vec::<String>::new());
    let selected = sr(&["--offline", "toolchain", "run", "rustc", "--", "-vV"]);
    assert_eq!(selected.lines().next(), Some("rustc 1.99.1 (58cf8f9c3 2026-10-15)"));
    let inventory = sr(&["--offline", "--format", "json", "toolchain", "list"]);
    assert!(
        inventory.contains(&format!(
            r#""origin":"borrowed","channel":"1.99.1","release":"1.99.1","host":"{host}""#
        )),
        "{inventory}"
    );
    assert!(inventory.contains(&format!(r#""targets":["{host}"]"#)), "{inventory}");
    assert!(
        inventory.contains(r#""selected":"rustup matches the lock","last_use":null,"reclaimable":0"#),
        "{inventory}"
    );
    let root = project.canonicalize().unwrap();
    assert!(
        inventory.contains(&format!(r#""workspaces":["{}"]"#, root.display())),
        "{inventory}"
    );
    let external = format!("toolchains.1.99.1={}", sysroot.display());
    let configured = sr(&["--offline", "--set", &external, "toolchain", "list"]);
    assert!(configured.contains("selected   machine configuration"), "{configured}");
    assert!(sr(&["toolchain", "remove", "--unused"]).contains("borrowed installation"));
    assert_eq!(held(), before);
    // The minimal profile of rustup, as `rustup toolchain install --profile minimal` and the `rust` images of Docker
    // install it, lists no `rustfmt` and no `clippy`, also where the manifest of rustup offers both. The sysroot serves
    // with no download, and `sr fmt` stops with SR2005, whose help adds `rustfmt` through rustup.
    fs::write(
        rustlib.join("components"),
        format!("rustc-{host}\ncargo-{host}\nrust-std-{host}\n"),
    )
    .unwrap();
    let offered = |tool: &str| {
        format!(
            "\n[pkg.{tool}-preview.target.{host}]\navailable = true\nurl = \
             \"https://static.rust-lang.org/dist/{tool}.tar.gz\"\nhash = \"{digest}\"\n\n[renames.{tool}]\nto = \
             \"{tool}-preview\"\n"
        )
    };
    let manifest = format!("manifest-version = \"2\"\n{}{}", offered("rustfmt"), offered("clippy"));
    fs::write(rustlib.join("multirust-channel-manifest.toml"), manifest).unwrap();
    let found = sr(&["--format", "json", "--offline", "query", "toolchain"]);
    assert!(found.starts_with(&head("local", "1.99.1", Some(&sysroot))), "{found}");
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(project.join("src/lib.rs"), "").unwrap();
    write("1.99.1", "\n[format]\nengine = \"rustfmt\"\n");
    let store = format!("store={}", scratch.0.join("store").display());
    let fmt = crate::support::sr(&project)
        .args(["--set", &store, "--offline", "fmt", "--check"])
        .env("RUSTUP_HOME", &home)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&fmt.stderr);
    assert_eq!(fmt.status.code(), Some(1), "{stderr}");
    let message = format!("error[SR2005]: the toolchain `{}` has no `rustfmt`", sysroot.display());
    let help = format!("run `rustup component add rustfmt --toolchain 1.99.1-{host}`");
    assert!(stderr.contains(&message) && stderr.contains(&help), "{stderr}");
    assert!(stderr.contains("sr toolchain run rustfmt"), "{stderr}");
    assert_eq!(origin::taken(&log), Vec::<String>::new());
    fs::remove_dir_all(project.join("src")).unwrap();
    fs::write(rustlib.join("multirust-channel-manifest.toml"), &published).unwrap();
    fs::write(rustlib.join("components"), &components).unwrap();
    // A declared standard library that the sysroot lacks changes no toolchain, and neither does that of a requested
    // target: a build takes the library alone from the dist.
    write("1.99.1", "std = [\"x86_64-unknown-test\"]\n");
    let found = sr(&["--format", "json", "query", "toolchain"]);
    assert!(found.starts_with(&head("local", "1.99.1", Some(&sysroot))), "{found}");
    write("1.99.1", "");
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(project.join("src/lib.rs"), "").unwrap();
    sr(&["build", "--plan", "--target", "x86_64-unknown-test"]);
    let probed = fs::read_to_string(&ran).unwrap();
    assert!(probed.contains("--target x86_64-unknown-test"), "{probed}");
    fs::remove_dir_all(project.join("src")).unwrap();
    // A list of components that does not read is no candidate, and no error: the install serves.
    let unreadable = |mode: u32| {
        fs::set_permissions(rustlib.join("components"), fs::Permissions::from_mode(mode)).unwrap();
    };
    unreadable(0o000);
    let found = sr(&["--format", "json", "query", "toolchain"]);
    unreadable(0o644);
    assert!(found.starts_with(&head("installed", "1.99.1", None)), "{found}");
    // The same path with a `rustc` of another commit selects the install.
    rustc("0000000000000000000000000000000000000000");
    let found = sr(&["--format", "json", "query", "toolchain"]);
    assert!(found.starts_with(&head("installed", "1.99.1", None)), "{found}");
    rustc("58cf8f9c35b355199727627d07ae34a4e2846d67");
    // While rustup holds the locked release of `stable`, `sr update` moves the record to the newer release of the dist.
    write("stable", "");
    sr(&["lock"]);
    *stable.lock().unwrap() = newer;
    assert_eq!(
        sr(&["update"]),
        "subrosa.lock: moved toolchain build 1.99.1 to 1.100.0\n"
    );
    assert_eq!(held(), before);
}

/// Contract: a sweep keeps a view of a toolchain that the state of a live workspace holds, each component
/// that the lock of the view names, each file of such a component, and each channel manifest that a state holds. It
/// removes the rest. A component whose files went installs again. Catches a component of a live view that goes, a
/// view lock that names no component, so each component stays, a channel manifest that no state holds, so a new
/// worktree cannot read its toolchain offline, and a record of a component that holds with no files.
/// Oracle: two dists of `tests/fixtures/toolchain` whose `rust-std` differs (`a` and `b`), the component IDs of the
/// toolchain install from the SHA-256 of each archive, the bytes of `libstd-0b.rlib` from `make.py`, and the log of the
/// origin.
#[cfg(unix)]
#[test]
fn a_sweep_removes_a_toolchain_that_no_lock_pins() {
    let scratch = Scratch::new("toolgc");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/toolchain");
    let sha = |file: &str| {
        let bytes = fs::read(fixtures.join(file)).unwrap();
        subrosa::digest::Sha256::of(&bytes).hex().digits(64).to_owned()
    };
    let [rustc, a, b] = ["rustc.tar.gz", "rust-std-a.tar.gz", "rust-std-b.tar.gz"].map(sha);
    let dist = |manifest: String| {
        let digest = subrosa::digest::Sha256::of(manifest.as_bytes()).hex();
        let digest = format!("{}  channel-rust-1.99.1.toml\n", digest.digits(64));
        let fixtures = fixtures.clone();
        origin::origin(move |asked| match asked.path.rsplit_once('/') {
            Some((_, "channel-rust-1.99.1.toml")) => (200, Vec::new(), manifest.clone().into_bytes()),
            Some((_, "channel-rust-1.99.1.toml.sha256")) => (200, Vec::new(), digest.clone().into_bytes()),
            Some(("/dist/2026-10-15", file)) => match fs::read(fixtures.join(file)) {
                Ok(bytes) => (200, Vec::new(), bytes),
                Err(_) => (404, Vec::new(), Vec::new()),
            },
            _ => (404, Vec::new(), Vec::new()),
        })
    };
    let (one, log) = dist(manifest(false));
    let other = manifest(false).replace("rust-std-a.tar.gz", "rust-std-b.tar.gz");
    let (two, _) = dist(other.replace(&a, &b));
    let sr = |project: &str, url: &str, args: &[&str]| {
        let dir = scratch.0.join(project);
        let store = format!("store={}", scratch.0.join("store").display());
        let dist = format!("dist={url}/dist");
        let output = crate::support::sr(dir)
            .args(["--set", &store, "--set", &dist])
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{project} {args:?}: {stderr}");
    };
    for (project, url) in [("a", &one), ("b", &two)] {
        fs::create_dir_all(scratch.0.join(project)).unwrap();
        let manifest = "[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"1.99.1\"\n";
        fs::write(scratch.0.join(project).join("subrosa.toml"), manifest).unwrap();
        sr(project, url, &["lock"]);
        sr(project, url, &["query", "toolchain"]);
    }
    let listed = |dir: &str| -> Vec<String> {
        let mut names: Vec<String> = (fs::read_dir(scratch.0.join("store/toolchains-v1").join(dir)).unwrap())
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.ends_with(".lock"))
            .collect();
        names.sort();
        names
    };
    // Each file of `files/` with its bytes.
    let files = || -> Vec<(String, Vec<u8>)> {
        let mut files = Vec::new();
        for dir in listed("files") {
            for name in listed(&format!("files/{dir}")) {
                let path = scratch.0.join("store/toolchains-v1/files").join(&dir).join(&name);
                files.push((format!("{dir}/{name}"), fs::read(path).unwrap()));
            }
        }
        files
    };
    let before = files();
    assert_eq!(listed("sysroots").len(), 2);
    fs::remove_file(scratch.0.join("b/subrosa.toml")).unwrap();
    // The test holds the activity lock of `a`, as a command that runs there, so `a` is live (disk spec D7).
    let state = (fs::read_dir(scratch.0.join("store/state")).unwrap().flatten())
        .map(|dir| dir.path())
        .find(|dir| fs::read_to_string(dir.join("root")).is_ok_and(|root| Path::new(&root).ends_with("a")))
        .unwrap();
    let live = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join("active.lock"))
        .unwrap();
    live.lock_shared().unwrap();
    sr("a", &one, &["store", "gc", "--set", "store-size=0"]);
    drop(live);
    // A component ID is the name, the target, and the first 32 hex digits of the SHA-256 of its gzip archive.
    let components = listed("components");
    let ends = |id: &String, hash: &str| hash.get(..32).is_some_and(|name| id.ends_with(&format!("-{name}")));
    assert_eq!(components.len(), 2, "{components:?}");
    assert!(
        components.iter().any(|id| id.starts_with("rustc-") && ends(id, &rustc))
            && components.iter().any(|id| id.starts_with("rust-std-") && ends(id, &a)),
        "{components:?}"
    );
    let gone: Vec<(String, Vec<u8>)> = (before.into_iter()).filter(|file| !files().contains(file)).collect();
    assert_eq!(
        gone.iter().map(|(_, bytes)| bytes.as_slice()).collect::<Vec<_>>(),
        [b"the standard library of b\n".as_slice()]
    );
    let views = listed("sysroots");
    assert_eq!(views.len(), 1);
    let view = scratch.0.join("store/toolchains-v1/sysroots").join(&views[0]);
    assert!(view.join("lib/rustlib/a/lib/libstd-0a.rlib").is_file());
    // A new worktree of `a` reads its toolchain offline: the store holds its manifest, view, and components.
    fs::create_dir_all(scratch.0.join("worktree")).unwrap();
    for file in ["subrosa.toml", "subrosa.lock"] {
        fs::copy(scratch.0.join("a").join(file), scratch.0.join("worktree").join(file)).unwrap();
    }
    origin::taken(&log);
    sr("worktree", &one, &["query", "toolchain", "--offline"]);
    assert_eq!(origin::taken(&log), Vec::<String>::new());
    // A component whose files a sweep took installs again, also while its record stays.
    fs::remove_dir_all(scratch.0.join("store/toolchains-v1/files")).unwrap();
    fs::remove_dir_all(&view).unwrap();
    sr("worktree", &one, &["query", "toolchain"]);
    let mut archives = origin::taken(&log);
    archives.sort();
    assert_eq!(
        archives,
        [
            "/dist/2026-10-15/rust-std-a.tar.gz 200",
            "/dist/2026-10-15/rustc.tar.gz 200"
        ]
    );
}

/// The ustar archive and the index line of the registry package `name` 1.0.0, with an edge to each of `deps`.
#[cfg(unix)]
fn package(dir: &Path, name: &str, deps: &[&str]) -> (Vec<u8>, String) {
    use std::fmt::Write as _;
    let tree = dir.join(format!("{name}-1.0.0"));
    fs::create_dir_all(tree.join("src")).unwrap();
    let mut manifest = format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2021\"\n");
    let mut edges = Vec::new();
    if !deps.is_empty() {
        manifest.push_str("\n[dependencies]\n");
    }
    for dep in deps {
        writeln!(manifest, "{dep} = \"1\"").unwrap();
        edges.push(format!(
            r#"{{"name":"{dep}","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}}"#
        ));
    }
    fs::write(tree.join("Cargo.toml"), manifest).unwrap();
    fs::write(tree.join("src/lib.rs"), "").unwrap();
    let archive = dir.join(format!("{name}.crate"));
    let made = Command::new("tar")
        .args(["--format=ustar", "-czf"])
        .arg(&archive)
        .arg("-C")
        .arg(dir)
        .arg(format!("{name}-1.0.0"))
        .env("COPYFILE_DISABLE", "1")
        .status()
        .unwrap();
    assert!(made.success());
    let bytes = fs::read(&archive).unwrap();
    let checksum = subrosa::digest::Sha256::of(&bytes).hex();
    let line = format!(
        r#"{{"name":"{name}","vers":"1.0.0","deps":[{}],"cksum":"{}","features":{{}},"yanked":false,"pubtime":"2026-01-01T00:00:00Z"}}{}"#,
        edges.join(","),
        checksum.digits(64),
        "\n"
    );
    (bytes, line)
}

/// Contract: a build whose store lacks its toolchain installs it beside the plan. The first walk lacks the facts of
/// the toolchain, and it downloads the tree of each unconditional edge, also a transitive one, while `rustc` installs.
/// A walk with the facts then downloads the tree of each edge whose condition holds, and none whose condition does
/// not. A build with no tree to download plans from a walk with the facts. Catches a plan that waits for the install
/// before it downloads, a first walk that waits for the domain facts of an external package or follows an unknown
/// condition, a final plan from an incomplete first walk, which omits conditional trees, and units of the first walk.
/// Oracle: `app` needs `plain`, which needs `deep`. The origin holds the archive of `rustc` until it served the archive
/// of `deep`, at most 20 s, and logs each answer in order. The fixture `rustc` prints `target_os="none"`, so the edge
/// to `none` holds, and the edge to `zzz`, on `cfg(windows)`, does not.
#[cfg(unix)]
#[test]
fn a_build_downloads_its_trees_while_its_toolchain_installs() {
    use std::sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    };
    let scratch = Scratch::new("beside");
    let manifest = manifest(true);
    let digest = subrosa::digest::Sha256::of(manifest.as_bytes()).hex();
    let digest = format!("{}  channel-rust-1.99.1.toml\n", digest.digits(64));
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/toolchain");
    let packages = [
        ("/pl/ai/plain", "plain", package(&scratch.0, "plain", &["deep"])),
        ("/de/ep/deep", "deep", package(&scratch.0, "deep", &[])),
        ("/no/ne/none", "none", package(&scratch.0, "none", &[])),
    ];
    let zzz = (packages[2].2.1).replace("none", "zzz");
    // Whether the origin served the archive of `deep`, and whether it had when it answered for `rustc`.
    let (deep, overlapped) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (served, answered) = (Arc::clone(&deep), Arc::clone(&overlapped));
    let base = Arc::new(OnceLock::new());
    let named = Arc::clone(&base);
    let (url, log) = origin::origin(move |asked| {
        let ok = |bytes: Vec<u8>| (200, Vec::new(), bytes);
        let path = asked.path.as_str();
        if path.ends_with("channel-rust-1.99.1.toml") {
            return ok(manifest.clone().into_bytes());
        }
        if path.ends_with("channel-rust-1.99.1.toml.sha256") {
            return ok(digest.clone().into_bytes());
        }
        if let Some(file) = path.strip_prefix("/dist/2026-10-15/") {
            if file.starts_with("rustc") {
                let limit = std::time::Instant::now() + std::time::Duration::from_secs(20);
                while !served.load(Ordering::Relaxed) && std::time::Instant::now() < limit {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                answered.store(served.load(Ordering::Relaxed), Ordering::Relaxed);
            }
            return fs::read(fixtures.join(file)).map_or((404, Vec::new(), Vec::new()), ok);
        }
        if path == "/index/config.json" {
            return ok(format!("{{\"dl\":\"{}/dl\"}}", named.get().unwrap()).into_bytes());
        }
        if path == "/index/3/z/zzz" {
            return ok(zzz.clone().into_bytes());
        }
        for (index, name, (archive, line)) in &packages {
            if path.strip_prefix("/index") == Some(*index) {
                return ok(line.clone().into_bytes());
            }
            if path == format!("/dl/{name}/1.0.0/download") {
                served.fetch_or(*name == "deep", Ordering::Relaxed);
                return ok(archive.clone());
            }
        }
        (404, Vec::new(), Vec::new())
    });
    base.set(url.clone()).unwrap();
    let project = scratch.0.join("app");
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(
        project.join("subrosa.toml"),
        "[package]\nname = \"app\"\n\n[deps]\nplain = \"1\"\nnone = { version = \"1\", when = \"cfg(target_os = \\\"none\\\")\" }\n\
         zzz = { version = \"1\", when = \"cfg(windows)\" }\n\n[toolchain]\nchannel = \"1.99.1\"\n",
    )
    .unwrap();
    fs::write(project.join("src/lib.rs"), "").unwrap();
    let sr = |store: &str, args: &[&str]| {
        let (store, dist, index) = (
            format!("store={}", scratch.0.join(store).display()),
            format!("dist={url}/dist"),
            format!("index={url}/index"),
        );
        let mut command = crate::support::sr(&project);
        command
            .args(["--set", &store, "--set", &dist, "--set", &index])
            .args(args);
        command.output().unwrap()
    };
    let locked = sr("locked", &["lock"]);
    assert_eq!(
        locked.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&locked.stderr)
    );
    origin::taken(&log);
    // The fixture `rustc` compiles nothing, so the build fails after its plan.
    let built = sr("store", &["build"]);
    let lines: Vec<String> = std::mem::take(&mut *log.lock().unwrap());
    let downloads: Vec<&str> = (lines.iter())
        .filter(|line| line.starts_with("/dl/"))
        .map(String::as_str)
        .collect();
    let expected = [
        "/dl/plain/1.0.0/download 200",
        "/dl/deep/1.0.0/download 200",
        "/dl/none/1.0.0/download 200",
    ];
    assert_eq!(downloads, expected, "{}", String::from_utf8_lossy(&built.stderr));
    assert!(overlapped.load(Ordering::Relaxed), "{lines:?}");
    // With no tree to download, the plan comes from a walk with the facts of the toolchain, which the build installs.
    // Its one compile then fails, as each compile of the fixture `rustc` does.
    fs::write(
        project.join("subrosa.toml"),
        "[package]\nname = \"app\"\n\n[toolchain]\nchannel = \"1.99.1\"\n",
    )
    .unwrap();
    let alone = sr("alone", &["build"]);
    let stderr = String::from_utf8_lossy(&alone.stderr);
    let failed = "error[SR5003]: build failed · 1 crate had errors (app)";
    let note = "  = note: `app` failed with no error diagnostic: it exited with code 1";
    let explain = "Run `sr explain SR5003` for the explanation.";
    let last: Vec<&str> = stderr.lines().rev().take(3).collect();
    assert_eq!(
        (alone.status.code(), last),
        (Some(1), vec![explain, note, failed]),
        "{stderr}"
    );
}

/// An extension that prints each of its arguments, then `SUBROSA` and `SUBROSA_ROOT`, one on each line, and exits with 7.
const ECHO: &str = r#"fn main() {
    for arg in std::env::args_os() {
        println!("{arg:?}");
    }
    for name in ["SUBROSA", "SUBROSA_ROOT"] {
        let value = std::env::var_os(name).map(|value| value.to_string_lossy().into_owned());
        println!("{}", value.unwrap_or_else(|| "unset".to_owned()));
    }
    std::process::exit(7);
}
"#;

/// Contract: when the first word names no command, `sr-<name>` on `PATH` runs in place of subrosa. It gets
/// each later word as it is, `SUBROSA` with the path of subrosa, and `SUBROSA_ROOT` with the root of the project of the working
/// directory, else no `SUBROSA_ROOT`. subrosa exits with its code and reads none of its words, also when it cannot start
/// (SR5004). A command of subrosa wins over a `sr-<command>`. After an option of subrosa, the name is SR0001, with help. Catches
/// a word that subrosa reads or changes, a member as the root, an inherited `SUBROSA_ROOT`, a search of `PATH` before the
/// commands, and an extension after an option, or a SR0001 that does not name it. Oracle: the design and the fixture,
/// by hand.
#[test]
fn an_extension_runs_in_place_of_sr() {
    use std::ffi::{OsStr, OsString};
    let scratch = Scratch::new("extension");
    let bin = scratch.0.join("bin");
    let exe = |name: &str| bin.join(format!("sr-{name}{}", std::env::consts::EXE_SUFFIX));
    fs::create_dir_all(&bin).unwrap();
    let source = scratch.0.join("echo.rs");
    fs::write(&source, ECHO).unwrap();
    let built = (Command::new("rustc").args(["--edition", "2024", "-o"]))
        .args([exe("echo"), source])
        .output()
        .unwrap();
    assert!(built.status.success(), "{built:?}");
    fs::copy(exe("echo"), exe("explain")).unwrap();
    fs::write(exe("bad"), "not a program").unwrap();
    let sr = |dir: &Path, args: &[&OsStr]| {
        let mut command = crate::support::sr(dir);
        command.args(args);
        command.env("PATH", &bin).env("SUBROSA_ROOT", "stale").output().unwrap()
    };
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();

    #[cfg(unix)]
    let odd: OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![0xff]);
    #[cfg(windows)]
    let odd: OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0xd800]);
    let trace = scratch.0.join("trace.json");
    let words = ["--format", "json", "--trace"].map(OsStr::new);
    let words = [&words[..], &[trace.as_os_str(), OsStr::new("--"), &odd]].concat();
    let member = sr(
        &fixture().join("crates/a"),
        &[&[OsStr::new("echo")][..], &words].concat(),
    );
    assert_eq!((member.status.code(), text(member.stderr)), (Some(7), String::new()));
    let stdout = text(member.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    let program = exe("echo");
    let args: Vec<String> = (std::iter::once(program.as_os_str()).chain(words))
        .map(|word| format!("{word:?}"))
        .collect();
    assert_eq!(lines[..7], args);
    let path = |path: &str| fs::canonicalize(path).unwrap();
    assert_eq!(path(lines[7]), path(env!("CARGO_BIN_EXE_sr")));
    assert_eq!(lines[8..], [fixture().display().to_string()]);
    assert!(!trace.exists(), "subrosa read `--trace` after the name");

    let outside = text(sr(&scratch.0, &[OsStr::new("echo")]).stdout);
    assert_eq!(outside.lines().skip(2).collect::<Vec<_>>(), ["unset"]);

    let explain = sr(&scratch.0, &["explain", "SR5004"].map(OsStr::new));
    assert_eq!(
        (explain.status.code(), text(explain.stdout).lines().next()),
        (Some(0), Some("SR5004: a tool cannot start"))
    );

    let after = sr(&scratch.0, &["--color", "never", "echo"].map(OsStr::new));
    let help = concat!(
        "error[SR0001]: unknown command `echo`\n",
        "  = help: to run the extension `sr-echo`, write `echo` first: `sr echo`\n",
        "  = help: run `sr --help` to list commands\n",
    );
    assert_eq!((after.status.code(), text(after.stderr)), (Some(2), help.to_owned()));

    let bad = sr(&scratch.0, &["bad", "--format", "json"].map(OsStr::new));
    // The error of the host for the start of a file that is no program: versions of Windows give 193 or 216.
    let error = Command::new(exe("bad")).spawn().unwrap_err();
    let failed = format!("error[SR5004]: cannot run `{}`: {error}\n", exe("bad").display());
    assert_eq!(
        (bad.status.code(), text(bad.stdout), text(bad.stderr)),
        (Some(1), String::new(), failed)
    );
}

/// A project can recover a locked compiler without rustup. A missing component must leave both project files intact.
/// Running a tool must use the locked view even when a different compiler is on PATH.
#[cfg(unix)]
#[test]
fn rust_installations_keep_the_project_lock_on_failure() {
    let scratch = Scratch::new("rust-selection");
    let dist = scratch.0.join("dist");
    let dated = dist.join("2026-10-15");
    let root = scratch.0.join("project");
    let store = scratch.0.join("store");
    fs::create_dir_all(&dated).unwrap();
    fs::create_dir_all(&root).unwrap();
    let files = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/toolchain");
    for name in ["rustc", "rust-std-a", "rust-src"] {
        let file = format!("{name}.tar.gz");
        fs::copy(files.join(&file), dated.join(file)).unwrap();
    }
    let write = |channel: &str, text: &str| {
        let name = if let Some(date) = channel.strip_prefix("nightly-") {
            fs::create_dir_all(dist.join(date)).unwrap();
            format!("{date}/channel-rust-nightly.toml")
        } else {
            format!("channel-rust-{channel}.toml")
        };
        fs::write(dist.join(&name), text).unwrap();
        let hash = subrosa::digest::Sha256::of(text.as_bytes()).hex();
        fs::write(
            dist.join(format!("{name}.sha256")),
            format!("{}  {name}\n", hash.digits(64)),
        )
        .unwrap();
    };
    let original = manifest(false);
    write("stable", &original);
    write("1.99.1", &original);
    let run = |dir: &Path, args: &[&str], status| {
        let out = crate::support::sr(dir)
            .env("SUBROSA_STORE", &store)
            .env("SUBROSA_DIST", &dist)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(status), "{args:?}: {out:?}");
        String::from_utf8(if status == 0 { out.stdout } else { out.stderr }).unwrap()
    };
    let manifest_path = root.join("subrosa.toml");
    let lock = root.join("subrosa.lock");
    let before = "[package]\nname = \"project\"\n\n[toolchain]\nchannel = \"stable\"\ncomponents = [\"rust-src\"]\n";
    fs::write(&manifest_path, before).unwrap();
    run(&root, &["lock"], 0);
    let saved = fs::read(&lock).unwrap();
    assert_eq!(
        run(&root, &["--format", "json", "toolchain", "list", "--offline"], 0),
        ""
    );
    assert!(!store.join("toolchains-v1/sysroots").exists());
    run(&root, &["toolchain", "install", "--offline"], 0);
    let names = run(&scratch.0, &["--format", "json", "toolchain", "list"], 0);
    assert!(
        names.contains(r#""origin":"managed","channel":"stable","release":"1.99.1""#),
        "{names}"
    );
    assert!(names.contains(r#""components":["rust-src","rustc"]"#), "{names}");
    assert!(names.contains(&root.display().to_string()), "{names}");
    let selected = run(&root, &["toolchain", "list"], 0);
    assert!(
        selected.contains("selected   subrosa.lock pins stable to 1.99.1"),
        "{selected}"
    );
    let version = run(&root, &["toolchain", "run", "rustc", "--offline", "--", "-vV"], 0);
    assert_eq!(version.lines().next(), Some("rustc 1.99.1 (58cf8f9c3 2026-10-15)"));
    let short = original
        .split("[pkg.rust-src]")
        .next()
        .unwrap()
        .replace("1.99.1", "1.99.2");
    write("stable", &short);
    let error = run(&root, &["toolchain", "update"], 1);
    assert!(error.contains("no `rust-src`"), "{error}");
    assert_eq!(fs::read(&lock).unwrap(), saved);
    assert_eq!(fs::read_to_string(&manifest_path).unwrap(), before);
    assert!(error.contains("1.99.1") && error.contains("1.99.2"), "{error}");
    let absent = short.replace("1.99.2", "1.100.0-nightly");
    write("nightly-2026-10-15", &absent);
    let rejected = run(&root, &["toolchain", "pin", "nightly-2026-10-15"], 1);
    assert!(rejected.contains("no `rust-src`"), "{rejected}");
    assert_eq!(fs::read(&lock).unwrap(), saved);
    assert_eq!(fs::read_to_string(&manifest_path).unwrap(), before);
    let updated = original.replace("1.99.1", "1.99.2");
    write("stable", &updated);
    let plan = run(&root, &["toolchain", "update", "--plan"], 0);
    assert!(plan.contains("1.99.1 → 1.99.2"), "{plan}");
    assert_eq!(fs::read(&lock).unwrap(), saved);
    run(&root, &["toolchain", "update"], 0);
    let revised = fs::read_to_string(&lock).unwrap();
    assert!(revised.contains("1.99.2"), "{revised}");
    let digest = |text: &str| subrosa::digest::Sha256::of(text.as_bytes()).hex().digits(64).to_owned();
    assert_eq!(
        String::from_utf8(saved.clone())
            .unwrap()
            .replace("1.99.1", "1.99.2")
            .replace(&digest(&original), &digest(&updated)),
        revised
    );
    run(&root, &["toolchain", "pin", "1.99.1"], 0);
    assert_eq!(
        fs::read_to_string(&manifest_path).unwrap(),
        before.replace("stable", "1.99.1")
    );
    assert!(run(&root, &["toolchain", "update"], 1).contains("pins a Rust release"));
    assert_eq!(
        fs::read(&lock).unwrap(),
        String::from_utf8(saved).unwrap().replace("stable", "1.99.1").as_bytes()
    );
    let id = names.split_once(r#""id":""#).unwrap().1.split('"').next().unwrap();
    let view = store.join("toolchains-v1/sysroots").join(id);
    // A first inventory in a Cargo checkout reads its channel without writing the native files of a trial.
    let trial = scratch.0.join("trial");
    fs::create_dir_all(trial.join("src")).unwrap();
    fs::write(
        trial.join("Cargo.toml"),
        "[package]\nname = \"trial\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(trial.join("src/lib.rs"), "").unwrap();
    fs::write(trial.join("rust-toolchain.toml"), "[toolchain]\nchannel = \"1.99.1\"\n").unwrap();
    let local = format!("toolchains.1.99.1={}", view.display());
    let chosen = run(&trial, &["--offline", "--set", &local, "toolchain", "list"], 0);
    assert!(chosen.contains("selected   machine configuration"), "{chosen}");
    assert!(!trial.join("target").exists());
    assert!(!trial.join("subrosa.toml").exists());
    run(&root, &["toolchain", "keep", id], 0);
    assert!(run(&root, &["toolchain", "remove", id], 0).contains("kept for offline use"));
    assert!(view.is_dir());
    run(&root, &["toolchain", "keep", id, "--release"], 0);
    let preview = run(&root, &["--format", "json", "toolchain", "remove", id, "--plan"], 0);
    assert!(view.is_dir());
    let removal = run(&root, &["--format", "json", "toolchain", "remove", id], 0);
    assert_eq!(preview.replace(r#""plan":true"#, r#""plan":false"#), removal);
    assert!(!removal.contains(r#""shared":0"#), "{removal}");
    assert!(!view.exists());
    assert_eq!(
        run(&root, &["toolchain", "run", "rustc", "--offline", "--", "-vV"], 0),
        version
    );
    run(&root, &["toolchain", "remove", id, "--component", "rust-src"], 0);
    let remaining = run(&scratch.0, &["toolchain", "list", "--format", "json"], 0);
    assert!(!view.exists());
    assert!(remaining.contains(r#""release":"1.99.1""#), "{remaining}");
    assert!(remaining.contains(r#""components":["rustc"]"#), "{remaining}");
    // Eight dated releases share the same archives with both stable installations.
    for day in 16..=23 {
        let date = format!("2026-10-{day}");
        let nightly = format!("nightly-{date}");
        write(&nightly, &absent.replacen("2026-10-15", &date, 1));
        run(&scratch.0, &["toolchain", "install", &nightly], 0);
    }
    let all = run(&scratch.0, &["--offline", "--format", "json", "toolchain", "list"], 0);
    let preview = run(&scratch.0, &["toolchain", "remove", "--unused", "--plan"], 0);
    for day in 16..=23 {
        let channel = format!(r#""channel":"nightly-2026-10-{day}""#);
        let line = all.lines().find(|line| line.contains(&channel)).unwrap();
        let id = line.split_once(r#""id":""#).unwrap().1.split('"').next().unwrap();
        assert!(
            preview
                .lines()
                .any(|line| line.starts_with("remove ") && line.ends_with(id)),
            "{preview}"
        );
    }
    let removed = run(&scratch.0, &["toolchain", "remove", "--unused"], 0);
    assert_eq!(preview.replace("reclaimable", "reclaimed"), removed);
    let after = run(&scratch.0, &["toolchain", "list"], 0);
    assert!(!after.contains("nightly-"), "{after}");

    // A user switch publishes the exact release independently of the pinned workspace.
    write("stable", &original);
    let personal = run(&scratch.0, &["toolchain", "default", "stable"], 0);
    assert!(personal.contains("stable") && personal.contains("1.99.1"), "{personal}");
    // Interrupt a switch between the two directory moves. A preview can read the previous selection in place.
    let views = store.join("toolchains-v1");
    fs::create_dir(views.join("switch")).unwrap();
    fs::rename(views.join("default"), views.join("switch/previous")).unwrap();
    let chosen = run(&scratch.0, &["toolchain", "list", "--offline"], 0);
    assert!(chosen.contains("selected   user default"), "{chosen}");
    let default_id = personal.trim().rsplit('/').next().unwrap();
    assert!(run(&scratch.0, &["toolchain", "remove", default_id], 0).contains("kept for offline use"));
    // Releasing a manual keep must leave the default protected, even without a manual marker.
    run(&scratch.0, &["toolchain", "keep", default_id, "--release"], 0);
    assert!(run(&scratch.0, &["toolchain", "remove", default_id], 0).contains("kept for offline use"));
    let unchanged = fs::read(&lock).unwrap();
    write("stable", &updated);
    let preview = run(&root, &["toolchain", "update", "--user", "--plan"], 0);
    assert!(preview.contains("1.99.1 → 1.99.2"), "{preview}");
    assert_eq!(
        run(&scratch.0, &["toolchain", "run", "rustc", "--offline", "--", "-vV"], 0),
        version
    );
    write("stable", &updated.replace("available = true", "available = false"));
    let error = run(&scratch.0, &["toolchain", "update", "--user"], 1);
    assert!(error.contains("error[SR"), "{error}");
    assert_eq!(
        run(&scratch.0, &["toolchain", "run", "rustc", "--offline", "--", "-vV"], 0),
        version
    );
    write("stable", &updated);
    assert!(views.join("switch/previous").is_dir());
    let updated = run(&root, &["toolchain", "update", "--user"], 0);
    assert!(!views.join("switch").exists());
    assert!(views.join("default").is_dir());
    assert!(updated.contains("1.99.1 → 1.99.2"), "{updated}");
    assert_eq!(fs::read(&lock).unwrap(), unchanged);
    // Two nightlies can have one release number, so the update names the date of each one.
    let nightly = original.replace("1.99.1", "1.101.0-nightly");
    write("nightly", &nightly);
    run(&root, &["toolchain", "pin", "nightly"], 0);
    write("nightly", &nightly.replacen("2026-10-15", "2026-10-16", 1));
    let plan = run(&root, &["toolchain", "update", "--plan"], 0);
    assert!(
        plan.contains("1.101.0-nightly+2026-10-15 → 1.101.0-nightly+2026-10-16"),
        "{plan}"
    );
}
