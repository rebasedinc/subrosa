//! `cargo xtask release` publishes one commit of `main`. This Mac controls each step, and GitHub holds no key.
//!
//! 1. The CI run of the commit must pass. It also builds and attests the six archives.
//! 2. This Mac checks the provenance of each archive and signs its checksum.
//! 3. `pre-release.yml` runs each check of the signed archives that has not passed yet. This Mac runs the full gate.
//! 4. This Mac puts the files in a draft, compares each checksum and publishes. GitHub creates the tag in the same call.
//!
//! A check that passed does not run again, so a second start continues after a failure.
//! Before the last call, GitHub has no tag and no public file. After it, the release is complete.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use subrosa::{
    digest::Sha256,
    format::{base64, json::Writer, tar},
    ops::release,
};

use crate::{
    gate,
    run::{commit, named, output, read, root, step, user_git, write},
};

/// The repository on GitHub.
const REPOSITORY: &str = "rebasedinc/subrosa";

/// The longest wait for a run. Each job ends in 90 minutes, but GitHub can hold it in a queue first.
const LIMIT: Duration = Duration::from_hours(3);

/// The pause between two questions to GitHub.
const PAUSE: Duration = Duration::from_secs(20);

/// The checks of the signed archives: a name, a runner of GitHub, and a command. `pre-release.yml` runs each one as a job,
/// in a checkout of `$COMMIT` with the archives and their signatures in `archives`.
const CHECKS: [[&str; 3]; 6] = [
    ["install x86_64-unknown-linux-gnu", "ubuntu-24.04", INSTALL],
    ["install x86_64-unknown-linux-musl", "ubuntu-24.04", INSTALL_ALPINE],
    ["install aarch64-unknown-linux-gnu", "ubuntu-24.04-arm", INSTALL],
    ["install aarch64-unknown-linux-musl", "ubuntu-24.04-arm", INSTALL_ALPINE],
    ["install x86_64-pc-windows-msvc", "windows-2025", INSTALL],
    ["install aarch64-apple-darwin", "macos-latest", INSTALL],
];
const INSTALL: &str = r#"sh .github/check-install archives "$COMMIT""#;
/// Alpine Linux takes the static archive.
const INSTALL_ALPINE: &str = r#"docker run --rm --volume "$PWD:/subrosa:ro" --workdir /subrosa alpine:3.25 sh -c \
  'apk add --quiet curl gcc musl-dev openssh-keygen && sh .github/check-install archives "$1"' - "$COMMIT""#;

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let (early, args) = match args {
        [flag, rest @ ..] if flag == "--override" => (true, rest),
        rest => (false, rest),
    };
    let notes = match args {
        [] => None,
        [path] if read(path)?.trim().is_empty() => return Err(format!("{path} holds no release notes")),
        [path] => Some(fs::canonicalize(path).map_err(named(path))?),
        _ => return Err("usage: cargo xtask release [--override] [NOTES]".to_owned()),
    };
    if !cfg!(target_os = "macos") {
        return Err("a release starts on the Mac, because CI does not qualify macOS".to_owned());
    }
    let commit = commit()?.ok_or("a release requires a clean checkout")?;
    user_git(&["fetch", "--quiet", "origin", "main"])?;
    user_git(&["merge-base", "--is-ancestor", &commit, "origin/main"])
        .map_err(|_| format!("`main` on GitHub does not hold {commit}"))?;
    let tag = format!("{}-v{}", subrosa::NAME, subrosa::VERSION);
    let tagged = tagged(&tag)?;
    if !tagged.is_empty() && !tagged.starts_with(&commit) {
        return Err(format!("{tag} is another commit. Raise the version in `subrosa.toml`"));
    }
    if api("", ".permissions.admin")? != "true" {
        return Err(format!("only an administrator of {REPOSITORY} can publish a release"));
    }
    if api("/immutable-releases", ".enabled")? != "true" {
        return Err(
            "turn on immutable releases in the settings of the repository, so that no release changes".to_owned(),
        );
    }
    let key = user_git(&["config", "--path", "user.signingkey"])
        .map_err(|_| "set `user.signingkey` of Git to the public key file of the release key")?;
    // A wrong key must not stop the release after the wait for CI.
    sign(&root().join("target/dist/commit"), &commit, &key)?;

    let ci = newest("ci.yml", &format!("branch=main&head_sha={commit}"))?;
    if ci.is_empty() {
        return Err(format!(
            "CI has no run for {commit}. It tests the last commit of each push. `gh workflow run ci.yml` tests the newest one"
        ));
    }
    if early {
        finished(&ci, Some("attest"))?;
    } else {
        finished(&ci, None).map_err(|error| {
            format!(
                "{error}\n`--override` starts the checks of the archives now. It publishes nothing before CI is green"
            )
        })?;
    }

    // A repeated CI run can hold other archives than the last start took.
    let dir = root().join("target/dist/archives");
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(named(&dir))?;
    }
    step(
        "download the archives",
        gh().args(["run", "download", &ci, "--pattern", "archive-*", "--dir"])
            .arg(&dir),
    )?;
    let Signed {
        files,
        sums,
        signatures,
    } = archives(&dir, &commit, &key)?;
    let checks = missing(&commit, &sums)?;
    let started = if checks == "[]" {
        None
    } else {
        let mut start = gh();
        start.args(["workflow", "run", "pre-release.yml", "--ref", "main"]);
        let signatures = base64::encode(&signatures);
        for (name, value) in [
            ("commit", &commit),
            ("run", &ci),
            ("signatures", &signatures),
            ("checks", &checks),
        ] {
            start.args(["--raw-field", &format!("{name}={value}")]);
        }
        let address = output(&mut start)?;
        let (_, id) = (address.rsplit_once('/')).ok_or_else(|| format!("gh names no run: {address}"))?;
        Some(id.to_owned())
    };
    let passed = || user_git(&["rev-parse", "--verify", "--quiet", gate::PASSED]).is_ok_and(|id| id == commit);
    if !passed() {
        gate::run(&["--check".to_owned()])?;
        if !passed() {
            return Err("the checkout changed during the gate".to_owned());
        }
    }
    if let Some(id) = started {
        finished(&id, None)?;
    }
    if early {
        finished(&ci, None)?;
    }

    let Some(notes) = notes else {
        println!("{tag} is ready. `cargo xtask release NOTES` publishes it with the text of the file NOTES");
        return Ok(());
    };
    let drafts = api(
        "/releases?per_page=100",
        &format!(r#".[] | select(.tag_name == "{tag}").draft"#),
    )?;
    if !drafts.lines().any(|draft| draft == "false") {
        for _ in drafts.lines() {
            step(
                "delete the draft of an earlier start",
                gh().args(["release", "delete", &tag, "--yes"]),
            )?;
        }
        write(dir.join("sha256.sum"), sums)?;
        publish(&dir, &commit, &tag, &notes, files)?;
    }
    let image = wait(Duration::from_mins(5), || {
        newest("release.yml", &format!("event=release&head_sha={commit}"))
    })?;
    finished(&image, None)?;
    println!("{}/releases/tag/{tag}", subrosa::REPOSITORY);
    Ok(())
}

