//! Signed team libraries through the build and signing command entry points.
use super::{Scratch, origin};
use std::{
    collections::BTreeMap,
    process::{Command, Output},
    sync::{Arc, Mutex},
};
use subrosa::format::{log::Key, team::Manifest, trace::OBSERVATION};

// The public conformance key comes from the signed-note vectors. The seed is 32 bytes of 1.
const SEED: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const NAMESPACE: &str = "ci";
const ROWS: &str = include_str!("../../fuzz/corpus/log/seed-team");
type Objects = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

fn bucket() -> (String, Objects, Arc<Mutex<Vec<String>>>) {
    let objects = Objects::default();
    let held = objects.clone();
    let (url, log) = origin::origin(move |r| {
        let mut held = held.lock().unwrap();
        let (status, body) = match r.method.as_str() {
            "GET" => held.get(&r.path).map_or((404, vec![]), |b| (200, b.clone())),
            "PUT"
                if r.condition.as_deref() == Some("*")
                    && r.authorization
                        .as_deref()
                        .is_some_and(|v| v.starts_with("AWS4-HMAC-SHA256 ")) =>
            {
                match held.entry(r.path.clone()) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(r.body.clone());
                        (200, vec![])
                    }
                    std::collections::btree_map::Entry::Occupied(_) => (412, vec![]),
                }
            }
            _ => (403, vec![]),
        };
        (status, vec![], body)
    });
    (url, objects, log)
}

