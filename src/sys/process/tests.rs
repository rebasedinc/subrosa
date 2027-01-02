use std::{
    ffi::OsString,
    fs,
    future::{Future, poll_fn},
    io::Read,
    path::{Path, PathBuf},
    pin::pin,
    time::{Duration, Instant},
};

use super::{ProcessResult, ProcessSpec, Status, found, run, start};
use crate::sys::rt::{Context, Runtime};

/// A `program` spec with `args` and a ten-second deadline. Uses a small environment: Unix `PATH` or required Windows
/// system variables.
pub(crate) fn spec(program: &str, args: &[&str]) -> ProcessSpec {
    #[cfg(unix)]
    let env = vec![("PATH".into(), "/usr/bin:/bin".into())];
    #[cfg(windows)]
    let env = ["SystemRoot", "windir", "TEMP", "TMP", "USERPROFILE"]
        .into_iter()
        .filter_map(|name| Some((name.into(), std::env::var_os(name)?)))
        .collect();
    let args = args.iter().map(OsString::from).collect();
    ProcessSpec {
        deadline: Some(Duration::from_secs(10)),
        ..ProcessSpec::new(PathBuf::from(program), args, env, std::env::temp_dir())
    }
}

/// A child that runs `script`: `sh` on Unix, and Windows PowerShell on Windows. A Windows script calls .NET methods and
/// no cmdlet. The first cmdlet of a script loads its module, and the host decides the time of that load. With no
/// module analysis cache, that time is longer than the deadline of [`spec`].
pub(crate) fn shell(script: &str) -> ProcessSpec {
    #[cfg(unix)]
    return spec("/bin/sh", &["-c", script]);
    #[cfg(windows)]
    return spec(
        &system(r"WindowsPowerShell\v1.0\powershell.exe"),
        &["-NoProfile", "-NonInteractive", "-Command", script],
    );
}

/// The path of a program in the Windows system directory.
#[cfg(windows)]
fn system(program: &str) -> String {
    let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    root.join("System32").join(program).display().to_string()
}

/// A Windows script that starts `program` with `arguments` as the process `$p`, which inherits the handles of the
/// script.
#[cfg(windows)]
fn descendant(program: &str, arguments: &str) -> String {
    format!(
        "$s = [Diagnostics.ProcessStartInfo]::new('{}', '{arguments}'); $s.UseShellExecute = $false; \
         $p = [Diagnostics.Process]::Start($s); ",
        system(program)
    )
}

/// An ordinary Windows child starts when its environment contains an obsolete observer path.
/// A second observation used to fail before the child could print its result.
#[cfg(windows)]
#[test]
fn a_windows_child_starts_with_an_inherited_observer_variable() {
    let mut child = spec(&system("cmd.exe"), &["/d", "/c", "echo ready"]);
    child.env.push((
        "SUBROSA_TRACE_DLL".into(),
        child.dir.join("missing-observer.dll").into_os_string(),
    ));
    let result = Runtime::new().unwrap().run(async |context| {
        let token = context.tokens().acquire().await.unwrap();
        run(context, &child, &token, std::future::pending(), |_| {})
            .await
            .unwrap()
    });
    assert_eq!(result.status, Status::Exited(0));
    assert_eq!(output(&result), (b"ready\r\n".to_vec(), Vec::new()));
}

fn output(result: &ProcessResult) -> (Vec<u8>, Vec<u8>) {
    let mut out = Vec::new();
    result.stdout.reader().unwrap().read_to_end(&mut out).unwrap();
    let mut err = Vec::new();
    result.stderr.reader().unwrap().read_to_end(&mut err).unwrap();
    (out, err)
}