/// The six archives with their checksums and their signatures.
struct Signed {
    files: Vec<PathBuf>,
    /// The lines of `sha256.sum`.
    sums: String,
    /// The signatures alone, as a tar.
    signatures: Vec<u8>,
}

/// Signs the checksum of each archive in `dir`, after GitHub proves that CI built it from `commit` on `main`.
fn archives(dir: &Path, commit: &str, key: &str) -> Result<Signed, String> {
    let (mut files, mut sums) = (Vec::new(), String::new());
    let mut signatures = tar::Writer::new("signatures");
    // A tar takes its files in byte order.
    let mut targets = release::TARGETS;
    targets.sort_unstable();
    for target in targets {
        let name = release::archive(target);
        let archive = dir.join(format!("archive-{target}")).join(&name);
        let checksum = archive.with_added_extension("sha256");
        let signature = checksum.with_added_extension("sig");
        let line = release::checksum(&name, &Sha256::of(&fs::read(&archive).map_err(named(&archive))?));
        let mut provenance = gh();
        provenance.args(["attestation", "verify"]).arg(&archive).args([
            "--repo",
            REPOSITORY,
            "--signer-workflow",
            &format!("{REPOSITORY}/.github/workflows/ci.yml"),
            "--source-ref",
            "refs/heads/main",
            "--source-digest",
            commit,
        ]);
        step(&format!("check the provenance of {name}"), &mut provenance)?;
        signatures
            .file(&format!("{name}.sha256.sig"), false, &sign(&checksum, &line, key)?)
            .map_err(|error| format!("the signature of {name} {}", error.rule))?;
        sums += &line;
        files.extend([archive, checksum, signature]);
    }
    Ok(Signed {
        files,
        sums,
        signatures: signatures.finish(),
    })
}