fn output(cmd: &mut Command, code: i32) -> String {
    let Output { status, stdout, stderr } = cmd.output().unwrap();
    assert_eq!(
        status.code(),
        Some(code),
        "{}{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    String::from_utf8([stdout, stderr].concat()).unwrap()
}

fn protected(command: &mut Command) -> &mut Command {
    command.envs([
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_EVENT_NAME", "push"),
        ("GITHUB_REF_PROTECTED", "true"),
        ("GITHUB_REF", "refs/heads/main"),
    ])
}

fn verifier(scratch: &Scratch) -> String {
    output(
        scratch
            .command(&["store", "publish", "--verifier", NAMESPACE])
            .env("SUBROSA_REMOTE_SIGNING_KEY", SEED),
        0,
    )
    .trim()
    .to_owned()
}

fn signer(scratch: &Scratch, remote: &str) -> Command {
    let mut signer = scratch.command(&["store", "publish"]);
    protected(&mut signer)
        .env("SUBROSA_REMOTE", remote)
        .env("SUBROSA_REMOTE_STAGE", scratch.0.join("handoff"))
        .env("AWS_ACCESS_KEY_ID", "fixture")
        .env("AWS_SECRET_ACCESS_KEY", "fixture")
        .env("SUBROSA_REMOTE_SIGNING_KEY", SEED);
    signer
}

fn release(s: &Scratch, compiler: &str, remote: &str) -> Command {
    let mut cmd = s.command(&["--set", compiler, "build", "--release", "--format", "json"]);
    if !remote.is_empty() {
        cmd.env("SUBROSA_REMOTE", remote);
    }
    cmd
}

/// Use the pinned distribution files for the signed action vector. Extra host components change its compiler inputs.
#[cfg(target_os = "macos")]
fn compiler(scratch: &Scratch) -> String {
    use std::{fs, path::Path};
    let source = Path::new(super::pinned::sysroot());
    let root = fs::canonicalize(&*scratch.0).unwrap().join("compiler");
    let rustlib = Path::new("lib/rustlib");
    // Each compiler needs its own file identity for dyld to find its libraries. APFS copies share the data blocks.
    let copy = |file: &Path| {
        let target = root.join(file);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(source.join(file), target).unwrap();
    };
    copy(&rustlib.join("multirust-channel-manifest.toml"));
    let components = ["rustc", "rust-std", "llvm-tools-preview"].map(|name| format!("{name}-aarch64-apple-darwin"));
    for name in &components {
        let list = rustlib.join(format!("manifest-{name}"));
        let manifest = fs::read_to_string(source.join(&list)).unwrap();
        for file in manifest.lines().filter_map(|line| line.strip_prefix("file:")) {
            copy(Path::new(file));
        }
        // As rustup, which writes the list of a component after its files.
        copy(&list);
    }
    fs::write(root.join(rustlib).join("components"), components.join("\n")).unwrap();
    format!("toolchains.{}={}", super::pinned::channel(), root.display())
}

#[cfg(not(target_os = "macos"))]
fn compiler(_: &Scratch) -> String {
    format!("toolchains.{}={}", super::pinned::channel(), super::pinned::sysroot())
}

/// Only a protected push publishes the signed closure. A duplicate checks the bytes that already occupy its address.
/// The independent vector encodes a single six-byte file named libanswer.rlib. A corrupt first writer must fail.
#[test]
fn the_signer_preserves_the_first_complete_verified_closure() {
    let scratch = Scratch::new("team-signer");
    let (url, objects, log) = bucket();
    let public = verifier(&scratch);
    let setting = format!("{url} {public}");
    let rows = ROWS.strip_prefix('T').unwrap();
    let body = format!("subrosa-team-v3 {OBSERVATION} ci\n{rows}");
    let action = rows.split_whitespace().next().unwrap().strip_prefix("b3:").unwrap();
    let blob = rows
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .strip_prefix("b3:")
        .unwrap();
    scratch.write(&format!("handoff/blobs/{blob}"), "answer");
    scratch.write(&format!("handoff/results/{action}"), &body);
    for (name, value) in [
        ("GITHUB_REF", "refs/tags/v1"),
        ("GITHUB_EVENT_NAME", "pull_request"),
        ("GITHUB_REF_PROTECTED", "false"),
    ] {
        assert!(output(signer(&scratch, &setting).env(name, value), 1).contains("SR5080"));
    }
    assert!(log.lock().unwrap().is_empty());
    let sent = output(&mut signer(&scratch, &setting), 0);
    assert!(sent.contains("Published 1 team build records"), "{sent}");
    let blob_path = format!("/team-v3/ci/blobs/{blob}");
    let record = format!("/team-v3/ci/results/{action}");
    let paths = log.lock().unwrap().clone();
    assert_eq!(paths, [format!("PUT {blob_path}? 200"), format!("PUT {record}? 200")]);
    let note = objects.lock().unwrap().get(&record).unwrap().clone();
    let note = std::str::from_utf8(&note).unwrap();
    assert_eq!(Key::parse(&public).unwrap().open(note).unwrap(), body);
    let key = format!("b3:{action}").parse().unwrap();
    for invalid in [
        body.replace("libanswer.rlib", "../x"),
        body.replace(" 6 ", " 06 "),
        body.replace(" 6 ", " 7 "),
        body.replace(" ci\n", " other\n"),
        body.replace(&OBSERVATION.to_string(), "548"),
    ] {
        assert_eq!(
            Manifest::parse(&invalid, "ci", &key).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }
    output(&mut signer(&scratch, &setting), 0);
    #[cfg(unix)]
    {
        let blobs = scratch.0.join("handoff/blobs");
        let elsewhere = scratch.0.join("outside-handoff");
        std::fs::rename(&blobs, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &blobs).unwrap();
        let requests = log.lock().unwrap().len();
        assert!(output(&mut signer(&scratch, &setting), 1).contains("SR5080"));
        assert_eq!(log.lock().unwrap().len(), requests);
        std::fs::remove_file(&blobs).unwrap();
        std::fs::rename(elsewhere, blobs).unwrap();
    }
    objects.lock().unwrap().insert(blob_path, b"wrong!".to_vec());
    assert!(output(&mut signer(&scratch, &setting), 1).contains("SR5080"));
    assert_eq!(objects.lock().unwrap()[&record], note.as_bytes());
}

/// A script record must preserve empty directories and bind each file to one portable path.
/// An incomplete tree, a path outside the output or an ambiguous file must never reach the store.
#[test]
fn script_records_bind_the_entire_output_tree() {
    let rows = include_str!("../../fuzz/corpus/log/seed-team-script")
        .strip_prefix('T')
        .unwrap();
    let body = format!("subrosa-team-v3 {OBSERVATION} ci\n{rows}");
    let key = rows.split_whitespace().next().unwrap().parse().unwrap();
    assert_eq!(Manifest::parse(&body, "ci", &key).unwrap().text("ci").unwrap(), body);
    for invalid in [
        body.replace("dir source\n", ""),
        body.replace("/nested/answer", "/../answer"),
        body.replace("/nested/empty", "/nested/ANSWER"),
        body.replace("effects ", "effects !!"),
    ] {
        assert_eq!(
            Manifest::parse(&invalid, "ci", &key).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }
}

/// The signer uses conditional writes for both cloud services. A shared directory keeps the first record
/// when another writer or a corrupted blob occupies its name.
#[test]
fn directory_records_bind_verified_cloud_blobs() {
    let scratch = Scratch::new("team-cloud");
    let public = verifier(&scratch);
    let rows = ROWS.strip_prefix('T').unwrap();
    let action = rows.split_whitespace().next().unwrap().strip_prefix("b3:").unwrap();
    let blob = rows
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .strip_prefix("b3:")
        .unwrap();
    let body = format!("subrosa-team-v3 {OBSERVATION} ci\n{rows}");
    scratch.write(&format!("handoff/blobs/{blob}"), "answer");
    scratch.write(&format!("handoff/results/{action}"), &body);
    for provider in ["azure", "gcs"] {
        let dir = scratch.0.join(format!("shared {provider}"));
        let setting = format!("dir:{} {public}", dir.display());
        let held = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&held);
        let (url, _) = origin::origin(move |r| {
            let field = |key| r.fields.iter().find(|(n, _)| n == key).map(|(_, v)| v.as_str());
            let mut stored = seen.lock().unwrap();
            if r.authorization.as_deref() != Some("Bearer vector") {
                return (403, vec![], vec![]);
            };
            match r.method.as_str() {
                "PUT" => {
                    let valid = if provider == "azure" {
                        field("x-ms-blob-type") == Some("BlockBlob")
                            && field("x-ms-version") == Some("2023-11-03")
                            && field("x-ms-date").is_some_and(|value| value.ends_with(" GMT"))
                            && r.condition.as_deref() == Some("*")
                    } else {
                        field("x-goog-if-generation-match") == Some("0")
                    };
                    if !valid {
                        return (400, vec![], vec![]);
                    }
                    if stored.is_some() {
                        return (412, vec![], vec![]);
                    }
                    *stored = Some(r.body.clone());
                    (201, vec![], vec![])
                }
                "GET" => stored
                    .as_ref()
                    .map_or((404, vec![], vec![]), |b| (200, vec![], b.clone())),
                _ => (405, vec![], vec![]),
            }
        });
        let publish = || {
            let mut cmd = signer(&scratch, &setting);
            cmd.env("SUBROSA_REMOTE_BLOBS", format!("{provider}+{url}")).env(
                if provider == "azure" {
                    "SUBROSA_AZURE_TOKEN"
                } else {
                    "SUBROSA_GCS_TOKEN"
                },
                "vector",
            );
            cmd
        };
        output(&mut publish(), 0);
        assert_eq!(held.lock().unwrap().as_deref(), Some(b"answer".as_slice()));
        let record = dir.join(format!("team-v3.ci.results.{action}"));
        let note = std::fs::read_to_string(&record).unwrap();
        assert_eq!(Key::parse(&public).unwrap().open(&note).unwrap(), body);
        output(&mut publish(), 0);
        *held.lock().unwrap() = Some(b"broken".to_vec());
        assert!(output(&mut publish(), 1).contains("SR5080"));
        assert_eq!(std::fs::read_to_string(record).unwrap(), note);
    }
    let dir = scratch.0.join("shared-blobs");
    let setting = format!("dir:{} {public}", dir.display());
    output(&mut signer(&scratch, &setting), 0);
    let saved = dir.join(format!("team-v3.ci.blobs.{blob}"));
    assert_eq!(std::fs::read(&saved).unwrap(), b"answer");
    std::fs::write(&saved, b"broken").unwrap();
    assert!(output(&mut signer(&scratch, &setting), 1).contains("SR5080"));
}

/// An OCI registry retains each output through an artifact tag. An existing tag cannot substitute other bytes.
#[test]
fn oci_conflicts_verify_the_referenced_layer() {
    let scratch = Scratch::new("team-oci");
    let public = verifier(&scratch);
    let rows = ROWS.strip_prefix('T').unwrap();
    let action = rows.split_whitespace().next().unwrap().strip_prefix("b3:").unwrap();
    let blob = rows
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .strip_prefix("b3:")
        .unwrap();
    scratch.write(&format!("handoff/blobs/{blob}"), "answer");
    let body = format!("subrosa-team-v3 {OBSERVATION} ci\n{rows}");
    scratch.write(&format!("handoff/results/{action}"), &body);
    let tag = format!("/v2/team/cache/manifests/b3-{blob}");
    let objects = Objects::default();
    let hold = Arc::clone(&objects);
    let (url, _) = origin::origin(move |r| {
        if r.authorization.as_deref() != Some("Bearer fixture") {
            return (403, vec![], vec![]);
        }
        let mut objects = hold.lock().unwrap();
        let ack = |code| (code, vec![], vec![]);
        match r.method.as_str() {
            "POST" if r.path == "/v2/team/cache/blobs/uploads/" => {
                (202, vec![("location".into(), "/upload/session?state=1".into())], vec![])
            }
            "PUT" if r.path.starts_with("/upload/session?state=1&digest=") => {
                let digest = subrosa::digest::Sha256::of(&r.body).to_string();
                if !r.path.ends_with(&digest) {
                    return ack(400);
                }
                objects.insert(format!("/v2/team/cache/blobs/{digest}"), r.body.clone());
                ack(201)
            }
            "PUT" if r.path == tag => {
                let text = std::str::from_utf8(&r.body).unwrap();
                for bytes in [b"{}".as_slice(), b"answer"] {
                    let sha = subrosa::digest::Sha256::of(bytes);
                    if !text.contains(&sha.to_string()) || !objects.contains_key(&format!("/v2/team/cache/blobs/{sha}"))
                    {
                        return ack(400);
                    }
                }
                objects.insert(tag.clone(), r.body.clone());
                ack(201)
            }
            "GET" => objects
                .get(&r.path)
                .map_or_else(|| ack(404), |bytes| (200, vec![], bytes.clone())),
            _ => ack(405),
        }
    });
    let setting = format!("dir:{} {public}", scratch.0.join("records").display());
    let publish = || {
        let mut cmd = signer(&scratch, &setting);
        cmd.env("SUBROSA_REMOTE_BLOBS", format!("oci+{url}/team/cache"))
            .env("SUBROSA_OCI_TOKEN", "fixture");
        cmd
    };
    output(&mut publish(), 0);
    output(&mut publish(), 0);
    let key = format!("/v2/team/cache/blobs/{}", subrosa::digest::Sha256::of(b"answer"));
    assert_eq!(
        objects.lock().unwrap().insert(key, b"broken".to_vec()).unwrap(),
        b"answer"
    );
    assert!(output(&mut publish(), 1).contains("SR5080"));
}
/// A fresh store restores the exact library and object time. Missing or untrusted data can never become a local hit.
/// Two empty stores must produce the same action and tree. A source outside the package must stay local.
/// The producer must show the compiler context for the rejected read.
/// A root `[env]` that no code reads keeps the library shared, also with a path of the checkout. Another value of an entry
/// takes no record, because rustc reads some variables, such as `RUSTC_BOOTSTRAP`, with no word about it.
#[test]
fn fresh_builds_verify_team_bytes_and_warm_builds_make_no_requests() {
    use super::sources::util_lock;
    use std::fs;
    const ENV: &str = "\n[env]\nHERE = { path = \"util\" }\nLEVEL = \"1\"\n";
    fn project(name: &str) -> Scratch {
        let s = Scratch::new(name);
        s.root(&["util"], ENV);
        s.write("subrosa.lock", &util_lock(""));
        s.write("util/src/data", "answer");
        s.write("util/src/lib.rs", "pub const DATA: &[u8] = include_bytes!(\"data\");\n");
        s
    }
    fn staged(s: &Scratch, mut command: Command) -> Vec<String> {
        let text = output(
            protected(&mut command).env("SUBROSA_REMOTE_STAGE", s.0.join("handoff")),
            0,
        );
        assert!(text.contains("\"compiled\":1,\"reused\":0"), "{text}");
        staged_library(s).unwrap()
    }
    fn staged_library(s: &Scratch) -> Option<Vec<String>> {
        let records: Vec<_> = fs::read_dir(s.0.join("handoff/results"))
            .unwrap()
            .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        let mut probes: Vec<_> = records
            .iter()
            .filter_map(|record| {
                let encoded = record.lines().nth(2)?.strip_prefix("probe ")?;
                let answer = String::from_utf8(subrosa::format::base64::decode(encoded).unwrap()).unwrap();
                Some((answer.contains("commit-hash: "), answer.contains("target_arch=")))
            })
            .collect();
        probes.sort_unstable();
        assert_eq!(probes, [(false, true), (true, false)]);
        let mut builds = records.iter().filter(|record| !record.contains("\nprobe "));
        let library = builds.next()?;
        assert_eq!(builds.next(), None);
        Some(library.lines().map(str::to_owned).collect())
    }
    let first = project("team-first");
    let (url, objects, log) = bucket();
    let setting = format!("{url} {}", verifier(&first));
    let compiler = compiler(&first);
    let build = |s: &Scratch, remote: &str| release(s, &compiler, remote);
    let a = staged(&first, build(&first, &setting));
    let second = project("team-second");
    let b = staged(&second, build(&second, &setting));
    assert_eq!(&a[..2], &b[..2]);
    // The pinned compiler keeps the same output tree.
    #[cfg(target_os = "macos")]
    assert_eq!(
        a[1].split_once(' ').unwrap().1,
        "b3:babe3592fcc798c169f4b0982fdc08b2976954d09bfb0895d38df8ed227587d7"
    );
    output(&mut signer(&first, &setting), 0);
    let sample = project("team-sample");
    let checked = output(
        protected(&mut build(&sample, &setting))
            .env("SUBROSA_REMOTE_STAGE", sample.0.join("handoff"))
            .env("SUBROSA_VERIFY_SAMPLE", "1/1"),
        0,
    );
    assert!(checked.contains("\"compiled\":1,\"reused\":0"), "{checked}");
    assert_eq!(
        output(&mut signer(&sample, &setting), 0).trim(),
        "Published 3 team build records"
    );
    let consumer = project("team-consumer");
    let hit = output(&mut build(&consumer, &setting), 0);
    assert!(hit.contains("\"compiled\":0,\"reused\":1"), "{hit}");
    assert!(hit.contains("\"type\":\"remote-cache\",\"hits\":1"), "{hit}");
    assert!(!hit.contains("\"event\":\"start\""));
    let find = |s: &Scratch, name: &str| {
        fs::read_dir(s.0.join("store/out"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path().join(name))
            .find(|p| p.is_file())
            .unwrap()
    };
    for line in &a[2..] {
        let name = line.split_whitespace().last().unwrap();
        let produced = find(&first, name);
        let restored = find(&consumer, name);
        assert_eq!(fs::read(&produced).unwrap(), fs::read(&restored).unwrap());
        assert_eq!(
            fs::metadata(produced).unwrap().modified().unwrap(),
            fs::metadata(restored).unwrap().modified().unwrap()
        );
    }
    let other = project("team-env");
    other.root(&["util"], &ENV.replace("\"1\"", "\"2\""));
    assert!(output(&mut build(&other, &setting), 0).contains("\"compiled\":1,\"reused\":0"));
    output(&mut consumer.command(&["store", "verify"]), 0);
    let requests = log.lock().unwrap().len();
    assert!(output(&mut build(&consumer, &setting), 0).contains("\"compiled\":0,\"reused\":1"));
    assert_eq!(log.lock().unwrap().len(), requests);
    let mut all = objects.lock().unwrap();
    let key = format!(
        "/team-v3/ci/results/{}",
        a[1].split_whitespace().next().unwrap().strip_prefix("b3:").unwrap()
    );
    let blob = all.keys().find(|k| k.contains("/blobs/")).unwrap().clone();
    let signed = all[&key].clone();
    let unsigned = signed
        .split_at(signed.windows(2).position(|w| w == b"\n\n").unwrap() + 1)
        .0
        .to_vec();
    let foreign = rscrypto::Ed25519SecretKey::from_bytes([2; 32]);
    let public = Key::of(
        NAMESPACE,
        subrosa::digest::Ed25519::from_bytes(foreign.public_key().to_bytes()),
    )
    .unwrap();
    let foreign_note = format!(
        "{}\n{}",
        std::str::from_utf8(&unsigned).unwrap(),
        public.line(&foreign.sign(&unsigned).to_bytes())
    );
    all.insert(key.clone(), unsigned);
    drop(all);
    let empty = project("team-reject");
    assert!(output(&mut build(&empty, &setting), 1).contains("SR5080"));
    objects.lock().unwrap().insert(key.clone(), foreign_note.into_bytes());
    assert!(output(&mut build(&empty, &setting), 1).contains("SR5080"));
    let mut changed = signed.clone();
    changed[0] ^= 1;
    objects.lock().unwrap().insert(key.clone(), changed);
    assert!(output(&mut build(&empty, &setting), 1).contains("SR5080"));
    let mut all = objects.lock().unwrap();
    all.insert(key, signed);
    all.get_mut(&blob).unwrap()[0] ^= 1;
    drop(all);
    assert!(output(&mut build(&empty, &setting), 1).contains("SR5080"));
    let mut all = objects.lock().unwrap();
    all.remove(&blob);
    drop(all);
    let miss = output(&mut build(&empty, &setting), 0);
    assert!(
        miss.contains("a team blob of `util-0.0.0` is missing") && miss.contains("\"compiled\":1,\"reused\":0"),
        "{miss}"
    );
    consumer.write("util/src/data", "changed");
    assert!(output(&mut build(&consumer, &setting), 0).contains("\"compiled\":1,\"reused\":0"));
    let (down, _) = origin::origin(|_| (503, vec![], vec![]));
    let policy = format!("{down} {}", verifier(&first));
    let offline = project("team-offline");
    let required = output(build(&offline, &policy).env("SUBROSA_REMOTE_REQUIRED", "true"), 1);
    assert!(
        required.contains("HTTP 503") && !required.contains("\"event\":\"start\""),
        "{required}"
    );
    let local = output(&mut build(&offline, &policy), 0);
    assert!(
        local.contains("HTTP 503") && local.contains("\"compiled\":1,\"reused\":0"),
        "{local}"
    );
    let physical = project("team-path");
    let name = fs::canonicalize(&*physical.0).unwrap();
    let name = name.to_str().unwrap();
    physical.write("util/src/lib.rs", &format!("pub static LOCATION: &[u8] = b{name:?};"));
    let local = output(
        protected(&mut build(&physical, &setting)).env("SUBROSA_REMOTE_STAGE", physical.0.join("handoff")),
        0,
    );
    assert!(local.contains("an output contains a physical path"), "{local}");
    assert_eq!(staged_library(&physical), None);
    let outside = project("team-outside");
    outside.write("private", "local only");
    outside.write(
        "util/src/lib.rs",
        &format!(
            "pub const PRIVATE: &[u8] = include_bytes!({:?});",
            outside.0.join("private")
        ),
    );
    let fallback = output(
        protected(&mut build(&outside, &setting)).env("SUBROSA_REMOTE_STAGE", outside.0.join("handoff")),
        0,
    );
    assert!(
        fallback.contains("Building the unit locally") && fallback.contains("include_bytes!"),
        "{fallback}"
    );
    assert_eq!(staged_library(&outside), None);
}

/// The team key covers the selected CPU and script directives. A fresh store must reuse the library,
/// and a change outside its package must not restore a stale value.
#[test]
fn team_libraries_follow_the_cpu_and_script_outputs() {
    let checkout = |name, flags: &str, value: &str| {
        let s = Scratch::new(name);
        s.root(&["util"], &format!("\n[target.'cfg(all())']\nrustflags = [{flags}]\n"));
        s.write("subrosa.lock", &super::sources::util_lock(""));
        s.write("value", value);
        s.write(
            "util/build.rs",
            r#"
fn main() {
    let text = std::fs::read_to_string("../value").unwrap();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::create_dir_all(out.join("nested/empty")).unwrap();
    std::fs::write(out.join("nested/c++"), &text).unwrap();
    println!("cargo::rustc-env=ANSWER={text}");
    println!("cargo::rustc-check-cfg=cfg(ready)");
    println!("cargo::rustc-cfg=ready");
}
"#,
        );
        s.write(
            "util/src/lib.rs",
            r#"
#[cfg(ready)]
pub const ANSWER: &str = env!("ANSWER");
pub const PACKAGE: &str = concat!(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION_PATCH"));
const _: () = assert!(ANSWER.as_bytes()[1] == b'2');
const _: () = assert!(include_str!(concat!(env!("OUT_DIR"), "/nested/c++")).as_bytes()[1] == b'2');
"#,
        );
        s
    };
    let flags = "'-C', 'target-cpu=generic'";
    let first = checkout("team-generated", flags, "42");
    let (url, _, _) = bucket();
    let setting = format!("{url} {}", verifier(&first));
    let compiler = compiler(&first);
    let build = |s: &Scratch| release(s, &compiler, &setting);
    let built = output(
        protected(&mut build(&first)).env("SUBROSA_REMOTE_STAGE", first.0.join("handoff")),
        0,
    );
    assert!(!built.contains("Building the unit locally"), "{built}");
    let fresh = checkout("team-generated-fresh", flags, "42");
    output(&mut signer(&first, &setting), 0);
    let hit = output(&mut build(&fresh), 0);
    let hits = if cfg!(target_os = "macos") {
        3
    } else if cfg!(unix) {
        2
    } else {
        1
    };
    assert!(
        hit.contains(&format!("\"type\":\"remote-cache\",\"hits\":{hits}")),
        "{built}\n{hit}"
    );
    assert!(
        !hit.lines()
            .any(|line| line.contains("\"event\":\"start\"") && line.contains("\"crate\":\"util\"")),
        "{hit}"
    );
    let changed = checkout("team-generated-changed", flags, "41");
    let error = output(&mut build(&changed), 1);
    assert!(error.contains("ANSWER.as_bytes()"), "{error}");
    let other = checkout("team-generated-flags", "", "42");
    let miss = output(&mut build(&other), 0);
    assert!(miss.contains("\"compiled\":3,\"reused\":0"), "{miss}");
    let native = checkout(
        "team-generated-native",
        "'-Ctarget-cpu=generic', '-L', 'native=.'",
        "42",
    );
    let local = output(
        protected(&mut build(&native)).env("SUBROSA_REMOTE_STAGE", native.0.join("handoff")),
        0,
    );
    assert!(local.contains("with unverified native search paths"), "{local}");
}

/// Only a verified expansion can serve a re-export. A macro that reads a local file must see the consumer's bytes.
#[cfg(target_os = "macos")]
#[test]
fn team_macro_binaries_do_not_authorize_expansions() {
    let checkout = |name, value: &str| {
        let s = Scratch::new(name);
        s.root(&["mac", "util", "outer"], "");
        s.write(
            "subrosa.lock",
            &super::sources::util_lock("\n[member.mac]\ndir = 'mac'\n\n[member.outer]\ndir = 'outer'\n"),
        );
        s.write(
            "mac/subrosa.toml",
            "[package]\nname='mac'\n[crates.mac]\nkind='proc-macro'\n",
        );
        s.write(
            "mac/src/lib.rs",
            r#"
#[proc_macro]
pub fn number(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    std::fs::read_to_string("value").unwrap().parse().unwrap()
}
"#,
        );
        s.write("value", value);
        s.write("util/subrosa.toml", "[package]\nname='util'\n[deps]\nmac=true\n");
        s.write("util/src/lib.rs", "pub use mac::number;");
        s.write("outer/subrosa.toml", "[package]\nname='outer'\n[deps]\nutil=true\n");
        s.write("outer/src/lib.rs", "const _: () = assert!(util::number!() == 42);");
        s
    };
    let first = checkout("team-macro", "42");
    let (url, _, _) = bucket();
    let setting = format!("{url} {}", verifier(&first));
    let compiler = compiler(&first);
    let build = |s: &Scratch| release(s, &compiler, &setting);
    let built = output(
        protected(&mut build(&first)).env("SUBROSA_REMOTE_STAGE", first.0.join("handoff")),
        0,
    );
    assert_eq!(
        output(&mut signer(&first, &setting), 0).trim(),
        "Published 4 team build records",
        "{built}"
    );
    let fresh = checkout("team-macro-fresh", "42");
    let hit = output(&mut build(&fresh), 0);
    assert!(hit.contains("\"compiled\":1,\"reused\":2"), "{hit}");
    let changed = checkout("team-macro-changed", "41");
    let error = output(&mut build(&changed), 1);
    assert!(error.contains("util::number!() == 42"), "{error}");

    let pure = |name| {
        let s = checkout(name, "41");
        s.write(
            "mac/src/lib.rs",
            "#[proc_macro] pub fn number(t: proc_macro::TokenStream) -> proc_macro::TokenStream {t}",
        );
        s.write("outer/src/lib.rs", "const _: () = assert!(util::number!(42) == 42);");
        s
    };
    let producer = pure("pure-macro");
    output(
        protected(&mut build(&producer)).env("SUBROSA_REMOTE_STAGE", producer.0.join("handoff")),
        0,
    );
    output(&mut signer(&producer, &setting), 0);
    let consumer = pure("pure-macro-fresh");
    let hit = output(&mut build(&consumer), 0);
    assert!(hit.contains("\"compiled\":0,\"reused\":3"), "{hit}");
    consumer.write("outer/src/lib.rs", "const _: () = assert!(util::number!(41) == 42);");
    let error = output(&mut build(&consumer), 1);
    assert!(error.contains("util::number!(41) == 42"), "{error}");
}

/// A fresh checkout and its next run must keep individual passes and the doctest outcomes separate.
/// A changed variable must expose the failing case.
#[cfg(target_os = "macos")]
#[test]
fn team_passes_recheck_the_environment_in_a_fresh_checkout() {
    let checkout = |name| {
        let s = Scratch::new(name);
        s.root(&["util"], "");
        s.write("subrosa.lock", &super::sources::util_lock(""));
        s.write("util/subrosa.toml", "[package]\nname='util'\n");
        s.write(
            "util/src/lib.rs",
            r#"/// ```
/// assert_eq!(util::answer(), 42);
/// ```
/// ```ignore
/// panic!();
/// ```
pub fn answer() -> u8 { 42 }
#[test] fn ready() { assert_eq!(std::env::var("FLAG").as_deref(), Ok("ready")); }"#,
        );
        s
    };
    let producer = checkout("pass-producer");
    let (url, _, _) = bucket();
    let remote = format!("{url} {}", verifier(&producer));
    let compiler = format!("toolchains.{}={}", super::pinned::channel(), super::pinned::sysroot());
    let test = |s: &Scratch, value: &str| {
        let mut cmd = s.command(&["--set", &compiler, "--format", "json", "test", "--release", "--locked"]);
        // Rustdoc searches PATH for its linker and sees the complete test environment.
        cmd.env("SUBROSA_REMOTE", &remote)
            .env("FLAG", value)
            .env("PATH", "/usr/bin:/bin");
        for name in [
            "SUBROSA_REMOTE_STAGE",
            "GITHUB_ACTIONS",
            "GITHUB_REF",
            "GITHUB_REF_PROTECTED",
            "GITHUB_EVENT_NAME",
        ] {
            cmd.args(["--unset-env", name]);
        }
        cmd
    };
    output(
        protected(&mut test(&producer, "ready")).env("SUBROSA_REMOTE_STAGE", producer.0.join("handoff")),
        0,
    );
    output(&mut signer(&producer, &remote), 0);
    let consumer = checkout("pass-consumer");
    let hit = output(&mut test(&consumer, "ready"), 0);
    assert!(
        hit.matches(r#""origin":"team store""#).count() == 2
            && hit.contains(r#""passed":2,"failed":0,"ignored":1"#)
            && hit.contains(r#""reused":2,"executed":0"#),
        "{hit}"
    );
    let warm = output(&mut test(&consumer, "ready"), 0);
    assert!(warm.contains(r#""reused":2,"executed":0"#), "{warm}");
    let changed = output(&mut test(&checkout("pass-changed"), "changed"), 1);
    assert!(changed.contains(r#""name":"ready","outcome":"failed""#), "{changed}");
}

/// A registry library retains its published file!() spelling when a fresh checkout restores it and its dependent. Their lock
/// domain names only a profile, so the compiler of the project, which the policy admits, builds them. `util` names only
/// `mid`, and rustc finds `leaf` in the directory of its library. A policy that hides the names in that directory gives
/// `can't find crate`. A restored script must also supply its directives and nested files to a changed library.
/// A compiler probe outside the package must bind the object to its tools without forcing another native compile.
#[test]
fn registry_paths_survive_a_fresh_team_restore() {
    use super::sources::{registry_line, registry_tree, util_lock};
    let (url, _, requests) = bucket();
    let checkout = |name| {
        let s = Scratch::new(name);
        s.root(
            &["util"],
            "\n[domains.own]\nmembers = [\"util\"]\nprofile = \"release\"\n",
        );
        let lock = util_lock(&format!(
            "requires.deps=[{{key=\"deps.mid\", version=\"^1\"}}]\n\n\
             [package.\"leaf 1\"]\nversion=\"1.0.0\"\nsha256=\"{}\"\n\n\
             [package.\"mid 1\"]\nversion=\"1.0.0\"\nsha256=\"{}\"\ndeps=[\"leaf\"]\n",
            "1".repeat(64),
            "2".repeat(64)
        ));
        for file in ["subrosa.lock", "subrosa.own.lock"] {
            s.write(file, &lock);
        }
        s.write("util/subrosa.toml", "[package]\nname=\"util\"\n[deps]\nmid=\"1\"\n");
        s.write("registry/config.json", r#"{"dl":"https://static.crates.io/crates"}"#);
        s.write("registry/le/af/leaf", &registry_line("leaf", "", '1'));
        let needs = r#"{"name":"leaf","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
        s.write("registry/3/m/mid", &registry_line("mid", needs, '2'));
        for (name, digit, deps) in [("leaf", '1', ""), ("mid", '2', "[dependencies]\nleaf=\"1\"\n")] {
            let tree = registry_tree(name, digit);
            s.write(
                &format!("{tree}/Cargo.toml"),
                &format!("[package]\nname=\"{name}\"\nversion=\"1.0.0\"\nedition=\"2021\"\n{deps}"),
            );
        }
        s.write(
            &format!("{}/src/lib.rs", registry_tree("mid", '2')),
            "pub use leaf::SOURCE;",
        );
        let leaf = registry_tree("leaf", '1');
        s.write(&format!("{leaf}/input"), "42");
        let native = if cfg!(target_os = "macos") {
            let tool = |name| {
                output(Command::new("xcrun").args(["--find", name]), 0)
                    .trim()
                    .to_owned()
            };
            s.write(&format!("{leaf}/answer.h"), "#define VALUE 42");
            s.write(
                &format!("{leaf}/answer.c"),
                "#include \"answer.h\"\nint answer(void) { return VALUE; }",
            );
            s.write(
                &format!("{leaf}/answer.cpp"),
                "#include \"answer.h\"\nstatic_assert(VALUE == 42, \"changed header\");",
            );
            format!(
                r#"
    for (source, object) in [("answer.c", "c.o"), ("answer.cpp", "cpp.o")] {{
        let status = std::process::Command::new({:?}).args(["-c", source, "-o"]).arg(out.join(object)).status().unwrap();
        assert!(status.success());
    }}
    let status = std::process::Command::new({:?}).args(["rcs", "libanswer.a", "c.o", "cpp.o"]).current_dir(&out).status().unwrap();
    assert!(status.success());
    println!("cargo::rustc-link-search=native={{}}", out.display());
    println!("cargo::rustc-link-lib=static=answer");
"#,
                tool("clang"),
                tool("ar")
            )
        } else {
            String::new()
        };
        s.write(
            &format!("{leaf}/build.rs"),
            &format!(
                r#"
fn main() {{
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::create_dir_all(out.join("nested/empty")).unwrap();
    std::fs::write(out.join("nested/answer"), std::fs::read("input").unwrap()).unwrap();
    println!("cargo::rustc-env=TAG=from-script");
    {native}
}}
"#
            ),
        );
        s.write(
            &format!("{leaf}/src/lib.rs"),
            r#"
pub const SOURCE: &str = file!();
const _: () = assert!(env!("TAG").len() == 11);
const _: () = assert!(include_str!(concat!(env!("OUT_DIR"), "/nested/answer")).as_bytes()[1] == b'2');
"#,
        );
        s.write(
            "util/src/lib.rs",
            r#"const _: () = {
    let actual = mid::SOURCE.as_bytes();
    let expected = if cfg!(windows) { br"leaf-1.0.0\src\lib.rs" } else { b"leaf-1.0.0/src/lib.rs" };
    assert!(actual.len() == expected.len());
    let mut i = 0;
    while i < expected.len() { assert!(actual[i] == expected[i]); i += 1; }
};"#,
        );
        s
    };
    let first = checkout("team-registry-first");
    let setting = format!("{url} {}", verifier(&first));
    let compiler = compiler(&first);
    let build = |s: &Scratch| {
        let index = format!("index={}", s.0.join("registry").display());
        let mut cmd = s.command(&[
            "--set",
            &compiler,
            "--set",
            &index,
            "build",
            "--release",
            "--format",
            "json",
        ]);
        cmd.env("SUBROSA_REMOTE", &setting);
        cmd
    };
    let built = output(
        protected(&mut build(&first)).env("SUBROSA_REMOTE_STAGE", first.0.join("handoff")),
        0,
    );
    assert!(built.contains("\"compiled\":5,\"reused\":0"), "{built}");
    let records = if cfg!(unix) { 5 } else { 4 };
    assert_eq!(
        output(&mut signer(&first, &setting), 0).trim(),
        format!("Published {} team build records", records + 2),
        "{built}"
    );
    let fresh = checkout("team-registry-fresh");
    let hit = output(&mut build(&fresh), 0);
    assert!(
        hit.contains(&format!("\"compiled\":{},\"reused\":{records}", 5 - records)),
        "{hit}\n{:?}",
        requests.lock().unwrap()
    );
    // The path of a generated file contributes to the crate hash and each dependent library.
    let control = checkout("team-registry-local");
    output(build(&control).env_remove("SUBROSA_REMOTE"), 0);
    let archives = |s: &Scratch| {
        s.outputs()
            .into_iter()
            .flat_map(|dir| std::fs::read_dir(dir).unwrap())
            .map(Result::unwrap)
            .filter(|file| file.path().extension().is_some_and(|ext| ext == "rlib"))
            .map(|file| (file.file_name(), std::fs::read(file.path()).unwrap()))
            .collect::<BTreeMap<_, _>>()
    };
    let expected = archives(&control);
    assert_eq!(expected.len(), 3);
    assert_eq!(archives(&fresh), expected);
    let out = |s: &Scratch| {
        let run = s
            .outputs()
            .into_iter()
            .map(|dir| dir.join("release/build"))
            .find(|dir| dir.is_dir())
            .unwrap();
        std::fs::read_dir(run)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("out")
    };
    let restored = out(&fresh);
    assert_eq!(std::fs::read(restored.join("nested/answer")).unwrap(), b"42");
    assert!(restored.join("nested/empty").is_dir());
    if cfg!(target_os = "macos") {
        assert!(!hit.contains("\"event\":\"start\""), "{hit}");
        let built = out(&control);
        for name in ["c.o", "cpp.o", "libanswer.a"] {
            let read = |dir: &std::path::Path| std::fs::read(dir.join(name)).unwrap();
            assert_eq!(read(&restored), read(&built), "{name}");
        }
        let changed = checkout("team-registry-header");
        changed.write(&format!("{}/answer.h", registry_tree("leaf", '1')), "#define VALUE 41");
        let rejected = output(&mut build(&changed), 1);
        assert!(rejected.contains("changed header"), "{rejected}");
    }
}

/// Contract: a result that this machine compiled serves each later build of it, with the team store and without it. A result
/// that came from the store serves only a build that names its signer. The producer says how many units it leaves out, for
/// each reason. Catches a key that names the store for a local result, with which each switch compiled all units again, and
/// a producer that shares a part of a project in silence. Oracle: the counts by hand, from one library and one program that
/// do not change.
#[test]
fn a_local_result_serves_a_build_with_the_team_store_and_without_it() {
    let checkout = |name| {
        let s = Scratch::new(name);
        s.write(
            "subrosa.lock",
            &super::sources::util_lock("\n[member.app]\ndir = \"app\"\n"),
        );
        s
    };
    let (url, _, log) = bucket();
    let first = checkout("team-switch");
    let setting = format!("{url} {}", verifier(&first));
    let compiler = compiler(&first);
    let build = |s: &Scratch, remote: &str| release(s, &compiler, remote);
    let counts = |s: &Scratch, remote: &str, counts: &str| {
        let text = output(&mut build(s, remote), 0);
        assert!(text.contains(counts), "{text}");
    };
    let (compiled, reused) = ("\"compiled\":2,\"reused\":0", "\"compiled\":0,\"reused\":2");
    counts(&first, &setting, compiled);
    counts(&first, "", reused);
    let second = checkout("team-switch-back");
    counts(&second, "", compiled);
    let requests = log.lock().unwrap().len();
    counts(&second, &setting, reused);
    assert_eq!(log.lock().unwrap().len(), requests);
    let producer = checkout("team-switch-producer");
    let staged = output(
        protected(&mut build(&producer, &setting)).env("SUBROSA_REMOTE_STAGE", producer.0.join("handoff")),
        0,
    );
    let consumer = checkout("team-switch-consumer");
    let signed = output(&mut signer(&producer, &setting), 0);
    if cfg!(unix) {
        assert_eq!(signed.trim(), "Published 4 team build records", "{staged}");
        let hit = output(&mut build(&consumer, &setting), 0);
        assert!(hit.contains(reused) && !hit.contains("\"event\":\"start\""), "{hit}");
        assert_eq!(
            output(&mut Command::new(consumer.0.join("target/release/app")), 0),
            "hi\n"
        );
        counts(&consumer, "", compiled);
    } else {
        let summary = "the team store leaves out 1 of 2 units";
        assert_eq!(staged.matches(summary).count(), 1, "{staged}");
        assert!(staged.contains("1 with no verified host linker"), "{staged}");
        assert_eq!(signed.trim(), "Published 3 team build records");
        counts(&consumer, &setting, "\"compiled\":1,\"reused\":1");
        counts(&consumer, "", "\"compiled\":1,\"reused\":1");
    }
    counts(&consumer, &setting, reused);
}

/// A tool verifies actual bytes even above 1 MiB, where an ordinary final link names its output by action.
/// A signed hit in a fresh checkout must execute those bytes. Damaged team data must never trigger a local fallback.
#[test]
#[cfg(target_os = "macos")]
fn a_large_tool_checks_the_signed_artifact_before_launch() {
    use super::sources::{registry_line, registry_tree, util_lock};
    let (url, objects, _) = bucket();
    let checkout = |name| {
        let s = Scratch::new(name);
        s.root(&["util"], "\n[tools]\nprobe = '1'\n");
        s.write("util/subrosa.toml", "[package]\nname='util'\n");
        s.write("util/src/lib.rs", "");
        s.write("subrosa.lock", &util_lock(""));
        s.write("registry/config.json", r#"{"dl":"https://static.crates.io/crates"}"#);
        s.write("registry/pr/ob/probe", &registry_line("probe", "", '1'));
        let tree = registry_tree("probe", '1');
        s.write(
            &format!("{tree}/Cargo.toml"),
            "[package]\nname='probe'\nversion='1.0.0'\nedition='2021'\n",
        );
        s.write(
            &format!("{tree}/src/main.rs"),
            "static DATA: [u8; 2 << 20] = [37; 2 << 20];\nfn main() { println!(\"probe {}\", std::hint::black_box(&DATA)[0]); }\n",
        );
        s
    };
    let first = checkout("team-tool");
    let setting = format!("{url} {}", verifier(&first));
    let compiler = compiler(&first);
    let run = |s: &Scratch| {
        let index = format!("index={}", s.0.join("registry").display());
        let mut cmd = s.command(&[
            "--set", &compiler, "--set", &index, "tool", "run", "probe", "--format", "json",
        ]);
        cmd.env("SUBROSA_REMOTE", &setting);
        cmd
    };
    let built = output(
        protected(&mut run(&first)).env("SUBROSA_REMOTE_STAGE", first.0.join("handoff")),
        0,
    );
    assert!(built.contains("probe 37"), "{built}");
    assert_eq!(
        output(&mut signer(&first, &setting), 0).trim(),
        "Published 3 team build records",
        "{built}"
    );
    let fresh = checkout("team-tool-new");
    let hit = output(&mut run(&fresh), 0);
    assert!(
        hit.contains("\"type\":\"remote-cache\",\"hits\":1") && hit.contains("probe 37"),
        "{hit}"
    );
    {
        let mut objects = objects.lock().unwrap();
        let (_, blob) = objects.iter_mut().find(|(name, _)| name.contains("/blobs/")).unwrap();
        blob[0] ^= 1;
    }
    let damaged = checkout("team-tool-corrupt");
    let refusal = output(&mut run(&damaged), 1);
    assert!(refusal.contains("SR5080") && !refusal.contains("probe 37"), "{refusal}");
}