/// A first name lookup must not interrupt child startup on macOS. A cold fork can lose libnotify's initialization lock.
/// The fork observer detects that ordering even when the lookup and the fork miss each other.
#[cfg(target_os = "macos")]
#[test]
fn children_start_during_the_first_name_lookup() {
    use std::{
        net::ToSocketAddrs,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    if !crate::alone::alone("sys::process::tests::children_start_during_the_first_name_lookup") {
        return;
    }
    static UNREADY_FORK: AtomicBool = AtomicBool::new(false);
    extern "C" fn before_fork() {
        // SAFETY: libSystem exports the aligned table. Apple's alloc_once_private.h assigns its first slot to libnotify.
        #[expect(unsafe_code, reason = "observe libnotify's initialization at a real fork")]
        unsafe {
            unsafe extern "C" {
                #[link_name = "_os_alloc_once_table"]
                static NOTIFY_ONCE: AtomicUsize;
            }
            // libplatform's OS_ONCE_DONE and OS_ONCE_IS_GEN both mean that the initializer returned.
            let state = NOTIFY_ONCE.load(Ordering::Acquire);
            if state != usize::MAX && state & 3 != 1 {
                UNREADY_FORK.store(true, Ordering::Relaxed);
            }
        }
    }
    // SAFETY: the callback uses only atomics. It lives until this isolated test process exits.
    #[expect(unsafe_code, reason = "observe the parent immediately before fork")]
    let registered = unsafe { libc::pthread_atfork(Some(before_fork), None, None) };
    assert_eq!(registered, 0);

    let runtime = Runtime::new().unwrap();
    let child = spec("/bin/echo", &["ready"]);
    std::thread::scope(|threads| {
        let lookups = [(); 2].map(|()| {
            let (start, ready) = std::sync::mpsc::sync_channel(1);
            threads.spawn(move || {
                ready.recv_timeout(Duration::from_secs(10)).unwrap();
                let mut addresses = ("localhost", 0).to_socket_addrs().unwrap();
                assert!(addresses.any(|address| address.ip().is_loopback()));
            });
            start
        });
        runtime.run(async |context| {
            let token = context.tokens().acquire().await.unwrap();
            for index in 0..9 {
                // The first fork checks the cold parent. The remaining starts share the process with both lookups.
                if index == 1 {
                    for start in &lookups {
                        start.send(()).unwrap();
                    }
                }
                let result = run(context, &child, &token, std::future::pending(), |_| {})
                    .await
                    .unwrap();
                assert_eq!(result.status, Status::Exited(0));
                assert_eq!(output(&result), (b"ready\n".to_vec(), Vec::new()));
            }
        });
    });
    assert!(
        !UNREADY_FORK.load(Ordering::Relaxed),
        "fork saw uninitialized libnotify state"
    );
}

/// Contract: a tree observation includes a quiet descendant and names its native byte meaning.
/// Catches root-only sampling and reporting an estimate as an observation. On macOS, also catches a sample of resident
/// bytes, which memory pressure lowers. The leaf retains 64 MiB of touched random data. Oracle: native root use (the
/// measure of the sampler of the host) plus 48 MiB, or 64 MiB of cgroup charges. The retained data exceeds both
/// bounds. The root holds the leaf for 300 ms, 12 periods of the sampler (`SAMPLING`, 25 ms), because no entry point
/// tells a test that a sample was taken.
#[test]
fn a_memory_observation_includes_a_quiet_descendant() {
    use std::io::{BufRead, Write};
    const ROLE: &str = "SUBROSA_TREE_MEMORY_ROLE";
    const TEST: &str = "sys::process::tests::a_memory_observation_includes_a_quiet_descendant";
    const MIB: u64 = 1024 * 1024;
    match std::env::var(ROLE).as_deref() {
        Ok("leaf") => {
            let mut data = vec![0u64; 8 * usize::try_from(MIB).unwrap()];
            let mut word = 1u64;
            for value in &mut data {
                word ^= word << 13;
                word ^= word >> 7;
                word ^= word << 17;
                *value = word;
            }
            println!("\nready");
            std::io::stdout().flush().unwrap();
            std::io::stdin().read_exact(&mut [0]).unwrap();
            std::hint::black_box(data);
            std::process::exit(0);
        }
        Ok("root") => {
            let mut leaf = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env(ROLE, "leaf")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut ready = std::io::BufReader::new(leaf.stdout.take().unwrap());
            loop {
                let mut line = String::new();
                assert!(ready.read_line(&mut line).unwrap() > 0);
                if line.trim() == "ready" {
                    break;
                }
            }
            println!("\nroot-bytes {}", root_memory());
            std::thread::sleep(Duration::from_millis(300));
            leaf.stdin.take().unwrap().write_all(b"x").unwrap();
            assert_eq!(leaf.wait().unwrap().code(), Some(0));
            std::process::exit(0);
        }
        _ => {}
    }
    let result = memory_tree(TEST, ROLE);
    assert!(!result.memory.oom);
    let text = String::from_utf8(output(&result).0).unwrap();
    let root: u64 = text
        .lines()
        .find_map(|line| line.strip_prefix("root-bytes "))
        .unwrap()
        .parse()
        .unwrap();
    let minimum = match result.memory.measure {
        crate::format::admission::Measure::ChargedKernel => 64 * MIB,
        crate::format::admission::Measure::ResidentSample | crate::format::admission::Measure::CommittedKernel => {
            root + 48 * MIB
        }
        other => panic!("the host reports no supported tree observation: {other:?}"),
    };
    assert!(
        result.memory.peak >= minimum,
        "{:?}, root {root}, minimum {minimum}",
        result.memory
    );
}

/// Contract: on Linux, a sample of a tree counts no clean page of a file that its processes map, as the
/// footprint of macOS counts none. Catches a sum of resident bytes, which counts each such page once for each process
/// that maps it: the code of `librustc_driver` in each rustc of a tree. The root and the leaf each map and read 96 MiB
/// of the program of this test, and the leaf writes 64 MiB of its own. Oracle: the sum of the footprint that each
/// process reads of itself while it holds its memory. One count of the mapped file is 96 MiB, twice the 48 MiB that the
/// test allows. A kernel charge of a delegated controller counts the file pages that the tree reads first, so it gets
/// the bound of the private memory alone.
#[cfg(target_os = "linux")]
#[test]
fn a_tree_sample_counts_no_page_of_a_mapped_file() {
    use std::io::{BufRead, Write};
    const ROLE: &str = "SUBROSA_TREE_FILE_ROLE";
    const TEST: &str = "sys::process::tests::a_tree_sample_counts_no_page_of_a_mapped_file";
    const MIB: usize = 1024 * 1024;
    // Maps 96 MiB of the program of this test, shared and read-only, and reads one byte of each page.
    let map = || {
        let program = fs::File::open(std::env::current_exe().unwrap()).unwrap();
        assert!(
            program.metadata().unwrap().len() >= 96 * 1024 * 1024,
            "the test program has less than 96 MiB"
        );
        // SAFETY: the mapping of 96 MiB lies inside the file, and it stays until the process exits. Each read is in it.
        #[expect(unsafe_code, reason = "a shared file mapping, which std does not give")]
        unsafe {
            use std::os::fd::AsRawFd;
            let view = libc::mmap(
                std::ptr::null_mut(),
                96 * MIB,
                libc::PROT_READ,
                libc::MAP_SHARED,
                program.as_raw_fd(),
                0,
            );
            assert_ne!(view, libc::MAP_FAILED);
            let sum = (0..96 * MIB).step_by(4096).fold(0u8, |sum, at| {
                sum.wrapping_add(view.cast::<u8>().add(at).read_volatile())
            });
            std::hint::black_box(sum);
        }
    };
    match std::env::var(ROLE).as_deref() {
        Ok("leaf") => {
            map();
            let mut data = vec![1u8; 64 * MIB];
            std::hint::black_box(&mut data);
            println!("\nready {}", root_memory());
            std::io::stdout().flush().unwrap();
            std::io::stdin().read_exact(&mut [0]).unwrap();
            std::hint::black_box(data);
            std::process::exit(0);
        }
        Ok("root") => {
            map();
            let mut leaf = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env(ROLE, "leaf")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut ready = std::io::BufReader::new(leaf.stdout.take().unwrap());
            let leaf_bytes = loop {
                let mut line = String::new();
                assert!(ready.read_line(&mut line).unwrap() > 0);
                if let Some(bytes) = line.trim().strip_prefix("ready ") {
                    break bytes.to_owned();
                }
            };
            println!("\ntree-bytes {} {leaf_bytes}", root_memory());
            std::thread::sleep(Duration::from_millis(300));
            leaf.stdin.take().unwrap().write_all(b"x").unwrap();
            assert_eq!(leaf.wait().unwrap().code(), Some(0));
            std::process::exit(0);
        }
        _ => {}
    }
    let result = memory_tree(TEST, ROLE);
    let text = String::from_utf8(output(&result).0).unwrap();
    let held: u64 = (text.lines().find_map(|line| line.strip_prefix("tree-bytes ")).unwrap())
        .split(' ')
        .map(|bytes| bytes.parse::<u64>().unwrap())
        .sum();
    let (peak, allowed) = (result.memory.peak, 48 * 1024 * 1024);
    match result.memory.measure {
        crate::format::admission::Measure::ResidentSample => {
            assert!(peak.abs_diff(held) < allowed, "{:?}, held {held}", result.memory);
        }
        crate::format::admission::Measure::ChargedKernel => {
            assert!(peak >= 64 * 1024 * 1024, "{:?}", result.memory);
        }
        other => panic!("Linux reports no tree observation: {other:?}"),
    }
}

/// A measured workload includes grandchildren in new process groups and counts overlapping memory once per scan.
/// Each of two leaves touches 64 MiB. A barrier holds both allocations together in one trial.
/// In the other trial the first leaf exits before the second allocates. Adding separate peaks gives the same result twice.
#[test]
fn workload_peak_follows_concurrent_clients_across_process_groups() {
    const TEST: &str = "sys::process::tests::workload_peak_follows_concurrent_clients_across_process_groups";
    const ROLE: &str = "SR_TEST_WORKLOAD_ROLE";
    const MIB: u64 = 1024 * 1024;
    let wait = |mark: &str| {
        let until = Instant::now() + Duration::from_secs(10);
        while !Path::new(mark).exists() {
            assert!(Instant::now() < until, "timed out waiting for {mark}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    if let Ok(role) = std::env::var(ROLE) {
        let first = std::env::var("SR_TEST_CLIENT").unwrap() == "first";
        let overlap = std::env::var("SR_TEST_OVERLAP").unwrap() == "true";
        if role == "root" {
            if !overlap && !first {
                wait("first-ended");
            }
            let mut leaf = std::process::Command::new(std::env::current_exe().unwrap());
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut leaf, 0);
            assert_eq!(
                leaf.args(["--exact", TEST, "--nocapture"])
                    .env(ROLE, "leaf")
                    .status()
                    .unwrap()
                    .code(),
                Some(0)
            );
            if first {
                fs::write("first-ended", []).unwrap();
            }
        } else {
            let mut data = vec![0u64; 8 * 1024 * 1024];
            let mut word = 27u64;
            for value in &mut data {
                word ^= word << 13;
                word ^= word >> 7;
                word ^= word << 17;
                *value = word;
            }
            if overlap {
                fs::write(if first { "first-ready" } else { "second-ready" }, []).unwrap();
                wait(if first { "second-ready" } else { "first-ready" });
            }
            // Keep dirty pages live for several nominal sample periods on the sampled hosts.
            std::thread::sleep(super::SAMPLING * 8);
            std::hint::black_box(data);
        }
        return;
    }
    let trial = |overlap: bool| {
        let dir = crate::scratch::Scratch::new("trial-memory").unwrap();
        let clients = ["first", "second"].map(|which| {
            let mut client = spec(
                std::env::current_exe().unwrap().to_str().unwrap(),
                &["--exact", TEST, "--nocapture"],
            );
            client.dir = dir.to_path_buf();
            client.deadline = Some(Duration::from_secs(30));
            client.env.extend([
                (ROLE.into(), "root".into()),
                ("SR_TEST_CLIENT".into(), which.into()),
                ("SR_TEST_OVERLAP".into(), overlap.to_string().into()),
            ]);
            client
        });
        let trial = super::measure(&clients, true).unwrap();
        for client in &trial.results {
            assert_eq!(
                client.status,
                Status::Exited(0),
                "{}",
                String::from_utf8_lossy(&output(client).1)
            );
        }
        assert!(
            trial.memory.peak >= 64 * MIB,
            "the trial missed its dirty pages: {:?}",
            trial.memory
        );
        trial.memory
    };
    let staggered = trial(false);
    let overlap = trial(true);
    assert_eq!(staggered.measure, overlap.measure);
    assert!(
        overlap.peak >= staggered.peak + 32 * MIB,
        "staggered {staggered:?}, simultaneous {overlap:?}"
    );
}

/// A Linux trial releases its cgroup after a detached helper exits. The last client exit stops the clock.
/// A helper keeps its group for 1.5 seconds after its client exits. A one-second cleanup limit loses the result.
#[cfg(target_os = "linux")]
#[test]
fn a_workload_keeps_its_deadline_after_its_last_client_exits() {
    use std::{os::unix::process::CommandExt, process::Stdio};

    const TEST: &str = "sys::process::tests::a_workload_keeps_its_deadline_after_its_last_client_exits";
    const ROLE: &str = "SR_TEST_WORKLOAD_LATE_HELPER";
    if std::env::var_os(ROLE).is_some() {
        let mut helper = std::process::Command::new("/bin/sh");
        helper.args([
            "-c",
            "read -r closed; sleep 1.5; printf released > ready && mv ready released",
        ]);
        helper
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _child = helper.spawn().unwrap();
        // The kernel closes the pipe writer at client exit. The detached helper then starts its shutdown.
        std::process::exit(0);
    }
    let dir = crate::scratch::Scratch::new("late-helper").unwrap();
    let mut client = spec(std::env::current_exe().unwrap().to_str().unwrap(), &["--exact", TEST]);
    client.dir = dir.to_path_buf();
    client.env.push((ROLE.into(), "client".into()));
    let started = Instant::now();
    let trial = super::measure(&[client], true).unwrap();
    assert_eq!(trial.results[0].status, Status::Exited(0));
    let released = dir.join("released");
    if trial.memory.measure != crate::format::admission::Measure::ChargedKernel {
        // The sampled path ends at client exit. Let its helper finish before the scratch directory closes.
        while !released.exists() && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(fs::read(released).unwrap(), b"released");
    assert!(started.elapsed().saturating_sub(trial.wall) >= Duration::from_secs(1));
}

/// Run the memory fixture as the root process under observation.
fn memory_tree(test: &str, role: &str) -> ProcessResult {
    let mut spec = spec("", &["--exact", test, "--nocapture"]);
    spec.program = std::env::current_exe().unwrap();
    spec.env.push((role.into(), "root".into()));
    let result = Runtime::new().unwrap().run(async |context| {
        run(
            context,
            &spec,
            &context.tokens().acquire().await.unwrap(),
            std::future::pending(),
            |_| {},
        )
        .await
        .unwrap()
    });
    assert_eq!(result.status, Status::Exited(0));
    result
}

/// Independent native root use for the descendant-memory oracle.
fn root_memory() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let text = fs::read_to_string("/proc/self/status").unwrap();
        let field = |name: &str| -> u64 {
            let line = text.lines().find_map(|line| line.strip_prefix(name)).unwrap();
            line.trim().strip_suffix(" kB").unwrap().parse::<u64>().unwrap() * 1024
        };
        field("RssAnon:") + field("RssShmem:") + field("VmSwap:")
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: the native call writes the exact v4 record for the current process.
        #[expect(unsafe_code, reason = "the independent root footprint oracle")]
        unsafe {
            let mut info: libc::rusage_info_v4 = std::mem::zeroed();
            assert_eq!(
                libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&raw mut info).cast()),
                0
            );
            info.ri_phys_footprint
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::{
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            Threading::GetCurrentProcess,
        };
        let mut info = PROCESS_MEMORY_COUNTERS_EX {
            cb: u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS_EX>()).unwrap(),
            ..PROCESS_MEMORY_COUNTERS_EX::default()
        };
        // SAFETY: the call writes the process-only counters into their complete extended record.
        #[expect(unsafe_code, reason = "the independent root committed-byte oracle")]
        let read = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut info).cast(), info.cb) };
        assert_ne!(read, 0);
        u64::try_from(info.PrivateUsage).unwrap()
    }
}