/// Writes `text` to `path` and its signature beside it. The SSH agent holds the release key, and `key` is its public file.
fn sign(path: &Path, text: &str, key: &str) -> Result<Vec<u8>, String> {
    write(path, text)?;
    let signature = path.with_added_extension("sig");
    let mut signer = Command::new("ssh-keygen");
    signer
        .args([
            "-Y",
            "sign",
            "-f",
            key,
            "-n",
            release::NAMESPACE,
            "-O",
            "hashalg=sha256",
        ])
        .stdin(File::open(path).map_err(named(path))?)
        .stdout(File::create(&signature).map_err(named(&signature))?);
    step(&format!("sign {}", path.display()), &mut signer)?;
    let bytes = fs::read(&signature).map_err(named(&signature))?;
    if !release::verified(&bytes, text) {
        return Err("`user.signingkey` of Git is not the release key".to_owned());
    }
    Ok(bytes)
}

/// The JSON list of the [`CHECKS`] that have not passed for the archives with `sums`. A pass is a job of `pre-release.yml`
/// that this login started on `main`. The name of the job ends with a hash of all that can change the result: the archives,
/// the script, the runner and the command.
fn missing(commit: &str, sums: &str) -> Result<String, String> {
    let login = output(gh().args(["api", "user", "--jq", ".login"]))?;
    let runs = api(
        &format!(
            "/actions/workflows/pre-release.yml/runs?branch=main&event=workflow_dispatch&actor={login}&per_page=10"
        ),
        ".workflow_runs[].id",
    )?;
    let mut passed = Vec::new();
    for id in runs.lines() {
        // The run of an earlier start can still go on.
        ended(id, None)?;
        passed.push(api(
            &format!("/actions/runs/{id}/jobs?per_page=100"),
            r#".jobs[] | select(.conclusion == "success").name"#,
        )?);
    }
    let script = user_git(&["rev-parse", &format!("{commit}:.github/check-install")])?;
    let mut list = Writer::new();
    list.array_start();
    for [name, runner, command] in CHECKS {
        let hash = Sha256::of([sums, &script, runner, command].join("\n").as_bytes()).hex();
        let name = format!("{name} {}", hash.digits(12));
        if passed.iter().any(|jobs| jobs.lines().any(|job| job == name)) {
            continue;
        }
        list.object_start();
        for (key, value) in [("name", &*name), ("runner", runner), ("command", command)] {
            list.key(key);
            list.string(value);
        }
        list.object_end();
    }
    list.array_end();
    Ok(list.finish())
}

