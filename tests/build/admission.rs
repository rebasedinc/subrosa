//! The admission of the machine: its service, its reservations, and its handoffs of flushes.

use super::Gate;
use super::Scratch;
use super::bounded;
#[cfg(unix)]
use super::flushed;
use super::json::Json;
use super::reaped;
use super::scratch;
use super::settled;
use super::summary;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use subrosa::format::admission::{Unit, Work};

/// Contract: a command that waits for the machine names each process that holds it (SR5029), and takes over admission
/// when the service ends. The holder keeps its CPU slots across that end. Catches a wait that names no holder, a wait
/// that fails with SR5023 after the service ends, and a holder that loses its run then. Oracle: an exclusive bench of
/// `holder` holds each CPU slot. The SR5029 of the build of `waiter` names the process, the slots, and the directory
/// of `sr bench`. After the test kills the service, both commands pass, and the program of `waiter` prints `hi`.
#[test]
fn own_machine_a_wait_for_the_machine_names_its_holder_and_outlives_the_service() {
    use std::{
        io::BufRead,
        time::{Duration, Instant},
    };

    let holder = Scratch::new("machine-holder");
    let waiter = Scratch::new("machine-waiter");
    let (begun, release) = (holder.0.join("started"), holder.0.join("release"));
    holding(&holder, &begun, &release);
    let piped = std::process::Stdio::piped;
    let mut bench = reaped::Reaped(Some(holder.command(&["bench"]).stderr(piped()).spawn().unwrap()));
    let benched = bench.0.as_mut().unwrap();
    started(benched, &begun);
    let mut build = reaped::Reaped(Some(waiter.command(&["build"]).stderr(piped()).spawn().unwrap()));
    let output = build.0.as_mut().unwrap().stderr.take().unwrap();
    let (send, lines) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(output).lines() {
            if send.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let next = || {
        lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("the build must write its complete SR5029 warning within 60 seconds")
    };
    let mut stderr = Vec::new();
    while stderr
        .last()
        .is_none_or(|line: &String| !line.starts_with("warning[SR5029]"))
    {
        stderr.push(next());
    }
    let warned = stderr.len() - 1;
    while !stderr.last().unwrap().starts_with("  = help:") {
        stderr.push(next());
    }
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let slots = if cores == 1 {
        "1 CPU slot".to_owned()
    } else {
        format!("{cores} CPU slots")
    };
    let named = format!("  = note: process {} holds {slots} and ", benched.id());
    let note =
        (stderr[warned..].iter().find_map(|line| line.strip_prefix(&named))).unwrap_or_else(|| panic!("{stderr:?}"));
    let (_, dir) = note.split_once(": `sr bench` in `").unwrap_or_else(|| panic!("{note}"));
    let dir = Path::new(dir.strip_suffix('`').unwrap());
    assert_eq!(fs::canonicalize(dir).unwrap(), fs::canonicalize(&holder.0).unwrap());
    assert_eq!(
        stderr[warned],
        "warning[SR5029]: work waits for machine admission: exclusive"
    );
    kill_admission_service();
    fs::write(&release, "").unwrap();
    let benched = bench.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(
        benched.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&benched.stderr)
    );
    let built = build.0.take().unwrap().wait().unwrap();
    stderr.extend(lines.iter());
    reader.join().unwrap();
    assert_eq!(built.code(), Some(0), "{stderr:?}");
    assert!(!stderr.iter().any(|line| line.contains("SR5023")), "{stderr:?}");
    let app = waiter
        .0
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(Command::new(app).output().unwrap().stdout, b"hi\n");
}

/// Each unit that the test harness of `package` needs, and the harness itself, as the plan names them.
fn planned(fixture: &Scratch, package: &str) -> Vec<Json> {
    let plan = bounded(&mut fixture.command(&[
        "build",
        "--plan",
        "--profile",
        "test",
        "--kind",
        "test",
        "-p",
        package,
        "--format",
        "json",
    ]));
    assert!(plan.status.success(), "{}", String::from_utf8_lossy(&plan.stderr));
    let stdout = String::from_utf8(plan.stdout).unwrap();
    super::records(&stdout, "unit").into_iter().map(Json::parse).collect()
}

/// Gives each unit a peak above the capacity, so its process runs alone. The service ends, and the next one reads it.
fn seed_peaks(fixture: &Scratch, units: impl IntoIterator<Item = Unit>) -> PathBuf {
    use subrosa::format::admission::{self, Measure, Message, Sample};

    let samples = units
        .into_iter()
        .map(|unit| Sample {
            unit,
            peak: u64::MAX,
            measure: Measure::ResidentSample,
        })
        .collect();
    settled(&fixture.0.join("store"));
    let (_, root) = scratch::admission().unwrap();
    scratch::end_services(&root).unwrap();
    let namespace = admission_namespaces().remove(0);
    fs::write(
        namespace.join("history"),
        admission::write(&Message::History(samples)).unwrap(),
    )
    .unwrap();
    namespace
}

/// Seeds a native case estimate from the planned test harness and its case name.
fn seed_case_peaks(fixture: &Scratch, names: &[&str]) -> PathBuf {
    let mut units = planned(fixture, "util");
    units.retain(|unit| unit.get("test") == &Json::Bool(true));
    let [unit] = units.as_slice() else {
        panic!("expected one test harness in {units:?}");
    };
    let unit = unit.get("id").text().parse().unwrap();
    let cases = names.iter().map(|name| {
        let mut key = subrosa::digest::Encoder::new(subrosa::digest::Domain::Case);
        key.str("test process memory");
        key.digest(&unit);
        key.str(name);
        Unit {
            key: key.finish(),
            work: Work::Test,
        }
    });
    seed_peaks(fixture, cases)
}