/// A successful child cannot return a partial capture, also when its other stream ends whole. Catches accepting zero
/// after an escaped child holds a pipe, and a check that needs both streams partial. Oracle: the holder starts a new
/// session and holds the standard error alone until the caller releases it. Its standard output is the null device.
#[cfg(unix)]
#[test]
fn a_successful_child_cannot_leave_partial_output() {
    use std::os::unix::process::CommandExt;

    const ROLE: &str = "SUBROSA_PROCESS_PARTIAL_ROLE";
    const CONTROL: &str = "SUBROSA_PROCESS_PARTIAL_CONTROL";
    const TEST: &str = "sys::process::tests::a_successful_child_cannot_leave_partial_output";
    match std::env::var(ROLE).as_deref() {
        Ok("holder") => {
            let control = PathBuf::from(std::env::var_os(CONTROL).unwrap());
            let started = Instant::now();
            while !control.join("release").exists() && started.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(10));
            }
            fs::write(control.join("closed"), "").unwrap();
            std::process::exit(0);
        }
        Ok("parent") => {
            let mut holder = std::process::Command::new(std::env::current_exe().unwrap());
            holder.args(["--exact", TEST, "--nocapture"]).env(ROLE, "holder");
            holder.stdout(std::process::Stdio::null());
            // SAFETY: the child calls only setsid before exec. The call takes no pointer.
            #[expect(unsafe_code, reason = "a child starts a separate session")]
            unsafe {
                holder.pre_exec(|| match libc::setsid() {
                    -1 => Err(std::io::Error::last_os_error()),
                    _ => Ok(()),
                });
            }
            #[expect(clippy::zombie_processes, reason = "the holder must outlive this parent")]
            holder.spawn().unwrap();
            return;
        }
        _ => {}
    }
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("sr-process-partial-{}-{time}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut child = spec(exe.to_str().unwrap(), &["--exact", TEST, "--nocapture"]);
    child.env.extend([
        (ROLE.into(), "parent".into()),
        (CONTROL.into(), dir.as_os_str().to_owned()),
    ]);
    let result = Runtime::new().unwrap().run(async |context| {
        run(
            context,
            &child,
            &context.tokens().acquire().await.unwrap(),
            std::future::pending(),
            |_| {},
        )
        .await
    });
    fs::write(dir.join("release"), "").unwrap();
    let started = Instant::now();
    while !dir.join("closed").exists() && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(dir.join("closed").exists(), "the holder exits before cleanup");
    fs::remove_dir_all(dir).unwrap();
    let error = result.unwrap_err();
    assert_eq!(
        (error.kind(), error.to_string()),
        (
            std::io::ErrorKind::UnexpectedEof,
            "the process output is incomplete".to_owned()
        )
    );
}

/// Contract: the output of a child is whole when the machine pauses longer than [`super::DRAIN`] after the exit, and the
/// end of a pipe arrives after the pause. Catches a bound that counts the clock: the pause ended it, and a passed test
/// failed without its output. Oracle: the text of the child. Its pipe hides the end during the pause, and one poll longer.
/// The two short waits before it let the supervisor see the exit.
#[test]
fn a_pause_of_the_machine_loses_no_output() {
    use std::{
        pin::Pin,
        task::{Poll, ready},
    };
    use tokio::io::{AsyncRead, ReadBuf};

    struct Late(super::Pipe, u32);
    impl AsyncRead for Late {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            output: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let Self(pipe, polls) = self.get_mut();
            ready!(pipe.as_mut().poll_read(cx, output))?;
            if !output.filled().is_empty() {
                return Poll::Ready(Ok(()));
            }
            *polls += 1;
            match polls {
                1 | 2 => std::thread::sleep(Duration::from_millis(50)),
                3 => std::thread::sleep(Duration::from_millis(1100)),
                4 => {}
                _ => return Poll::Ready(Ok(())),
            }
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
    #[cfg(unix)]
    let talker = shell("printf text");
    #[cfg(windows)]
    let talker =
        shell("$b = [Text.Encoding]::ASCII.GetBytes('text'); [Console]::OpenStandardOutput().Write($b, 0, $b.Length)");
    let result = Runtime::new().unwrap().run(async |context| {
        let token = context.tokens().acquire().await.unwrap();
        let mut child = start(context, &talker, &token, std::future::pending(), |_| {})
            .await
            .unwrap();
        child.pipes[0] = Some(Box::pin(Late(child.pipes[0].take().unwrap(), 0)));
        child.end().await.unwrap()
    });
    assert_eq!(
        (result.status, output(&result).0),
        (Status::Exited(0), b"text".to_vec())
    );
}

/// A pipe read error stops the child and leaves an incomplete capture, also when the caller pulls stdout.
/// Catches treating a read error as EOF. Oracle: one literal prefix followed by PermissionDenied at the I/O seam.
#[test]
fn a_pipe_read_error_cannot_be_an_end_of_stream() {
    use std::{pin::Pin, task::Poll};
    use tokio::io::{AsyncRead, ReadBuf};

    struct ReadFailure(bool);
    impl AsyncRead for ReadFailure {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            output: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let sent = &mut self.get_mut().0;
            if *sent {
                Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "pipe read fails",
                )))
            } else {
                *sent = true;
                output.put_slice(b"prefix");
                Poll::Ready(Ok(()))
            }
        }
    }
    #[cfg(unix)]
    let quiet = shell("printf ready; sleep 60");
    #[cfg(windows)]
    let quiet = shell(
        "$b = [Text.Encoding]::ASCII.GetBytes('ready'); [Console]::OpenStandardOutput().Write($b, 0, $b.Length); [Threading.Thread]::Sleep(60000)",
    );
    for pulled in [false, true] {
        let (result, error) = Runtime::new().unwrap().run(async |context| {
            let token = context.tokens().acquire().await.unwrap();
            let mut child = start(context, &quiet, &token, std::future::pending(), |_| {})
                .await
                .unwrap();
            assert_eq!(child.stdout().await.unwrap(), Some(b"ready".to_vec()));
            child.pipes[0] = Some(Box::pin(ReadFailure(false)));
            let error = if pulled {
                assert_eq!(child.stdout().await.unwrap(), Some(b"prefix".to_vec()));
                Some(child.stdout().await.unwrap_err())
            } else {
                None
            };
            (child.end().await.unwrap(), error)
        });
        assert_eq!(
            (result.status, result.cleaned, result.stdout.complete()),
            (Status::CaptureFailed, true, false)
        );
        let prefix: &[u8] = if pulled { b"" } else { b"prefix" };
        assert_eq!(output(&result), (prefix.to_vec(), Vec::new()));
        assert_eq!(
            error.map(|error| (error.kind(), error.to_string())),
            pulled.then(|| (std::io::ErrorKind::PermissionDenied, "pipe read fails".to_owned()))
        );
    }
}