/// Publishes `files` with the sums and the installers. Only accounts with write access see the draft before the last call.
fn publish(dir: &Path, commit: &str, tag: &str, notes: &Path, mut files: Vec<PathBuf>) -> Result<(), String> {
    files.push(dir.join("sha256.sum"));
    for name in ["install.sh", "install.ps1"] {
        let path = dir.join(name);
        let file = File::create(&path).map_err(named(&path))?;
        let mut show = Command::new("git");
        show.args(["show", &format!("{commit}:installer/{name}")]);
        step(
            &format!("take {name} from the commit"),
            show.current_dir(root()).stdout(file),
        )?;
        files.push(path);
    }
    let mut create = gh();
    create.args(["release", "create", tag, "--draft", "--target", commit, "--title", tag]);
    step(
        "upload the files to a draft",
        create.arg("--notes-file").arg(notes).args(&files),
    )?;
    let mut sent = Vec::new();
    for path in &files {
        let digest = Sha256::of(&fs::read(path).map_err(named(path))?).hex();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        sent.push(format!("{name} sha256:{}", digest.digits(64)));
    }
    sent.sort_unstable();
    let held = api(
        "/releases?per_page=100",
        &format!(r#".[] | select(.tag_name == "{tag}").assets | map("\(.name) \(.digest)") | sort[]"#),
    )?;
    if !held.lines().eq(&sent) {
        return Err(format!(
            "the draft of {tag} does not hold the files of this Mac:\n{held}\nThis Mac has:\n{}",
            sent.join("\n")
        ));
    }
    step(
        "publish the release",
        gh().args(["release", "edit", tag, "--draft=false", "--latest"]),
    )?;
    if !tagged(tag)?.starts_with(commit) {
        return Err(format!("GitHub gave {tag} to another commit"));
    }
    Ok(())
}

/// The commit of `tag` on GitHub and its name, or an empty text.
fn tagged(tag: &str) -> Result<String, String> {
    user_git(&["ls-remote", "origin", &format!("refs/tags/{tag}")])
}

/// The newest run of `workflow` that `query` takes, or an empty text.
fn newest(workflow: &str, query: &str) -> Result<String, String> {
    api(
        &format!("/actions/workflows/{workflow}/runs?per_page=1&{query}"),
        ".workflow_runs[].id",
    )
}

/// Waits for the end of the run `id`, or of its job `job` alone. It must pass. The error names each job that did not.
fn finished(id: &str, job: Option<&str>) -> Result<(), String> {
    let address = format!("{}/actions/runs/{id}", subrosa::REPOSITORY);
    eprintln!("── wait for {address}");
    let conclusion = ended(id, job)?;
    if conclusion == "success" {
        return Ok(());
    }
    let failed = api(
        &format!("/actions/runs/{id}/jobs?per_page=100"),
        r#".jobs[] | select(.conclusion | IN("success", "skipped", null) | not) | "\(.name): \(.html_url)""#,
    )?;
    Err(format!(
        "{address} ended with `{conclusion}`\n{failed}\nAfter a fault of a runner, use `gh run rerun {id} --failed`"
    ))
}

/// The conclusion of the run `id`, or of its job `job` alone, after its end.
fn ended(id: &str, job: Option<&str>) -> Result<String, String> {
    wait(LIMIT, || match job {
        None => api(&format!("/actions/runs/{id}"), r#".conclusion // """#),
        Some(job) => api(
            &format!("/actions/runs/{id}/jobs?per_page=100"),
            &format!(r#".jobs[] | select(.name == "{job}").conclusion // """#),
        ),
    })
}

/// Asks again until the answer holds text. The network can fail during a long wait, so an error does not end it.
fn wait(limit: Duration, ask: impl Fn() -> Result<String, String>) -> Result<String, String> {
    let started = Instant::now();
    while started.elapsed() < limit {
        match ask() {
            Ok(answer) if answer.is_empty() => {}
            Ok(answer) => return Ok(answer),
            Err(error) => eprintln!("{error}"),
        }
        thread::sleep(PAUSE);
    }
    Err(format!("GitHub gave no result in {} minutes", limit.as_secs() / 60))
}

/// What the filter `jq` takes from the answer of GitHub to `path` of the repository.
fn api(path: &str, jq: &str) -> Result<String, String> {
    output(gh().args(["api", &format!("repos/{REPOSITORY}{path}"), "--jq", jq]))
}

/// A command of the GitHub CLI for the repository.
fn gh() -> Command {
    let mut command = Command::new("gh");
    command.env("GH_REPO", REPOSITORY).current_dir(root());
    command
}