/// A test with a saved pass checks its inputs while another build holds memory. Fresh verification needs admission.
/// A recorded peak above capacity makes the test process run alone without allocating that memory in the fixture.
/// The held compiler leaves other CPU slots free. On one core even the input check must wait for CPU.
#[test]
fn own_machine_a_cached_test_needs_process_memory_only_if_it_runs() {
    use std::time::{Duration, Instant};

    let test = Scratch::new("cached-admission");
    test.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n[crates.util]\nkind = \"lib\"\ndoctest = false\n",
    );
    test.write("util/src/lib.rs", "#[test] fn sum() { assert_eq!(2 + 2, 4); }\n");
    let args = ["--format", "json", "test", "-p", "util"];
    let first = bounded(&mut test.command(&args));
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    seed_case_peaks(&test, &["sum"]);

    let holder = Scratch::new("held-compile");
    let mut gate = Gate::new(&holder);
    let mut build = reaped::Reaped(Some(holder.command(&["build", "-j", "1"]).spawn().unwrap()));
    gate.reached();
    let start = |name: &str, extra: &[&str]| {
        let log = test.0.join(name);
        let mut command = test.command(&args);
        let child = command
            .args(extra)
            .stdout(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        (reaped::Reaped(Some(child)), log)
    };
    let (mut cached, cached_log) = start("cached.jsonl", &[]);
    let (mut verify, mut verify_log) = start("verify.jsonl", &["--verify-reuse"]);
    let one_cpu = std::thread::available_parallelism().unwrap().get() == 1;
    let deadline = Instant::now() + Duration::from_secs(30);
    let memory = r#""reason":"memory""#;
    let (cached_state, verify_state) = loop {
        // A log is complete only when its command ended before the read.
        let ended = cached.0.as_mut().unwrap().try_wait().unwrap().is_some();
        let cache = fs::read_to_string(&cached_log).unwrap();
        let fresh = fs::read_to_string(&verify_log).unwrap();
        if cache.contains(memory)
            || (one_cpu && cache.contains(r#""reason":"cpu""#))
            || (ended && fresh.contains(memory))
        {
            break (cache, fresh);
        }
        assert!(Instant::now() < deadline, "cached: {cache}\nverify: {fresh}");
        std::thread::sleep(Duration::from_millis(10));
    };
    if !one_cpu {
        let light = Scratch::new("fresh-light");
        let result = light.0.join("ran");
        light.write(
            "util/src/lib.rs",
            &format!("#[test] fn light() {{ std::fs::write({result:?}, b\"fresh\").unwrap(); }}"),
        );
        let light = bounded(&mut light.command(&args));
        assert_eq!(
            light.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&light.stderr)
        );
        assert_eq!(fs::read(result).unwrap(), b"fresh");
        assert_eq!(verify.0.as_mut().unwrap().try_wait().unwrap(), None);
        verify.0.as_mut().unwrap().kill().unwrap();
        assert!(!verify.0.take().unwrap().wait().unwrap().success());
        (verify, verify_log) = start("retried.jsonl", &["--verify-reuse"]);
    }
    gate.open();
    for child in [&mut build, &mut cached, &mut verify] {
        assert_eq!(
            super::exit_of(child.0.take().unwrap(), "the released command").code(),
            Some(0)
        );
    }
    assert!(!cached_state.contains(memory), "{cached_state}");
    if !one_cpu {
        assert!(cached_state.contains(r#""origin":"this machine""#), "{cached_state}");
        assert!(verify_state.contains(memory), "{verify_state}");
    }
    let fresh = fs::read_to_string(verify_log).unwrap();
    assert!(fresh.contains(r#""verified":1,"differed":0"#), "{fresh}");
}

/// At one job, a blocked heavy case lets a light case of the same binary finish beside another root.
/// The heavy case runs after the holder exits. Each case takes the same native lock to check the local limit.
#[test]
fn own_machine_a_light_case_finishes_before_a_blocked_case_of_the_same_command() {
    use std::time::{Duration, Instant};

    let cases = Scratch::new("one-place-cases");
    let holder = Scratch::new("one-place-holder");
    let args = ["--format", "json", "test", "-p", "util", "-j", "1"];
    let manifest = "[package]\nname = \"util\"\n[crates.util]\nkind = \"lib\"\ndoctest = false\n";
    let [heavy, light, lock] = ["heavy", "light", "lock"].map(|name| cases.0.join("store").join(name));
    let [light_open, next] = ["release-light", "next"].map(|name| cases.0.join("store").join(name));
    let [holding, release] = ["holding", "release"].map(|name| holder.0.join("store").join(name));
    let wait = r#"fn hold(path: &str) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !std::path::Path::new(path).exists() {
            assert!(std::time::Instant::now() < end);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }"#;
    // The first complete offer contains only other heavy cases. A later offer must reach both light cases.
    let names: Vec<_> = (0..=64).map(|i| format!("a_heavy_{i:02}")).collect();
    let tests: String = names
        .iter()
        .map(|name| format!("#[test] fn {name}() {{ heavy(); }}\n"))
        .collect();
    let held_lock = holder.0.join("store/held.lock");
    cases.write("util/subrosa.toml", manifest);
    cases.write(
        "util/src/lib.rs",
        &format!(
            r#"{wait}
        fn place() -> std::fs::File {{
            let file = std::fs::File::create({lock:?}).unwrap();
            file.try_lock().unwrap();
            file
        }}
        {tests}
        fn heavy() {{
            let _place = place();
            std::fs::write({heavy:?}, []).unwrap();
            if std::path::Path::new({holding:?}).exists() {{
                std::fs::File::open({held_lock:?}).unwrap().try_lock().unwrap();
            }}
        }}
        #[test] fn b_light() {{
            let _place = place();
            std::fs::write({light:?}, []).unwrap();
            hold({light_open:?});
        }}
        #[test] fn c_light() {{
            let _place = place();
            std::fs::write({next:?}, []).unwrap();
        }}"#
        ),
    );
    holder.write("util/subrosa.toml", manifest);
    holder.write(
        "util/src/lib.rs",
        &format!(
            r#"{wait}
        #[test] fn holder() {{
            let lock = std::fs::File::create({held_lock:?}).unwrap();
            lock.lock().unwrap();
            std::fs::write({holding:?}, []).unwrap();
            hold({release:?});
        }}"#
        ),
    );
    let warm = bounded(cases.command(&args).arg("test:a_heavy_00"));
    assert!(warm.status.success(), "{}", String::from_utf8_lossy(&warm.stderr));
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let directory = seed_case_peaks(&cases, &names);
    fs::remove_file(&heavy).unwrap();
    let mut other = reaped::Reaped(Some(holder.command(&args).spawn().unwrap()));
    started(other.0.as_mut().unwrap(), &holding);
    let mut both = reaped::Reaped(Some(cases.command(&args).arg("--verify-reuse").spawn().unwrap()));
    let end = Instant::now() + Duration::from_secs(12);
    while !light.exists() {
        assert!(!heavy.exists(), "the heavy case started beside the holder");
        assert!(
            Instant::now() < end,
            "the waiting heavy case blocked the light case at -j1"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid = both.0.as_ref().unwrap().id();
    let (_, row) = find_row(pid, &cases.0, [directory.clone()]).expect("the running case owns its row");
    assert_eq!(
        grants(&directory, row).len(),
        1,
        "one local place reserves memory for one case"
    );
    assert!(!next.exists(), "two light bodies must not share one local place");
    fs::write(light_open, []).unwrap();
    started(both.0.as_mut().unwrap(), &next);
    assert!(!heavy.exists());
    fs::write(release, []).unwrap();
    for process in [&mut other, &mut both] {
        assert_eq!(
            super::exit_of(process.0.take().unwrap(), "the released cases").code(),
            Some(0)
        );
    }
    assert!(heavy.is_file(), "the heavy case must run after the holder exits");
}

/// At one job, a ready case in another binary can finish while the first binary waits for memory.
/// A saved failure puts the heavy binary first. Its body needs the holder's native lock.
#[test]
fn own_machine_a_light_case_in_a_second_binary_finishes_during_the_first_binarys_memory_wait() {
    let cases = Scratch::new("two-binary-cases");
    let holder = Scratch::new("two-binary-holder");
    let (heavy, light) = (cases.0.join("store/heavy"), cases.0.join("store/light"));
    let (holding, release) = (holder.0.join("store/holding"), holder.0.join("store/release"));
    let lock = holder.0.join("store/held.lock");
    let manifest = |name| format!("[package]\nname = \"{name}\"\n[crates.{name}]\nkind = \"lib\"\ndoctest = false\n");
    cases.root(&["util", "peer"], "");
    cases.write("util/subrosa.toml", &manifest("util"));
    cases.write("peer/subrosa.toml", &manifest("peer"));
    cases.write(
        "util/src/lib.rs",
        &format!(
            r#"#[test] fn heavy() {{
        let file = std::fs::File::open({lock:?}).unwrap();
        file.try_lock().unwrap();
        std::fs::write({heavy:?}, b"heavy").unwrap();
    }}"#
        ),
    );
    cases.write(
        "peer/src/lib.rs",
        &format!("#[test] fn light() {{ std::fs::write({light:?}, []).unwrap(); }}"),
    );
    holder.write("util/subrosa.toml", &manifest("util"));
    holder.write(
        "util/src/lib.rs",
        &format!(
            r#"#[test] fn holds() {{
        let file = std::fs::File::create({lock:?}).unwrap();
        file.lock().unwrap();
        std::fs::write({holding:?}, []).unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !std::path::Path::new({release:?}).exists() {{
            assert!(std::time::Instant::now() < end);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }}
    }}"#
        ),
    );
    let args = ["--format", "json", "test", "-j", "1"];
    let warm = bounded(&mut cases.command(&args));
    assert!(!warm.status.success());
    fs::remove_file(&light).unwrap();
    seed_case_peaks(&cases, &["heavy"]);
    let mut other = reaped::Reaped(Some(holder.command(&args).args(["-p", "util"]).spawn().unwrap()));
    started(other.0.as_mut().unwrap(), &holding);
    let mut both = reaped::Reaped(Some(cases.command(&args).arg("--verify-reuse").spawn().unwrap()));
    let end = std::time::Instant::now() + std::time::Duration::from_secs(12);
    while !light.exists() {
        assert!(
            std::time::Instant::now() < end,
            "the first binary blocked the light case"
        );
        assert_eq!(both.0.as_mut().unwrap().try_wait().unwrap(), None);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!heavy.exists());
    assert_eq!(other.0.as_mut().unwrap().try_wait().unwrap(), None);
    fs::write(release, []).unwrap();
    for process in [&mut other, &mut both] {
        assert_eq!(
            super::exit_of(process.0.take().unwrap(), "the released cases").code(),
            Some(0)
        );
    }
    assert_eq!(fs::read(&heavy).unwrap(), b"heavy");
}