/// A cancelled process keeps its quota through the release of its output guard.
/// An early return lets a peer take the quota while the store operation is still locked.
/// A killed group member delays cleanup until this test reaps it. The guard checks the only available token.
#[cfg(target_os = "macos")]
#[test]
fn the_end_of_a_cleanup_gives_back_the_token_that_it_kept() {
    use std::os::unix::process::CommandExt;

    struct Output(crate::sys::rt::Tokens, tokio::sync::mpsc::Sender<bool>);
    impl Drop for Output {
        fn drop(&mut self) {
            self.1.try_send(self.0.idle().is_some()).unwrap();
        }
    }

    let mark = std::env::temp_dir().join(format!("sr-cleanup-{}", std::process::id()));
    Runtime::new().unwrap().run(async |context| {
        let tokens = context.tokens();
        let ready = std::future::ready(Ok(None));
        let held = tokens.grant((1, true), tokens.demand(0), |_| {}, ready).await.unwrap();
        let others: Vec<_> = std::iter::from_fn(|| tokens.idle()).collect();
        let spec = shell(&format!(
            "echo $$; while [ ! -e '{}' ]; do sleep 0.01; done",
            mark.display()
        ));
        let (sender, mut released) = tokio::sync::mpsc::channel(1);
        let output = Box::new(Output(tokens.clone(), sender));
        let mut child = super::start_for(
            context,
            &spec,
            &held[0],
            std::future::pending(),
            |_| {},
            (false, Some(output), None),
        )
        .await
        .unwrap();
        let group = String::from_utf8(child.stdout().await.unwrap().unwrap()).unwrap();
        let mut member = std::process::Command::new("/bin/sleep");
        let mut member = member
            .arg("600")
            .process_group(group.trim().parse().unwrap())
            .spawn()
            .unwrap();
        fs::write(&mark, "").unwrap();
        let error = child.end().await.unwrap_err();
        assert_eq!(error.to_string(), "cannot confirm that the process tree is empty");
        held[0].give_back();
        assert!(
            tokens.idle().is_none(),
            "the grant keeps the token of the process in cleanup"
        );
        member.wait().unwrap();
        let during_release = tokio::time::timeout(Duration::from_secs(10), released.recv())
            .await
            .unwrap();
        assert_eq!(during_release, Some(false), "output cleanup still owns the token");
        let back = tokio::time::timeout(Duration::from_secs(10), tokens.acquire()).await;
        back.expect("the end of the cleanup gives back the token before the grant drops")
            .unwrap();
        drop((held, others));
    });
    fs::remove_file(&mark).unwrap();
}

/// A denied signal-zero query cannot confirm cleanup or return its token.
/// Catches treating EPERM as an absent group and returning quota after an unconfirmed end.
/// Oracle: a kernel filter denies signal-zero queries. Other held tokens leave no free quota. The child exits zero.
/// The cleanup thread inherits the filter and must exit with this test process.
#[cfg(target_os = "linux")]
#[test]
fn a_denied_group_query_cannot_confirm_cleanup() {
    if !crate::alone::alone("sys::process::tests::a_denied_group_query_cannot_confirm_cleanup") {
        return;
    }
    crate::sys::tests::deny(libc::SYS_kill, Some(0));
    let result = Runtime::new().unwrap().run(async |context| {
        let mut held = Vec::new();
        for _ in 1..context.tokens().count() {
            held.push(context.tokens().acquire().await.unwrap());
        }
        let result = run(
            context,
            &spec("/bin/true", &[]),
            &context.tokens().acquire().await.unwrap(),
            std::future::pending(),
            |_| {},
        )
        .await;
        assert_eq!(
            context.tokens().idle().map(drop),
            None,
            "unconfirmed cleanup retains the full token"
        );
        drop(held);
        result
    });
    let error = result.unwrap_err();
    assert_eq!(
        (error.kind(), error.to_string()),
        (
            std::io::ErrorKind::Other,
            "cannot confirm that the process tree is empty".to_owned()
        )
    );
}

/// A process to watch: its id on Unix. Windows reuses a free process id at once, so a handle holds the process.
#[cfg(unix)]
const fn watch(pid: i32) -> i32 {
    pid
}

/// Whether the watched process still exists.
#[cfg(unix)]
fn alive(pid: &i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    #[expect(unsafe_code, reason = "a foreign call")]
    unsafe {
        libc::kill(*pid, 0) == 0
    }
}

/// A process to watch: an open handle, because Windows reuses a free process id at once.
#[cfg(windows)]
#[expect(unsafe_code, reason = "Windows calls")]
fn watch(pid: u32) -> std::os::windows::io::OwnedHandle {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
    // SAFETY: the call takes no pointers.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(!handle.is_null(), "process {pid} runs");
    // SAFETY: the handle is new, valid, and owned here.
    unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle) }
}

/// Whether the watched process still runs.
#[cfg(windows)]
#[expect(unsafe_code, reason = "a Windows call")]
fn alive(process: &std::os::windows::io::OwnedHandle) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{Foundation::WAIT_TIMEOUT, System::Threading::WaitForSingleObject};
    // SAFETY: the handle has synchronize access. A zero timeout only reads the state.
    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT }
}

/// Both pipes drain together, so a child that fills both never blocks. Output past 64 KiB goes to the spool.
/// Catches draining one pipe to its end first, and a lost head or spool byte.
/// Oracle: the child writes 250,000 lines of `out` and of `err`, interleaved.
#[test]
fn both_streams_drain_together_through_the_spool() {
    #[cfg(unix)]
    let script = "yes out | head -n 250000 & yes err | head -n 250000 >&2; wait";
    // 250 writes of 1000 lines to each stream, in turn.
    #[cfg(windows)]
    let script = "$o = [Console]::OpenStandardOutput(); $e = [Console]::OpenStandardError(); \
                  $a = [Text.Encoding]::ASCII.GetBytes(('out' + [char]10) * 1000); \
                  $b = [Text.Encoding]::ASCII.GetBytes(('err' + [char]10) * 1000); \
                  for ($i = 0; $i -lt 250; $i++) { $o.Write($a, 0, 4000); $e.Write($b, 0, 4000) }";
    let runtime = Runtime::new().unwrap();
    let result = runtime
        .run(async |context| {
            run(
                context,
                &shell(script),
                &context.tokens().acquire().await.unwrap(),
                std::future::pending(),
                |_| {},
            )
            .await
        })
        .unwrap();
    assert_eq!((result.status, result.cleaned), (Status::Exited(0), true));
    assert_eq!((result.stdout.bytes(), result.stderr.bytes()), (1_000_000, 1_000_000));
    assert!(result.stdout.complete() && result.stderr.complete());
    let (out, err) = output(&result);
    assert_eq!(out, b"out\n".repeat(250_000));
    assert_eq!(err, b"err\n".repeat(250_000));
}

/// Contract (`Child::tail`): a capture with a tail keeps the head and the last bytes of its stream, in memory, and
/// names the count of the bytes between them on a line of their own. A stream that fits keeps each byte, with no line.
/// Catches a tail out of order after its ring wraps, a lost head, a wrong count, a line for a stream that fits, and a
/// spool under a tail. Oracle: the child writes 64 KiB of `a`, 3 MiB of `b`, 1 MiB of `c`, and 100 bytes of `d` to
/// standard output, so the ring of 1 MiB wraps and its oldest byte is not its first. It writes 64 KiB of `e` and 1000
/// bytes of `f` to standard error, which the head and the ring hold. By arithmetic.
#[test]
fn a_tail_keeps_the_head_and_the_end_of_a_stream() {
    #[cfg(unix)]
    let script = "head -c 65536 /dev/zero | tr '\\0' a; head -c 3145728 /dev/zero | tr '\\0' b; \
                  head -c 1048576 /dev/zero | tr '\\0' c; head -c 100 /dev/zero | tr '\\0' d; \
                  head -c 65536 /dev/zero | tr '\\0' e >&2; head -c 1000 /dev/zero | tr '\\0' f >&2";
    #[cfg(windows)]
    let script = "$o = [Console]::OpenStandardOutput(); $e = [Console]::OpenStandardError(); \
                  function W($s, $n, $c) { $b = [byte[]](,$c * $n); $s.Write($b, 0, $n) }; \
                  W $o 65536 97; W $o 1048576 98; W $o 1048576 98; W $o 1048576 98; W $o 1048576 99; W $o 100 100; \
                  W $e 65536 101; W $e 1000 102";
    let (runtime, spec) = (Runtime::new().unwrap(), shell(script));
    let result = runtime
        .run(async |context| {
            let token = context.tokens().acquire().await.unwrap();
            let child = start(context, &spec, &token, std::future::pending(), |_| {})
                .await
                .unwrap();
            child.tail(1024 * 1024).unwrap().end().await
        })
        .unwrap();
    assert_eq!(result.status, Status::Exited(0));
    let (out, err) = output(&result);
    let mut expected = vec![b'a'; 65_536];
    expected.extend_from_slice(b"\n[subrosa left out 3145828 bytes of this output]\n");
    expected.extend([vec![b'c'; 1_048_476], vec![b'd'; 100]].concat());
    let whole = [vec![b'e'; 65_536], vec![b'f'; 1000]].concat();
    assert_eq!(
        (
            out == expected,
            err == whole,
            result.stdout.bytes(),
            result.stderr.bytes()
        ),
        (true, true, 4_259_940, 66_536)
    );
}

