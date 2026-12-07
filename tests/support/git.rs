use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// How long a git process of a test may run.
const DEADLINE: Duration = Duration::from_secs(60);

/// Runs git with `args` in `dir`, and gives its standard output, trimmed. A git that runs past [`DEADLINE`] fails the
/// test.
pub(crate) fn run(dir: &Path, args: &[&str]) -> String {
    let mut child = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // git before 2.32 reads no `GIT_CONFIG_GLOBAL`, so a home with no configuration hides that of the user.
        .env("GIT_CONFIG_GLOBAL", dir.join(".none"))
        .env("HOME", dir.join(".none"))
        .env("XDG_CONFIG_HOME", dir.join(".none"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let drain = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).unwrap();
            bytes
        })
    };
    let stdout = drain(Box::new(child.stdout.take().unwrap()));
    let stderr = drain(Box::new(child.stderr.take().unwrap()));
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > DEADLINE {
            drop(child.kill());
            drop(child.wait());
            panic!("git {args:?} did not end in {DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let (stdout, stderr) = (stdout.join().unwrap(), stderr.join().unwrap());
    assert!(status.success(), "git {args:?}: {}", String::from_utf8_lossy(&stderr));
    String::from_utf8_lossy(&stdout).trim().to_owned()
}

pub(crate) fn file_url(dir: &Path) -> String {
    let path = dir.display().to_string().replace('\\', "/");
    match path.starts_with('/') {
        true => format!("file://{path}"),
        false => format!("file:///{path}"),
    }
}

pub(crate) fn processes(trace: &str) -> usize {
    [r#""name":"git","cat":"process""#, r#""name":"git.exe","cat":"process""#]
        .iter()
        .map(|span| trace.matches(span).count())
        .sum()
}