/// Contract: the actions of one command that wait for memory share one CPU place, so each other place runs tests.
/// Catches a place for each waiting compile: at `-j 2`, two of them then stop each test until one gets its memory.
/// Oracle: the history gives two libraries a peak above the capacity, so none compiles beside the held build of another
/// project. A previous slot of `one` must not select the incremental estimate when the compiler needs current source lines.
/// The case of `util` leaves its file before that build goes on. The log names the wait of each library.
#[test]
fn own_machine_a_test_starts_while_two_compiles_wait_for_memory() {
    let tests = Scratch::new("waiting-compiles");
    let ran = tests.0.join("store/ran");
    let member = |name: &str, more: &str, source: &str| {
        let manifest =
            format!("[package]\nname = \"{name}\"\n[crates.{name}]\nkind = \"lib\"\ndoctest = false\n{more}");
        tests.write(&format!("{name}/subrosa.toml"), &manifest);
        tests.write(&format!("{name}/src/lib.rs"), source);
    };
    tests.root(&["util", "one", "two", "both"], "");
    let source = format!("#[test] fn runs() {{ std::fs::write({ran:?}, []).unwrap(); }}\n");
    member("util", "", &source);
    member("one", "test = false\n", "pub fn answer() -> u32 { 1 }\n");
    member("two", "test = false\n", "pub fn answer() -> u32 { 2 }\n");
    let source = "#[test] fn adds() { assert_eq!(one::answer() + two::answer(), 3); }\n";
    member("both", "[deps]\none = true\ntwo = true\n", source);
    let built = bounded(&mut tests.command(&["build", "--profile", "test", "-p", "one", "--kind", "lib"]));
    assert_eq!(
        built.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    tests.write("one/src/lib.rs", "pub fn answer() -> u32 { 2 - 1 }\n");
    // A compile needs one of the two claims of `-j 2`, and the libraries hold both. So the harness of `util` exists first.
    let built = bounded(&mut tests.command(&["test", "-p", "util", "--no-run"]));
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(0), "{stderr}");
    let mut libraries = planned(&tests, "both");
    libraries.retain(|unit| unit.get("test") == &Json::Bool(false));
    let compiles = libraries.iter().map(|unit| Unit {
        key: unit.get("id").text().parse().unwrap(),
        work: Work::Compile,
    });
    seed_peaks(&tests, compiles);

    let holder = Scratch::new("compile-beside-tests");
    let mut gate = Gate::new(&holder);
    let mut build = reaped::Reaped(Some(holder.command(&["build", "-j", "1"]).spawn().unwrap()));
    gate.reached();
    let log = tests.0.join("log.jsonl");
    let mut command = tests.command(&["--format", "json", "test", "-j", "2"]);
    command.stdout(fs::File::create(&log).unwrap());
    let mut test = reaped::Reaped(Some(command.spawn().unwrap()));
    started(test.0.as_mut().unwrap(), &ran);
    gate.open();
    for child in [&mut build, &mut test] {
        let status = super::exit_of(child.0.take().unwrap(), "the released command");
        assert_eq!(status.code(), Some(0));
    }
    let log = fs::read_to_string(log).unwrap();
    for name in ["one", "two"] {
        assert!(log.contains(&format!(r#""crate":"{name}","reason":"memory""#)), "{log}");
    }
}

/// Two worktrees can each run a case on local CPU quota. Each case keeps its machine memory until native cleanup.
/// An exclusive benchmark must see both holders and must acquire both case locks after one exit and one cancellation.
#[test]
fn own_machine_live_test_memory_survives_cpu_handoff_and_cancel() {
    use std::time::{Duration, Instant};

    let left = Scratch::new("case-memory-left");
    let right = Scratch::new("case-memory-right");
    let probe = Scratch::new("case-memory-probe");
    let start = |fixture: &Scratch| {
        fixture.write(
            "util/subrosa.toml",
            "[package]\nname = \"util\"\n[crates.util]\nkind = \"lib\"\ndoctest = false\n",
        );
        let [lock, ready, release] = ["held", "ready", "release"].map(|name| fixture.0.join(name));
        fixture.write(
            "util/src/lib.rs",
            &format!(
                "#[test] fn holds() {{\n    let lock = std::fs::File::create({lock:?}).unwrap();\n    \
                 lock.lock().unwrap();\n    std::fs::write({ready:?}, []).unwrap();\n    \
                 let end = std::time::Instant::now() + std::time::Duration::from_secs(60);\n    \
                 while !std::path::Path::new({release:?}).exists() {{\n        assert!(std::time::Instant::now() < end);\n        \
                 std::thread::sleep(std::time::Duration::from_millis(10));\n    }}\n}}\n"
            ),
        );
        let mut test = fixture.command(&["test", "-p", "util", "-j", "1"]);
        let mut child = reaped::Reaped(Some(test.spawn().unwrap()));
        started(child.0.as_mut().unwrap(), &ready);
        child
    };
    let mut first = start(&left);
    let mut second = start(&right);
    let locks = [left.0.join("held"), right.0.join("held")];
    probe.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n[crates.probe]\nkind = \"bench\"\npath = \"probe.rs\"\nharness = false\n",
    );
    probe.write(
        "util/probe.rs",
        &format!(
            "fn main() {{ for path in {locks:?} {{ std::fs::File::open(path).unwrap().try_lock().unwrap(); }} }}\n"
        ),
    );
    let log = probe.0.join("waiting.jsonl");
    let mut command = probe.command(&["--format", "json", "bench", "-p", "util"]);
    let mut bench = reaped::Reaped(Some(command.stdout(fs::File::create(&log).unwrap()).spawn().unwrap()));
    let holders =
        [&first, &second].map(|child| format!("process {} holds 0 CPU slots and ", child.0.as_ref().unwrap().id()));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let notes = fs::read_to_string(&log).unwrap();
        if holders.iter().all(|holder| notes.contains(holder)) {
            break;
        }
        assert_eq!(bench.0.as_mut().unwrap().try_wait().unwrap(), None, "{notes}");
        assert!(Instant::now() < deadline, "{notes}");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        kill(&admission_service()),
        "the waiting benchmark must recover both case leases"
    );
    fs::write(left.0.join("release"), []).unwrap();
    assert_eq!(
        super::exit_of(first.0.take().unwrap(), "the released case").code(),
        Some(0)
    );
    second.0.as_mut().unwrap().kill().unwrap();
    assert!(!second.0.take().unwrap().wait().unwrap().success());
    assert_eq!(
        super::exit_of(bench.0.take().unwrap(), "the exclusive probe").code(),
        Some(0)
    );
}

/// Contract (`SUBROSA_ADMISSION`, `src/sys/rt/machine.rs`): a command that names another admission root waits for no
/// command of this one, and sees none of them. Catches one root that each command of the user shares, so that a bench
/// that holds the whole machine makes each other command wait (SR5029). Oracle: while an exclusive bench in another
/// root holds each CPU slot, a build in the root of this checkout passes with no SR5029.
#[test]
fn a_command_of_another_admission_root_waits_for_no_command_of_this_one() {
    let holder = Scratch::new("root-holder");
    let (begun, release) = (holder.0.join("started"), holder.0.join("release"));
    holding(&holder, &begun, &release);
    let (variable, _) = scratch::admission().unwrap();
    let other = holder.0.parent().unwrap().join("m");
    let mut bench = reaped::Reaped(Some(holder.command(&["bench"]).env(variable, &other).spawn().unwrap()));
    started(bench.0.as_mut().unwrap(), &begun);
    let built = bounded(&mut Scratch::new("root-builder").command(&["build"]));
    fs::write(&release, "").unwrap();
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(0), "{stderr}");
    assert!(!stderr.contains("SR5029"), "{stderr}");
    assert_eq!(bench.0.take().unwrap().wait().unwrap().code(), Some(0));
}

/// Contract (`SUBROSA_ADMISSION`, `src/sys/rt/machine/unix.rs`): a root whose endpoint paths do not fit the address of
/// a socket fails the command at once with SR5023, which names the variable, the directory, and the bytes that fit.
/// Catches a command that takes each failed connect for a service that does not listen yet, waits, and names no
/// variable. Oracle: `sockaddr_un` holds a path of 104 bytes on macOS and of 108 on Linux, so a root of 120 bytes fits
/// on neither.
#[cfg(unix)]
#[test]
fn an_admission_root_too_long_for_a_socket_fails_at_once() {
    let scratch = Scratch::new("root-long");
    let (variable, _) = scratch::admission().unwrap();
    let root = format!("/tmp/{}", "a".repeat(115));
    let built = bounded(scratch.command(&["build"]).env(variable, &root));
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!(built.status.code(), Some(1), "{stderr}");
    let named = "`SUBROSA_ADMISSION` names a directory too long for a socket of this host";
    assert!(stderr.contains("error[SR5023]") && stderr.contains(named), "{stderr}");
    assert!(stderr.contains(&format!("bytes: `{root}`")), "{stderr}");
    assert!(
        !Path::new(&root).exists(),
        "the command made the directory of a root that it refused"
    );
}

/// Contract: the admission service keeps a client that reads its replies late, as a client on a busy host does. A fetch
/// asks for a slot for each index file that waits, and cancels when another grant reads that file. Catches a bound on
/// the replies that such a client reaches: the service then closes the connection, and the command fails with SR6006
/// or SR5023. Oracle: one request holds each CPU slot, and 2,048 requests wait and end while the client reads nothing.
/// After the slots come back, the next request gets its grant. Unix only: the test needs the socket of the service.
#[cfg(unix)]
#[test]
fn own_machine_a_client_that_reads_its_replies_late_keeps_its_connection() {
    use std::io::{Read, Write};
    use std::os::unix::{fs::OpenOptionsExt, net::UnixStream};
    use subrosa::format::admission::{self, Class, Demand, Message};

    let scratch = Scratch::new("late-client");
    let queried = bounded(&mut scratch.command(&["query"]));
    let stderr = String::from_utf8_lossy(&queried.stderr);
    assert_eq!(queried.status.code(), Some(0), "{stderr}");
    let namespace = admission_namespaces().remove(0);
    let row = 7;
    let mut private = fs::File::options();
    let lease = (private.write(true).create(true).mode(0o600))
        .open(namespace.join(format!("root-{row:04}.lock")))
        .unwrap();
    lease.lock().unwrap();
    let mut service = UnixStream::connect(namespace.join("control.sock")).unwrap();
    service
        .set_read_timeout(Some(std::time::Duration::from_secs(20)))
        .unwrap();
    let mut replies = service.try_clone().unwrap();
    let mut send = |message| {
        let bytes = admission::write(&message).unwrap();
        let size = u32::try_from(bytes.len()).unwrap().to_le_bytes();
        service.write_all(&[&size[..], &bytes].concat()).unwrap();
    };
    let mut reply = || {
        let mut size = [0; 4];
        replies.read_exact(&mut size).unwrap();
        let mut bytes = vec![0; usize::try_from(u32::from_le_bytes(size)).unwrap()];
        replies.read_exact(&mut bytes).unwrap();
        admission::read(&bytes).unwrap()
    };
    let demand = |cores| Demand {
        cores,
        memory: 0,
        priority: 0,
        class: Class::Ordinary,
        unit: None,
    };
    send(Message::Hello(std::process::id(), row, false));
    let Message::Welcome(cores, ..) = reply() else {
        panic!("the service must welcome the client");
    };
    send(Message::Ask(0, demand(cores)));
    while !matches!(reply(), Message::Granted(0, ..)) {}
    for request in 1..=2048 {
        send(Message::Ask(request, demand(1)));
        send(Message::Cancelled(request));
    }
    send(Message::Returned(0));
    send(Message::Ask(2049, demand(1)));
    while !matches!(reply(), Message::Granted(2049, ..)) {}
}

/// Contract: the admission service waits ten minutes for its next client, and exits at once when its namespace
/// directory goes. Catches a service that exits two seconds after its last client, so that most commands start one.
/// Also catches a service or a named wake object that outlives the removal of its root.
/// The private refund pipe must lose its name with the directory. Oracle: a query in a new admission
/// root starts one service. A second query three seconds later finds the same one service. After the test removes the
/// root, the process ends within ten seconds. Unix only: Windows removes no namespace whose service runs.
#[cfg(unix)]
#[test]
fn own_machine_the_admission_service_waits_for_its_next_client_and_ends_with_its_root() {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};

    let scratch = Scratch::new("idle-service");
    let (_, root) = scratch::admission().unwrap();
    let query = || {
        let queried = bounded(&mut scratch.command(&["query"]));
        assert_eq!(
            queried.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&queried.stderr)
        );
    };
    query();
    let first = admission_services(&root);
    assert_eq!(first.len(), 1, "{first:?}");
    let [namespace]: [PathBuf; 1] = admission_namespaces().try_into().unwrap();
    let pipe = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(namespace.join("refund"))
        .unwrap();
    let named = pipe.metadata().unwrap();
    assert!(named.file_type().is_fifo());
    assert_eq!(named.mode() & 0o777, 0o600);
    std::thread::sleep(std::time::Duration::from_secs(3));
    query();
    assert_eq!(admission_services(&root), first);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(pipe.metadata().unwrap().nlink(), 0);
    let start = std::time::Instant::now();
    while !admission_services(&root).is_empty() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "the service of a removed root runs"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn admission_services(root: &Path) -> Vec<String> {
    (scratch::admission_services().unwrap().into_iter())
        .filter(|(_, at)| at == root)
        .map(|(process, _)| process.to_string())
        .collect()
}