/// Contract (`Child::tail`): a tail costs the capture class exactly its bound, so a class with room for one ring and
/// the head keeps the stream. A class that cannot pay for the ring ends the child with `CaptureFailed`, and the capture
/// counts the bytes that it took. Catches a ring that grows by doubling, which holds 1.5 to 3 times its bound at its
/// last growth, a count that leaves out the part of a chunk that the head took, so the reader underflows, and a line
/// of "1 bytes". Oracle: the test holds the capture class in blocks of 256 KiB until it is full, then frees five, so
/// the room is 1.25 MiB. A ring of 1 MiB and a head of less than 128 KiB fit it, and a ring of 2 MiB does not. The
/// first child writes one byte more than the head and the ring hold. The second child writes `first` and waits until
/// the caller sees it, so the head holds 6 bytes, and the chunk that fills the head goes on past it. The second child
/// still writes when the ring fails, because only a child that runs ends with `CaptureFailed`. A Windows pipe holds
/// 64 KiB and a read takes 16 KiB, so that child writes 200,000 bytes: more than the head, the pipe, and one read.
#[test]
fn a_tail_costs_the_capture_class_its_bound() {
    let seen = std::env::temp_dir().join(format!("sr-process-tail-{}", std::process::id()));
    #[cfg(unix)]
    let (long, short) = (
        "head -c 1114113 /dev/zero | tr '\\0' a".to_owned(),
        format!(
            "echo first >&2; while [ ! -e {} ]; do sleep 0.01; done; head -c 70000 /dev/zero | tr '\\0' b >&2",
            seen.display()
        ),
    );
    #[cfg(windows)]
    let (long, short) = (
        "$o = [Console]::OpenStandardOutput(); $b = [byte[]](,97 * 1114113); $o.Write($b, 0, 1114113)".to_owned(),
        format!(
            "$e = [Console]::OpenStandardError(); \
             function W($t) {{ $b = [Text.Encoding]::ASCII.GetBytes($t); $e.Write($b, 0, $b.Length); $e.Flush() }}; \
             W ('first' + [char]10); while (-not [IO.File]::Exists('{}')) {{ [Threading.Thread]::Sleep(10) }}; \
             W ('b' * 200000)",
            seen.display()
        ),
    );
    let mut kept = vec![b'a'; 65_536];
    kept.extend_from_slice(b"\n[subrosa left out 1 byte of this output]\n");
    kept.extend(vec![b'a'; 1_048_576]);
    let (fits, full) = Runtime::new().unwrap().run(async |context| {
        let mut held = Vec::new();
        while let Ok(block) = context.capture_buffers().vec::<u8>(256 * 1024) {
            held.push(block);
        }
        held.truncate(held.len() - 5);
        let token = context.tokens().acquire().await.unwrap();
        let tailed = async |script: &str, bytes: usize| {
            let spec = shell(script);
            let child = start(context, &spec, &token, std::future::pending(), |line| {
                if line == b"first" {
                    fs::write(&seen, b"").unwrap();
                }
            })
            .await
            .unwrap();
            child.tail(bytes).unwrap().end().await.unwrap()
        };
        // The result of the first child drops at the end of this block, so its capture gives back its room before the
        // second child starts, and each child has the whole room. A second `let` only hides that result: it keeps its
        // capture to the end of the closure.
        let fits = {
            let fits = tailed(&long, 1024 * 1024).await;
            (fits.status, fits.stdout.bytes(), output(&fits).0 == kept)
        };
        (fits, tailed(&short, 2 * 1024 * 1024).await)
    });
    fs::remove_file(&seen).unwrap();
    let mut head = b"first\n".to_vec();
    head.extend(vec![b'b'; 65_530]);
    assert_eq!(
        (fits, full.status, full.stderr.bytes()),
        ((Status::Exited(0), 1_114_113, true), Status::CaptureFailed, 65_536)
    );
    assert!(output(&full).1 == head, "{}", full.stderr.bytes());
}

/// Contract (`Child::stdout`): callers pull stdout chunks in child-write order. Stderr lines continue to arrive. A
/// pulled chunk leaves the capture, and `Child::end` keeps the rest. A caller that pulls to the end leaves the
/// capture empty. Catches captures retaining pulled chunks, lost or repeated chunks, supervisor drains stealing
/// caller stdout, and end operations losing unpulled trailing bytes. Oracle: the child writes 245,760 lines of
/// `0123456789abcdef`, 4,177,920 bytes, between the lines `start` and `end` of standard error.
#[test]
fn the_caller_pulls_the_standard_output_of_a_child() {
    #[cfg(unix)]
    let script = "echo start >&2; yes 0123456789abcdef | head -n 245760; echo end >&2";
    #[cfg(windows)]
    let script = "$o = [Console]::OpenStandardOutput(); $e = [Console]::OpenStandardError(); \
                  function W($t) { $b = [Text.Encoding]::ASCII.GetBytes($t + [char]10); $e.Write($b, 0, $b.Length) }; \
                  W 'start'; $a = [Text.Encoding]::ASCII.GetBytes(('0123456789abcdef' + [char]10) * 4096); \
                  for ($i = 0; $i -lt 60; $i++) { $o.Write($a, 0, $a.Length) }; W 'end'";
    let written = b"0123456789abcdef\n".repeat(245_760);
    let runtime = Runtime::new().unwrap();
    // Pull at least 1 MiB, then end. Pull to the end, then end.
    for wanted in [1 << 20, usize::MAX] {
        let (pulled, result, lines) = runtime.run(async |context| {
            let spec = shell(script);
            let token = context.tokens().acquire().await.unwrap();
            let mut lines = Vec::new();
            let mut child = start(context, &spec, &token, std::future::pending(), |line| {
                lines.push(line.to_vec())
            })
            .await
            .unwrap();
            let mut pulled = Vec::new();
            while pulled.len() < wanted {
                match child.stdout().await.unwrap() {
                    Some(chunk) => {
                        assert!(
                            !chunk.is_empty() && chunk.len() <= 64 << 10,
                            "a chunk of at most 64 KiB"
                        );
                        pulled.extend_from_slice(&chunk);
                    }
                    None => break,
                }
            }
            let result = child.end().await.unwrap();
            (pulled, result, lines)
        });
        assert_eq!((result.status, result.cleaned), (Status::Exited(0), true));
        let (rest, _) = output(&result);
        assert_eq!(result.stdout.bytes(), rest.len() as u64);
        assert_eq!([pulled, rest].concat(), written, "the pulled chunks, then the capture");
        assert_eq!(lines, [b"start".to_vec(), b"end".to_vec()]);
        if wanted == usize::MAX {
            assert_eq!(
                result.stdout.bytes(),
                0,
                "a caller that pulls to the end leaves no capture"
            );
        }
    }
}

/// Contract (`ProcessSpec::stdin`): the standard input of a child takes bytes of any length, written as its pipe
/// takes them while the output drains, then closes. A child that reads part of it and exits ends as it would with no
/// input. Catches writing all input before draining, which fills both pipes until the deadline. Catches lost or
/// repeated bytes, unclosed input preventing `cat` exit, and closed-input failures. Oracle: `cat` gives back each
/// byte of 4 MiB, more than the two pipes hold, and `head -c 1` reads one byte.
#[test]
fn a_child_takes_standard_input_of_any_length() {
    let input: Vec<u8> = (0..4 << 20).map(|at: u32| (at % 251) as u8).collect();
    #[cfg(unix)]
    let (echo, first) = (shell("cat"), shell("head -c 1"));
    #[cfg(windows)]
    let (echo, first) = (
        shell("[Console]::OpenStandardInput().CopyTo([Console]::OpenStandardOutput())"),
        shell("$b = [Console]::OpenStandardInput().ReadByte(); [Console]::OpenStandardOutput().WriteByte($b)"),
    );
    let runtime = Runtime::new().unwrap();
    for (mut spec, expected) in [(echo, &input[..]), (first, &input[..1])] {
        spec.stdin = Some(input.clone());
        let result = runtime.run(async |context| {
            let token = context.tokens().acquire().await.unwrap();
            run(context, &spec, &token, std::future::pending(), |_| {})
                .await
                .unwrap()
        });
        assert_eq!((result.status, result.cleaned), (Status::Exited(0), true));
        assert_eq!(output(&result).0, expected);
    }
}

/// Contract (`ProcessSpec::terminal`): children without terminals lead separate Unix sessions, with no controlling
/// terminal. Windows children have no console. A child with the terminal stays in the session of subrosa. Catches
/// terminal-free children retaining the subrosa session, where ssh can wait for passphrases until the deadline. Catches
/// terminal-attached children leaving their session. Oracle: `getsid(2)` of the child is its process ID when it leads
/// a session (POSIX), and that of subrosa when it does not. On Windows, `cmd` writes to `CONOUT$` only in a process with a
/// console. Windows PowerShell is no oracle: it writes nothing with no console, and .NET Framework opens no device
/// path.
#[test]
fn a_child_with_no_terminal_has_no_terminal() {
    let runtime = Runtime::new().unwrap();
    for terminal in [false, true] {
        #[cfg(unix)]
        let mut spec = shell("echo $$; sleep 2");
        #[cfg(windows)]
        let mut spec = spec(
            &system("cmd.exe"),
            &["/c", "(echo x> CONOUT$) 2>nul && echo console || echo none"],
        );
        spec.terminal = terminal;
        let line = runtime.run(async |context| {
            let token = context.tokens().acquire().await.unwrap();
            let mut child = start(context, &spec, &token, std::future::pending(), |_| {})
                .await
                .unwrap();
            let line = String::from_utf8(child.stdout().await.unwrap().unwrap()).unwrap();
            #[cfg(unix)]
            {
                let pid: libc::pid_t = line.trim().parse().unwrap();
                // SAFETY: `getsid` takes a process ID and reads no memory of the caller.
                #[expect(unsafe_code, reason = "a foreign call")]
                let (child, ours) = unsafe { (libc::getsid(pid), libc::getsid(0)) };
                assert_eq!(child == pid, !terminal, "a child with no terminal leads its session");
                assert_eq!(
                    child == ours,
                    terminal,
                    "a child with the terminal stays in the session of subrosa"
                );
            }
            assert_eq!(child.end().await.unwrap().status, Status::Exited(0));
            line
        });
        #[cfg(windows)]
        assert_eq!(
            line.trim(),
            if terminal { "console" } else { "none" },
            "a child with no terminal has no console, and a child with the terminal has one"
        );
        #[cfg(unix)]
        drop(line);
    }
}

