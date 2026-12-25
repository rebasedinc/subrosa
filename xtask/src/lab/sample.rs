//! The native measurement boundary. The host prepares one command and one, five or eight private working directories.

use super::{Cost, ProcessSpec, Status, Writer, named, process, spec, write};
use std::{
    fs::File,
    path::Path,
    process::Command,
    sync::{
        OnceLock,
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};

const INTERVAL: Duration = Duration::from_secs(1);

pub(super) fn footprint(paths: &[String]) -> Result<u64, String> {
    subrosa::store::footprint(paths)
        .map(|size| size.physical)
        .map_err(|error| error.to_string())
}

fn split(words: &[String]) -> Result<(&[String], &[String]), String> {
    let n = words.iter().position(|w| w == "--").ok_or("missing sample separator")?;
    Ok((&words[..n], &words[n + 1..]))
}

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let [out, seconds, mode, rest @ ..] = args else {
        return Err("incomplete workload".into());
    };
    let seconds = seconds
        .parse::<u64>()
        .ok()
        .filter(|n| (1..=86400).contains(n))
        .ok_or("invalid workload deadline")?;
    let (diagnostic, rest) = match (mode.as_str(), rest) {
        ("diagnostic", [code, message, tail @ ..]) => {
            let code = code.parse::<i32>().map_err(|e| e.to_string())?;
            if !matches!(code, 1 | 101) || message.is_empty() {
                return Err("invalid expected diagnostic".into());
            }
            (Some((code, message.as_bytes())), tail)
        }
        ("on" | "off", _) => (None, rest),
        _ => return Err("invalid sampling mode".into()),
    };
    let (paths, rest) = split(rest)?;
    let (trees, argv) = split(rest)?;
    let [program, arguments @ ..] = argv else {
        return Err("missing workload command".into());
    };
    if !matches!(trees.len(), 1 | 5 | 8) || diagnostic.is_some() && trees.len() != 1 || paths.is_empty() {
        return Err("invalid workload scope".into());
    }
    let out = Path::new(out);
    let specs: Vec<_> = trees
        .iter()
        .map(|tree| ProcessSpec {
            stdout: true,
            deadline: Some(Duration::from_secs(seconds)),
            ..spec(Command::new(program).args(arguments).current_dir(tree))
        })
        .collect();
    let collect = mode != "off";
    std::thread::scope(|scope| {
        let (done, stop) = mpsc::sync_channel::<()>(0);
        let sampler = scope.spawn(move || {
            let mut peak = None;
            if collect {
                for _ in 0..seconds {
                    match stop.recv_timeout(INTERVAL) {
                        Err(RecvTimeoutError::Timeout) => {
                            let size = footprint(paths).ok()?;
                            if stop.try_recv() != Err(mpsc::TryRecvError::Empty) {
                                break;
                            }
                            peak = Some(size.max(peak.unwrap_or_default()));
                        }
                        _ => break,
                    }
                }
            }
            peak
        });
        let first = OnceLock::new();
        let trial = process::Measurement::observe(&specs, collect, |line, start| {
            if let Some((_, expected)) = diagnostic
                && line.trim_ascii() == expected
            {
                first.get_or_init(|| start.elapsed());
            }
        })
        .map_err(named(program))?;
        drop(done);
        let mut w = Writer::new();
        w.object_start();
        Cost::from_trial(&trial).write_fields(&mut w);
        if let Some(delay) = first.get() {
            w.key("diagnostic_ns");
            w.u64(u64::try_from(delay.as_nanos()).map_err(|e| e.to_string())?);
        }
        w.key("client_ns");
        w.array_start();
        for exit in &trial.exits {
            w.u64(u64::try_from(exit.as_nanos()).map_err(|e| e.to_string())?);
        }
        w.array_end();
        w.key("io_method");
        w.string(if cfg!(windows) {
            "job-transfer"
        } else if cfg!(target_os = "linux") {
            "cgroup-io-stat"
        } else {
            "darwin-diskio-sample"
        });
        for (i, key) in ["read_bytes", "write_bytes"].iter().enumerate() {
            w.key(key);
            if let Some(bytes) = trial.io_bytes {
                w.u64(bytes[i]);
            } else {
                w.null();
            }
        }
        w.key("status");
        w.array_start();
        for result in &trial.results {
            w.string(if result.leaked || !result.cleaned {
                "unclean exit"
            } else if let Some((code, _)) = diagnostic {
                if result.status == Status::Exited(code) && first.get().is_some() {
                    "expected error"
                } else {
                    "failed"
                }
            } else if result.status == Status::Exited(0) {
                "ok"
            } else {
                "failed"
            });
        }
        w.array_end();
        w.object_end();
        // Preserve the timing even if a later file or disk counter fails.
        write(out.join("measurement.json"), w.finish())?;
        for (i, result) in trial.results.into_iter().enumerate() {
            for (name, stream) in [("stdout", result.stdout), ("stderr", result.stderr)] {
                let file = out.join(format!("{i}.{name}"));
                let mut reader = stream.reader().map_err(named(&file))?;
                std::io::copy(&mut reader, &mut File::create(&file).map_err(named(&file))?).map_err(named(&file))?;
            }
        }
        let mut w = Writer::new();
        w.object_start();
        w.key("disk_interval_ns");
        w.u64(INTERVAL.as_nanos().try_into().expect("the interval fits u64"));
        w.key("workspace_peak_bytes");
        if let Some(peak) = sampler.join().map_err(|_| "workspace sampler failed")? {
            w.u64(peak);
        } else {
            w.null();
        }
        w.object_end();
        write(out.join("allocation.json"), w.finish())
    })
}