/// The process ID of the one machine admission service of the admission root of this test. Waits while no service, or
/// more than one, runs: a client that takes over starts the next service at once.
fn admission_service() -> String {
    let (_, root) = scratch::admission().unwrap();
    let start = std::time::Instant::now();
    loop {
        let services = admission_services(&root);
        if let [service] = &services[..] {
            return service.clone();
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(60), "{services:?}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Kills the process `process` at once, so no drop and no cleanup of its own runs. Gives whether the kill succeeded.
fn kill(process: &str) -> bool {
    #[cfg(unix)]
    let killed = Command::new("kill").args(["-KILL", process]).status();
    #[cfg(windows)]
    let killed = Command::new("taskkill").args(["/F", "/PID", process]).status();
    killed.unwrap().success()
}

/// Kills the machine admission service of this test, then waits for the next one, which a waiting client starts when it
/// takes over.
fn kill_admission_service() {
    let ended = admission_service();
    kill(&ended);
    let start = std::time::Instant::now();
    while admission_service() == ended {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(60),
            "the service {ended} does not end"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// The bench `hold` of `util` in `scratch`, which writes `started` and holds each CPU slot of the machine, as an
/// exclusive bench does, until `release` exists.
fn holding(scratch: &Scratch, started: &Path, release: &Path) {
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.hold]\nkind = \"bench\"\npath = \"hold.rs\"\nharness = false\n",
    );
    let bench = format!(
        "fn main() {{\n    std::fs::write({started:?}, \"\").unwrap();\n    \
         let start = std::time::Instant::now();\n    while !std::path::Path::new({release:?}).exists() {{\n        assert!(start.elapsed().as_secs() < 300, \"the test did not release the fixture\");\n        \
         std::thread::sleep(std::time::Duration::from_millis(10));\n    }}\n}}\n"
    );
    scratch.write("util/hold.rs", &bench);
}

/// Waits until `child` writes `started`. Fails when it ends first, or after a minute, so a wait that never ends gives
/// the machine back through the drop of the child.
fn started(child: &mut std::process::Child, started: &Path) {
    let start = std::time::Instant::now();
    while !started.exists() {
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "the bench ends before it holds the machine"
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(60),
            "the bench does not start"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Contract: a bench that waits for the machine stops no other command and no flush. So a command that holds a CPU
/// slot while it waits for another command, which needs grants, passes, and the bench then runs. Catches a queue that,
/// after eight grants, stops each new grant until the machine drains: each command then waits forever. Also catches a
/// bench that takes its machine reservation before its CPU slots, which stops each flush while the bench waits. Also
/// catches a bench that runs beside the held compile. Oracle: the [`Gate`] holds a compile of `holder` with one CPU
/// slot, and an exclusive bench waits (SR5029). A build of nine crates, so nine grants, passes and flushes while the
/// bench waits. After the gate opens, the held build and the bench pass.
#[test]
fn own_machine_a_bench_that_waits_for_the_machine_stops_no_other_command() {
    use std::io::BufRead;

    let limit = std::time::Duration::from_secs(60);
    let holder = Scratch::new("waits-holder");
    let bench = Scratch::new("waits-bench");
    let waiter = Scratch::new("waits-waiter");
    let mut gate = Gate::new(&holder);
    let piped = std::process::Stdio::piped;
    let held = holder.command(&["build"]).stdout(piped()).stderr(piped()).spawn();
    let mut held = reaped::Reaped(Some(held.unwrap()));
    gate.reached();
    bench.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[crates.quick]\nkind = \"bench\"\npath = \"quick.rs\"\nharness = false\n",
    );
    bench.write("util/quick.rs", "fn main() {}\n");
    let benched = bench.command(&["bench"]).stdout(piped()).stderr(piped()).spawn();
    let mut benched = reaped::Reaped(Some(benched.unwrap()));
    let output = benched.0.as_mut().unwrap().stderr.take().unwrap();
    let (send, lines) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(output).lines() {
            drop(send.send(line.unwrap()));
        }
    });
    let mut stderr = Vec::new();
    while stderr.last().map(String::as_str) != Some("warning[SR5029]: work waits for machine admission: exclusive") {
        stderr.push(lines.recv_timeout(limit).unwrap_or_else(|_| panic!("{stderr:?}")));
    }
    let members: Vec<String> = (0..9).map(|index| format!("\"m{index}\"")).collect();
    let root = fs::read_to_string(waiter.0.join("subrosa.toml")).unwrap();
    waiter.write("subrosa.toml", &root.replace("\"util\", \"app\"", &members.join(", ")));
    for index in 0..9 {
        waiter.write(
            &format!("m{index}/subrosa.toml"),
            &format!("[package]\nname = \"m{index}\"\n"),
        );
        waiter.write(&format!("m{index}/src/lib.rs"), "pub fn f() {}\n");
    }
    let built = waiter.command(&["build"]).stdout(piped()).stderr(piped()).spawn();
    let mut built = reaped::Reaped(Some(built.unwrap()));
    // Waits until `child` ends, and fails with `late` after a minute.
    let ended = |child: &mut reaped::Reaped, late: &str| {
        let start = std::time::Instant::now();
        while child.0.as_mut().unwrap().try_wait().unwrap().is_none() {
            assert!(start.elapsed() < limit, "{late}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    ended(&mut built, "the build waits behind a bench that waits");
    let built = built.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(
        (built.status.code(), summary(&built)),
        (Some(0), "profile=dev · 9 compiled, 0 reused\n".to_owned()),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    // The flush of the build ends, so the waiting bench holds no reservation.
    settled(&waiter.0.join("store"));
    assert_eq!(
        benched.0.as_mut().unwrap().try_wait().unwrap(),
        None,
        "the bench ran beside the held compile"
    );
    gate.open();
    ended(&mut held, "the held build does not end");
    let held = held.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(held.status.code(), Some(0), "{}", String::from_utf8_lossy(&held.stderr));
    ended(&mut benched, "the bench does not get the machine");
    let benched = benched.0.take().unwrap().wait().unwrap();
    stderr.extend(lines.iter());
    reader.join().unwrap();
    assert_eq!(benched.code(), Some(0), "{stderr:?}");
    assert!(
        stderr
            .last()
            .is_some_and(|line| line.ends_with(" · 1 benchmark passed")),
        "{stderr:?}"
    );
}

/// The admission namespace of each boot below the admission root of this test.
fn admission_namespaces() -> Vec<PathBuf> {
    (fs::read_dir(scratch::admission().unwrap().1)
        .into_iter()
        .flatten()
        .flatten())
    .filter(|namespace| namespace.file_type().is_ok_and(|kind| kind.is_dir()))
    .map(|namespace| namespace.path())
    .collect()
}

/// The admission namespace and the ledger row of the command `process` in the directory `dir`. For a command that runs
/// in one process.
fn ledger_row(process: u32, dir: &Path) -> Option<(PathBuf, usize)> {
    find_row(process, dir, admission_namespaces())
}

fn find_row(process: u32, dir: &Path, namespaces: impl IntoIterator<Item = PathBuf>) -> Option<(PathBuf, usize)> {
    ledger_rows(process, dir, namespaces).into_iter().next()
}

/// Each row whose holder record (`root-<row>.holder`) names the process `process` in the directory `dir`, with its
/// namespace. The record of a dead root stays in its free row, and a process ID comes back, so the directory names the
/// root too. The record of a build worker names its caller, so a build that moved to a worker has two rows.
fn ledger_rows(process: u32, dir: &Path, namespaces: impl IntoIterator<Item = PathBuf>) -> Vec<(PathBuf, usize)> {
    let dir = fs::canonicalize(dir).unwrap();
    let names =
        |(holder, _, at): (u32, String, PathBuf)| holder == process && fs::canonicalize(at).is_ok_and(|at| at == dir);
    let mut rows = Vec::new();
    for namespace in namespaces {
        for entry in fs::read_dir(&namespace).into_iter().flatten().flatten() {
            let name = entry.file_name().into_string().unwrap_or_default();
            let row = name.strip_prefix("root-").and_then(|row| row.strip_suffix(".holder"));
            let Some(row) = row.and_then(|row| row.parse().ok()) else {
                continue;
            };
            let record = fs::read(entry.path()).unwrap_or_default();
            if subrosa::format::admission::holder_read(&record).is_some_and(names) {
                rows.push((namespace.clone(), row));
            }
        }
    }
    rows
}

/// Reads only the requested words. The Linux ledger has a sparse section for deep cgroup hierarchies.
fn ledger_words<const N: usize>(file: &mut fs::File, at: u64) -> [u64; N] {
    use std::io::{Read as _, Seek as _, SeekFrom};
    file.seek(SeekFrom::Start(at)).unwrap();
    std::array::from_fn(|_| {
        let mut bytes = [0; 8];
        file.read_exact(&mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    })
}

/// A reclaimed row holds zero credits and zero controllers.
fn credits(namespace: &Path, row: usize) -> [u64; 4] {
    let mut file = fs::File::open(namespace.join("ledger")).unwrap();
    ledger_words(&mut file, (subrosa::format::admission::LEDGER_HEADER + row * 64) as u64)
}

/// The slot rows follow the 4096 root rows. Each 64-byte slot starts with its estimate, holder, and observed footprint.
fn grants(namespace: &Path, row: usize) -> Vec<(u64, u64)> {
    let mut file = fs::File::open(namespace.join("ledger")).unwrap();
    let slots = (subrosa::format::admission::LEDGER_HEADER + 4096 * 64) as u64;
    let [rows] = ledger_words(&mut file, 24);
    (0..rows)
        .filter_map(|slot| {
            let [estimate, holder, observed] = ledger_words(&mut file, slots + slot * 64);
            (holder == row as u64 + 1).then_some((estimate, observed))
        })
        .collect()
}

/// Holds a real case until the service records a positive footprint. Short cases can finish between samples.
fn measured_case(command: &mut Command, fixture: &Scratch, began: &Path, release: &Path, root: &Path) -> PathBuf {
    use std::time::{Duration, Instant};
    let mut run = reaped::Reaped(Some(command.spawn().unwrap()));
    let child = run.0.as_mut().unwrap();
    started(child, began);
    let namespaces = fs::read_dir(root).unwrap().map(|entry| entry.unwrap().path());
    let (namespace, row) = find_row(child.id(), &fixture.0, namespaces).expect("the warm case owns a native row");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !grants(&namespace, row).iter().any(|&(_, observed)| observed > 0) {
        assert!(Instant::now() < deadline, "the live case has no footprint");
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::write(release, []).unwrap();
    assert_eq!(
        super::exit_of(run.0.take().unwrap(), "the measured warm case").code(),
        Some(0)
    );
    namespace
}

/// Cases of one binary have separate native charges. A delegated command stays in its caller's charge.
/// The heavy case holds 32 MiB while its nested build script holds 128 MiB in another process group.
/// On a multicore host a second case holds 16 MiB. Its exit must release only its own charge.
#[test]
fn own_machine_overlapping_cases_charge_nested_memory_once() {
    use super::pinned;
    use std::time::{Duration, Instant};

    const MIB: u64 = 1 << 20;
    let outer = Scratch::new("nested-case-memory");
    let inner = Scratch::new("nested-case-memory-inner");
    outer.root(&["util"], "\n[test]\ntimeout = 90\n");
    outer.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n[crates.util]\nkind = \"lib\"\ndoctest = false\n",
    );
    let [armed, light, done] = ["armed", "light", "release-light"].map(|name| outer.0.join("store").join(name));
    let [heavy, release] = ["heavy", "release-heavy"].map(|name| inner.0.join("store").join(name));
    let parallel = std::thread::available_parallelism().unwrap().get() > 1;
    let warm = outer.0.join("store/warm");
    let release_warm = outer.0.join("store/release-warm");
    let support = r#"
fn fill(mib: usize) -> Vec<u8> {
    let mut bytes = vec![0; mib << 20];
    for page in bytes.chunks_mut(4096) { page[0] = 1; }
    bytes
}
fn hold(ready: &str, release: &str) {
    std::fs::write(ready, []).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !std::path::Path::new(release).exists() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
"#;
    inner.write(
        "util/build.rs",
        &format!(
            "{support}\nfn main() {{ let bytes = fill(128); hold({heavy:?}, {release:?}); std::hint::black_box(bytes); }}"
        ),
    );
    let mut args = vec!["--set".to_owned(), format!("store={}", inner.0.join("store").display())];
    for (key, value) in pinned::keys(pinned::channel(), pinned::sysroot()) {
        args.extend(["--set".to_owned(), format!("{key}={value}")]);
    }
    args.push("check".to_owned());
    let sr = crate::support::executable();
    let pidfile = outer.0.join("store/nested-pid");
    let dir = &inner.0;
    outer.write(
        "util/src/lib.rs",
        &format!(
            r#"{support}
#[test] fn heavy() {{
    if !std::path::Path::new({armed:?}).exists() {{ hold({warm:?}, {release_warm:?}); return; }}
    let bytes = fill(32);
    let mut nested = std::process::Command::new({sr:?}).args({args:?}).current_dir({dir:?})
        .env_remove("SUBROSA_JOBSERVER").env_remove("CARGO_MAKEFLAGS").env_remove("MAKEFLAGS").spawn().unwrap();
    std::fs::write({pidfile:?}, nested.id().to_string()).unwrap();
    assert!(nested.wait().unwrap().success());
    std::hint::black_box(bytes);
}}
#[test] fn light() {{
    if !std::path::Path::new({armed:?}).exists() {{ return; }}
    let bytes = fill(16);
    if {parallel} {{ hold({light:?}, {done:?}); }}
    std::hint::black_box(bytes);
}}
"#
        ),
    );
    let args = ["--format", "json", "test", "-p", "util", "-j", "2"];
    let namespace = measured_case(
        &mut outer.command(&args),
        &outer,
        &warm,
        &release_warm,
        &scratch::admission().unwrap().1,
    );
    fs::write(armed, []).unwrap();
    let log = outer.0.join("verify.jsonl");
    let mut command = outer.command(&args);
    let mut run = reaped::Reaped(Some(
        command
            .arg("--verify-reuse")
            .stdout(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    ));
    let child = run.0.as_mut().unwrap();
    started(child, &heavy);
    if parallel {
        started(child, &light);
    }
    let (_, row) = find_row(child.id(), &outer.0, [namespace.clone()]).expect("the live test command owns a row");
    let wait_for = |count: usize, minimum: u64| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut live = grants(&namespace, row);
            live.sort_by_key(|&(_, observed)| observed);
            if live.len() == count && live.last().is_some_and(|&(_, observed)| observed >= minimum) {
                return live;
            }
            assert!(
                Instant::now() < deadline,
                "expected {count} case charges with a peak of at least {minimum}, saw {live:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let concurrent = wait_for(1 + usize::from(parallel), 160 * MIB);
    let nested_pid = fs::read_to_string(pidfile).unwrap().parse().unwrap();
    let (nested_namespace, nested_row) =
        ledger_row(nested_pid, &inner.0).expect("the nested command registers its runtime");
    assert_eq!(nested_namespace, namespace);
    assert!(
        grants(&namespace, nested_row).is_empty(),
        "the nested action acquired a second native grant"
    );
    let &(estimate, peak) = concurrent.last().unwrap();
    assert!(
        peak > estimate,
        "the 160 MiB case must grow beyond its own warm estimate: {concurrent:?}"
    );
    if parallel {
        assert!(
            concurrent[0].1 >= 16 * MIB,
            "the light case has its own 16 MiB charge: {concurrent:?}"
        );
        fs::write(done, []).unwrap();
        wait_for(1, 160 * MIB);
    }
    fs::write(release, []).unwrap();
    assert_eq!(
        super::exit_of(run.0.take().unwrap(), "both verified cases").code(),
        Some(0)
    );
    assert!(
        grants(&namespace, row).is_empty(),
        "the completed cases still hold memory"
    );
    let output = fs::read_to_string(log).unwrap();
    assert_eq!(
        super::case_outcomes(&output),
        ["util heavy passed", "util light passed"],
        "{output}"
    );
}

/// Contract: the ledger counts the grant of an action by the footprint of its process tree, which its root samples,
/// and the slot row clears when the action ends. So a unit that grows past its estimate keeps later work out while it
/// runs. Catches a ledger that holds only the estimate of each grant: the service then starts more work than the
/// memory of the machine holds, or each estimate must cover the heaviest unit. Oracle: the build script of `util`
/// fills 768 MiB, more than the 640 MiB of a unit with no sample, and waits. A slot row of the build then holds a
/// footprint of 768 MiB or more. After the build, neither its first process nor its worker holds a slot.
#[test]
fn own_machine_the_ledger_follows_the_footprint_of_a_running_action() {
    const FILLED: u64 = 768 << 20;
    let scratch = Scratch::new("machine-footprint");
    // The script looks for `release` below the store, which its trace leaves out. A path of the workspace that changes
    // while the script runs fails the build (SR5032).
    let (begun, release) = (scratch.0.join("started"), scratch.0.join("store/release"));
    let script = format!(
        "fn main() {{\n    let mut filled = vec![0u8; {FILLED}];\n    for page in filled.chunks_mut(4096) {{\n        \
         page[0] = 1;\n    }}\n    std::hint::black_box(&filled);\n    std::fs::write({begun:?}, \"\").unwrap();\n    \
         let start = std::time::Instant::now();\n    while !std::path::Path::new({release:?}).exists() {{\n        \
         assert!(start.elapsed().as_secs() < 300, \"the test did not release the fixture\");\n        \
         std::thread::sleep(std::time::Duration::from_millis(10));\n    }}\n}}\n"
    );
    scratch.write("util/build.rs", &script);
    let mut build = reaped::Reaped(Some(scratch.command(&["build"]).spawn().unwrap()));
    let child = build.0.as_mut().unwrap();
    started(child, &begun);
    let rows = ledger_rows(child.id(), &scratch.0, admission_namespaces());
    let held = || -> Vec<_> {
        (rows.iter())
            .flat_map(|(namespace, row)| grants(namespace, *row))
            .collect()
    };
    let start = std::time::Instant::now();
    while held().iter().all(|&(_, footprint)| footprint < FILLED) {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "the ledger holds {:?} for a tree of {FILLED} bytes in the rows {rows:?}",
            held()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    fs::write(&release, "").unwrap();
    assert_eq!(build.0.take().unwrap().wait().unwrap().code(), Some(0));
    let start = std::time::Instant::now();
    while !held().is_empty() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "the root that ended still holds {:?}",
            held()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Contract: a client that took over admission, and then dies, gives back its row of the ledger and its CPU slots. The
/// service that it reached never had its lifetime connection, so the lifetime lease of the row (`root-<row>.lock`)
/// decides the reclaim. Catches a service that reclaims only the row of a lifetime connection: the credits of the dead
/// client then stay reserved. Oracle: `client` charges its row, the test kills the service, and `client` takes over.
/// The test kills `client` while the bench of `holder` holds each slot. The service clears the row and keeps its
/// holder record, which a root that takes the row replaces. So the words of the row become 0 while the record still
/// names `client`. A next exclusive bench then passes.
#[test]
fn own_machine_a_client_that_took_over_admission_and_died_gives_back_its_row_and_its_slots() {
    let holder = Scratch::new("takeover-holder");
    let client = Scratch::new("takeover-client");
    let (held, release) = (holder.0.join("started"), holder.0.join("release"));
    let (granted, ended) = (client.0.join("started"), client.0.join("release"));
    holding(&holder, &held, &release);
    holding(&client, &granted, &ended);
    // Whether the next service gave back the row of the dead `client`. False when another root took the row first.
    let tried = || {
        let mut bench = reaped::Reaped(Some(holder.command(&["bench"]).spawn().unwrap()));
        started(bench.0.as_mut().unwrap(), &held);
        let mut taker = reaped::Reaped(Some(client.command(&["bench"]).spawn().unwrap()));
        let process = taker.0.as_ref().unwrap().id();
        let mut row: Option<(PathBuf, usize)> = None;
        while row
            .as_ref()
            .is_none_or(|(namespace, at)| credits(namespace, *at) == [0; 4])
        {
            assert_eq!(
                taker.0.as_mut().unwrap().try_wait().unwrap(),
                None,
                "the bench of `client` ends"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
            row = row.or_else(|| ledger_row(process, &client.0));
        }
        let row = row.unwrap();
        kill_admission_service();
        fs::write(&release, "").unwrap();
        assert_eq!(bench.0.take().unwrap().wait().unwrap().code(), Some(0));
        started(taker.0.as_mut().unwrap(), &granted);
        let (namespace, at) = &row;
        assert!(kill(&process.to_string()));
        drop(taker.0.take().unwrap().wait());
        fs::write(&ended, "").unwrap();
        let start = std::time::Instant::now();
        loop {
            if ledger_row(process, &client.0).as_ref() != Some(&row) {
                return false;
            }
            if credits(namespace, *at) == [0; 4] {
                std::thread::sleep(std::time::Duration::from_millis(500));
                return ledger_row(process, &client.0).as_ref() == Some(&row);
            }
            assert!(
                start.elapsed() < std::time::Duration::from_secs(60),
                "the row of a dead client stays reserved"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    assert!(tried(), "another root took the row of the dead client");
    fs::remove_file(&held).unwrap();
    let next = holder.sr(&["bench"]);
    assert_eq!(next.status.code(), Some(0));
    assert!(held.exists());
}

/// Contract: a command whose admission service ends before it welcomes the command reaches the next service, and
/// passes. Catches a start that fails with SR5023. Also catches a command that gives up while the endpoint of a killed
/// service still takes connections: Linux closes the newest descriptor of a process first, so its connections end
/// before its endpoint. Oracle: the test plays that service. It closes the first connection of a query, and then its
/// endpoint and the second connection. Unix only: `std` makes no named pipe of Windows.
#[cfg(unix)]
#[test]
fn own_machine_a_command_whose_service_ends_before_its_welcome_reaches_the_next_one() {
    let scratch = Scratch::new("start-reach");
    assert_eq!(scratch.sr(&["query"]).status.code(), Some(0));
    scratch::end_services(&scratch::admission().unwrap().1).unwrap();
    let endpoint = admission_namespaces()[0].join("control.sock");
    fs::remove_file(&endpoint).unwrap();
    let service = std::os::unix::net::UnixListener::bind(endpoint).unwrap();
    std::thread::spawn(move || {
        drop(service.accept().unwrap());
        let second = service.accept().unwrap();
        drop(service);
        drop(second);
    });
    let queried = bounded(&mut scratch.command(&["query"]));
    let stderr = String::from_utf8_lossy(&queried.stderr);
    assert_eq!(queried.status.code(), Some(0), "{stderr}");
}

/// Contract: a command below the process of a scope with no owner runs as any other command, also while another command
/// asks about that scope. It removes the name of the scope, which a later process with this ID would find. Catches a
/// question that takes the lock of the owner: two commands of one shell or CI job then fail with SR5023. Oracle: the
/// lock and the name that a killed command leaves, and a shared lock as the question of another command takes it. Windows
/// looks up each process above a command. Unix looks up its process group, which all tests of `cargo test` share. So the
/// command joins a new group.
#[test]
fn a_command_below_the_process_of_a_dead_scope_runs() {
    let scratch = Scratch::new("dead-scope");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let version = format!("-v{}", subrosa::format::admission::WIRE);
    let namespace = (admission_namespaces().into_iter())
        .find(|dir| dir.to_string_lossy().ends_with(&version))
        .unwrap();
    let mut build = scratch.command(&["build"]);
    #[cfg(windows)]
    let process = std::process::id();
    #[cfg(unix)]
    let (process, _leader) = {
        use std::os::unix::process::CommandExt;
        let leader = Command::new("/bin/sleep").arg("600").process_group(0).spawn().unwrap();
        build.process_group(leader.id().cast_signed());
        (leader.id(), reaped::Reaped(Some(leader)))
    };
    let name = format!("jobserver-0-0-{process:x}-0");
    let (scope, tree) = (namespace.join(&name), namespace.join(format!("tree-{process}")));
    fs::create_dir_all(&scope).unwrap();
    let question = fs::File::create(scope.join("owner.lock")).unwrap();
    question.lock_shared().unwrap();
    fs::write(&tree, &name).unwrap();
    let built = build.output().unwrap();
    let left = tree.exists();
    drop(question);
    fs::remove_dir_all(&scope).unwrap();
    let stderr = String::from_utf8_lossy(&built.stderr);
    assert_eq!((built.status.code(), left), (Some(0), false), "{stderr}");
}

/// Contract: a client that connects and closes at once ends no service. A lookup of the pipe is such a client, as
/// `File.Exists` makes it. Catches a service that exits when the client closes before the service waits for it: each
/// command then waits ten seconds for a service, and fails with SR5023. Oracle: one process serves before and after
/// 2,000 such clients. Windows only: a Unix socket keeps such a client in its queue.
#[cfg(windows)]
#[test]
fn own_machine_a_client_that_closes_at_once_ends_no_service() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let scratch = Scratch::new("closed-client");
    assert_eq!(scratch.sr(&["query"]).status.code(), Some(0));
    let service = admission_service();
    let [namespace] = admission_namespaces().try_into().unwrap();
    let pipe = control_pipe(&namespace);
    let clients = AtomicUsize::new(0);
    let start = std::time::Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while clients.load(Ordering::Relaxed) < 2_000 {
                    if fs::File::options().read(true).write(true).open(&pipe).is_ok() {
                        clients.fetch_add(1, Ordering::Relaxed);
                    }
                    assert!(
                        start.elapsed() < std::time::Duration::from_secs(60),
                        "{clients:?} clients"
                    );
                }
            });
        }
    });
    assert_eq!(admission_service(), service);
    assert_eq!(scratch.sr(&["query"]).status.code(), Some(0));
}

/// A stopped service, which its drop kills. It takes no connection from its queue and answers nothing.
#[cfg(unix)]
struct Stopped(String);

#[cfg(unix)]
impl Stopped {
    /// Stops the process `service`. Gives none when it is gone.
    fn new(service: String) -> Option<Self> {
        let stopped = Command::new("kill").args(["-STOP", &service]).status();
        stopped.unwrap().success().then_some(Self(service))
    }

    fn alive(&self) -> bool {
        let found = Command::new("kill").args(["-0", &self.0]).status();
        found.unwrap().success()
    }
}

#[cfg(unix)]
impl Drop for Stopped {
    fn drop(&mut self) {
        kill(&self.0);
    }
}

/// Cancelling a command during registration leaves the service available to the next command that uses its root row.
/// Both queries reach the stopped service. The survivor must complete with the original service after it resumes.
#[cfg(unix)]
#[test]
fn own_machine_cancelling_a_registration_keeps_the_service_for_the_next_command() {
    let scratch = Scratch::new("cancel-registration");
    assert_eq!(scratch.sr(&["query"]).status.code(), Some(0));
    let service = Stopped::new(admission_service()).expect("the original service runs");
    let register = |name: &str| {
        let log = scratch.0.join(name);
        let query = scratch
            .command(&["query"])
            .stdout(std::process::Stdio::null())
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let id = query.id();
        let mut query = reaped::Reaped(Some(query));
        super::await_until(|| ledger_row(id, &scratch.0).is_some(), query.0.as_mut().unwrap(), &log);
        query
    };
    let mut cancelled = register("cancelled.log");
    let row = ledger_row(cancelled.0.as_ref().unwrap().id(), &scratch.0).unwrap();
    cancelled.0.as_mut().unwrap().kill().unwrap();
    assert!(!cancelled.0.take().unwrap().wait().unwrap().success());
    let mut next = register("next.log");
    assert_eq!(ledger_row(next.0.as_ref().unwrap().id(), &scratch.0), Some(row));
    assert!(
        Command::new("kill")
            .args(["-CONT", &service.0])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        super::exit_of(next.0.take().unwrap(), "the surviving query").code(),
        Some(0),
        "{}",
        fs::read_to_string(scratch.0.join("next.log")).unwrap()
    );
    assert_eq!(
        admission_service(),
        service.0,
        "one cancelled registration replaced the service"
    );
}

/// Contract: a command can lose its admission service during the flush handoff of its operation. It reaches the next
/// service once more, hands off there, and passes. Catches a handoff that fails with SR5002 when the service ends
/// before its answer. Also catches an action that waits for the answer to the spare request of its child jobserver,
/// which a host with many cores opens: the build does not reach its handoff. Oracle: the [`Gate`] holds the last
/// compile, and the test stops the service there. The build writes `ended` in its mark and waits for the answer to its
/// handoff, and the test kills the service. The build exits 0, and its flush leaves no mark. Limit: a kill before the
/// build connects also passes with no second reach, so only a failure proves a defect. Unix only: Windows has no
/// signal that stops a process.
#[cfg(unix)]
#[test]
fn own_machine_a_command_whose_service_ends_during_its_flush_handoff_reaches_the_next_one() {
    let scratch = Scratch::new("handoff-reach");
    let mut gate = Gate::new(&scratch);
    // The compile of `util` is the last action, so the build needs no grant after the gate.
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace(", \"app\"", ""));
    let piped = std::process::Stdio::piped;
    let build = scratch.command(&["build"]).stdout(piped()).stderr(piped()).spawn();
    let mut build = reaped::Reaped(Some(build.unwrap()));
    gate.reached();
    let stopped = Stopped::new(admission_service()).expect("the service of the build runs");
    gate.open();
    let tmp = scratch.0.join("store/tmp");
    let handed = || (fs::read_dir(&tmp).into_iter().flatten().flatten()).any(|mark| mark.path().join("ended").exists());
    let start = std::time::Instant::now();
    while !handed() {
        assert_eq!(
            build.0.as_mut().unwrap().try_wait().unwrap(),
            None,
            "the build ends before its handoff"
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(60),
            "the build does not reach its handoff"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(stopped.alive(), "another process ended the stopped service");
    drop(stopped);
    let output = build.0.take().unwrap().wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    flushed::flushed(&scratch.0.join("store"));
}

/// Each pending record of a flush handoff to the service of this test whose mark is below `store`: its path and its
/// bytes, which are the bytes of the handoff message. The service keeps it until its batch ends.
pub(super) fn pending_handoffs(store: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    use subrosa::format::{
        admission::{self, Message},
        state::{Decoder, Persist},
    };
    let real = fs::canonicalize(store).unwrap();
    let mut pending = Vec::new();
    for namespace in admission_namespaces() {
        for entry in fs::read_dir(&namespace).into_iter().flatten().flatten() {
            let name = entry.file_name().into_string().unwrap_or_default();
            if !name.starts_with("flush-") || !name.ends_with(".pending") {
                continue;
            }
            let record = fs::read(entry.path()).unwrap_or_default();
            let Some(Message::Flush(_, mark, _)) = admission::read(&record) else {
                continue;
            };
            let mark = PathBuf::decode(&mut Decoder::new(&mark));
            if mark.is_some_and(|mark| mark.starts_with(store) || mark.starts_with(&real)) {
                pending.push((entry.path(), record));
            }
        }
    }
    pending
}

#[cfg(unix)]
type Control = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Control = fs::File;

/// A failed native wait wakes custody clients. The CPU slot stays locked until the guardian closes its writer.
/// A byte on the completion FIFO makes the real wait fail while the process tree can still own the slot.
#[cfg(unix)]
#[test]
fn own_machine_custody_reports_failed_cleanup_and_holds_the_slot_until_native_completion() {
    use std::{io::Write as _, time::Duration};
    use subrosa::format::admission::{Message, write};

    let scratch = Scratch::new("custody-failure");
    let pid = std::process::id();
    let (_, root) = scratch::admission().unwrap();
    let endpoint = "jobserver-0-0-0-1";
    let name = format!(
        "c-{}.sock",
        subrosa::digest::B3::of(endpoint.as_bytes()).hex().digits(24)
    );
    let log = scratch.0.join("custody.log");
    let mut server = reaped::Reaped(Some(
        super::support::sr(&scratch.0)
            .args(["--sr-custody-serve", endpoint])
            .arg(&root)
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    ));
    let socket = || {
        fs::read_dir(&root)
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path().join(&name))
            .find(|path| path.exists())
    };
    super::await_until(|| socket().is_some(), server.0.as_mut().unwrap(), &log);
    let socket = socket().unwrap();
    // The server ends after two seconds with no client, and the start of `mkfifo` can take longer on a loaded host.
    let mut guardian = Control::connect(&socket).unwrap();
    let dir = socket.parent().unwrap();
    let fifo = dir.join(format!("{endpoint}.done"));
    assert_eq!(
        Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(&fifo)
            .status()
            .unwrap()
            .code(),
        Some(0)
    );
    let mut writer = fs::File::options().read(true).write(true).open(fifo).unwrap();
    let ask = |peer: &mut Control, message| asked(peer, &write(&message).unwrap()).unwrap();
    assert_eq!(
        ask(&mut guardian, Message::Custody(pid, 0, endpoint.to_owned())),
        Message::Adopted(0)
    );
    let mut peer = Control::connect(&socket).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    assert_eq!(ask(&mut peer, Message::Hello(pid, 0, false)), Message::Adopted(0));
    assert_eq!(ask(&mut peer, Message::Granted(19, vec![0], 0)), Message::Adopted(19));
    let slot = fs::File::open(dir.join("cpu-0000.lock")).unwrap();
    // Close the connection even if the reply reader still holds a copy of the socket.
    guardian.shutdown(std::net::Shutdown::Both).unwrap();
    writer.write_all(b"x").unwrap();
    assert_eq!(
        ask(&mut peer, Message::Returned(19)),
        Message::Failed(
            19,
            format!("native cleanup of process {pid} failed: process completion carries data")
        )
    );
    assert!(matches!(slot.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
    drop(writer);
    assert_eq!(ask(&mut peer, Message::Quiesce(20)), Message::Adopted(20));
    slot.try_lock().unwrap();
}

/// A connection to the control endpoint of the service of `namespace`, as a client of the service opens it.
#[cfg(unix)]
fn control(namespace: &Path) -> Control {
    Control::connect(namespace.join("control.sock")).unwrap()
}

/// See the Unix form. A pipe is busy until the service listens for its next client.
#[cfg(windows)]
fn control(namespace: &Path) -> Control {
    let pipe = control_pipe(namespace);
    let start = std::time::Instant::now();
    loop {
        match fs::File::options().read(true).write(true).open(&pipe) {
            Ok(control) => return control,
            Err(error) => assert!(start.elapsed() < std::time::Duration::from_secs(60), "{pipe}: {error}"),
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// The control pipe of the service of `namespace`. Its name ends with the digest of the UTF-16 text of the root of
/// `namespace`, and then its boot.
#[cfg(windows)]
fn control_pipe(namespace: &Path) -> String {
    use std::os::windows::ffi::OsStrExt;
    let root: Vec<u8> = (namespace.parent().unwrap().as_os_str().encode_wide())
        .flat_map(u16::to_le_bytes)
        .collect();
    let boot = format!(
        "-{}-{}",
        subrosa::digest::B3::of(&root).hex().digits(24),
        namespace.file_name().unwrap().to_str().unwrap()
    );
    let pipes = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            r"[System.IO.Directory]::GetFiles('\\.\pipe\')",
        ])
        .output()
        .unwrap();
    let pipes = String::from_utf8(pipes.stdout).unwrap();
    (pipes.lines().map(str::trim))
        .find(|pipe| pipe.starts_with(r"\\.\pipe\tsm-") && pipe.ends_with(&boot))
        .unwrap_or_else(|| panic!("{pipes}"))
        .to_owned()
}

/// Sends the bytes `message` of one admission message on `control`, and gives the answer of the service. Fails when
/// no answer comes in a minute, so a service that says nothing does not hold the test.
fn asked(control: &mut Control, message: &[u8]) -> Option<subrosa::format::admission::Message> {
    use std::io::{Read, Write};

    let size = u32::try_from(message.len()).unwrap().to_le_bytes();
    control.write_all(&size).unwrap();
    control.write_all(message).unwrap();
    let mut reader = control.try_clone().unwrap();
    let (send, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut size = [0; 4];
        reader.read_exact(&mut size).unwrap();
        let mut answer = vec![0; usize::try_from(u32::from_le_bytes(size)).unwrap()];
        reader.read_exact(&mut answer).unwrap();
        drop(send.send(answer));
    });
    let answer = answer.recv_timeout(std::time::Duration::from_secs(60));
    subrosa::format::admission::read(&answer.expect("the service gives no answer"))
}

/// A worker survives its caller while a live reader needs its claim. A canceled caller cannot
/// retain another worker. A premature stop loses the original compile. A cycle leaks both workers.
/// The third worker's exit proves that the service handled the first disconnect before the next claim.
#[test]
fn own_machine_only_live_callers_keep_shared_claims_running() {
    use std::{io::Read, sync::mpsc, time::Duration};
    use subrosa::{
        digest::B3,
        format::admission::{Message, write},
    };

    let scratch = Scratch::new("shared-claims");
    assert_eq!(scratch.sr(&["query"]).status.code(), Some(0));
    let namespaces = admission_namespaces();
    let namespace = namespaces
        .iter()
        .find(|path| {
            fs::File::options()
                .read(true)
                .write(true)
                .open(path.join("service.lock"))
                .is_ok_and(|file| matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock)))
        })
        .expect("the running service holds its namespace lock");
    let change = |peer: &mut Control, message| {
        assert_eq!(asked(peer, &write(&message).unwrap()), Some(message));
    };
    let start = |name: &[u8]| {
        let id = B3::of(name);
        let mut caller = control(namespace);
        change(&mut caller, Message::Caller(id));
        let mut worker = control(namespace);
        change(&mut worker, Message::Worker(id));
        (caller, worker)
    };
    let stopped = |mut peer: Control| {
        let (sent, answer) = mpsc::channel();
        std::thread::spawn(move || {
            sent.send(peer.read(&mut [0])).unwrap();
        });
        let end = answer.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            matches!(end, Ok(0)) || matches!(&end, Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe),
            "{end:?}"
        );
    };
    let (owner, mut first) = start(b"first");
    let (reader, mut second) = start(b"reader");
    let (other, mut third) = start(b"other");
    let shared = B3::of(b"shared");
    let extra = B3::of(b"extra");
    change(&mut first, Message::Need(shared));
    change(&mut first, Message::Hold(shared));
    change(&mut second, Message::Need(shared));
    change(&mut third, Message::Need(extra));
    change(&mut third, Message::Hold(extra));
    change(&mut first, Message::Need(extra));
    drop(other);
    drop(owner);
    stopped(third);
    change(&mut first, Message::Release(extra));
    change(&mut first, Message::Need(B3::of(b"next")));
    drop(reader);
    stopped(second);
    stopped(first);
}

/// Contract: a process that a command runs before its plan, such as a probe of rustc, takes the next free CPU slot, also
/// when the action of another command waits. Catches a probe with the last place in the queue: eight other grants pass
/// before each probe, so beside a build the first answer of an editor passes its limit of five seconds.
/// Oracle: a client of the service holds each slot. A second client listens, and the service tells it when the probe
/// waits. The next request of the first client then waits too, with the shortest critical path above zero. The first
/// client gives back one slot. When its request gets that slot, a probe has left its note in the new store.
#[test]
fn own_machine_a_probe_goes_before_each_waiting_action() {
    use subrosa::format::admission::{Class, Demand, Message, write};

    let scratch = Scratch::new("probe-first");
    // The first command starts the service, and it leaves its notes in another store.
    assert_eq!(scratch.sr_in("other", &["build", "--plan"]).0, Some(0));
    let [namespace] = admission_namespaces().try_into().unwrap();
    // The service welcomes a client whose row has a held lock. The first command made the lock file of the first row.
    let row = fs::File::open(namespace.join("root-0000.lock")).unwrap();
    row.lock().unwrap();
    let ask = |client: &mut Control, message| asked(client, &write(&message).unwrap()).unwrap();
    let client = || {
        let mut client = control(&namespace);
        let Message::Welcome(slots, ..) = ask(&mut client, Message::Hello(std::process::id(), 0, false)) else {
            panic!("the service does not welcome the client");
        };
        (client, u64::from(slots))
    };
    let (mut holder, slots) = client();
    let (mut listener, _) = client();
    let demand = Demand {
        cores: 1,
        memory: 0,
        priority: 1,
        class: Class::Ordinary,
        unit: None,
    };
    for slot in 0..slots {
        let answer = ask(&mut holder, Message::Ask(slot, demand.clone()));
        assert!(matches!(answer, Message::Granted(id, ..) if id == slot), "{answer:?}");
    }
    let mut command = scratch.command(&["build", "--plan"]);
    let mut plan = reaped::Reaped(Some(command.stdout(std::process::Stdio::null()).spawn().unwrap()));
    assert_eq!(ask(&mut listener, Message::Listen), Message::Recall);
    let answer = ask(&mut holder, Message::Ask(slots, demand));
    assert!(matches!(answer, Message::Waiting(id, _) if id == slots), "{answer:?}");
    let answer = ask(&mut holder, Message::Returned(0));
    assert!(matches!(answer, Message::Granted(id, ..) if id == slots), "{answer:?}");
    let notes = fs::read_dir(scratch.0.join("store/probes-v1")).map_or(0, Iterator::count);
    assert_ne!(notes, 0, "the action got its slot before the probe");
    // The end of the client gives back its slots.
    drop(holder);
    assert_eq!(super::exit_of(plan.0.take().unwrap(), "the plan").code(), Some(0));
}

/// The flush contains each new invocation index, including a script whose output tree already exists.
/// The service must also receive a mark without the sparse observation reports that would bloat a container image.
/// Holding the flush exposes its manifest. Two script versions give different directives and the same empty output tree.
#[test]
fn own_machine_a_flush_keeps_new_script_indexes_and_removes_observation_reports() {
    use subrosa::format::{
        admission::{self, Message},
        state::{Decoder, Persist},
    };

    let scratch = Scratch::new("handoff-records");
    let store = scratch.0.join("store");
    let build = |greeting: &str| {
        scratch.write(
            "util/build.rs",
            &format!("fn main() {{ println!(\"cargo::rustc-env=GREETING={greeting}\"); }}\n"),
        );
        assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    };
    build("one");
    settled(&store);
    let indexes = || {
        fs::read_dir(store.join("invocations-v4"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let previous = indexes();
    let gates: Vec<fs::File> = (admission_namespaces().iter())
        .filter_map(|namespace| fs::File::open(namespace.join("machine.lock")).ok())
        .inspect(|gate| gate.lock().unwrap())
        .collect();
    assert!(!gates.is_empty());
    build("two");
    let held = pending_handoffs(&store);
    let [(_, handoff)] = &held[..] else {
        panic!("{held:?}");
    };
    let Some(Message::Flush(_, mark, _)) = admission::read(handoff) else {
        panic!("{handoff:?}");
    };
    let mark = PathBuf::decode(&mut Decoder::new(&mark)).unwrap();
    assert!(mark.join("operation.lock").is_file(), "{}", mark.display());
    assert!(!mark.join("reports").exists(), "{}", mark.display());
    let (_, writes) = admission::flush_read(&fs::read(mark.join("flush")).unwrap()).unwrap();
    let mut added = indexes();
    added.retain(|index| !previous.contains(index));
    assert!(!added.is_empty());
    for index in &added {
        assert!(
            writes.iter().any(|path| path == index),
            "missing index {}",
            index.display()
        );
    }
    drop(gates);
    settled(&store);
}

/// Contract: a service answers `Adopted` to a flush handoff that it holds already, from the pending record of the
/// service before it, and to a handoff whose mark directory is gone. It keeps one journal for each mark. A mark that is
/// there and does not open, and a mark path that is not absolute, still fail their handoff. A pending record that is
/// gone at the end of its batch fails no batch. Catches a second journal of a held mark, which writes its pending
/// record again and, on Windows, fails with SR5002 on byte 1 of the operation lock. Also catches a handoff of a mark
/// that a batch removed first (SR5002). Also catches a mark with no manifest that is taken as gone, so its command
/// passes with no flush. Also catches a batch that fails at a record that is gone, and then fails each later batch of
/// that filesystem. Oracle: the test holds the machine gate of the flush worker, so the batch of a build waits. After
/// the test kills the service and removes the record, the bytes of the record, sent again, get `Adopted(1)` and write
/// no record. After the gate opens and the mark goes, they get `Adopted(1)` again. A mark with a lock and no manifest
/// gets `Failed` with the error of the system, and a relative path gets `Failed`. The next build flushes.
#[test]
fn own_machine_a_service_answers_a_flush_handoff_that_it_holds_or_whose_mark_is_gone() {
    use subrosa::format::admission::Message;

    let scratch = Scratch::new("handoff-held");
    let store = scratch.0.join("store");
    // A build that compiles writes records, so its operation hands off a flush. The first flush of a boot makes the gate.
    let build = |greeting: &str| {
        let util = format!("pub fn greet() -> &'static str {{\n    \"{greeting}\"\n}}\n");
        scratch.write("util/src/lib.rs", &util);
        assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    };
    build("one");
    settled(&store);
    let gates: Vec<fs::File> = (admission_namespaces().iter())
        .filter_map(|namespace| fs::File::open(namespace.join("machine.lock")).ok())
        .inspect(|gate| gate.lock().unwrap())
        .collect();
    assert!(!gates.is_empty());
    build("two");
    let held = pending_handoffs(&store);
    let [(record, handoff)] = &held[..] else {
        panic!("{held:?}");
    };
    let namespace = record.parent().unwrap();
    // A client that takes over, or else the query, starts the next service. Its batch waits at the gate.
    let ended = admission_service();
    assert!(kill(&ended));
    let (_, root) = scratch::admission().unwrap();
    let start = std::time::Instant::now();
    while admission_services(&root).contains(&ended) {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(60),
            "the service {ended} does not end"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(scratch.sr(&["query"]).status.code(), Some(0));
    let mut control = control(namespace);
    // The service took the record at its start. A batch that failed once after it removed the record leaves this state.
    fs::remove_file(record).unwrap();
    assert_eq!(asked(&mut control, handoff), Some(Message::Adopted(1)));
    assert_eq!(pending_handoffs(&store), []);
    drop(gates);
    settled(&store);
    assert_eq!(asked(&mut control, handoff), Some(Message::Adopted(1)));
    let Some(Message::Flush(_, _, filesystem)) = subrosa::format::admission::read(handoff) else {
        panic!("{handoff:?}");
    };
    let broken = store.join("tmp").join("broken");
    fs::create_dir(&broken).unwrap();
    fs::write(broken.join("operation.lock"), "").unwrap();
    let absent = fs::File::open(broken.join("flush")).unwrap_err().to_string();
    let handed = |mark: &Path| {
        let mut path = subrosa::format::state::Writer::into(Vec::new());
        subrosa::format::state::Persist::encode(&mark.to_path_buf(), &mut path);
        subrosa::format::admission::write(&Message::Flush(1, path.finish(), filesystem)).unwrap()
    };
    assert_eq!(asked(&mut control, &handed(&broken)), Some(Message::Failed(1, absent)));
    fs::remove_dir_all(&broken).unwrap();
    // A relative path names no mark for the service, which runs in another directory. It is not a gone mark.
    let relative = "the flush mark path is not absolute".to_owned();
    assert_eq!(
        asked(&mut control, &handed(Path::new("store/tmp/none"))),
        Some(Message::Failed(1, relative))
    );
    build("three");
    settled(&store);
}