/// Contract (`sys::process`): a child reads its standard input from the null device, and writes its standard output
/// there unless the caller reads it. Each start after the first takes a copy of one descriptor of the device.
/// Catches a standard input that gives a byte, and a standard output that takes no write.
/// Oracle: a read of the null device gives no byte, and a write to it succeeds. `wc` counts the bytes that `head` read.
#[cfg(unix)]
#[test]
fn a_child_reads_and_writes_the_null_device() {
    let script = "[ \"$(head -c 1 | wc -c | tr -d ' ')\" = 0 ] || exit 3; printf out | cat || exit 4";
    let mut quiet = shell(script);
    quiet.stdout = false;
    let runtime = Runtime::new().unwrap();
    let statuses = runtime.run(async |context| {
        let mut statuses = Vec::new();
        for _ in 0..2 {
            let token = context.tokens().acquire().await.unwrap();
            let result = run(context, &quiet, &token, std::future::pending(), |_| {}).await;
            statuses.push(result.unwrap().status);
        }
        statuses
    });
    assert_eq!(statuses, [Status::Exited(0), Status::Exited(0)]);
}

/// The caller gets each line of standard error while the child runs, and the capture keeps the whole stream. The
/// child writes a line, then waits until the caller has seen it, so lines that arrive only at exit end in the
/// deadline. A line of 1 MiB arrives, and a longer one does not. Catches lines delayed until exit, split lines, lost
/// final lines without line feeds, and lost captured bytes. Catches off-by-one bounds and bounds failing captures.
/// Oracle: the lines that the script writes, and the 1 MiB bound of the process contract.
#[test]
fn each_line_of_standard_error_arrives_while_the_child_runs() {
    let seen = std::env::temp_dir().join(format!("sr-process-seen-{}", std::process::id()));
    #[cfg(unix)]
    let script = format!(
        "echo first >&2; while [ ! -e {} ]; do sleep 0.01; done; printf sec >&2; sleep 0.2; echo ond >&2; \
         head -c 1048576 /dev/zero | tr '\\0' y >&2; echo >&2; head -c 1048577 /dev/zero | tr '\\0' x >&2; \
         printf '\\nlast' >&2",
        seen.display()
    );
    #[cfg(windows)]
    let script = format!(
        "$e = [Console]::OpenStandardError(); \
         function W($t) {{ $b = [Text.Encoding]::ASCII.GetBytes($t); $e.Write($b, 0, $b.Length); $e.Flush() }}; \
         W ('first' + [char]10); while (-not [IO.File]::Exists('{}')) {{ [Threading.Thread]::Sleep(10) }}; \
         W 'sec'; [Threading.Thread]::Sleep(200); W ('ond' + [char]10); \
         W ('y' * 1048576 + [char]10); W ('x' * 1048577 + [char]10 + 'last')",
        seen.display()
    );
    let mut lines = Vec::new();
    let runtime = Runtime::new().unwrap();
    let result = runtime
        .run(async |context| {
            run(
                context,
                &shell(&script),
                &context.tokens().acquire().await.unwrap(),
                std::future::pending(),
                |line| {
                    if line == b"first" {
                        fs::write(&seen, b"").unwrap();
                    }
                    lines.push(String::from_utf8_lossy(line).into_owned());
                },
            )
            .await
        })
        .unwrap();
    fs::remove_file(&seen).unwrap();
    assert_eq!(result.status, Status::Exited(0));
    let long = "y".repeat(1 << 20);
    assert!(
        lines == ["first", "second", &long, "last"],
        "{:?}",
        lines.iter().map(String::len).collect::<Vec<_>>()
    );
    let stream = format!("first\nsecond\n{long}\n{}\nlast", "x".repeat((1 << 20) + 1));
    assert!(output(&result).1 == stream.as_bytes(), "{}", result.stderr.bytes());
}

/// Contract: the output of a child arrives while other children write nothing.
/// Catches a runtime whose threads the quiet pipes of other children hold. Then no line of the child arrives, and its
/// capture ends incomplete after the drain.
/// Two quiet children hold four output pipes open. A third child writes one line and exits.
#[test]
fn the_output_of_a_child_arrives_while_others_are_quiet() {
    #[cfg(unix)]
    let (quiet, talker) = (spec("/bin/sleep", &["5"]), shell("echo line >&2"));
    #[cfg(windows)]
    let (quiet, talker) = (
        shell("[Threading.Thread]::Sleep(5000)"),
        shell(
            "$e = [Console]::OpenStandardError(); $b = [Text.Encoding]::ASCII.GetBytes('line' + [char]10); \
             $e.Write($b, 0, $b.Length)",
        ),
    );
    let mut lines = Vec::new();
    let result = Runtime::new().unwrap().run(async |context| {
        let token = context.tokens().acquire().await.unwrap();
        let mut quiet: Vec<_> = (0..2)
            .map(|_| Some(Box::pin(run(context, &quiet, &token, std::future::pending(), |_| {}))))
            .collect();
        let mut talking = pin!(run(context, &talker, &token, std::future::pending(), |line| {
            lines.push(line.to_vec());
        }));
        poll_fn(|cx| {
            for child in &mut quiet {
                if child.as_mut().is_some_and(|run| run.as_mut().poll(cx).is_ready()) {
                    *child = None;
                }
            }
            talking.as_mut().poll(cx)
        })
        .await
        .unwrap()
    });
    assert_eq!(result.status, Status::Exited(0));
    assert!(result.stderr.complete());
    assert_eq!(lines, [b"line"]);
}

/// Runs `spec` with a stop after `stop_after`, if given. Returns how the child ended and how long it took.
async fn ending(context: &Context, spec: ProcessSpec, stop_after: Option<Duration>) -> (Status, Duration) {
    let stop = async move {
        match stop_after {
            Some(delay) => tokio::time::sleep(delay).await,
            None => std::future::pending().await,
        }
    };
    let started = Instant::now();
    // A lost kill fails here instead of hanging. The dropped run kills its tree.
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        run(context, &spec, &context.tokens().acquire().await.unwrap(), stop, |_| {}),
    )
    .await
    .expect("the child ends")
    .unwrap();
    assert!(result.cleaned);
    (result.status, started.elapsed())
}

/// The Unix endings: exit, signal, deadline, cancellation, a grace kill, and a stop after a deadline.
/// Returns the program and status of each child, in order.
#[cfg(unix)]
async fn endings(context: &Context) -> Vec<(&'static str, &'static str)> {
    assert_eq!(ending(context, shell("exit 3"), None).await.0, Status::Exited(3));
    assert_eq!(
        ending(context, shell("kill -KILL $$"), None).await.0,
        Status::Signaled(9)
    );
    let mut sleeper = spec("/bin/sleep", &["30"]);
    sleeper.deadline = Some(Duration::from_millis(100));
    let (ended, took) = ending(context, sleeper.clone(), None).await;
    assert_eq!(ended, Status::Deadline);
    assert!(took < Duration::from_secs(1), "{took:?}");
    sleeper.deadline = None;
    let cancelled = ending(context, sleeper, Some(Duration::from_millis(100))).await;
    assert_eq!(cancelled.0, Status::Cancelled);
    let mut stubborn = shell("trap '' TERM; while :; do sleep 1; done");
    stubborn.deadline = Some(Duration::from_millis(100));
    let (ended, took) = ending(context, stubborn.clone(), None).await;
    assert_eq!(ended, Status::Deadline);
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_secs(3),
        "{took:?}"
    );
    // The stop completes during the grace period of an earlier deadline. The first ending stays.
    stubborn.deadline = Some(Duration::from_millis(50));
    let late = ending(context, stubborn, Some(Duration::from_millis(150))).await;
    assert_eq!(late.0, Status::Deadline);
    vec![
        ("sh", "Exited(3)"),
        ("sh", "Signaled(9)"),
        ("sleep", "Deadline"),
        ("sleep", "Cancelled"),
        ("sh", "Deadline"),
        ("sh", "Deadline"),
    ]
}

/// The Windows endings: exit, deadline, and cancellation. A deadline or a stop kills the job at once,
/// because Windows has no polite stop for a whole job.
/// Returns the program and status of each child, in order.
#[cfg(windows)]
async fn endings(context: &Context) -> Vec<(&'static str, &'static str)> {
    let exit = spec(&system("cmd.exe"), &["/D", "/C", "exit 3"]);
    assert_eq!(ending(context, exit, None).await.0, Status::Exited(3));
    let mut sleeper = spec(&system("PING.EXE"), &["-n", "30", "127.0.0.1"]);
    sleeper.deadline = Some(Duration::from_millis(100));
    let (ended, took) = ending(context, sleeper.clone(), None).await;
    assert_eq!(ended, Status::Deadline);
    assert!(took < Duration::from_secs(1), "{took:?}");
    sleeper.deadline = None;
    let cancelled = ending(context, sleeper, Some(Duration::from_millis(100))).await;
    assert_eq!(cancelled.0, Status::Cancelled);
    vec![
        ("cmd.exe", "Exited(3)"),
        ("PING.EXE", "Deadline"),
        ("PING.EXE", "Cancelled"),
    ]
}

