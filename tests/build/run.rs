//! The output and exit status of the final program of `sr run`.

use std::{fs, io::Write, process::Stdio};

use super::{Scratch, await_until, exit_of, json::Json};

/// An agent must read a prompt before sending input. Each stream must preserve its bytes through a nonzero exit.
/// Catches unframed or delayed output, lost binary data, and a build status that hides the child's exit code. A read can
/// split a character, and only the parts of that character can leave the text.
/// The child fixture supplies the expected prompt, output bytes, and native exit code.
#[test]
fn run_json_streams_a_prompt_binary_bytes_and_the_exit_code() {
    let scratch = Scratch::new("run-json");
    scratch.write(
        "app/src/main.rs",
        r#"use std::io::{Read, Write};
fn main() {
    let mut out = std::io::stdout().lock();
    out.write_all(b"ready> ").unwrap();
    out.flush().unwrap();
    let mut answer = [0; 3];
    std::io::stdin().read_exact(&mut answer).unwrap();
    out.write_all(&answer).unwrap();
    out.write_all("\u{2192}".repeat(21845).as_bytes()).unwrap();
    out.flush().unwrap();
    std::io::stderr().write_all(&[255, 0, 10]).unwrap();
    std::process::exit(if cfg!(windows) { i32::from_be_bytes([0xc0, 0, 0, 42]) } else { 7 });
}
"#,
    );
    let log = scratch.0.join("run.jsonl");
    let errors = scratch.0.join("run.stderr");
    let mut child = scratch
        .command(&["run", "--format", "json"])
        .stdin(Stdio::piped())
        .stdout(fs::File::create(&log).unwrap())
        .stderr(fs::File::create(&errors).unwrap())
        .spawn()
        .unwrap();
    await_until(
        || fs::read_to_string(&log).unwrap().contains("ready> "),
        &mut child,
        &errors,
    );
    child.stdin.take().unwrap().write_all(b"ok\n").unwrap();
    let (code, last) = if cfg!(windows) {
        (-1_073_741_782, r#"{"type":"exit","code":3221225514}"#)
    } else {
        (7, r#"{"type":"exit","code":7}"#)
    };
    assert_eq!(exit_of(child, "sr run --format json").code(), Some(code));
    assert_eq!(fs::read(errors).unwrap(), b"");
    let text = fs::read_to_string(log).unwrap();
    let records: Vec<_> = text.lines().map(Json::parse).collect();
    assert_eq!(text.lines().last(), Some(last));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    for record in records
        .iter()
        .skip_while(|record| record.get("type").text() != "build")
        .skip(1)
    {
        let target = match record.get("type").text() {
            "stdout" => &mut stdout,
            "stderr" => &mut stderr,
            "exit" => continue,
            other => panic!("unexpected record {other}"),
        };
        let bytes = match (record.get("text"), record.get("base64")) {
            (Json::Text(text), Json::Null) => text.as_bytes().to_vec(),
            (Json::Null, Json::Text(data)) if data.len() == 4 => subrosa::format::base64::decode(data).unwrap(),
            other => panic!("unexpected output fields {other:?}"),
        };
        assert!((1..=16384).contains(&bytes.len()));
        target.extend(bytes);
    }
    let mut expected = b"ready> ok\n".to_vec();
    expected.extend("\u{2192}".repeat(21845).as_bytes());
    assert_eq!(stdout, expected);
    assert_eq!(stderr, [255, 0, 10]);
}

/// A signal addressed only to `sr` must reach the running program. The final record and native status must agree.
/// The test sends SIGTERM to the wrapper alone. Both the process status and the final record must report that
/// signal.
#[cfg(unix)]
#[test]
fn run_json_reports_a_signal_sent_to_the_wrapper() {
    use std::os::unix::process::ExitStatusExt;

    let scratch = Scratch::new("run-json-signal");
    scratch.write(
        "app/src/main.rs",
        "fn main() { println!(\"listening\"); std::thread::sleep(std::time::Duration::from_secs(15)); }\n",
    );
    let log = scratch.0.join("signal.jsonl");
    let mut child = scratch
        .command(&["--format=json", "run"])
        .stdout(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    await_until(
        || fs::read_to_string(&log).unwrap().contains("listening"),
        &mut child,
        &log,
    );
    super::signal(child.id(), "TERM");
    assert_eq!(exit_of(child, "signal sent to sr").signal(), Some(libc::SIGTERM));
    let stream = fs::read_to_string(log).unwrap();
    assert_eq!(stream.lines().last(), Some(r#"{"type":"exit","signal":15}"#));
}

/// A service can handle several termination requests before it exits. A second request must not stop the relay.
/// The child prints one marker per signal and exits 23 after the second. A stopped relay loses the second
/// marker.
#[cfg(unix)]
#[test]
fn run_json_keeps_reporting_after_a_handled_signal() {
    let scratch = Scratch::new("run-json-handled");
    scratch.write(
        "app/src/main.rs",
        r#"use std::os::unix::process::CommandExt;
fn main() {
    let script = r"n=0
trap 'n=$((n+1)); echo handled-$n' TERM
echo listening
turn=0
while [ $turn -lt 100 ]; do
    if [ $n -eq 2 ]; then exit 23; fi
    turn=$((turn+1))
    sleep 0.1
done
exit 99";
    let error = std::process::Command::new("/bin/sh").args(["-c", script]).exec();
    panic!("{error}");
}
"#,
    );
    let log = scratch.0.join("handled.jsonl");
    let mut child = scratch
        .command(&["run", "--format=json"])
        .stdin(Stdio::null())
        .stdout(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    for phrase in ["listening", "handled-1"] {
        await_until(|| fs::read_to_string(&log).unwrap().contains(phrase), &mut child, &log);
        super::signal(child.id(), "TERM");
    }
    assert_eq!(exit_of(child, "service that handles two signals").code(), Some(23));
    assert_eq!(
        fs::read_to_string(log).unwrap().lines().last(),
        Some(r#"{"type":"exit","code":23}"#)
    );
}