/// Exit codes, signals, deadlines, and cancellation each have their own status. On Unix, a child that ignores SIGTERM
/// dies after the one-second grace period, and a stop after a deadline keeps the deadline status. Relative programs
/// and missing programs fail before a child exists. A trace records each child on a lane of its own, named after its
/// program, with its status. Catches signals reported as exits, stops waiting for children, omitted grace kills,
/// completed stop futures polled again, and child traces on root or unnamed lanes. Oracle: POSIX exit and signal
/// numbers, the exit code of `cmd`, and the grace period of the runtime contracts.
#[test]
fn each_ending_has_its_own_status() {
    let trace = std::env::temp_dir().join(format!("sr-process-trace-{}.json", std::process::id()));
    let missing = if cfg!(windows) {
        r"C:\nonexistent\sr-program.exe"
    } else {
        "/nonexistent/sr-program"
    };
    let runtime = Runtime::new().unwrap();
    let expected = runtime.run(async |context| {
        context.start_trace(&trace).unwrap();
        let expected = endings(context).await;
        let relative = run(
            context,
            &spec("sh", &[]),
            &context.tokens().acquire().await.unwrap(),
            std::future::pending(),
            |_| {},
        )
        .await
        .unwrap_err();
        assert_eq!(relative.kind(), std::io::ErrorKind::InvalidInput);
        let missing = run(
            context,
            &spec(missing, &[]),
            &context.tokens().acquire().await.unwrap(),
            std::future::pending(),
            |_| {},
        )
        .await
        .unwrap_err();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
        assert!(context.end_trace().is_none());
        expected
    });
    let events = crate::sys::rt::tests::spans(&fs::read(&trace).unwrap());
    fs::remove_file(&trace).unwrap();
    let spans: Vec<_> = events.iter().filter(|event| event.category == "process").collect();
    let children: Vec<(&str, &str)> = spans
        .iter()
        .map(|span| (span.name.as_str(), span.args[0].1.as_str()))
        .collect();
    assert_eq!(children, expected);
    let lanes: crate::model::hash::FastSet<u64> = spans.iter().map(|span| span.lane).collect();
    assert_eq!(lanes.len(), spans.len());
    for span in spans {
        let named = |event: &&crate::sys::rt::tests::Span| event.name == "thread_name" && event.lane == span.lane;
        assert_eq!(events.iter().find(named).unwrap().args[0].1, span.name);
    }
}

/// The least CPU time that the busy child of the CPU test wrote. Unix `times` reports shell user/system time, then
/// child user/system time. Values such as `0m1.250s` round to milliseconds. On Windows the child writes the time of
/// its descendant in units of 100 ns.
fn reported(result: &ProcessResult) -> Duration {
    let text = String::from_utf8(output(result).0).unwrap();
    #[cfg(unix)]
    return {
        let values: Vec<Duration> = (text.split_whitespace())
            .map(|value| {
                let (minutes, seconds) = value.strip_suffix('s').unwrap().split_once('m').unwrap();
                let time = Duration::from_secs(minutes.parse::<u64>().unwrap() * 60)
                    + Duration::from_secs_f64(seconds.parse().unwrap());
                time.saturating_sub(Duration::from_micros(500))
            })
            .collect();
        assert_eq!(values.len(), 4, "{text}");
        values.into_iter().sum()
    };
    #[cfg(windows)]
    return Duration::from_nanos(text.trim().parse::<u64>().unwrap() * 100);
}

/// The variable that makes this test binary act as the parent in the parent-death proof.
const PARENT: &str = "SUBROSA_PROCESS_TEST_PARENT";

/// Contract (`ProcessResult::cpu`): tree CPU includes descendants waited on by the child. Process trace spans record
/// that time in microseconds. A child that sleeps has little. Catches a time without the descendants of the child, a
/// time that is the wall time or zero, and a span without it. Oracle: the busy child runs a loop in a descendant,
/// then writes the CPU time that the system counted for the descendant. The tree holds at least that.
/// Stop the loop on CPU time. A fixed amount of shell work can exceed the deadline under load.
#[test]
fn own_machine_the_cpu_time_of_a_tree_holds_its_descendants() {
    #[cfg(unix)]
    let (busy, idle) = {
        const ROLE: &str = "SUBROSA_PROCESS_CPU_CHILD";
        if std::env::var_os(ROLE).is_some() {
            let started = Instant::now();
            loop {
                let mut cpu = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                // SAFETY: The process clock writes to a live timespec.
                #[expect(unsafe_code, reason = "the Unix process CPU clock")]
                let status = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &raw mut cpu) };
                assert_eq!(status, 0);
                if cpu.tv_sec > 0 || cpu.tv_nsec >= 150_000_000 {
                    return;
                }
                assert!(started.elapsed() < Duration::from_secs(10));
            }
        }
        let mut child = shell(r#""$0" --exact "$1" > /dev/null && times"#);
        child.args.push(std::env::current_exe().unwrap().into_os_string());
        child.args.push(std::thread::current().name().unwrap().into());
        child.env.push((ROLE.into(), "1".into()));
        (child, spec("/bin/sleep", &["1"]))
    };
    #[cfg(windows)]
    let (busy, idle) = (
        shell(&format!(
            "{}$p.WaitForExit(); $p.TotalProcessorTime.Ticks",
            descendant(
                r"WindowsPowerShell\v1.0\powershell.exe",
                "-NoProfile -NonInteractive -Command $me=[Diagnostics.Process]::GetCurrentProcess(); \
                 $until=$me.TotalProcessorTime.TotalMilliseconds+150; while($me.TotalProcessorTime.TotalMilliseconds -lt $until){}"
            )
        )),
        spec(&system("PING.EXE"), &["-n", "2", "127.0.0.1"]),
    );
    let scratch = crate::scratch::Scratch::new("process-cpu").unwrap();
    // The observer control keeps passive CPU for both clients, including their waited-for descendants.
    let workload = super::measure(&[busy.clone(), busy.clone()], false).unwrap();
    let mut minimum = Duration::ZERO;
    for client in &workload.results {
        assert_eq!(client.status, Status::Exited(0));
        let observed = reported(client);
        assert!(observed >= Duration::from_millis(100), "{observed:?}");
        minimum += observed;
    }
    assert!(
        workload.cpu.unwrap() >= minimum,
        "workload {:?}, descendants {minimum:?}",
        workload.cpu
    );
    assert_eq!(workload.memory.measure, crate::format::admission::Measure::Unknown);
    let trace = scratch.join("trace.json");
    for (spec, busy) in [(busy, true), (idle, false)] {
        let started = Instant::now();
        let result = Runtime::new().unwrap().run(async |context| {
            context.start_trace(&trace).unwrap();
            let token = context.tokens().acquire().await.unwrap();
            let result = run(context, &spec, &token, std::future::pending(), |_| {})
                .await
                .unwrap();
            assert!(context.end_trace().is_none());
            result
        });
        let wall = started.elapsed();
        assert_eq!(result.status, Status::Exited(0));
        let cpu = result.cpu;
        if busy {
            let reported = reported(&result);
            let bounds = format!("cpu {cpu:?}, reported {reported:?}");
            assert!(reported >= Duration::from_millis(100), "{bounds}");
            assert!(cpu >= reported, "{bounds}");
        } else {
            assert!(cpu * 10 <= wall, "cpu {cpu:?}, wall {wall:?}");
        }
        let spans = crate::sys::rt::tests::spans(&fs::read(&trace).unwrap());
        let span = spans.iter().find(|span| span.category == "process").unwrap();
        let micros = (span.args.iter()).find_map(|(key, value)| (key == "cpu").then_some(value.as_str()));
        assert_eq!(micros, Some(cpu.as_micros().to_string().as_str()));
    }
}

/// A script that starts a 600-second grandchild, which shares the stdout pipe of the child. With `pid`, it also writes
/// the process id of the grandchild to that file and the line `ready` to stderr, then waits.
fn grandchild(pid: Option<&Path>) -> String {
    #[cfg(unix)]
    let (start, id, wait) = ("sleep 600 & ".to_owned(), "$!", "wait");
    #[cfg(windows)]
    let (start, id, wait) = (descendant("PING.EXE", "-n 600 127.0.0.1"), "$p.Id", "$p.WaitForExit()");
    let Some(pid) = pid else {
        return start;
    };
    #[cfg(unix)]
    let write = format!("echo {id} > {}; echo ready >&2", pid.display());
    #[cfg(windows)]
    let write = format!(
        "[IO.File]::WriteAllText('{}', {id}); [Console]::Error.WriteLine('ready')",
        pid.display()
    );
    format!("{start}{write}; {wait}")
}

/// A grandchild that outlives its parent dies when its tree is cleaned. A tree also dies when the `sr` process that
/// owns it dies: this test runs itself as that parent and kills it. Catches surviving process trees after exit,
/// grandchildren retaining pipes, missing Unix guardians, and Windows jobs outliving their last handle. Oracle: the
/// stdout pipe that the first grandchild holds, and the process id that the second one writes. The parent marks the
/// tree as held on a line of its script, which `run` gives only after the spawn registers the tree.
#[test]
fn trees_die_with_their_child_and_with_their_parent() {
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os("SUBROSA_TEST_ASSIGNMENT") {
        assignment_failure(&PathBuf::from(dir));
        return;
    }
    if let Some(dir) = std::env::var_os(PARENT) {
        // The parent role: hold a tree until this process is killed.
        let dir = PathBuf::from(dir);
        let mut held = shell(&grandchild(Some(&dir.join("grandchild"))));
        held.deadline = None;
        // `run` gives a line only after the tree is held, so `ready` exists only then.
        let ready = |line: &[u8]| {
            if line.trim_ascii() == b"ready" {
                fs::write(dir.join("ready"), "").unwrap();
            }
        };
        let ended = Runtime::new().unwrap().run(async |context| {
            run(
                context,
                &held,
                &context.tokens().acquire().await.unwrap(),
                std::future::pending(),
                ready,
            )
            .await
        });
        panic!("the test kills this process before its tree ends: {ended:?}");
    }
    let runtime = Runtime::new().unwrap();
    let result = runtime
        .run(async |context| {
            run(
                context,
                &shell(&grandchild(None)),
                &context.tokens().acquire().await.unwrap(),
                std::future::pending(),
                |_| {},
            )
            .await
        })
        .unwrap();
    assert_eq!((result.status, result.cleaned), (Status::Exited(0), true));
    // The grandchild holds the stdout pipe, so a complete capture shows that it is gone.
    assert!(result.stdout.complete());

    let dir = crate::scratch::Scratch::new("process-parent").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let mut parent = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "sys::process::tests::trees_die_with_their_child_and_with_their_parent",
        ])
        .env(PARENT, &dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ready = dir.join("ready");
    let started = Instant::now();
    while !ready.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the parent did not start its tree"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let grandchild = watch(
        fs::read_to_string(dir.join("grandchild"))
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
    );
    assert!(alive(&grandchild));
    parent.kill().unwrap();
    parent.wait().unwrap();
    let killed = Instant::now();
    while alive(&grandchild) {
        assert!(
            killed.elapsed() < Duration::from_secs(5),
            "the tree outlived its parent"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A write handle with the sharing flags that the background flush uses.
#[cfg(windows)]
fn writer(program: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
    fs::File::options()
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(program)
        .unwrap()
}

/// A Windows program waits for a temporary writer, while other root futures run. A permanent writer stays an error.
/// Catches a launch that fails during a background flush, a wait that blocks the root, and a wait that spins.
/// Oracle: a write handle makes CreateProcess return 32. Releasing it permits cmd to print one line and exit 23.
/// The 500 ms holder needs at most ten start polls. Six more polls allow other wakes.
#[cfg(windows)]
#[test]
fn a_program_waits_for_a_writer_without_blocking_the_root() {
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    let dir = crate::scratch::Scratch::new("process-sharing").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let program = dir.join("program.exe");
    fs::copy(system("cmd.exe"), &program).unwrap();
    let held = writer(&program);
    let error = std::process::Command::new(&program)
        .args(["/d", "/c", "exit 99"])
        .spawn()
        .unwrap_err();
    assert_eq!(error.raw_os_error(), i32::try_from(ERROR_SHARING_VIOLATION).ok());
    let child = spec(program.to_str().unwrap(), &["/d", "/c", "echo started&exit 23"]);
    let (result, polls) = Runtime::new().unwrap().run(async |context| {
        let token = context.tokens().acquire().await.unwrap();
        let release = async move {
            crate::sys::rt::sleep(Duration::from_millis(500)).await;
            drop(held);
        };
        let mut starting = pin!(start(context, &child, &token, std::future::pending(), |_| {}));
        let mut polls = 0;
        let observed = poll_fn(|cx| {
            polls += 1;
            starting.as_mut().poll(cx)
        });
        let (child, ()) = crate::sys::rt::both(observed, release).await;
        (child.unwrap().end().await.unwrap(), polls)
    });
    assert!(polls <= 16, "{polls} start polls");
    assert_eq!(result.status, Status::Exited(23));
    assert_eq!(output(&result), (b"started\r\n".to_vec(), Vec::new()));
    assert!(result.cleaned);
    let held = writer(&program);
    let error = Runtime::new().unwrap().run(async |context| {
        let token = context.tokens().acquire().await.unwrap();
        tokio::time::timeout(
            Duration::from_secs(5),
            run(context, &child, &token, std::future::pending(), |_| {}),
        )
        .await
        .expect("a permanent sharing violation stays bounded")
        .unwrap_err()
    });
    drop(held);
    assert_eq!(error.raw_os_error(), i32::try_from(ERROR_SHARING_VIOLATION).ok());
}

/// Windows replacement waits for a temporary writer and keeps the program's exit code.
/// Catches `sr run` returning a sharing violation while a writer holds its final program.
/// Oracle: a write handle refuses a launch with 32. A released cmd exits 23.
#[cfg(windows)]
#[test]
fn a_replaced_program_waits_for_a_writer() {
    use std::process::Command;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    const PROGRAM: &str = "SUBROSA_PROCESS_REPLACE_PROGRAM";
    const TEST: &str = "sys::process::tests::a_replaced_program_waits_for_a_writer";
    if let Some(program) = std::env::var_os(PROGRAM) {
        let program = PathBuf::from(program);
        let held = writer(&program);
        let mut command = Command::new(&program);
        command.args(["/d", "/c", "exit 23"]);
        let error = command.spawn().unwrap_err();
        assert_eq!(error.raw_os_error(), i32::try_from(ERROR_SHARING_VIOLATION).ok());
        drop(std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            drop(held);
        }));
        panic!("{}", super::replace(command));
    }
    let dir = crate::scratch::Scratch::new("process-replace").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let program = dir.join("program.exe");
    fs::copy(system("cmd.exe"), &program).unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut child = spec(exe.to_str().unwrap(), &["--exact", TEST, "--nocapture"]);
    child.stdout = false;
    child.env.push((PROGRAM.into(), program.into_os_string()));
    let result = Runtime::new()
        .unwrap()
        .run(async |context| {
            run(
                context,
                &child,
                &context.tokens().acquire().await.unwrap(),
                std::future::pending(),
                |_| {},
            )
            .await
        })
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(result.status, Status::Exited(23), "{:?}", output(&result));
    assert!(result.cleaned);
}

/// Contract: the kernel decides which file is a program. A file that it refuses, such as the test binary of another
/// target, does not start. Catches the shell of `execvp`, which runs such a file as a script and can end with success.
/// Oracle: `execve(2)`, which gives `ENOEXEC` for a file of no known format. Another test of the process can register a
/// start helper, which reports the refusal in its own way.
#[cfg(unix)]
#[test]
fn a_file_that_the_kernel_refuses_does_not_start() {
    use std::os::unix::fs::PermissionsExt;
    if !crate::alone::alone("sys::process::tests::a_file_that_the_kernel_refuses_does_not_start") {
        return;
    }
    let dir = crate::scratch::Scratch::new("process-refused").unwrap();
    let file = dir.join("module.wasm");
    fs::write(&file, "exit 0\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    let child = spec(file.to_str().unwrap(), &[]);
    let refused = Runtime::new().unwrap().run(async |context| {
        let token = context.tokens().acquire().await.unwrap();
        run(context, &child, &token, std::future::pending(), |_| {}).await.err()
    });
    assert_eq!(refused.and_then(|error| error.raw_os_error()), Some(libc::ENOEXEC));
}

/// Contract (`process::found`): a name of more than one component is a path as written, from the current directory,
/// and takes no search of `PATH`. Catches a search of `PATH` for such a path, which finds another program or none.
/// Oracle: Cargo and nextest run each test in the root of its package, which holds `src/main.rs`.
#[test]
fn a_program_path_with_a_separator_takes_no_search() {
    let root = std::env::current_dir().unwrap();
    assert_eq!(found("src/main.rs"), Some(root.join("src").join("main.rs")));
}

/// The native debugger holds a failed start's exit event. No token returns before that native exit completes.
/// The manual Windows qualification runs this role through the existing tree-lifetime test entry.
#[cfg(windows)]
fn assignment_failure(dir: &Path) {
    Runtime::new().unwrap().run(async |context| {
        let mut held = Vec::new();
        for _ in 1..context.tokens().count() {
            held.push(context.tokens().acquire().await.unwrap());
        }
        drop(super::completion_info().unwrap());
        fs::write(dir.join("prepared"), std::process::id().to_string()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !dir.join("armed").exists() {
            assert!(
                Instant::now() < deadline,
                "the native debugger does not arm the assignment"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let result = run(
            context,
            &spec(&system("cmd.exe"), &["/c", "exit", "0"]),
            &context.tokens().acquire().await.unwrap(),
            std::future::pending(),
            |_| {},
        )
        .await;
        let error = result.unwrap_err();
        fs::write(dir.join("error"), format!("{error:?}")).unwrap();
        assert_eq!(error.raw_os_error(), Some(5));
        let available = context.tokens().idle().map(drop);
        fs::write(dir.join("available"), format!("{available:?}")).unwrap();
        assert_eq!(
            available, None,
            "an unconfirmed failed start retains its complete token"
        );
        let token = context.tokens().acquire().await.unwrap();
        assert_eq!(context.tokens().idle().map(drop), None, "the token returns once");
        fs::write(dir.join("returned-once"), "returned").unwrap();
        drop(token);
        drop(held);
    });
}
