//! `sr ci`: its plans, its shards, its bundles, its records, and its output in GitHub Actions.

use super::Scratch;
use super::age;
use super::assignments;
use super::basics::stored_outputs;
use super::bounded;
use super::ci_fixture;
use super::diagnostics_of;
use super::entries;
use super::git;
use super::item_ends;
use super::json::Json;
use super::manifest;
use super::old_rustc;
use super::origin;
use super::partitioned;
use super::pinned;
use super::publishable;
use super::reaped;
use super::records;
use super::scratch;
use super::selections;
use super::summary;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

/// Contract: `sr ci --plan` gives each root of the request of each required check, in its context, as one item on one
/// shard, the unused-dependency invariant of `features` and the format check as one item each, and plans nothing that a
/// host cannot check. With no recorded duration, it takes each shard that `--shards` allows, and at most one shard for
/// each item. One commit plans the same digest twice, and its clone gives the same items. A shard refuses a plan file
/// that changed (SR5035), and a plan of another commit or another worktree (SR5036), which names each changed path.
/// Recorded work of less than 30 s takes one shard. A missing check fails the plan. A plan reads the committed lock and
/// writes none: with no lock, it is SR6008. Catches an item lost or given twice, a shard with no item, a prerequisite
/// counted as an item, a plan that depends on the path of its checkout, a shard that runs another source, and a plan
/// that writes the lock after it binds the worktree. Oracle: the roots of the fixture, by hand: the check of `app` and
/// `util`, of the unit tests of both and of the test `greet`, a run of these tests and of the doctests of `util`, and the
/// MSRV context of `util`.
#[test]
fn sr_ci_plans_each_item_on_one_shard_and_binds_its_source() {
    let (release, sysroot) = old_rustc();
    let local = format!("toolchains.{release}={sysroot}");
    let scratch = ci_fixture("ci-plan", &local);
    // A store of its own holds no recorded duration.
    let store = format!("store={}", scratch.0.parent().unwrap().join("plans").display());
    let sr = |dir: &Path, args: &[&str]| {
        let args = [&["--set", &store, "--set", &local][..], args].concat();
        scratch.command(&args).current_dir(dir).output().unwrap()
    };
    let plan = |dir: &Path| {
        let output = sr(dir, &["ci", "--plan", "--shards", "3", "--format", "json"]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let first = plan(&scratch.0);
    let header = Json::parse(records(&first, "ci-plan")[0]);
    assert_eq!(header.get("shards"), &Json::Number(3));
    let mut work: Vec<String> = assignments(&first).into_iter().map(|(_, _, work)| work).collect();
    work.sort();
    assert_eq!(
        work,
        [
            "check app bin",
            "check app bin test",
            "check greet test test",
            "check util lib",
            "check util lib test",
            "features",
            "fmt",
            "msrv util lib msrv 1.78.0",
            "test app bin test",
            "test greet test test",
            "test util lib",
            "test util lib test",
        ]
    );
    let items: Vec<(String, u64, String)> = assignments(&first);
    assert!(items.iter().all(|(_, shard, _)| (1..=3).contains(shard)), "{items:?}");
    // Each shard holds at least one item, so 20 shards of 12 items are 12.
    let capped = sr(&scratch.0, &["ci", "--plan", "--shards", "20", "--format", "json"]);
    let capped = String::from_utf8(capped.stdout).unwrap();
    assert_eq!(
        Json::parse(records(&capped, "ci-plan")[0]).get("shards"),
        &Json::Number(12)
    );
    assert_eq!(
        obligations(&first),
        [
            "check planned",
            "test planned",
            "features planned",
            "msrv planned",
            "fmt planned"
        ]
    );
    let again = plan(&scratch.0);
    assert_eq!(
        Json::parse(records(&again, "ci-plan")[0]).get("digest"),
        header.get("digest")
    );
    let clone = scratch.0.parent().unwrap().join("clone");
    git::run(
        &scratch.0,
        &["clone", "-q", &git::file_url(&scratch.0), clone.to_str().unwrap()],
    );
    let cloned = plan(&clone);
    let ids = |stdout: &str| -> Vec<String> { assignments(stdout).into_iter().map(|(item, _, _)| item).collect() };
    assert_eq!(ids(&cloned), ids(&first), "a clone of the commit gives the same items");
    // The store of the fixture recorded the MSRV check, far less than 30 s of work, so one shard holds each item.
    let args = ["--set", &local, "ci", "--plan", "--shards", "3", "--format", "json"];
    let recorded = String::from_utf8(scratch.command(&args).output().unwrap().stdout).unwrap();
    assert_eq!(
        Json::parse(records(&recorded, "ci-plan")[0]).get("shards"),
        &Json::Number(1)
    );
    // Each shard reads the plan file from outside the worktree: an untracked file changes the worktree.
    let file = scratch.0.parent().unwrap().join("plan.jsonl");
    let shard = |plan: &str| {
        fs::write(&file, plan).unwrap();
        let output = sr(
            &scratch.0,
            &["ci", "--partition", "1/3", "--plan-file", file.to_str().unwrap()],
        );
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    let tampered = first.replacen("\"weight\":1", "\"weight\":2", 1);
    assert!(
        shard(&tampered).contains("error[SR5035]: the plan file"),
        "an edited plan is not intact"
    );
    scratch.write("stray.txt", "stray\n");
    let stray = shard(&first);
    assert!(
        stray.contains("error[SR5036]: the plan names another worktree"),
        "{stray}"
    );
    assert!(
        stray.contains("note: this checkout differs from `HEAD` at `stray.txt`"),
        "{stray}"
    );
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "stray"]);
    let commit = shard(&first);
    assert!(
        commit.contains("error[SR5036]: the plan names another commit of `HEAD`"),
        "{commit}"
    );
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace(r#""fmt"]"#, r#""fmt", "supply-chain"]"#));
    let supply = sr(&scratch.0, &["ci", "--plan", "--format", "json"]);
    assert_eq!(supply.status.code(), Some(0));
    let stdout = String::from_utf8(supply.stdout).unwrap();
    assert_eq!(obligations(&stdout).last().unwrap(), "supply-chain planned");
    assert!(records(&stdout, "diagnostic").is_empty(), "{stdout}");
    git::run(&scratch.0, &["checkout", "-q", "--", "subrosa.toml"]);
    git::run(&scratch.0, &["rm", "-q", "subrosa.lock"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "no lock"]);
    let unlocked = sr(&scratch.0, &["ci", "--plan", "--format", "json"]);
    assert_eq!(unlocked.status.code(), Some(1));
    let stdout = String::from_utf8(unlocked.stdout).unwrap();
    let refused = Json::parse(records(&stdout, "diagnostic")[0]);
    assert_eq!(refused.get("code").text(), "SR6008", "{stdout}");
    let implied = "`sr ci --plan` and `sr ci --partition` imply `--locked`, so each shard runs the lock of the plan";
    assert!(refused.get("notes").texts().contains(&implied), "{stdout}");
    assert!(!scratch.0.join("subrosa.lock").exists(), "a plan wrote the lock");
}

/// Contract: the shards of a plan, each in a store of its own, cover each item of the plan once, and give the outcome
/// of one `sr ci`. A shard that runs again reuses each unchanged result, and a failed test fails its item and its
/// shard. Catches an item that no shard runs or two shards cover, a shard that runs the roots of another shard, a
/// cancelled item that counts as covered, and a failure that a partition hides. Oracle: the items of the plan, and
/// `sr ci` of the same commit in a fourth store.
#[test]
fn sr_ci_shards_cover_the_plan_and_give_the_outcome_of_one_run() {
    let (release, sysroot) = old_rustc();
    let local = format!("toolchains.{release}={sysroot}");
    let scratch = ci_fixture("ci-shards", &local);
    let sr = |store: &str, args: &[&str]| scratch.sr_in(store, &[&["--set", &local][..], args].concat());
    let file = scratch.0.parent().unwrap().join("plan.jsonl");
    let file = file.to_str().unwrap();
    // Plans, runs each shard and `sr ci`, and gives each item of the plan with its status, the exit codes of the
    // shards, and the obligations of `sr ci`.
    let round = || {
        let (_, planned) = sr("plan", &["ci", "--plan", "--shards", "3", "--format", "json"]);
        fs::write(file, &planned).unwrap();
        let (mut covered, mut codes) = (Vec::new(), Vec::new());
        for k in 1..=3 {
            let partition = format!("{k}/3");
            let (code, stdout) = sr(
                &format!("shard-{k}"),
                &["ci", "--partition", &partition, "--plan-file", file, "--format", "json"],
            );
            codes.push(code);
            let shard = Json::parse(records(&stdout, "shard")[0]);
            assert_eq!(
                shard.get("plan"),
                Json::parse(records(&planned, "ci-plan")[0]).get("digest")
            );
            let ended = Json::parse(records(&stdout, "shard-end")[0]);
            let mine = item_ends(&stdout);
            assert_eq!(ended.get("items"), &Json::Number(mine.len() as u64));
            covered.extend(mine);
        }
        let mut statuses: Vec<String> = assignments(&planned)
            .into_iter()
            .map(|(item, _, work)| {
                let mut statuses = (covered.iter())
                    .filter(|(covered, _)| *covered == item)
                    .map(|(_, status)| status);
                let status = statuses.next().map_or("missing", String::as_str).to_owned();
                assert_eq!(statuses.next(), None, "two shards cover `{work}`");
                format!("{work} {status}")
            })
            .collect();
        statuses.sort();
        assert_eq!(covered.len(), statuses.len(), "a shard covers an item of no plan");
        let (_, whole) = sr("whole", &["ci", "--format", "json"]);
        (statuses, codes, obligations(&whole))
    };
    let (statuses, codes, whole) = round();
    assert_eq!(codes, [Some(0); 3]);
    assert!(
        statuses
            .iter()
            .all(|status| status.ends_with(" ran") || status.ends_with(" reused")),
        "{statuses:?}"
    );
    assert_eq!(
        whole,
        [
            "check passed",
            "test passed",
            "features passed",
            "msrv passed",
            "fmt passed"
        ]
    );
    scratch.write(
        "util/tests/greet.rs",
        "#[test]\nfn greets() {\n    assert_eq!(util::greet(), \"no\");\n}\n",
    );
    git::run(&scratch.0, &["commit", "-q", "-a", "-m", "fail"]);
    let (statuses, codes, whole) = round();
    // Each test runs in each run. The check and each feature context check the changed test `greet` again. The check and
    // the MSRV context reuse each other result.
    let failed: Vec<&String> = statuses.iter().filter(|status| status.ends_with(" failed")).collect();
    assert_eq!(failed, ["test greet test test failed"]);
    let compiles = statuses
        .iter()
        .filter(|status| ["check ", "msrv "].iter().any(|of| status.starts_with(of)));
    let ran: Vec<&String> = compiles.filter(|status| !status.ends_with(" reused")).collect();
    assert_eq!(ran, ["check greet test test ran"], "{statuses:?}");
    assert_eq!((codes.iter()).filter(|code| **code == Some(1)).count(), 1, "{codes:?}");
    assert_eq!(
        whole,
        [
            "check passed",
            "test failed",
            "features passed",
            "msrv passed",
            "fmt passed"
        ]
    );
}

/// Contract: `sr test --plan` plans the obligation `test` alone, with the policy
/// `["test"]`, and `sr test --partition` runs its shards, each in a store of its own. The shards cover each item once,
/// give the outcome of one `sr test`, and `sr ci verify` takes their records. A plan of `sr ci` is SR5036 for a shard of
/// `sr test`, a shard with no plan file is SR0006, and a plan with words is SR0005. Catches a plan that holds a check of
/// the policy, an item that no shard runs, a failed test that a shard hides, and a shard that runs the plan of
/// another command. Oracle: the fixture by hand: the test crate `fails` fails, and each other test passes, as `sr test`
/// gives it in a third store.
#[test]
fn sr_test_shards_cover_their_plan_and_give_the_outcome_of_one_run() {
    let scratch = required("test-shards", r#"["check", "test", "fmt"]"#);
    let util = "[package]\nname = \"util\"\n\n[crates.passes]\nkind = \"test\"\npath = \"tests/passes.rs\"\n\n\
                [crates.fails]\nkind = \"test\"\npath = \"tests/fails.rs\"\n";
    scratch.write("util/subrosa.toml", util);
    scratch.write("util/tests/passes.rs", "#[test]\nfn passes() {}\n");
    scratch.write(
        "util/tests/fails.rs",
        "#[test]\nfn fails() {\n    panic!(\"it fails\");\n}\n",
    );
    scratch.write(".gitignore", "/store/\n/target/\n");
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let outside = scratch.0.parent().unwrap().to_path_buf();
    let path = |name: &str| outside.join(name).to_str().unwrap().to_owned();
    let (code, planned) = scratch.sr_in("plan", &["test", "--plan", "--shards", "2", "--format", "json"]);
    assert_eq!(code, Some(0), "{planned}");
    fs::write(path("plan.jsonl"), &planned).unwrap();
    let plan = Json::parse(records(&planned, "ci-plan")[0]);
    assert_eq!(plan.get("policy").texts(), ["test"]);
    assert_eq!(obligations(&planned), ["test planned"]);
    let items = assignments(&planned);
    assert!(items.iter().all(|(_, _, work)| work.starts_with("test ")), "{items:?}");
    let shards: Vec<(Option<i32>, String)> = ["1/2", "2/2"]
        .iter()
        .map(|k| {
            let partition = [
                "test",
                "--partition",
                k,
                "--plan-file",
                &path("plan.jsonl"),
                "--format",
                "json",
            ];
            scratch.sr_in(&format!("shard-{k}").replace('/', "-"), &partition)
        })
        .collect();
    let ended: Vec<(String, String)> = shards.iter().flat_map(|(_, stdout)| item_ends(stdout)).collect();
    let mut statuses: Vec<String> = (items.iter())
        .map(|(item, _, work)| {
            let mut covered = ended.iter().filter(|(ended, _)| ended == item);
            let status = covered.next().map_or("missing", |(_, status)| status.as_str());
            assert_eq!(covered.next(), None, "two shards cover `{work}`");
            format!("{work} {status}")
        })
        .collect();
    statuses.sort();
    let failed: Vec<&String> = statuses.iter().filter(|status| !status.ends_with(" ran")).collect();
    assert_eq!(failed, ["test fails test test failed"], "{statuses:?}");
    let codes: Vec<Option<i32>> = shards.iter().map(|(code, _)| *code).collect();
    assert_eq!((codes.iter()).filter(|code| **code == Some(1)).count(), 1, "{codes:?}");
    let (code, whole) = scratch.sr_in("whole", &["test", "--format", "json"]);
    let mut outcomes: Vec<String> = (records(&whole, "test").into_iter().map(Json::parse))
        .map(|test| format!("{} {}", test.get("crate").text(), test.get("status").text()))
        .collect();
    outcomes.sort();
    assert_eq!(code, Some(1));
    assert!(outcomes.contains(&"fails exit 101".to_owned()), "{outcomes:?}");
    assert_eq!(
        outcomes.iter().filter(|outcome| !outcome.ends_with(" exit 0")).count(),
        1,
        "{outcomes:?}"
    );
    for (at, (_, stdout)) in shards.iter().enumerate() {
        fs::write(path(&format!("record-{at}")), stdout).unwrap();
    }
    let verify = [
        "ci",
        "verify",
        &path("plan.jsonl"),
        &path("record-0"),
        &path("record-1"),
        "--format",
        "json",
    ];
    let (code, verified) = scratch.sr_in("verify", &verify);
    assert_eq!(code, Some(1), "{verified}");
    let coverage = Json::parse(records(&verified, "coverage")[0]);
    let rows: Vec<&str> = match coverage.get("rows") {
        Json::Array(rows) => rows.iter().map(|row| row.get("status").text()).collect(),
        _ => Vec::new(),
    };
    assert_eq!(
        rows.iter().filter(|status| **status != "verified").collect::<Vec<_>>(),
        [&"failed"]
    );
    let (_, whole_plan) = scratch.sr_in("plan", &["ci", "--plan", "--format", "json"]);
    fs::write(path("ci.jsonl"), &whole_plan).unwrap();
    let partition = [
        "test",
        "--partition",
        "1/1",
        "--plan-file",
        &path("ci.jsonl"),
        "--format",
        "json",
    ];
    let (code, refused) = scratch.sr_in("refused", &partition);
    let refused = Json::parse(records(&refused, "diagnostic")[0]);
    assert_eq!((code, refused.get("code").text()), (Some(1), "SR5036"));
    assert!(
        refused
            .get("message")
            .text()
            .contains("another policy: `check, test, fmt`"),
        "{refused:?}"
    );
    let (code, alone) = scratch.sr_in("refused", &["test", "--partition", "1/2", "--format", "json"]);
    assert_eq!(
        (code, Json::parse(records(&alone, "diagnostic")[0]).get("code").text()),
        (Some(2), "SR0006")
    );
    let (code, words) = scratch.sr_in("refused", &["test", "--plan", "crate:passes", "--format", "json"]);
    assert_eq!(
        (code, Json::parse(records(&words, "diagnostic")[0]).get("code").text()),
        (Some(2), "SR0005")
    );
}

/// Contract: `sr test --bundle` builds the tests, and writes their plan and each file that they need, but no doctest
/// (SR5055). `sr test --run-bundle` runs each shard of it in a clone of the commit, with a store of its own, no
/// toolchain, and no file of the host that built it. With no `--partition`, it runs each test. A test there finds the
/// directory of its package, the binary of its package (`CARGO_BIN_EXE_<name>`), and the file that the build script of
/// its package wrote into its `OUT_DIR`. The runner of the target, a program of the commit, starts each test. `sr ci
/// verify --native` takes the bundle and the records of its shards, and a record of another host covers nothing. An
/// option of an edit, and an option of the build with `--run-bundle`, are SR0005. A changed worktree is SR5036. A cut
/// bundle and a bundle with no file are SR5054, and a place that the run host cannot write is SR5013. Catches a run that
/// compiles or needs a toolchain, a path or a file of the host that built the bundle, an output directory that the
/// bundle does not carry, a file of one content that reaches only one of its two places, a runner that the run host
/// looks for below the target directory, an item that no shard runs, a failed test that a shard hides, a shard of
/// another host that verifies, an edit that a bundle ignores, and a bundle that runs with a missing file. Oracle: the
/// fixture by hand: the test crate `fails` fails, and each other test passes, as one `sr test` gives it in a third
/// store.
#[test]
fn a_bundle_runs_its_shards_in_a_clone_with_no_toolchain() {
    use subrosa::format::bundle::{Archive, Bundle, Part, Unbundle};
    let scratch = Scratch::new("bundle");
    // Two files of one content in two directories: the bundle holds it once, and the run host places it twice.
    let script = "fn main() {\n    let out = std::path::PathBuf::from(std::env::var_os(\"OUT_DIR\").unwrap());\n    \
                  for dir in [\"one\", \"two\"] {\n        std::fs::create_dir(out.join(dir)).unwrap();\n        \
                  std::fs::write(out.join(dir).join(\"made\"), \"\").unwrap();\n    }\n}\n";
    scratch.write("util/build.rs", script);
    let library = "/// ```\n/// assert_eq!(util::greet(), \"hi\");\n/// ```\npub fn greet() -> &'static str {\n    \"hi\"\n}\n\n\
                   #[test]\nfn reads_its_out_dir() {\n    let out = std::env::var_os(\"OUT_DIR\").unwrap();\n    \
                   for dir in [\"one\", \"two\"] {\n        \
                   assert!(std::path::Path::new(&out).join(dir).join(\"made\").is_file());\n    }\n}\n";
    scratch.write("util/src/lib.rs", library);
    let app = "[package]\nname = \"app\"\n\n[deps]\nutil = true\n\n[crates.main]\nkind = \"test\"\npath = \"tests/main.rs\"\n\n\
               [crates.fails]\nkind = \"test\"\npath = \"tests/fails.rs\"\n";
    scratch.write("app/subrosa.toml", app);
    scratch.write("app/data.txt", "data\n");
    let main = "#[test]\nfn runs_the_binary_of_its_package() {\n    \
                let binary = std::env::var(\"CARGO_BIN_EXE_app\").unwrap();\n    \
                let out = std::process::Command::new(binary).output().unwrap();\n    \
                assert_eq!(String::from_utf8(out.stdout).unwrap(), \"hi\\n\");\n    \
                let dir = std::path::PathBuf::from(std::env::var(\"CARGO_MANIFEST_DIR\").unwrap());\n    \
                assert_eq!(std::fs::read_to_string(dir.join(\"data.txt\")).unwrap(), \"data\\n\");\n    \
                assert_eq!(std::env::current_dir().unwrap().canonicalize().unwrap(), dir.canonicalize().unwrap());\n}\n";
    scratch.write("app/tests/main.rs", main);
    scratch.write(
        "app/tests/fails.rs",
        "#[test]\nfn fails() {\n    panic!(\"it fails\");\n}\n",
    );
    // With arguments, `app` runs them: a copy of it in the commit is the runner of each test.
    let main = "fn main() {\n    let mut args = std::env::args_os().skip(1);\n    match args.next() {\n        \
                Some(test) => {\n            let status = std::process::Command::new(test).args(args).status().unwrap();\n            \
                std::process::exit(status.code().unwrap_or(1));\n        }\n        \
                None => println!(\"{}\", util::greet()),\n    }\n}\n";
    scratch.write("app/src/main.rs", main);
    let runner = format!("tools/run{}", std::env::consts::EXE_SUFFIX);
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[target.\"cfg(all())\"]\nrunner = [\"{runner}\"]\n"),
    );
    scratch.write(".gitignore", "/store/\n/target/\n");
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    assert_eq!(scratch.sr(&["build", "-p", "app"]).status.code(), Some(0));
    let built = format!("target/debug/app{}", std::env::consts::EXE_SUFFIX);
    fs::create_dir_all(scratch.0.join("tools")).unwrap();
    fs::copy(scratch.0.join(built), scratch.0.join(&runner)).unwrap();
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let outside = scratch.0.parent().unwrap().to_path_buf();
    let path = |name: &str| outside.join(name).to_str().unwrap().to_owned();
    let outcomes = |stdout: &str| {
        let tests = records(stdout, "test").into_iter().map(Json::parse);
        let mut outcomes: Vec<String> = (tests.filter(|test| test.get("harness").text() != "doctest"))
            .map(|test| {
                format!(
                    "{} {} {}",
                    test.get("crate").text(),
                    test.get("kind").text(),
                    test.get("status").text()
                )
            })
            .collect();
        outcomes.sort();
        outcomes
    };
    let (code, whole) = scratch.sr_in("bundle-whole", &["test", "--format", "json"]);
    assert_eq!(code, Some(1), "{whole}");
    let bundle = path("bundle.tar");
    // A bundle holds no edit, and its run takes no option of the build.
    let edits = path("edits.jsonl");
    for (args, option) in [
        (&["--bundle", &bundle, "--edits", &edits][..], "--edits"),
        (&["--bundle", &bundle, "--accept"], "--accept"),
        (&["--run-bundle", &bundle, "--edits", &edits], "--edits"),
        (&["--run-bundle", &bundle, "--accept"], "--accept"),
        (&["--run-bundle", &bundle, "--workspace"], "--workspace"),
    ] {
        let (code, stdout) = scratch.sr_in("bundle-whole", &[&["test"][..], args, &["--format", "json"]].concat());
        let refused = Json::parse(records(&stdout, "diagnostic")[0]);
        assert_eq!((code, refused.get("code").text()), (Some(2), "SR0005"), "{stdout}");
        assert!(
            refused.get("message").text().contains(&format!("takes no `{option}`")),
            "{stdout}"
        );
    }
    assert!(!Path::new(&bundle).exists());
    let written = scratch.sr(&["test", "--bundle", &bundle, "--shards", "2", "--format", "json"]);
    let planned = String::from_utf8(written.stdout).unwrap();
    assert_eq!(written.status.code(), Some(0), "{planned}");
    let left = records(&planned, "diagnostic")[0];
    assert_eq!(Json::parse(left).get("code").text(), "SR5055");
    assert!(left.contains("it leaves out the doctests of `util`"), "{left}");
    let items = assignments(&planned);
    assert_eq!(items.len(), 4, "{items:?}");
    // No path of this checkout and no file of its build serves the clone.
    fs::remove_dir_all(scratch.0.join("target")).unwrap();
    fs::remove_dir_all(scratch.0.join("store")).unwrap();
    let host = Scratch(scratch::Scratch::new("bundle-host").unwrap());
    git::run(&host.0, &["clone", "-q", scratch.0.to_str().unwrap(), "."]);
    let missing = host.0.join("no-toolchain");
    let toolchain = format!("toolchains.{}={}", pinned::channel(), missing.display());
    let run = |store: &str, args: &[&str]| host.sr_in(store, &[&["--set", &toolchain][..], args].concat());
    let (code, built) = run("bundle-build", &["build", "--format", "json"]);
    let unbuilt = Json::parse(records(&built, "diagnostic")[0]);
    assert_eq!((code, unbuilt.get("code").text()), (Some(1), "SR2001"), "{built}");
    let shards: Vec<(Option<i32>, String)> = [("1", "1/2"), ("2", "2/2")]
        .iter()
        .map(|(number, k)| {
            let record = path(&format!("record-{number}"));
            let partition = [
                "test",
                "--run-bundle",
                &bundle,
                "--partition",
                k,
                "--record",
                &record,
                "--format",
                "json",
            ];
            run(&format!("bundle-{number}"), &partition)
        })
        .collect();
    // Each shard records its own selection even when the host has no compiler.
    let mut names = Vec::new();
    for store in ["bundle-1", "bundle-2"] {
        let (code, report) = run(store, &["why", "reuse", "--format", "json"]);
        assert_eq!(code, Some(0), "{report}");
        names.extend(
            records(&report, "reuse")
                .into_iter()
                .map(|line| Json::parse(line).get("name").text().to_owned()),
        );
    }
    names.sort();
    assert_eq!(names, ["fails", "reads_its_out_dir", "runs_the_binary_of_its_package"]);
    let codes: Vec<Option<i32>> = shards.iter().map(|(code, _)| *code).collect();
    assert_eq!((codes.iter()).filter(|code| **code == Some(1)).count(), 1, "{shards:?}");
    let ended: Vec<(String, String)> = shards.iter().flat_map(|(_, stdout)| item_ends(stdout)).collect();
    let mut statuses: Vec<String> = (items.iter())
        .map(|(item, _, work)| {
            let mut covered = ended.iter().filter(|(ended, _)| ended == item);
            let status = covered.next().map_or("missing", |(_, status)| status.as_str());
            assert_eq!(covered.next(), None, "two shards cover `{work}`");
            format!("{work} {status}")
        })
        .collect();
    statuses.sort();
    let failed: Vec<&String> = statuses.iter().filter(|status| !status.ends_with(" ran")).collect();
    assert_eq!(failed, ["test fails test test failed"], "{statuses:?}");
    let ran: String = shards.iter().map(|(_, stdout)| stdout.as_str()).collect();
    assert_eq!(outcomes(&ran), outcomes(&whole));
    let (code, all) = run("bundle-all", &["test", "--run-bundle", &bundle, "--format", "json"]);
    assert_eq!((code, outcomes(&all)), (Some(1), outcomes(&whole)), "{all}");
    assert!(!host.0.parent().unwrap().join("bundle-1/out").exists(), "{shards:?}");
    // The rows of the coverage record, in plan order: the shard of each item and its status.
    let verify = |pair: [&str; 2]| {
        let args = [
            "ci", "verify", "--native", &bundle, pair[0], pair[1], "--format", "json",
        ];
        let (code, verified) = run("bundle-verify", &args);
        let coverage = Json::parse(records(&verified, "coverage")[0]);
        let rows: Vec<String> = (coverage.get("rows").items().iter().zip(&items))
            .map(|(row, (_, shard, _))| format!("{shard} {}", row.get("status").text()))
            .collect();
        (code, rows)
    };
    let (records_1, records_2) = (path("record-1"), path("record-2"));
    let (code, rows) = verify([&records_1, &records_2]);
    assert_eq!(code, Some(1));
    assert_eq!(
        rows.iter().filter(|row| !row.ends_with(" verified")).count(),
        1,
        "{rows:?}"
    );
    // A record of shard 2 from another host covers nothing.
    let other = fs::read_to_string(&records_2)
        .unwrap()
        .replacen("\"host\":\"", "\"host\":\"other-", 1);
    let (other_2, shard_2) = (
        path("record-other"),
        items.iter().filter(|(_, shard, _)| *shard == 2).count(),
    );
    fs::write(&other_2, other).unwrap();
    let (_, rows) = verify([&records_1, &other_2]);
    assert_eq!(
        rows.iter().filter(|row| row.ends_with(" missing")).count(),
        shard_2,
        "{rows:?}"
    );
    assert!(
        rows.iter().all(|row| row.starts_with('1') || row.ends_with(" missing")),
        "{rows:?}"
    );
    let refused = |bundle: &str, shard: &[&str]| {
        let args = [&["test", "--run-bundle", bundle][..], shard, &["--format", "json"]].concat();
        let (code, stdout) = run("bundle-refused", &args);
        let diagnostic = Json::parse(records(&stdout, "diagnostic")[0]);
        (
            code,
            diagnostic.get("code").text().to_owned(),
            diagnostic.get("message").text().to_owned(),
        )
    };
    let first = ["--partition", "1/2"];
    fs::write(host.0.join("app/data.txt"), "changed\n").unwrap();
    let (code, refusal, message) = refused(&bundle, &first);
    assert_eq!((code, refusal.as_str()), (Some(1), "SR5036"), "{message}");
    assert!(message.contains("another worktree"), "{message}");
    git::run(&host.0, &["checkout", "-q", "--", "app/data.txt"]);
    let bytes = fs::read(&bundle).unwrap();
    let mut manifest = None;
    let mut take = |part: Part<'_>| {
        if let Part::Manifest(read) = part {
            manifest = Some(*read);
        }
    };
    Unbundle::default().read(&bytes, &mut take).unwrap();
    let manifest = manifest.unwrap();
    let written = |bundle: &Bundle, name: &str| {
        let archive = Archive::new(bundle, Vec::new()).unwrap();
        fs::write(path(name), archive.finish().unwrap()).unwrap();
        path(name)
    };
    fs::write(path("cut.tar"), &bytes[..bytes.len() / 2]).unwrap();
    let (code, refusal, message) = refused(&path("cut.tar"), &first);
    assert_eq!((code, refusal.as_str()), (Some(1), "SR5054"), "{message}");
    // A cut at the end of an entry: the manifest, and no file.
    let (code, refusal, message) = refused(&written(&manifest, "manifest.tar"), &first);
    assert_eq!((code, refusal.as_str()), (Some(1), "SR5054"), "{message}");
    assert!(message.contains("that a run unit needs"), "{message}");
    // The output directory of the build script of `util` goes below `target/debug/bundle`, which is a file now.
    let outputs = host.0.join("target").join("debug").join("bundle");
    fs::remove_dir_all(&outputs).unwrap();
    fs::write(&outputs, "").unwrap();
    let (code, refusal, message) = refused(&bundle, &[]);
    assert_eq!((code, refusal.as_str()), (Some(1), "SR5013"), "{message}");
    assert!(message.contains("cannot write"), "{message}");
}

/// Contract: when this host cannot start the tests of a target, `sr test` fails with one SR5085, which names the target
/// or the program of its `runner`. The target of a lock domain gives the same error. Each run unit carries that code,
/// so none counts as run. The tests go into a bundle in the output directory. A clone with the runner runs that bundle
/// with the statuses of a direct run, and a clone without it gives SR5085. Catches a module that a shell reads as a
/// script, a unit that counts as run or as passed, and a bundle that only a host of its target takes, because no host
/// is WebAssembly. Oracle: no kernel runs a WebAssembly module, and the runner of the fixture, by hand, passes each
/// file that is one.
#[test]
fn a_target_with_no_runner_fails_and_bundles_its_tests() {
    let scratch = Scratch::new("no-runner");
    let module = "[package]\nname = \"module\"\n\n[crates.module]\nkind = \"test\"\npath = \"tests/module.rs\"\nharness = false\n";
    scratch.write("module/subrosa.toml", module);
    // rustc links this module without a standard library of the target.
    scratch.write(
        "module/tests/module.rs",
        "#![feature(no_core)]\n#![no_core]\n#![no_main]\n",
    );
    let main = "fn main() {\n    let test = std::env::args_os().nth(1).unwrap();\n    \
                assert!(std::fs::read(test).unwrap().starts_with(b\"\\0asm\"));\n}\n";
    scratch.write("app/src/main.rs", main);
    scratch.write(".gitignore", "/store/\n/target/\n/tools/\n");
    let runner = format!("tools/run{}", std::env::consts::EXE_SUFFIX);
    let linked = scratch.0.parent().unwrap().join("linked");
    super::support::linked(&linked, pinned::sysroot(), &["wasm32-unknown-unknown"]);
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    let told = |scratch: &Scratch, args: &[&str]| {
        let command = ["--set", &key, "test", "--format", "json"];
        let (code, stdout) = scratch.sr_in("store", &[&command[..], args].concat());
        let units = records(&stdout, "test").into_iter().map(Json::parse);
        let statuses: Vec<String> = units.map(|unit| unit.get("status").text().to_owned()).collect();
        let refused = (diagnostics_of(&stdout).into_iter()).filter(|error| error.get("code").text() == "SR5085");
        let messages: Vec<String> = refused.map(|error| error.get("message").text().to_owned()).collect();
        (code, statuses, messages)
    };
    let failed = |message: &str| (Some(1), vec!["SR5085".to_owned()], vec![message.to_owned()]);
    let passed = (Some(0), vec!["exit 0".to_owned()], Vec::new());
    let args = ["-p", "module", "--target", "wasm32-unknown-unknown"];
    scratch.root(&["util", "app", "module"], "");
    let none = "this host has no runner for the target `wasm32-unknown-unknown`, so no test of it ran";
    assert_eq!(told(&scratch, &args), failed(none));
    let domain = "\n[domains.web]\nmembers = [\"module\"]\ntarget = \"wasm32-unknown-unknown\"\n";
    scratch.root(&["util", "app", "module"], domain);
    assert_eq!(told(&scratch, &args[..2]), failed(none));
    let declared = format!("\n[target.wasm32-unknown-unknown]\nrunner = [\"{runner}\"]\n");
    scratch.root(&["util", "app", "module"], &declared);
    assert_eq!(scratch.sr(&["build", "-p", "app"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let (code, statuses, messages) = told(&scratch, &args);
    assert_eq!((code, statuses), (Some(1), vec!["SR5085".to_owned()]));
    assert!(messages[0].contains("tools") && messages.len() == 1, "{messages:?}");
    let host = Scratch(scratch::Scratch::new("no-runner-host").unwrap());
    git::run(&host.0, &["clone", "-q", scratch.0.to_str().unwrap(), "."]);
    let bundle = scratch.0.join("target").join("tests.tar");
    let run = ["--run-bundle", bundle.to_str().unwrap()];
    let (code, statuses, _) = told(&host, &run);
    assert_eq!((code, statuses), (Some(1), vec!["SR5085".to_owned()]));
    let built = scratch
        .0
        .join(format!("target/debug/app{}", std::env::consts::EXE_SUFFIX));
    for scratch in [&scratch, &host] {
        fs::create_dir_all(scratch.0.join("tools")).unwrap();
        fs::copy(&built, scratch.0.join(&runner)).unwrap();
    }
    assert_eq!(told(&scratch, &args), passed);
    assert_eq!(told(&host, &run), passed);
}

/// Contract: `sr test --bundle` refuses each test that needs what a host with no
/// toolchain and no store does not have, and writes no bundle. SR0018 names each such test and what it needs: a
/// variable that names the store, a link in the output directory of a build script (Unix), and the standard library as
/// a dynamic library (`-C prefer-dynamic`). It names no test that needs none of them. Catches a bundle that carries a
/// path of the store, a bundle that leaves out a link, and a test that does not start where no toolchain is. Oracle:
/// the fixture by hand: the build script of `linked` makes a link and gives its output directory as metadata
/// (`links`), and the build script of `app` gives that directory, which is in the store, to its tests.
#[test]
fn a_bundle_refuses_each_test_that_needs_its_build_host() {
    let scratch = Scratch::new("bundle-refusals");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml"))
        .unwrap()
        .replace("\"app\"]", "\"app\", \"linked\"]");
    scratch.write("subrosa.toml", &root);
    let library = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n#[test]\nfn greets() {}\n";
    scratch.write("util/src/lib.rs", library);
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\nlinked = true\n",
    );
    let stored = "fn main() {\n    \
                  println!(\"cargo:rustc-env=LINKED={}\", std::env::var(\"DEP_LINKED_DIR\").unwrap());\n}\n";
    scratch.write("app/build.rs", stored);
    scratch.write(
        "linked/subrosa.toml",
        "[package]\nname = \"linked\"\nlinks = \"linked\"\n",
    );
    scratch.write("linked/src/lib.rs", "#[test]\nfn links() {}\n");
    let link = "fn main() {\n    let out = std::path::PathBuf::from(std::env::var_os(\"OUT_DIR\").unwrap());\n    \
                std::fs::write(out.join(\"made\"), \"\").unwrap();\n    \
                #[cfg(unix)]\n    std::os::unix::fs::symlink(\"made\", out.join(\"link\")).unwrap();\n    \
                println!(\"cargo:dir={}\", out.display());\n}\n";
    scratch.write("linked/build.rs", link);
    scratch.write(".gitignore", "/store/\n/target/\n/bundle.tar\n");
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let bundle = scratch.0.join("bundle.tar");
    // The code and the messages of SR0018 of `sr test --bundle <args>`.
    let refused = |args: &[&str]| {
        let args = [
            &["test", "--bundle", bundle.to_str().unwrap()][..],
            args,
            &["--format", "json"],
        ]
        .concat();
        let output = scratch.sr(&args);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut messages: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .filter(|diagnostic| diagnostic.get("code").text() == "SR0018")
            .map(|diagnostic| diagnostic.get("message").text().to_owned())
            .collect();
        messages.sort();
        (output.status.code(), messages)
    };
    let (code, messages) = refused(&[]);
    let mut expected = vec!["the binary `app` of `app` takes `LINKED`, which names the store of this host"];
    if cfg!(unix) {
        expected.push("the library of `linked` needs the link `bundle/");
    }
    assert_eq!((code, messages.len()), (Some(1), expected.len()), "{messages:?}");
    for (message, expected) in messages.iter().zip(expected) {
        assert!(message.starts_with(expected), "{message}");
    }
    if cfg!(unix) {
        assert!(
            messages[1].ends_with("/link` of the output directory of a build script"),
            "{messages:?}"
        );
    }
    assert!(!bundle.exists());
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[target.\"cfg(all())\"]\nrustflags = [\"-C\", \"prefer-dynamic\"]\n"),
    );
    git::run(&scratch.0, &["commit", "-q", "-a", "-m", "dynamic"]);
    let dynamic = "the library of `util` links the standard library dynamically (`-C prefer-dynamic`)";
    assert_eq!(refused(&["-p", "util"]), (Some(1), vec![dynamic.to_owned()]));
    assert!(!bundle.exists());
}

/// Contract: a shard of any size runs, and gives the outcome of one `sr ci`. Each query key of a shard holds the
/// digest of the roots of its items, so its size does not follow their count. Catches a key that holds the ID of each
/// root: past about 1,000 roots it passes the bound of a query key, and the shard fails with a false SR0013. Oracle:
/// `sr ci` of the same commit in a second store, and the fixture by hand. The library of `util`, its unit tests, and
/// 1,098 `bin` crates of `app` with no tests are 1,100 roots. The library has a type error, so its two items fail, and no
/// `bin` item starts. The diagnostics and the item statuses carry the test: the exit code and the obligation are equal
/// with a false SR0013.
#[test]
fn sr_ci_shard_of_1100_roots_gives_the_outcome_of_one_run() {
    let scratch = required("ci-roots", r#"["check"]"#);
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str {\n    1\n}\n");
    let mut app = "[package]\nname = \"app\"\n\n[deps]\nutil = true\n".to_owned();
    for bin in 1..=1098 {
        writeln!(
            app,
            "\n[crates.bin{bin}]\nkind = \"bin\"\npath = \"src/main.rs\"\ntest = false"
        )
        .unwrap();
    }
    scratch.write("app/subrosa.toml", &app);
    scratch.write(".gitignore", "/store/\n/target/\n");
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let ([planned, shard, whole], code) = partitioned(&scratch, &[]);
    assert_eq!(obligations(&shard), obligations(&whole));
    assert_eq!((code, obligations(&whole)), (Some(1), vec!["check failed".to_owned()]));
    let ends = item_ends(&shard);
    let mut statuses: Vec<String> = assignments(&planned)
        .into_iter()
        .map(|(item, _, work)| {
            let ended = ends.iter().find(|(ended, _)| *ended == item);
            format!("{work} {}", ended.map_or("missing", |(_, status)| status))
        })
        .collect();
    statuses.sort();
    let mut expected: Vec<String> = (1..=1098).map(|bin| format!("check bin{bin} bin cancelled")).collect();
    expected.extend(["check util lib failed", "check util lib test failed"].map(str::to_owned));
    expected.sort();
    assert_eq!(statuses, expected);
}

/// Contract: on a toolchain that is not nightly, a root crate for a nightly compiler is no required context. A plan
/// gives it no item and gives its SR4022 warning. So the plan job and the shard together give each diagnostic of one
/// `sr ci`, and the shard gives its exit code. A context whose every root is such a crate has no item: the shard runs
/// nothing, and a plan with no item verifies. A shard also plans each such root that a root of its items needs, and
/// gives no SR4022 for it again. Catches a plan that holds an item for such a crate: no shard does its work, so the
/// item ends `cancelled`, and the shard fails a check that `sr ci` passes. Also catches a partitioned run that leaves
/// the crate out in silence, and one that gives its warning twice. Oracle: `sr ci` of the same commit in a store of its
/// own, and the fixture by hand. The MSRV context of `util` holds its library and the binary `tool`, which links the
/// library. The crate prelude of `tool` holds `#![feature(test)]`. The second commit gives it to the library too, and
/// the third takes it from `tool`. rustc 1.78.0 refuses the library, so the third check fails.
#[test]
fn sr_ci_shard_leaves_out_a_crate_for_a_nightly_compiler_as_one_run_does() {
    let (release, sysroot) = old_rustc();
    let local = format!("toolchains.{release}={sysroot}");
    let scratch = required("ci-nightly", r#"["msrv"]"#);
    let util = "[package]\nname = \"util\"\nedition = \"2021\"\nrust-version = \"1.78\"\n\n\
                [crates.tool]\nkind = \"bin\"\npath = \"src/tool.rs\"\n";
    scratch.write("util/subrosa.toml", util);
    scratch.write("util/src/tool.rs", "#![feature(test)]\nfn main() {}\n");
    scratch.write(".gitignore", "/store/\n/target/\n");
    assert_eq!(scratch.sr(&["--set", &local, "check", "--msrv"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    // The code and the message of each diagnostic of the JSON Lines `stdout`, sorted.
    let warnings = |stdout: &str| -> Vec<String> {
        let mut warnings: Vec<String> = (diagnostics_of(stdout).iter())
            .map(|record| format!("{} {}", record.get("code").text(), record.get("message").text()))
            .collect();
        warnings.sort();
        warnings
    };
    // The code and the message of the SR4022 warning of the crate `krate` of `util`.
    let unchecked = |krate: &str| {
        format!("SR4022 crate {krate} of package `util` needs a nightly compiler, so no required context checks it")
    };
    let passed = (Some(0), vec!["msrv passed".to_owned()]);
    let ([planned, shard, whole], code) = partitioned(&scratch, &["--set", &local]);
    assert_eq!((code, obligations(&whole)), passed);
    assert_eq!(obligations(&shard), obligations(&whole));
    assert_eq!(warnings(&planned), [unchecked("`tool` (bin)")]);
    assert_eq!(warnings(&whole), warnings(&planned));
    let items = assignments(&planned);
    let work: Vec<&str> = items.iter().map(|(_, _, work)| work.as_str()).collect();
    assert_eq!(work, ["msrv util lib msrv 1.78.0"]);
    assert_eq!(item_ends(&shard), [(items[0].0.clone(), "ran".to_owned())]);
    // The library needs a nightly compiler too, so the check of the context leaves out each root.
    let lib = fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap();
    scratch.write("util/src/lib.rs", &format!("#![feature(test)]\n{lib}"));
    git::run(&scratch.0, &["commit", "-q", "-a", "-m", "nightly"]);
    let ([planned, shard, whole], code) = partitioned(&scratch, &["--set", &local]);
    assert_eq!((code, obligations(&whole)), passed);
    assert_eq!(
        warnings(&planned),
        [unchecked("`tool` (bin)"), unchecked("`util` (lib)")]
    );
    assert_eq!(warnings(&whole), warnings(&planned));
    // The plan holds no item, so the shard runs no check. `sr ci verify` gives `0 of 0` for such a plan with any
    // record. So its assertion proves only that a plan with no item verifies.
    assert_eq!(
        (obligations(&planned), assignments(&planned)),
        (vec!["msrv planned".to_owned()], Vec::new())
    );
    assert_eq!((obligations(&shard), item_ends(&shard)), (Vec::new(), Vec::new()));
    let outside = scratch.0.parent().unwrap();
    let (file, record) = (outside.join("plan.jsonl"), outside.join("record.jsonl"));
    fs::write(&record, &shard).unwrap();
    let verified = scratch.sr(&["ci", "verify", file.to_str().unwrap(), record.to_str().unwrap()]);
    assert_eq!(
        (verified.status.code(), String::from_utf8(verified.stdout).unwrap()),
        (Some(0), "0 of 0 assignments verified\n".to_owned())
    );
    // The binary needs no nightly compiler now, and it links the library, which does. So the plan of the shard holds
    // the library as a root, and the shard gives no second SR4022 for it. rustc 1.78.0 refuses the library, so the
    // binary does not start.
    scratch.write("util/src/tool.rs", "fn main() {}\n");
    git::run(&scratch.0, &["commit", "-q", "-a", "-m", "tool"]);
    let ([planned, shard, whole], code) = partitioned(&scratch, &["--set", &local]);
    assert_eq!((code, obligations(&whole)), (Some(1), vec!["msrv failed".to_owned()]));
    assert_eq!(obligations(&shard), obligations(&whole));
    // Each SR4022 of the JSON Lines `stdout`, among the errors of rustc.
    let skips = |stdout: &str| -> Vec<String> {
        let skips = warnings(stdout)
            .into_iter()
            .filter(|warning| warning.starts_with("SR4022"));
        skips.collect()
    };
    assert_eq!(warnings(&planned), [unchecked("`util` (lib)")]);
    assert_eq!(skips(&whole), warnings(&planned));
    let items = assignments(&planned);
    let work: Vec<&str> = items.iter().map(|(_, _, work)| work.as_str()).collect();
    assert_eq!(work, ["msrv tool bin msrv 1.78.0"]);
    assert_eq!(item_ends(&shard), [(items[0].0.clone(), "cancelled".to_owned())]);
}

/// Contract: the state keeps the names of the features of a request, and a key that the engine reads from its state
/// holds only their digest. A shard asks the plan of its selection. The engine then computes the plan of the whole
/// request again from such a key, and that plan reads the names in the state. Catches a plan that reads the names in
/// its key: the second shard then plans `util` with no feature, finds no root of its item, and fails. Oracle: `sr ci`
/// of the same commit in a store of its own, and rustc. The library of `util` compiles only with the feature `loud`,
/// which its one policy context names. The second commit adds the member `extra`, so the plan of the whole request
/// computes again.
#[test]
fn sr_ci_shard_plans_again_with_the_features_that_the_state_keeps() {
    let (release, sysroot) = old_rustc();
    let local = format!("toolchains.{release}={sysroot}");
    let scratch = required("ci-features", r#"["msrv"]"#);
    let util = "[package]\nname = \"util\"\nedition = \"2021\"\nrust-version = \"1.78\"\n\n\
                [features]\nloud = []\n\n[policy]\nfeatures = [\"loud\"]\n";
    scratch.write("util/subrosa.toml", util);
    let lib = "#[cfg(not(feature = \"loud\"))]\ncompile_error!(\"the feature is off\");\n\n\
               pub fn greet() -> &'static str {\n    \"hi\"\n}\n";
    scratch.write("util/src/lib.rs", lib);
    scratch.write(".gitignore", "/store/\n/target/\n");
    assert_eq!(scratch.sr(&["--set", &local, "check", "--msrv"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    // One partitioned run and one `sr ci`: the exit code, the obligations of the shard, and the status of its one item.
    let run = || {
        let ([planned, shard, whole], code) = partitioned(&scratch, &["--set", &local]);
        assert_eq!(obligations(&shard), obligations(&whole));
        let items = assignments(&planned);
        let work: Vec<&str> = items.iter().map(|(_, _, work)| work.as_str()).collect();
        assert_eq!(work, ["msrv util lib msrv 1.78.0"]);
        let ends: Vec<String> = item_ends(&shard).into_iter().map(|(_, status)| status).collect();
        (code, obligations(&shard), ends)
    };
    let passed = |status: &str| (Some(0), vec!["msrv passed".to_owned()], vec![status.to_owned()]);
    assert_eq!(run(), passed("ran"));
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &root.replace(r#"["util", "app"]"#, r#"["util", "app", "extra"]"#),
    );
    scratch.write("extra/subrosa.toml", "[package]\nname = \"extra\"\n");
    scratch.write("extra/src/lib.rs", "");
    assert_eq!(scratch.sr(&["--set", &local, "lock"]).status.code(), Some(0));
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "extra"]);
    assert_eq!(run(), passed("reused"));
}

/// Contract: a shard records the weight of the work of each of its items: the actions of its unit and its test run. A
/// plan in the store of the shards weighs each item so, also when a shard selected it, and the recorded runs then
/// decide the shards. A plan in a new store with `--weights` and the shard records gives the same plan, and a record
/// wins over a build in the store. A record that gives no weight is SR5043, and the plan weighs as with no record.
/// `--weights` needs `--plan`. Catches a plan that reads no build of a selection, so that it weighs the items of no
/// shard, or of one, a test item that weighs only its build, a CI plan that learns only from its one restored store,
/// and a broken record that fails a plan. Oracle: the `item-end` records of the shards and an edit of one of them, and
/// eight tests that each sleep 4 s, so each weighs at least 4 s. The time of each build depends on the host, so the
/// oracle holds for each weight that the plan gives.
#[test]
fn sr_ci_weighs_each_item_by_the_work_that_its_shards_recorded() {
    let scratch = required("ci-runs", r#"["test"]"#);
    let mut util = "[package]\nname = \"util\"\n".to_owned();
    for slow in 1..=8 {
        writeln!(
            util,
            "\n[crates.slow{slow}]\nkind = \"test\"\npath = \"tests/slow{slow}.rs\""
        )
        .unwrap();
        let sleep = "#[test]\nfn sleeps() {\n    std::thread::sleep(std::time::Duration::from_secs(4));\n}\n";
        scratch.write(&format!("util/tests/slow{slow}.rs"), sleep);
    }
    scratch.write("util/subrosa.toml", &util);
    scratch.write(".gitignore", "/store/\n/target/\n");
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let file = scratch.0.parent().unwrap().join("plan.jsonl");
    let file = file.to_str().unwrap();
    let plan = || {
        let output = scratch.sr(&["ci", "--plan", "--shards", "4", "--format", "json"]);
        assert_eq!(output.status.code(), Some(0));
        String::from_utf8(output.stdout).unwrap()
    };
    let number = |json: &Json| match json {
        Json::Number(number) => *number,
        _ => u64::MAX,
    };
    // Each record of the type `kind` in `stdout` as `(<item>, <weight>)`, sorted.
    let weights = |stdout: &str, kind: &str| -> Vec<(String, u64)> {
        let mut weights: Vec<(String, u64)> = (records(stdout, kind).into_iter().map(Json::parse))
            .map(|record| (record.get("item").text().to_owned(), number(record.get("weight"))))
            .collect();
        weights.sort();
        weights
    };
    let first = plan();
    assert_eq!(number(Json::parse(records(&first, "ci-plan")[0]).get("shards")), 4);
    fs::write(file, &first).unwrap();
    let outside = scratch.0.parent().unwrap();
    let (mut recorded, mut files) = (Vec::new(), Vec::new());
    for k in 1..=4 {
        let partition = format!("{k}/4");
        let output = scratch.sr(&["ci", "--partition", &partition, "--plan-file", file, "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        recorded.extend(weights(&stdout, "item-end"));
        let record = outside.join(format!("record-{k}.jsonl"));
        fs::write(&record, &stdout).unwrap();
        files.push(record.to_str().unwrap().to_owned());
    }
    recorded.sort();
    let second = plan();
    let planned = weights(&second, "assignment");
    assert_eq!(planned, recorded, "each item weighs the work that its shard recorded");
    // The recorded runs take more than one shard of 30 s, and at most the 4 that `--shards` allows.
    let shards = number(Json::parse(records(&second, "ci-plan")[0]).get("shards"));
    assert!((2..=4).contains(&shards), "{second}");
    let slow: Vec<u64> = (records(&second, "assignment").into_iter().map(Json::parse))
        .filter(|record| record.get("unit").get("crate").text().starts_with("slow"))
        .map(|record| number(record.get("weight")))
        .collect();
    assert_eq!(slow.len(), 8);
    assert!(slow.iter().all(|&weight| weight >= 4_000_000), "{slow:?}");
    // Each item goes to the shard with the least weight, so the weights of two shards differ by at most the heaviest item.
    let assigned: Vec<(u64, u64)> = (records(&second, "assignment").into_iter().map(Json::parse))
        .map(|record| (number(record.get("shard")), number(record.get("weight"))))
        .collect();
    let loads: Vec<u64> = (1..=shards)
        .map(|k| {
            assigned
                .iter()
                .filter(|(shard, _)| *shard == k)
                .map(|(_, weight)| weight)
                .sum()
        })
        .collect();
    let heaviest = assigned.iter().map(|&(_, weight)| weight).max().unwrap();
    let (lightest, most) = (loads.iter().min().unwrap(), loads.iter().max().unwrap());
    assert!(
        most - lightest <= heaviest,
        "{loads:?} with the heaviest item of {heaviest} µs"
    );
    let fresh = format!("store={}", outside.join("fresh").display());
    let weighed = |store: &str, given: &[&str]| {
        let mut args = vec!["--set", store, "ci", "--plan", "--shards", "4", "--format", "json"];
        for record in given {
            args.extend(["--weights", record]);
        }
        let output = scratch.command(&args).output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        (String::from_utf8(output.stdout).unwrap(), stderr)
    };
    let given: Vec<&str> = files.iter().map(String::as_str).collect();
    let (third, _) = weighed(&fresh, &given);
    for kind in ["ci-plan", "assignment"] {
        assert_eq!(
            records(&third, kind),
            records(&second, kind),
            "a new store with the records plans as the store of the shards"
        );
    }
    // A record counts as the newest build: its weight wins over the build in the store.
    let text = fs::read_to_string(&files[0]).unwrap();
    let line = Json::parse(records(&text, "item-end")[0]);
    let (item, weight) = (line.get("item").text().to_owned(), number(line.get("weight")));
    let edited = outside.join("edited.jsonl");
    fs::write(
        &edited,
        text.replacen(&format!("\"weight\":{weight},"), "\"weight\":18446744073709551615,", 1),
    )
    .unwrap();
    let own = format!("store={}", scratch.0.join("store").display());
    let (fourth, _) = weighed(&own, &[edited.to_str().unwrap()]);
    let taken = weights(&fourth, "assignment")
        .into_iter()
        .find(|(planned, _)| *planned == item);
    assert_eq!(taken, Some((item, u64::MAX)));
    let broken = outside.join("broken.jsonl");
    fs::write(&broken, "{\"type\":\"shard\"}\n").unwrap();
    let missing = outside.join("no-such-record.jsonl");
    let (fifth, _) = weighed(&fresh, &[broken.to_str().unwrap(), missing.to_str().unwrap()]);
    let warned = (records(&fifth, "diagnostic").into_iter().map(Json::parse))
        .filter(|diagnostic| diagnostic.get("code").text() == "SR5043")
        .count();
    assert_eq!(warned, 2, "{fifth}");
    assert_eq!(number(Json::parse(records(&fifth, "ci-plan")[0]).get("shards")), 4);
    let shard = scratch.sr(&["ci", "--partition", "1/4", "--plan-file", file, "--weights", &files[0]]);
    assert_eq!(shard.status.code(), Some(2), "`--weights` needs `--plan`");
}

/// The crate of each action that the `actions` record of the JSON Lines `stdout` announces, and the reasons of the `end`
/// events of each one, by its index. Each complete line of `stdout` is one JSON object: a cut last line stays out.
pub(super) fn ends(stdout: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let lines: Vec<&str> = stdout
        .split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .collect();
    let actions = Json::parse(records(&lines.concat(), "actions")[0]);
    let crates: Vec<String> = actions.get("crates").texts().into_iter().map(str::to_owned).collect();
    let mut ends = vec![Vec::new(); crates.len()];
    for event in records(&lines.concat(), "event").into_iter().map(Json::parse) {
        assert_eq!(
            event.get("operation"),
            actions.get("operation"),
            "one operation names each event"
        );
        if event.get("event").text() == "end"
            && let Json::Number(action) = event.get("action")
        {
            ends[usize::try_from(*action).unwrap()].push(event.get("reason").text().to_owned());
        }
    }
    (crates, ends)
}

/// Contract: a JSON event stream first announces each action of its build, and a
/// completed stream gives each announced action exactly one `end`: `failed` for a failed compile, `skipped` for each
/// action that needs it, also with `--fail-fast`, and `reused` for each action that took its result before its build
/// started, as each compile of a warm `sr test` does. Each event names the one operation of the announcement. Catches
/// a stream that no consumer can check for completeness, an action with no end or two, a skipped action with no end,
/// and a warm build that announces an action and gives it no end. Oracle: the fixture, by hand: `util` does not
/// compile, `app` needs it, and `tool` needs nothing. Then each run unit of the warm `sr test`, as its `test` record
/// names it, runs again, and each other action takes its result.
#[test]
fn a_completed_event_stream_ends_each_announced_action_once() {
    let scratch = Scratch::new("events-ended");
    let root = manifest(&["util", "app", "tool"], "");
    scratch.write("subrosa.toml", &root);
    scratch.write("tool/subrosa.toml", "[package]\nname = \"tool\"\n");
    scratch.write("tool/src/main.rs", "fn main() {}\n");
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str {\n    1\n}\n");
    for args in [
        &["build", "--format", "json"][..],
        &["build", "--fail-fast", "--format", "json"],
    ] {
        let output = scratch.sr(args);
        assert_eq!(output.status.code(), Some(1));
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(records(&stdout, "build").len(), 1, "the stream completed");
        let (crates, ends) = ends(&stdout);
        let mut ended: Vec<String> = (crates.iter().zip(&ends))
            .map(|(krate, ends)| format!("{krate} {}", ends.join(" ")))
            .collect();
        ended.sort();
        assert_eq!(ended[0], "app skipped");
        assert_eq!(ended[2], "util failed");
        assert!(
            matches!(ended[1].as_str(), "tool ran" | "tool reused" | "tool skipped"),
            "{ended:?}"
        );
        assert_eq!(ended.len(), 3);
    }
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hi\"\n}\n");
    assert_eq!(scratch.sr(&["test"]).status.code(), Some(0));
    let output = scratch.sr(&["test", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let (crates, ends) = ends(&stdout);
    let runs = records(&stdout, "test").len();
    assert!(runs > 0 && runs < crates.len(), "{stdout}");
    let mut reasons: Vec<String> = ends.iter().map(|ends| ends.join(" ")).collect();
    reasons.sort();
    let mut wanted = vec!["ran".to_owned(); runs];
    wanted.extend(vec!["reused".to_owned(); crates.len() - runs]);
    assert_eq!(reasons, wanted, "{stdout}");
}

/// A killed JSON build stream retains its valid prefix. The unfinished script and `app` have no end record.
/// Queries report SR5007 until another build writes a log. A warm no-op leaves the event directory untouched.
/// Recovery removes temporary files from interrupted mark publication and interrupted log publication.
/// It preserves a temporary file that a live operation still owns.
#[test]
fn a_killed_event_stream_names_its_incomplete_actions() {
    use std::{
        io::{BufRead, BufReader, Read},
        process::Stdio,
    };
    let scratch = Scratch::new("events-killed");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let script = "fn main() {\n    std::thread::sleep(std::time::Duration::from_secs(5));\n}\n";
    scratch.write("app/build.rs", script);
    let mut command = scratch.command(&["build", "--format", "json"]);
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let (mut stdout, mut line, mut starts) = (String::new(), String::new(), 0);
    while reader.read_line(&mut line).unwrap() > 0 {
        stdout.push_str(&line);
        if line.contains("\"event\":\"start\"") && line.contains("\"crate\":\"build-script-build\"") {
            starts += 1;
        }
        line.clear();
        // The first start of the build script is its compile, and the second its run.
        if starts == 2 {
            break;
        }
    }
    child.kill().unwrap();
    reader.read_to_string(&mut stdout).unwrap();
    child.wait().unwrap();
    let logs = entries(&scratch.0.join("store/state"))[0].join("events");
    let names = |logs: &Path| -> Vec<String> {
        (entries(logs).iter())
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    };
    let mark = (names(&logs).into_iter())
        .find_map(|name| name.strip_suffix(".lock").map(str::to_owned))
        .unwrap();
    // A process that the build starts at the kill can hold the lock of the build until its exec.
    let lock = fs::File::open(logs.join(format!("{mark}.lock"))).unwrap();
    lock.lock().unwrap();
    drop(lock);
    fs::write(logs.join(format!("{mark}.tmp")), "a part of a log").unwrap();
    fs::write(logs.join("interrupted-before-publication.tmp"), []).unwrap();
    let staging = logs.join("live-publication.tmp");
    let live_dir = scratch.0.join("store/tmp/live-publication");
    fs::create_dir(&live_dir).unwrap();
    let live = fs::File::create_new(live_dir.join("operation.lock")).unwrap();
    live.try_lock().unwrap();
    fs::write(&staging, []).unwrap();
    assert_eq!(
        records(&stdout, "build"),
        Vec::<&str>::new(),
        "a killed stream holds no build record"
    );
    let (crates, ends) = ends(&stdout);
    let mut incomplete: Vec<&str> = (crates.iter().zip(&ends))
        .filter(|(_, ends)| ends.is_empty())
        .map(|(krate, _)| krate.as_str())
        .collect();
    incomplete.sort_unstable();
    assert_eq!(incomplete, ["app", "build-script-build"]);
    let left = "error[SR5007]: the newest build of this workspace left no event log";
    for args in [&["query", "timings"][..], &["why", "rebuild", "app"]] {
        let output = scratch.sr(args);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(left), "{stderr}");
    }
    scratch.write("app/build.rs", "fn main() {}\n");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    assert_eq!(names(&logs), ["1", "2", "live-publication.tmp"]);
    assert_eq!(scratch.sr(&["query", "timings"]).status.code(), Some(0));
    drop(live);
    scratch.write("app/build.rs", "fn main() { println!(\"cargo::rustc-cfg=after\"); }\n");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    assert_eq!(names(&logs), ["1", "2", "3"]);
    age(logs.parent().unwrap());
    let kept = |logs: &Path| (entries(logs), fs::metadata(logs).unwrap().modified().unwrap());
    let before = kept(&logs);
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    assert_eq!(kept(&logs), before);
}

/// Contract: a kill of a build at any moment leaves a store that verifies, and the next build gives what a clean build
/// gives. Six kills of a cold build, each in a workspace and a store of its own, come at the first `start` event, the
/// first `end` event, and the `build` record of its JSON stream, and at the first, second, and third change in the
/// listing of its store. The moment of a kill can differ on each run, also after the build ended, so each failure
/// names the moment. Catches a publication that a kill can cut, such as a copy in place of one rename, a record that
/// names an output before its seal, and a store or a workspace that the next command cannot read. Oracle: a clean
/// build of the same workspace in another store. Once `sr store gc` removes each output that no workspace holds, both
/// stores hold the same result records and the same trees, and the program prints `hi`. A linked binary with unpacked
/// debug information names its objects by their path in its store, so only its program output counts. Each build is
/// repeatable ([`Scratch::repeatable`]).
#[test]
fn a_build_killed_at_each_moment_recovers() {
    use std::io::{BufRead, BufReader};
    // The relative path of each entry below `dir`, sorted. An entry that goes during the walk is not in it.
    fn listing(dir: &Path) -> Vec<String> {
        let (mut names, mut dirs) = (Vec::new(), vec![dir.to_path_buf()]);
        while let Some(at) = dirs.pop() {
            for entry in fs::read_dir(&at).into_iter().flatten().flatten() {
                let path = entry.path();
                names.push(path.strip_prefix(dir).unwrap().to_string_lossy().into_owned());
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    dirs.push(path);
                }
            }
        }
        names.sort();
        names
    }
    // A moment of the build: a JSON record that holds the text, or the nth change in the listing of its store.
    #[derive(Clone, Copy)]
    enum Moment {
        Record(&'static str),
        Change(usize),
    }
    let moments = [
        Moment::Record("\"event\":\"start\""),
        Moment::Record("\"event\":\"end\""),
        Moment::Record("{\"type\":\"build\","),
        Moment::Change(1),
        Moment::Change(2),
        Moment::Change(3),
    ];
    for (case, moment) in moments.into_iter().enumerate() {
        let scratch = Scratch::new(&format!("killed-{case}"));
        scratch.repeatable();
        scratch.write("app/build.rs", "fn main() {}\n");
        let mut command = scratch.command(&["build", "--format", "json"]);
        let mut child = reaped::Reaped(Some(
            command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap(),
        ));
        let running = child.0.as_mut().unwrap();
        // A thread drains the stream, so the build never waits for its pipe.
        let (lines, stream) = std::sync::mpsc::channel();
        let stdout = BufReader::new(running.stdout.take().unwrap());
        std::thread::spawn(move || {
            stdout
                .lines()
                .map_while(Result::ok)
                .try_for_each(|line| lines.send(line))
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        let store = scratch.0.join("store");
        let (mut before, mut changes) = (listing(&store), 0);
        let hit = loop {
            assert!(
                std::time::Instant::now() < deadline,
                "case {case}: no kill moment in 300 s"
            );
            let now = match moment {
                Moment::Record(record) => match stream.recv_timeout(std::time::Duration::from_millis(10)) {
                    Ok(line) if line.contains(record) => break format!("the record `{line}`"),
                    _ => None,
                },
                Moment::Change(nth) => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    let now = listing(&store);
                    if now != before {
                        changes += 1;
                        if changes == nth {
                            let new: Vec<_> = (now.iter()).filter(|name| !before.contains(name)).take(3).collect();
                            let gone: Vec<_> = (before.iter()).filter(|name| !now.contains(name)).take(3).collect();
                            break format!("change {nth} of the store, which added {new:?} and removed {gone:?}");
                        }
                    }
                    Some(now)
                }
            };
            if running.try_wait().unwrap().is_some() {
                break "the end of the build".to_owned();
            }
            before = now.unwrap_or(before);
        };
        drop(running.kill());
        let ended = child.0.take().unwrap().wait().unwrap().success();
        let hit = match ended {
            true => format!("case {case}: the build ended before the kill, which came at {hit}"),
            false => format!("case {case}: the kill came at {hit}"),
        };
        eprintln!("{hit}");
        let (clean, size) = (format!("store={}", scratch.0.join("clean").display()), "store-size=0");
        for args in [
            &["store", "verify"][..],
            &["build"],
            &["run", "-p", "app"],
            &["store", "gc", "--set", size],
            &["--set", &clean, "build"],
            &["--set", &clean, "run", "-p", "app"],
            &["--set", &clean, "store", "gc", "--set", size],
        ] {
            let output = bounded(&mut scratch.command(args));
            let text = String::from_utf8_lossy(&output.stdout);
            assert_eq!(output.status.code(), Some(0), "{hit}: `sr {}`: {text}", args.join(" "));
            if args.contains(&"run") {
                assert_eq!(text, "hi\n", "{hit}: `sr {}`", args.join(" "));
            }
        }
        assert_eq!(
            stored_outputs(&store),
            stored_outputs(&scratch.0.join("clean")),
            "{hit}"
        );
    }
}

/// Contract: `CARGO_PRIMARY_PACKAGE` is `1` in the compile of each root package of the
/// request, and unset in each other, as Cargo sets it. The request selects it, so the invocation does not key it. A
/// result keys it only when the compile reads it, as its dep-info shows. So `sr build` of each member, then
/// `sr run -p app`, compiles nothing: `util` is a root of the build and only a dependency of the run. A crate that reads
/// the variable compiles once for each value, sees each value, and then reuses each result. Catches an invocation that
/// keys the variable, so that a library compiles again for each selection, and a result of one value that a compile of
/// the other value takes. Oracle: for a crate that does not read the variable, Cargo, where `cargo build`, then
/// `cargo run -p app`, gives `Fresh` for each crate. For a crate that reads it, the rule of keys: an observed set holds
/// each variable that the compile read, with its value. There Cargo keeps the value of the first compile, because its
/// check of dep-info skips each variable that it sets.
#[test]
fn a_compile_keys_its_primary_package_only_when_it_reads_it() {
    let scratch = Scratch::new("primary");
    let app = scratch
        .0
        .join(format!("target/debug/app{}", std::env::consts::EXE_SUFFIX));
    let reads = "pub fn greet() -> &'static str {\n    match option_env!(\"CARGO_PRIMARY_PACKAGE\") {\n        \
                 Some(_) => \"primary\",\n        None => \"hi\",\n    }\n}\n";
    let steps = [
        (None, &["build"][..], "2 compiled, 0 reused", "hi\n"),
        (None, &["run", "-p", "app"], "0 compiled, 2 reused", "hi\n"),
        (Some(reads), &["build"], "2 compiled, 0 reused", "primary\n"),
        (None, &["run", "-p", "app"], "2 compiled, 0 reused", "hi\n"),
        (None, &["build"], "0 compiled, 2 reused", "primary\n"),
        (None, &["run", "-p", "app"], "0 compiled, 2 reused", "hi\n"),
    ];
    for (step, (source, args, counts, printed)) in steps.into_iter().enumerate() {
        if let Some(source) = source {
            scratch.write("util/src/lib.rs", source);
        }
        let output = scratch.sr(args);
        assert_eq!(output.status.code(), Some(0), "step {step}");
        assert_eq!(summary(&output), format!("profile=dev · {counts}\n"), "step {step}");
        let stdout = match args[0] {
            "run" => output.stdout,
            _ => Command::new(&app).output().unwrap().stdout,
        };
        assert_eq!(String::from_utf8_lossy(&stdout), printed, "step {step}");
    }
}

/// A package description affects a library only when rustc reads it.
/// This catches a needless compile after a manifest edit and a stale value in the linked program.
#[test]
fn a_library_tracks_the_package_description_it_reads() {
    let scratch = Scratch::new("description");
    let reads = "pub fn greet() -> &'static str { env!(\"CARGO_PKG_DESCRIPTION\") }\n";
    for (description, source, counts, printed) in [
        ("first", None, "2 compiled, 0 reused", "hi\n"),
        ("second", None, "0 compiled, 2 reused", "hi\n"),
        ("second", Some(reads), "2 compiled, 0 reused", "second\n"),
        ("third", None, "2 compiled, 0 reused", "third\n"),
        ("second", None, "0 compiled, 2 reused", "second\n"),
    ] {
        if let Some(source) = source {
            scratch.write("util/src/lib.rs", source);
        }
        scratch.write(
            "util/subrosa.toml",
            &format!("[package]\nname = \"util\"\ndescription = \"{description}\"\n"),
        );
        let output = scratch.sr(&["run", "-p", "app"]);
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(summary(&output), format!("profile=dev · {counts}\n"));
        assert_eq!(String::from_utf8_lossy(&output.stdout), printed);
    }
}

/// Contract: a proc macro that reads `CARGO_PRIMARY_PACKAGE` through `std::env::var` keys its value, though no
/// dep-info names the variable: the trace of the compile shows the read. So `sr build` and `sr run -p app` each print
/// the value of their request, `1` where `util` is a root package and `none` where it is a dependency, and then each
/// reuses its result. rustdoc gets no such variable, so the page of `greet` says `none` after `sr doc`, where `util` is
/// a root package. Catches a traced read that keys no value, so that `sr run -p app` takes the result of `sr build`,
/// and a doc step that gets the variable of the compile of its unit. Oracle: Cargo sets the variable to `1` in the
/// compile of each root package, and in no other compile and no rustdoc. The proc macro gives the value that it gets.
#[test]
fn a_proc_macro_sees_the_primary_package_of_its_request_and_rustdoc_sees_none() {
    let scratch = Scratch::new("primary-macro");
    let root = format!(
        "[workspace]\nmembers = [\"mac\", \"util\", \"app\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "mac/subrosa.toml",
        "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
    );
    let primary = "#[proc_macro]\npub fn primary(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
                   let value = std::env::var(\"CARGO_PRIMARY_PACKAGE\").unwrap_or_else(|_| \"none\".to_owned());\n    \
                   proc_macro::TokenTree::Literal(proc_macro::Literal::string(&value)).into()\n}\n";
    scratch.write("mac/src/lib.rs", primary);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[deps]\nmac = true\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "#[doc = mac::primary!()]\npub fn greet() -> &'static str {\n    mac::primary!()\n}\n",
    );
    let app = scratch
        .0
        .join(format!("target/debug/app{}", std::env::consts::EXE_SUFFIX));
    let steps = [
        (&["build"][..], "3 compiled, 0 reused", "1\n"),
        (&["run", "-p", "app"], "2 compiled, 1 reused", "none\n"),
        (&["build"], "0 compiled, 3 reused", "1\n"),
        (&["run", "-p", "app"], "0 compiled, 3 reused", "none\n"),
    ];
    for (step, (args, counts, printed)) in steps.into_iter().enumerate() {
        let output = scratch.sr(args);
        assert_eq!(output.status.code(), Some(0), "step {step}");
        assert_eq!(summary(&output), format!("profile=dev · {counts}\n"), "step {step}");
        let stdout = match args[0] {
            "run" => output.stdout,
            _ => Command::new(&app).output().unwrap().stdout,
        };
        assert_eq!(String::from_utf8_lossy(&stdout), printed, "step {step}");
    }
    assert_eq!(scratch.sr(&["doc"]).status.code(), Some(0));
    let page = fs::read_to_string(scratch.0.join("target/doc/util/fn.greet.html")).unwrap();
    assert!(page.contains("<p>none</p>"), "{page}");
}

/// Contract: `sr ci verify` gives one row for each assignment of a plan, and verifies an assignment only with the one
/// record of its shard that binds the plan, its source, and its toolchain, ends, ends each announced action once, and
/// covers the assignment with work that ran or reused its result. Each other case is a row that does not verify, and
/// SR5041: no record of a shard (`missing`), two records of one shard (`failed`), a cancelled item, a record cut before
/// its end or in its last line, or a build with an announced action that has no end (`cancelled`), a record of another
/// source (`missing`), and a record of a plan of another policy (`missing`). A shard above the plan has no item, and
/// its record covers nothing and fails nothing. A failed test fails its row. The retry of its shard compiles nothing,
/// and its record covers the plan, but the failed record beside it stays visible. With `--base`, a failed row keeps the
/// outcome of the base run, a note names a failure that the base gives too, and the check still fails. A required
/// check that the plan states `missing` fails each set of records, and a plan file whose edit states it `planned` is
/// not intact (SR5035). Plain output gives the count line, and the step summary the count line and one row for each
/// assignment, first each one that did not verify. With `--record`, a shard keeps human output and the step summary,
/// and writes its shard record to a file, or SR5042 and runs nothing. Catches a coverage that an exit code or a count
/// proves, a cut record that counts, a duplicate shard that counts twice, a record of another plan or source that
/// covers this one, a warm shard that does not cover, a retry that compiles again, a base failure that passes a check
/// or that a passed base claims, a missing check that verifies, and a record file that differs from the JSON output
/// of a shard. Oracle: the plan of two shards of the fixture, the edits of the test to its records, and the test
/// `flag`, which fails while the file `flag` is beside the worktree. Its failed record and its passed retry stand for
/// the runs of a base.
#[test]
fn sr_ci_verify_covers_a_plan_only_with_one_complete_record_of_each_shard() {
    let scratch = required("ci-verify", r#"["check", "test"]"#);
    let util = "[package]\nname = \"util\"\n\n[crates.flag]\nkind = \"test\"\npath = \"tests/flag.rs\"\n";
    scratch.write("util/subrosa.toml", util);
    let flag = "#[test]\nfn no_flag() {\n    let flag = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../flag\");\n    \
                assert!(!flag.exists());\n}\n";
    scratch.write("util/tests/flag.rs", flag);
    scratch.write(".gitignore", "/store/\n/target/\n");
    scratch.repeatable();
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let outside = scratch.0.parent().unwrap().to_path_buf();
    let path = |name: &str| outside.join(name).to_str().unwrap().to_owned();
    // Writes the plan of two shards to the file `file`, and gives its records.
    let plan = |file: &str| {
        let (_, planned) = scratch.sr_in("plans", &["ci", "--plan", "--shards", "2", "--format", "json"]);
        fs::write(path(file), &planned).unwrap();
        planned
    };
    // Runs shard `k` of the plan in `file` in the store `store`, and gives its exit code and its records.
    let shard = |k: &str, store: &str, file: &str| {
        let partition = ["ci", "--partition", k, "--plan-file", &path(file), "--format", "json"];
        scratch.sr_in(store, &partition)
    };
    // Writes each record of `given` to a file, and runs `sr ci verify` of the plan in `file` with `extra`.
    let verify = |file: &str, given: &[&str], extra: &[&str]| {
        let mut args = vec!["ci".to_owned(), "verify".to_owned(), path(file)];
        for (at, record) in given.iter().enumerate() {
            fs::write(path(&format!("record-{at}")), record).unwrap();
            args.push(path(&format!("record-{at}")));
        }
        args.extend(extra.iter().map(|&arg| arg.to_owned()));
        scratch.command(&args.iter().map(String::as_str).collect::<Vec<_>>())
    };
    // The exit code of `sr ci verify --format json`, the status of each row, and the missing checks.
    let json = |file: &str, given: &[&str]| -> (Option<i32>, Vec<String>, Vec<String>) {
        let output = verify(file, given, &["--format", "json"]).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let coverage = Json::parse(records(&stdout, "coverage")[0]);
        let rows = coverage
            .get("rows")
            .items()
            .iter()
            .map(|row| row.get("status").text().to_owned())
            .collect();
        let missing = coverage.get("missing").texts().into_iter().map(str::to_owned).collect();
        (output.status.code(), rows, missing)
    };
    let planned = plan("plan");
    let items = assignments(&planned);
    // The status of each row when the items of shard `k` have the status `status`, and the others verify.
    let each = |k: u64, status: &str| -> Vec<String> {
        let row = |shard: u64| if shard == k { status } else { "verified" };
        items.iter().map(|(_, shard, _)| row(*shard).to_owned()).collect()
    };
    let verified = |rows: Vec<String>| (Some(0), rows, Vec::<String>::new());
    let failed = |rows: Vec<String>| (Some(1), rows, Vec::<String>::new());
    let (one, two) = (shard("1/2", "one", "plan"), shard("2/2", "two", "plan"));
    assert_eq!((one.0, two.0), (Some(0), Some(0)), "{}{}", one.1, two.1);
    let (one, two) = (one.1, two.1);
    assert_eq!(json("plan", &[&one, &two]), verified(each(0, "")));
    // A CI with a fixed count of jobs larger than the plan runs each shard of the plan, and each shard above it holds no
    // item and passes. A count below the plan is SR0004.
    let ids = |stdout: &str| -> Vec<String> { item_ends(stdout).into_iter().map(|(item, _)| item).collect() };
    let (code, again) = shard("2/4", "two", "plan");
    assert_eq!((code, ids(&again)), (Some(0), ids(&two)), "{again}");
    let (code, empty) = shard("4/4", "empty", "plan");
    assert_eq!(code, Some(0), "{empty}");
    let ended = Json::parse(records(&empty, "shard-end")[0]);
    assert_eq!((ended.get("items"), item_ends(&empty)), (&Json::Number(0), Vec::new()));
    assert_eq!(json("plan", &[&one, &two, &empty]), verified(each(0, "")));
    assert_eq!(shard("1/1", "empty", "plan").0, Some(2));
    let summary = outside.join("shard-summary.md");
    let recorded = |file: &str| {
        let store = format!("store={}", outside.join("recorded").display());
        let args = [
            "ci",
            "--partition",
            "1/2",
            "--plan-file",
            &path("plan"),
            "--record",
            file,
        ];
        let mut command = scratch.command(&[&["--set", &store][..], &args[..]].concat());
        command
            .env("GITHUB_ACTIONS", "true")
            .env("GITHUB_STEP_SUMMARY", &summary);
        let output = command.output().unwrap();
        (output.status.code(), String::from_utf8(output.stderr).unwrap())
    };
    let (code, stderr) = recorded(&path("record"));
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stderr.contains("shard 1/2 · "), "{stderr}");
    // The step summary holds the row of each check that has an item on shard 1.
    let summarized = fs::read_to_string(&summary).unwrap();
    for (_, _, work) in items.iter().filter(|(_, shard, _)| *shard == 1) {
        let check = work.split(' ').next().unwrap();
        assert!(summarized.contains(&format!("| {check} | passed |")), "{summarized}");
    }
    let record = fs::read_to_string(path("record")).unwrap();
    for kind in ["shard", "shard-end"] {
        assert_eq!(records(&record, kind), records(&one, kind), "{record}");
    }
    // Each `item-end` record of `stdout` with its item, its status, and its result keys.
    let ended = |stdout: &str| -> Vec<(String, String, Vec<String>)> {
        (records(stdout, "item-end").into_iter().map(Json::parse))
            .map(|record| {
                let results = record.get("results").texts().into_iter().map(str::to_owned).collect();
                (
                    record.get("item").text().to_owned(),
                    record.get("status").text().to_owned(),
                    results,
                )
            })
            .collect()
    };
    assert_eq!(ended(&record), ended(&one), "{record}");
    assert_eq!(json("plan", &[&record, &two]), verified(each(0, "")));
    let (code, stderr) = recorded(&path("no-such-dir/record"));
    assert_eq!(code, Some(1));
    assert!(
        stderr.contains("error[SR5042]: cannot write the shard record"),
        "{stderr}"
    );
    assert!(
        !stderr.lines().any(|line| line.starts_with("shard ")),
        "a shard that cannot start its record runs nothing: {stderr}"
    );
    assert_eq!(json("plan", &[&one]), failed(each(2, "missing")));
    assert_eq!(json("plan", &[&one, &one, &two]), failed(each(1, "failed")));
    // The first `item-end` record of shard 2 says that its work did not end.
    let line = records(&two, "item-end")[0];
    let first = Json::parse(line).get("item").text().to_owned();
    let edited = (line.replace("\"status\":\"ran\"", "\"status\":\"cancelled\""))
        .replace("\"status\":\"reused\"", "\"status\":\"cancelled\"");
    let cancelled = two.replacen(line, &edited, 1);
    let rows = (items.iter()).map(|(item, _, _)| (if *item == first { "cancelled" } else { "verified" }).to_owned());
    assert_eq!(json("plan", &[&one, &cancelled]), failed(rows.collect()));
    // The lines of shard 2 with the first line that `cut` names left out.
    let without = |cut: &str| {
        let at = two.lines().position(|line| line.contains(cut)).unwrap();
        let kept = two.lines().enumerate().filter(|&(index, _)| index != at);
        kept.map(|(_, line)| format!("{line}\n")).collect::<String>()
    };
    let cut = without("{\"type\":\"shard-end\"");
    assert_eq!(json("plan", &[&one, &cut]), failed(each(2, "cancelled")));
    let unended = two.strip_suffix('\n').unwrap();
    assert_eq!(json("plan", &[&one, unended]), failed(each(2, "cancelled")));
    assert_eq!(
        json("plan", &[&one, &without("\"event\":\"end\"")]),
        failed(each(2, "cancelled"))
    );
    let stale = one.replacen("\"head\":\"", "\"head\":\"0", 1);
    assert_eq!(json("plan", &[&stale, &two]), failed(each(1, "missing")));

    let summary = outside.join("summary.md");
    let mut github = verify("plan", &[&one], &[]);
    github
        .env("GITHUB_ACTIONS", "true")
        .env("GITHUB_STEP_SUMMARY", &summary);
    let output = github.output().unwrap();
    let (stdout, stderr) = (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    );
    let ones = items.iter().filter(|(_, shard, _)| *shard == 1).count();
    let count = format!("{ones} of {} assignments verified", items.len());
    assert_eq!((output.status.code(), stdout), (Some(1), format!("{count}\n")));
    let message = format!(
        "error[SR5041]: {} of {} assignments did not verify",
        items.len() - ones,
        items.len()
    );
    assert!(stderr.contains(&message), "{stderr}");
    assert!(
        stderr.contains("of shard 2 is missing: no record of shard 2"),
        "{stderr}"
    );
    let summary = fs::read_to_string(&summary).unwrap();
    assert!(
        summary.contains(&format!("\n{count}\n\n| Shard | Assignment | Status | Result |\n")),
        "{summary}"
    );
    let cells = |line: &str| -> Vec<String> {
        line.trim_matches('|')
            .split(" | ")
            .map(|cell| cell.trim().to_owned())
            .collect()
    };
    let rows: Vec<Vec<String>> = (summary.lines())
        .skip_while(|line| !line.starts_with("| Shard |"))
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .map(cells)
        .collect();
    let mut wanted: Vec<(String, &str)> = (items.iter())
        .map(|(_, shard, _)| (shard.to_string(), if *shard == 2 { "missing" } else { "verified" }))
        .collect();
    wanted.sort_by_key(|(_, status)| *status != "missing");
    let shown: Vec<(String, &str)> = rows.iter().map(|row| (row[0].clone(), row[2].as_str())).collect();
    assert_eq!(shown, wanted, "{summary}");
    // The row of the test `flag` names the last result key of its `item-end` record, or nothing with no record of its
    // shard.
    let (flag, k, _) = items.iter().find(|(_, _, work)| work == "test flag test test").unwrap();
    let result = match *k {
        1 => {
            let mut covered = records(&one, "item-end").into_iter().map(Json::parse);
            let covered = covered.find(|record| *flag == record.get("item").text()).unwrap();
            covered.get("results").texts().last().unwrap().replace(':', r"\:")
        }
        _ => String::new(),
    };
    let row = rows.iter().find(|row| row[1] == r"test util\/flag test test").unwrap();
    assert_eq!(
        (row[0].as_str(), row[3].as_str()),
        (k.to_string().as_str(), result.as_str()),
        "{summary}"
    );

    let partition = format!("{k}/2");
    let others = |mine: &str| {
        if *k == 1 {
            [mine.to_owned(), two.clone()]
        } else {
            [one.clone(), mine.to_owned()]
        }
    };
    fs::write(outside.join("flag"), "").unwrap();
    let (code, broken) = shard(&partition, "retry", "plan");
    assert_eq!(code, Some(1), "{broken}");
    assert!(checks(&broken).iter().any(|&compiled| compiled > 0), "{broken}");
    let [a, b] = others(&broken);
    let (code, rows, _) = json("plan", &[&a, &b]);
    let unverified: Vec<String> = (items.iter().zip(&rows))
        .filter(|(_, status)| *status != "verified")
        .map(|((_, _, work), status)| format!("{work} {status}"))
        .collect();
    assert_eq!(
        (code, unverified),
        (Some(1), vec!["test flag test test failed".to_owned()])
    );
    fs::remove_file(outside.join("flag")).unwrap();
    let (code, again) = shard(&partition, "retry", "plan");
    assert_eq!(code, Some(0), "{again}");
    let compiled = checks(&again);
    assert!(
        !compiled.is_empty() && compiled.iter().all(|&compiled| compiled == 0),
        "{again}"
    );
    let [a, b] = others(&again);
    assert_eq!(json("plan", &[&a, &b]), verified(each(0, "")));
    assert_eq!(json("plan", &[&a, &b, &broken]), failed(each(*k, "failed")));
    let [a, b] = others(&broken);
    // The exit code, the status of the row of the test `flag` and its status at the base, whether both name the same
    // result keys, and the notes of `sr ci verify --base`.
    let based = |base: &str| {
        fs::write(path("base"), base).unwrap();
        let args = ["--base", &path("base"), "--format", "json"];
        let output = verify("plan", &[&a, &b], &args).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let coverage = Json::parse(records(&stdout, "coverage")[0]);
        let rows = coverage.get("rows").items();
        let row = rows.iter().find(|row| row.get("item").text() == flag).unwrap();
        let (status, at_base) = (row.get("status").text(), row.get("base").get("status").text());
        let same = row.get("base").get("results") == row.get("results");
        let diagnostic = Json::parse(records(&stdout, "diagnostic")[0]);
        let notes: Vec<String> = diagnostic.get("notes").texts().into_iter().map(str::to_owned).collect();
        (output.status.code(), format!("{status} {at_base} {same}"), notes)
    };
    let suspected = "and it failed at the base too, with the same result keys";
    let (code, row, notes) = based(&broken);
    assert_eq!((code, row.as_str()), (Some(1), "failed failed true"));
    assert!(notes.iter().any(|note| note.ends_with(suspected)), "{notes:?}");
    let (code, row, notes) = based(&again);
    assert_eq!((code, row.as_str()), (Some(1), "failed ran true"));
    assert!(notes.iter().all(|note| !note.contains("at the base")), "{notes:?}");

    // A plan of another policy is another plan.
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace(r#""test"]"#, r#""test", "fuzz"]"#));
    let wider = plan("wider");
    assert_eq!(obligations(&wider).last().unwrap(), "fuzz missing");
    let (wide_one, wide_two) = (shard("1/2", "one", "wider"), shard("2/2", "two", "wider"));
    assert_eq!((wide_one.0, wide_two.0), (Some(0), Some(0)));
    assert_eq!(json("plan", &[&wide_one.1, &two]), failed(each(1, "missing")));
    let all: Vec<String> = assignments(&wider).iter().map(|_| "verified".to_owned()).collect();
    assert_eq!(
        json("wider", &[&wide_one.1, &wide_two.1]),
        (Some(1), all, vec!["fuzz".to_owned()])
    );
    // The digest covers the status of each check, so a plan file that states the missing check `planned` is not intact.
    let forged = wider.replace("\"status\":\"missing\"", "\"status\":\"planned\"");
    fs::write(path("forged"), forged).unwrap();
    let output = verify("forged", &[&wide_one.1, &wide_two.1], &[]).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("error[SR5035]: the plan file"), "{stderr}");
}

/// Contract: each count of the human lines of `sr ci` takes the singular noun for one. The plan of a small project holds
/// one shard, so a user meets these lines. Catches "1 items", "1 shards", and "1 assignments". Oracle: the fixture,
/// whose policy `fmt` gives one item, the default of one shard, and the plain text of each line, written by hand.
#[test]
fn sr_ci_counts_one_item_one_shard_and_one_assignment_in_the_singular() {
    let scratch = required("ci-one", r#"["fmt"]"#);
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    scratch.write(".gitignore", "/store/\n/target/\n");
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let human = |args: &[&str]| {
        let output = scratch.sr(args);
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        (output.status.code(), text(output.stdout), text(output.stderr))
    };
    let (code, stdout, stderr) = human(&["ci", "--plan"]);
    assert_eq!((code, stderr.as_str()), (Some(0), "Planned ci · 1 item on 1 shard\n"));
    assert!(stdout.starts_with("Shard 1 of 1: 1 item · weight "), "{stdout}");
    let plan = scratch.0.parent().unwrap().join("one.jsonl");
    fs::write(&plan, scratch.sr(&["ci", "--plan", "--format", "json"]).stdout).unwrap();
    let plan = plan.to_str().unwrap();
    let (code, _, stderr) = human(&["ci", "--partition", "2/2", "--plan-file", plan]);
    let above = "shard 2 · no work\n";
    assert_eq!((code, stderr.as_str()), (Some(0), above));
    let (code, stdout, stderr) = human(&["ci", "verify", plan]);
    assert_eq!((code, stdout.as_str()), (Some(1), "0 of 1 assignment verified\n"));
    assert!(
        stderr.starts_with("error[SR5041]: 1 of 1 assignment did not verify\n"),
        "{stderr}"
    );
}

/// The workspace of [`Scratch::new`] with the root `[policy] required = <required>`.
pub(super) fn required(name: &str, required: &str) -> Scratch {
    let scratch = Scratch::new(name);
    let root = manifest(&["util", "app"], &format!("\n[policy]\nrequired = {required}\n"));
    scratch.write("subrosa.toml", &root);
    scratch
}

/// Each `obligation` record of the JSON Lines `stdout` as `<name> <status>`, in order.
pub(super) fn obligations(stdout: &str) -> Vec<String> {
    (records(stdout, "obligation").into_iter().map(Json::parse))
        .map(|record| format!("{} {}", record.get("name").text(), record.get("status").text()))
        .collect()
}

/// The `compiled` count of the `build` record of each check that the JSON Lines `stdout` holds, in order.
fn checks(stdout: &str) -> Vec<u64> {
    (records(stdout, "build").into_iter().map(Json::parse))
        .map(|record| match record.get("compiled") {
            Json::Number(count) => *count,
            _ => u64::MAX,
        })
        .collect()
}

/// Cargo CI checks every member, including members outside Cargo's default selection.
/// A clean checkout with a warm store must use its Cargo files and verify eligible passes on request.
/// The test process must never inherit a variable that the CI command removes.
/// A changed test input must fail CI. The two named cases and the tracked files give the expected results.
#[test]
fn cargo_ci_checks_every_member_and_verifies_cached_passes() {
    let scratch = Scratch(scratch::Scratch::new("cargo-ci").unwrap());
    let ws = scratch.0.join("ws");
    scratch.write("ws/.gitignore", "/target/\n");
    scratch.write(
        "ws/Cargo.toml",
        "[workspace]\nmembers = [\"first\", \"second\"]\ndefault-members = [\"first\"]\nresolver = \"2\"\n",
    );
    scratch.write(
        "ws/rust-toolchain.toml",
        &format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel()),
    );
    for name in ["first", "second"] {
        scratch.write(
            &format!("ws/{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2021\"\n"),
        );
        scratch.write(
            &format!("ws/{name}/src/main.rs"),
            "fn main() {}\n#[test]\nfn answer() { assert_eq!(include_str!(\"answer\"), \"yes\"); \
             assert!(std::env::var_os(\"CI_SLOT\").is_none()); }\n",
        );
        scratch.write(&format!("ws/{name}/src/answer"), "yes");
    }
    let run = |flags: &[&str], code: i32| {
        let output = scratch
            .command(&["--offline", "--format", "json", "ci", "--unset-env", "CI_SLOT"])
            .args(flags)
            .env("CI_SLOT", "private")
            .env("CI", "true")
            .current_dir(&ws)
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
    };
    let missing = run(&["--locked"], 1);
    let errors = records(&missing, "diagnostic");
    assert!(
        matches!(&errors[..], [line] if Json::parse(line).get("code").text() == "SR6008"),
        "{missing}"
    );
    scratch.write(
        "ws/Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"first\"\nversion = \"1.0.0\"\n\n[[package]]\nname = \"second\"\nversion = \"1.0.0\"\n",
    );
    git::run(&ws, &["init", "-q"]);
    git::run(&ws, &["add", "."]);
    git::run(&ws, &["commit", "-qm", "Cargo inputs"]);
    let cold = run(&[], 0);
    assert_eq!(obligations(&cold), ["check passed", "test passed"]);
    assert_eq!(
        super::case_outcomes(&cold),
        ["first answer passed", "second answer passed"]
    );
    assert_eq!(git::run(&ws, &["status", "--porcelain"]), "");
    // Only the store survives between jobs.
    fs::rename(ws.join("target"), scratch.0.join("first-target")).unwrap();
    let warm = run(&["--locked", "--verify-reuse"], 0);
    assert_eq!(checks(&warm), [0, 0], "{warm}");
    let tests = records(&warm, "tests");
    assert!(
        matches!(&tests[..], [line] if Json::parse(line).get("verified") == &Json::Number(2)),
        "{warm}"
    );
    assert_eq!(git::run(&ws, &["status", "--porcelain"]), "");
    scratch.write("ws/second/src/answer", "changed");
    let failed = run(&["--locked"], 1);
    assert_eq!(obligations(&failed), ["check passed", "test failed"]);
    assert_eq!(
        super::case_outcomes(&failed),
        ["first answer passed", "second answer failed"]
    );
    assert_eq!(git::run(&ws, &["status", "--porcelain"]), "M second/src/answer");
}

/// Cargo CI must reject two observed sizes of one build input.
/// Retrying one obligation on a new revision can hide that the original capture changed.
#[test]
fn cargo_ci_refuses_a_build_input_that_changes_between_reads() {
    let scratch = Scratch(scratch::Scratch::new("cargo-ci-input").unwrap());
    scratch.write(
        "ws/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    scratch.write(
        "ws/rust-toolchain.toml",
        &format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel()),
    );
    scratch.write("ws/src/main.rs", "fn main() {}\n");
    scratch.write("ws/input", "a");
    scratch.write(
        "ws/build.rs",
        r#"fn main() {
    let size = || std::fs::metadata("input").unwrap().len();
    let before = size();
    if before == 1 {
        std::fs::write("../ready", []).unwrap();
        let start = std::time::Instant::now();
        while !std::path::Path::new("../resume").exists() {
            assert!(start.elapsed().as_secs() < 30);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    println!("cargo:rustc-env=SIZES={before} {}", size());
}"#,
    );
    let log = scratch.0.join("stderr");
    let mut child = scratch
        .command(&["--offline", "--format", "json", "ci"])
        .current_dir(scratch.0.join("ws"))
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    super::test::await_file(&scratch.0.join("ready"), &mut child, &log);
    scratch.write("ws/input", "ab");
    scratch.write("resume", "");
    let result = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert_eq!(result.status.code(), Some(1), "{stdout}");
    assert!(obligations(&stdout).contains(&"check failed".to_owned()), "{stdout}");
    assert!(
        records(&stdout, "diagnostic")
            .iter()
            .any(|line| Json::parse(line).get("code").text() == "SR5032"),
        "{stdout}"
    );
}

/// Contract: `sr ci` runs the command of each check that the root `[policy] required` names, in the order of the table
/// of obligations, in one session, and passes when each one passes. `msrv` runs `sr check --msrv`. A warm run loads the
/// state once, reuses each validated result, and still passes, also when `--since` omits each unit. In GitHub Actions,
/// it prints one line for each check and one final line. An edit makes the next run compile again, and a policy that
/// adds `test` runs the tests. Catches a session for each check, which reads a second capture of the inputs, an
/// obligation that an empty change set waives, a stale result that counts as passed, an obligation of an old policy, a
/// test run that no policy asks for, and a line for each feature context. Oracle: the fixture of `util` and `app`,
/// whose check compiles two crates and the unit tests of each, the `rust-version` of `util`, and the policies that the
/// test writes.
#[test]
fn sr_ci_runs_each_required_check_and_reuses_each_validated_result() {
    let (release, sysroot) = old_rustc();
    let local = format!("toolchains.{release}={sysroot}");
    let scratch = required("ci-pass", r#"["check", "features", "msrv", "fmt"]"#);
    let util = "[package]\nname = \"util\"\nedition = \"2021\"\nrust-version = \"1.78\"\n";
    scratch.write("util/subrosa.toml", util);
    let trace = scratch.0.parent().unwrap().join("ci.trace.json");
    let ci = |expected: i32| {
        let args = [
            "--set",
            &local,
            "--trace",
            trace.to_str().unwrap(),
            "ci",
            "--format",
            "json",
        ];
        let output = scratch.sr(&args);
        assert_eq!(output.status.code(), Some(expected));
        String::from_utf8(output.stdout).unwrap()
    };
    let cold = ci(0);
    let each = ["check passed", "features passed", "msrv passed", "fmt passed"];
    assert_eq!(obligations(&cold), each);
    let minimum = Json::parse(records(&cold, "context").last().unwrap());
    assert_eq!(
        (minimum.get("package").text(), minimum.get("msrv").text()),
        ("util", "1.78.0")
    );
    assert_eq!(records(&cold, "test"), Vec::<&str>::new());
    git::run(&scratch.0, &["init", "-q"]);
    scratch.write(".gitignore", "/store/\n/target/\n");
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let since = scratch.sr(&["--set", &local, "ci", "--since", "HEAD", "--format", "json"]);
    let since = String::from_utf8(since.stdout).unwrap();
    assert_eq!(obligations(&since), each);
    let choices = selections(&since);
    assert!(
        !choices.is_empty() && choices.iter().all(|choice| choice.ends_with(" omitted unchanged -")),
        "{choices:?}"
    );
    let warm = ci(0);
    assert_eq!(obligations(&warm), each);
    assert_eq!(checks(&warm)[0], 0, "a warm check reuses each validated result");
    let github = scratch
        .command(&["--set", &local, "ci"])
        .env("GITHUB_ACTIONS", "true")
        .output()
        .unwrap();
    let stderr = String::from_utf8(github.stderr).unwrap();
    assert_eq!(github.status.code(), Some(0), "{stderr}");
    let lines = github_results(&stderr, ["check", "features", "msrv", "fmt", "ci"]);
    assert!(lines[0].ends_with("4 units reused"), "{stderr}");
    assert!(lines[4].ends_with("4 checks"), "{stderr}");
    let loads = fs::read_to_string(&trace).unwrap().matches("\"state read\"").count();
    assert_eq!(loads, 1, "each check runs in the session of the first");
    scratch.write("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hey\"\n}\n");
    let edited = ci(0);
    assert!(checks(&edited)[0] > 0, "a stale result does not count as passed");
    scratch.write(
        "subrosa.toml",
        &fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap().replace(
            r#"required = ["check", "features", "msrv", "fmt"]"#,
            r#"required = ["check", "test"]"#,
        ),
    );
    let policy = ci(0);
    assert_eq!(obligations(&policy), ["check passed", "test passed"]);
    let mut runs: Vec<String> = (records(&policy, "test").into_iter().map(Json::parse))
        .map(|test| format!("{} {}", test.get("crate").text(), test.get("harness").text()))
        .collect();
    runs.sort();
    assert_eq!(runs, ["app libtest", "util doctest", "util libtest"]);
}

/// Contract: `sr ci` runs the tests of a package again in each context that its `test-features` names. Each context is a
/// required check, also when `required` leaves out `test`. Its outcome, items and errors name it, and SR4032 names each
/// other declared context. One run, the shards of a plan, and a run with `--since` fail the same checks. A plan that
/// leaves out such a check, and a plan with no record of one shard, each fail `sr ci verify` with a message of its own.
/// Catches a broken optional back end that passes `sr ci`, a shard that runs the tests of another context, a selection
/// that waives an affected context, a named context that runs nothing, a lost check that verifies, and a command in a
/// help that does not find the error.
/// Oracle: the fixture by hand. The default features of `util` turn on `std` alone, so `test` runs its context
/// `feature:std`. The test of `util` passes, and fails only with the feature `disk` while its back end is broken. A back
/// end that does not compile also fails the check of `features`.
#[test]
fn sr_ci_runs_the_tests_of_a_package_in_each_context_that_it_names() {
    let scratch = required("ci-contexts", r#"["check", "test", "features"]"#);
    let policy = |more: &str| {
        let util = "[package]\nname = \"util\"\n\n[features]\ndefault = [\"std\"]\nstd = []\ndisk = []\n\n[policy]\n\
                    features = [\"mode:none\", \"mode:all\", \"std\"]\n";
        scratch.write("util/subrosa.toml", &format!("{util}{more}"));
    };
    let disk = |bytes: &str| {
        let library = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n#[cfg(not(feature = \"disk\"))]\npub const BYTES: usize = 1;\n\
                       #[test]\nfn holds_bytes() {\n    assert_eq!(BYTES, 1);\n}\n";
        let backend = format!("#[cfg(feature = \"disk\")]\npub const BYTES: usize = {bytes};\n");
        scratch.write("util/src/lib.rs", &format!("{library}{backend}"));
    };
    let outside = scratch.0.parent().unwrap().to_path_buf();
    let path = |name: &str| outside.join(name).to_str().unwrap().to_owned();
    let ci = |store: &str, args: &[&str]| scratch.sr_in(store, &[&["ci", "--format", "json"], args].concat());
    // The notes and the help of each diagnostic with the code `code`, each on one line.
    let told = |stdout: &str, code: &str| -> String {
        (diagnostics_of(stdout).iter())
            .filter(|diagnostic| diagnostic.get("code").text() == code)
            .flat_map(|diagnostic| [diagnostic.get("notes").texts(), diagnostic.get("help").texts()].concat())
            .map(|text| text.to_owned() + "\n")
            .collect()
    };
    let passed = [
        "check passed",
        "test passed",
        "test in util: all passed",
        "features passed",
    ];
    let failed = [
        "check passed",
        "test passed",
        "test in util: all failed",
        "features passed",
    ];

    policy("");
    disk("0");
    let (code, stdout) = ci("whole", &[]);
    assert_eq!(code, Some(0), "{stdout}");
    assert_eq!(obligations(&stdout), ["check passed", "test passed", "features passed"]);
    let untested = told(&stdout, "SR4032");
    assert!(untested.starts_with("`util: none`, `util: all`\n"), "{untested}");

    policy("test-features = \"all\"\n");
    let (code, stdout) = ci("whole", &[]);
    assert_eq!(
        (code, obligations(&stdout)),
        (Some(1), failed.map(str::to_owned).to_vec())
    );
    let untested = told(&stdout, "SR4032");
    assert!(untested.starts_with("`util: none`\n"), "{untested}");
    let error = told(&stdout, "SR5077");
    assert!(error.contains("in context `util: all`"), "{error}");
    let again = "run it again with `sr test -p util --all-features test:holds_bytes";
    assert!(error.contains(again), "{error}");
    let human = scratch.sr(&["ci"]);
    let stderr = String::from_utf8(human.stderr).unwrap();
    assert!(
        stderr.lines().any(|line| line.starts_with("test in util: all failed")),
        "{stderr}"
    );

    disk("\"\"");
    let (code, stdout) = ci("whole", &[]);
    assert_eq!(code, Some(1), "{stdout}");
    assert_eq!(
        obligations(&stdout)[2..],
        ["test in util: all failed", "features failed"]
    );
    let error = told(&stdout, "SR5003");
    let again = "compile it again with `sr test -p util --no-run --all-features`";
    assert_eq!(error.matches(again).count(), 1, "{error}");

    disk("0");
    scratch.write(".gitignore", "/store/\n/target/\n");
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "broken"]);
    // Writes the plan of two shards, and gives it with the exit code and the record of each shard.
    let split = |file: &str, planned: &str| {
        fs::write(path(file), planned).unwrap();
        ["1/2", "2/2"].map(|k| {
            let store = k.replace('/', "-of-");
            ci(&store, &["--partition", k, "--plan-file", &path(file)])
        })
    };
    let (_, planned) = ci("plan", &["--plan", "--shards", "2"]);
    let [one, two] = split("plan.json", &planned);
    let both = one.1 + &two.1;
    let ends = |stdout: &str, status: &str| -> Vec<String> {
        (obligations(stdout).into_iter())
            .filter(|end| end.ends_with(status))
            .collect()
    };
    assert_eq!(ends(&both, " failed"), ["test in util: all failed"], "{both}");
    let item = (item_ends(&both).into_iter()).filter(|(_, status)| status == "failed");
    let items: Vec<String> = item.map(|(item, _)| item).collect();
    let contexts: Vec<String> = (records(&planned, "assignment").into_iter().map(Json::parse))
        .filter(|record| items.contains(&record.get("item").text().to_owned()))
        .map(|record| {
            ["mode", "package", "policy"]
                .map(|key| record.get("context").get(key).text())
                .join(" ")
        })
        .collect();
    assert_eq!(contexts, ["test util all"]);

    disk("1");
    git::run(&scratch.0, &["commit", "-q", "-a", "-m", "whole"]);
    let runs = |expected: [&str; 4]| {
        for since in [&[][..], &["--since", "HEAD"]] {
            let (_, stdout) = ci("whole", since);
            assert_eq!(obligations(&stdout), expected, "{since:?}: {stdout}");
        }
    };
    disk("0");
    runs(failed);
    disk("1");
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"hello, {}\", util::greet());\n}\n",
    );
    runs(passed);

    git::run(&scratch.0, &["checkout", "-q", "app/src/main.rs"]);
    let verify = |file: &str, given: &[&str]| {
        let mut args = vec!["ci".to_owned(), "verify".to_owned(), path(file)];
        for (at, record) in given.iter().enumerate() {
            args.push(path(&format!("record-{at}")));
            fs::write(&args[args.len() - 1], record).unwrap();
        }
        let output = scratch.sr(&args.iter().map(String::as_str).collect::<Vec<_>>());
        (output.status.code(), String::from_utf8(output.stderr).unwrap())
    };
    let (_, planned) = ci("plan", &["--plan", "--shards", "2"]);
    let [one, two] = split("plan.json", &planned);
    let (code, stderr) = verify("plan.json", &[&one.1, &two.1]);
    assert_eq!(code, Some(0), "{stderr}");
    let unstated = "does not state the required check `test in util: all`";
    let (code, stderr) = verify("plan.json", &[&one.1]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("no record of shard 2") && !stderr.contains(unstated),
        "{stderr}"
    );
    let mut plan = subrosa::format::ci::read(planned.as_bytes()).unwrap();
    plan.items.retain(|item| item.context.is_none());
    plan.obligations.retain(|(name, _)| name != "test in util: all");
    let [one, two] = split("cut.json", &plan.lines());
    let (code, stderr) = verify("cut.json", &[&one.1, &two.1]);
    assert_eq!((one.0, two.0, code), (Some(0), Some(0), Some(1)), "{stderr}");
    assert!(
        stderr.contains(unstated) && !stderr.contains("no record of shard"),
        "{stderr}"
    );

    disk("0");
    let root = manifest(&["util", "app"], "\n[policy]\nrequired = [\"check\"]\n");
    scratch.write("subrosa.toml", &root);
    let (code, stdout) = ci("whole", &[]);
    assert_eq!(code, Some(1), "{stdout}");
    assert_eq!(obligations(&stdout), ["check passed", "test in util: all failed"]);
    let untested = told(&stdout, "SR4032");
    let named = "`app: default`, `util: none`, `util: feature:std`\n";
    assert!(untested.starts_with(named), "{untested}");

    // With no check `test`, a context of the default features runs the tests with those features.
    policy("test-features = [\"mode:default\"]\n");
    let library = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n#[test]\nfn has_std() {\n    \
                   assert!(cfg!(feature = \"std\"));\n}\n";
    scratch.write("util/src/lib.rs", library);
    let (code, stdout) = ci("whole", &[]);
    let passed = ["check passed", "test in util: default passed"].map(str::to_owned);
    assert_eq!((code, obligations(&stdout)), (Some(0), passed.to_vec()), "{stdout}");
}

/// Contract: the check `check` of `sr ci` takes each crate of each member, also a fuzz crate, which gets
/// `cfg(fuzzing)`. SR4038 names each fuzz crate that no required check covers.
/// Catches a test, a bench, an example or a fuzz crate that does not compile and passes CI, and a fuzz crate that fails
/// because the library lacks what it gives to fuzzers.
/// Oracle: the one crate that each case breaks. `cargo check --workspace --all-targets` fails for each one but the fuzz
/// crate, and `cargo fuzz check`, which sets `cfg(fuzzing)`, fails for that one.
#[test]
fn sr_ci_checks_each_crate_of_each_member() {
    let scratch = required("ci-crates", r#"["check"]"#);
    let util = "[package]\nname = \"util\"\n\n[crates.parse]\nkind = \"fuzz\"\npath = \"fuzz/parse.rs\"\n";
    scratch.write("util/subrosa.toml", util);
    let library = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n#[cfg(fuzzing)]\npub fn seed() {}\n";
    scratch.write("util/src/lib.rs", library);
    let crates = [
        ("util/tests/main.rs", "util", "fn main() {}\n"),
        ("util/benches/speed.rs", "speed", "fn main() {}\n"),
        ("util/examples/show.rs", "show", "fn main() {}\n"),
        ("util/fuzz/parse.rs", "parse", "fn main() {\n    util::seed();\n}\n"),
        (
            "app/src/main.rs",
            "app",
            "fn main() {\n    println!(\"{}\", util::greet());\n}\n",
        ),
    ];
    for (path, _, text) in crates {
        scratch.write(path, text);
    }
    // The exit code, and each crate that a build of the check names as failed. A program and its unit tests have one name.
    let ci = || {
        let (code, stdout) = scratch.sr_in("store", &["ci", "--format", "json"]);
        let builds = records(&stdout, "build").into_iter().map(Json::parse);
        let mut failed: Vec<String> = builds
            .flat_map(|build| {
                let failed = build.get("failed").texts();
                failed.into_iter().map(str::to_owned).collect::<Vec<_>>()
            })
            .collect();
        failed.dedup();
        (code, failed)
    };
    assert_eq!(ci(), (Some(0), Vec::new()));
    for (path, krate, text) in crates {
        scratch.write(path, "fn main() {\n    missing();\n}\n");
        assert_eq!(ci(), (Some(1), vec![krate.to_owned()]), "{path}");
        scratch.write(path, text);
    }
    let root = manifest(&["util", "app"], "\n[policy]\nrequired = [\"fmt\"]\n");
    scratch.write("subrosa.toml", &root);
    let (_, stdout) = scratch.sr_in("store", &["ci", "--format", "json"]);
    let told = diagnostics_of(&stdout);
    let warning = told.iter().find(|one| one.get("code").text() == "SR4038").unwrap();
    assert_eq!(warning.get("message").text(), "no required check covers 1 fuzz crate");
    assert_eq!(warning.get("notes").texts(), ["`util/parse`"]);
}

/// Contract: on a toolchain that is not nightly, the check `check` leaves out a crate that only a nightly compiler reads,
/// and SR4022 names it. The shards of a plan do the same.
/// Catches a project that passed CI and now fails for its bench with `#![feature(test)]`, a crate that stays out in
/// silence, and an item of a plan that no shard can run.
/// Oracle: rustc 1.78.0 refuses the attribute (E0554), so the check cannot compile the bench, and it compiles the two
/// other crates.
#[test]
fn sr_ci_check_leaves_out_a_crate_for_a_nightly_compiler() {
    let (release, sysroot) = old_rustc();
    let local = format!("toolchains.{release}={sysroot}");
    let scratch = required("ci-crates-nightly", r#"["check"]"#);
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace(pinned::channel(), release));
    for member in ["util", "app"] {
        let package = format!("[package]\nname = \"{member}\"\nedition = \"2021\"\n");
        let deps = if member == "app" {
            "\n[deps]\nutil = { path = \"../util\" }\n"
        } else {
            ""
        };
        scratch.write(&format!("{member}/subrosa.toml"), &format!("{package}{deps}"));
    }
    scratch.write("util/benches/speed.rs", "#![feature(test)]\nfn main() {}\n");
    scratch.write(".gitignore", "/store/\n/target/\n");
    assert_eq!(scratch.sr(&["--set", &local, "check"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    let ([planned, shard, whole], code) = partitioned(&scratch, &["--set", &local]);
    assert_eq!((code, obligations(&whole)), (Some(0), vec!["check passed".to_owned()]));
    assert_eq!(obligations(&shard), obligations(&whole));
    let warned: Vec<String> = (diagnostics_of(&whole).iter())
        .map(|one| format!("{} {}", one.get("code").text(), one.get("message").text()))
        .collect();
    let message = "crate `speed` (bench) of package `util` needs a nightly compiler, so no required context checks it";
    assert_eq!(warned, [format!("SR4022 {message}")]);
    let work: Vec<String> = assignments(&planned).into_iter().map(|(_, _, work)| work).collect();
    let each = [
        "check app bin",
        "check app bin test",
        "check util lib",
        "check util lib test",
    ];
    assert_eq!(work, each);
}

/// Contract: the check `targets` of `sr ci` checks the crates that users build on each target of `[toolchain] targets`,
/// with the default features, or with the feature sets of `[policy.targets]` of the package. Its error gives the command
/// that checks the package again. SR4038 names each target that no required check covers, but not the target of the
/// other checks. SR1003 refuses an entry for a target that the project does not have.
/// Catches an error on another target that passes CI, a package that the project does not build there and that fails, and
/// an entry with a wrong name that checks nothing.
/// Oracle: the fixture by hand. The library of `util` has no `core` on WebAssembly, and it uses a crate that does not
/// exist when its feature `std` is on there. So it compiles there only with no feature, and `app` never does.
#[test]
fn sr_ci_checks_each_target_of_the_project() {
    let scratch = Scratch::new("ci-targets");
    let guest = "wasm32-unknown-unknown";
    let linked = scratch.0.parent().unwrap().join("linked");
    let host = super::support::linked(&linked, pinned::sysroot(), &[guest]);
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    let root = |required: &str| {
        let more = format!("targets = [\"{host}\", \"{guest}\"]\n\n[policy]\nrequired = [\"{required}\"]\n");
        scratch.write("subrosa.toml", &manifest(&["util", "app"], &more));
    };
    let wasm = "target_family = \"wasm\"";
    let library = format!(
        "#![cfg_attr({wasm}, feature(no_core), no_core)]\n#[cfg(all({wasm}, feature = \"std\"))]\nuse missing as _;\n\
         #[cfg(not({wasm}))]\npub fn greet() -> &'static str {{\n    \"hi\"\n}}\n"
    );
    scratch.write("util/src/lib.rs", &library);
    let policies = |util: &str, app: &str| {
        let features = "[features]\ndefault = [\"std\"]\nstd = []\n";
        let table = |entry: &str| match entry {
            "" => String::new(),
            entry => format!("\n[policy.targets]\n{entry}\n"),
        };
        let package = format!("[package]\nname = \"util\"\n\n{features}{}", table(util));
        scratch.write("util/subrosa.toml", &package);
        let package = "[package]\nname = \"app\"\n\n[deps]\nutil = { path = \"../util\" }\n";
        scratch.write("app/subrosa.toml", &format!("{package}{}", table(app)));
    };
    // The exit code, the outcome of each check, and each diagnostic of subrosa with its notes and its help.
    let ci = || {
        let (code, stdout) = scratch.sr_in("store", &["--set", &key, "ci", "--format", "json"]);
        let told: Vec<String> = (diagnostics_of(&stdout).iter())
            .filter(|one| one.get("code").text().starts_with("SR"))
            .map(|one| {
                let lines = [one.get("notes").texts(), one.get("help").texts()].concat().join(" / ");
                format!("{} {} / {lines}", one.get("code").text(), one.get("message").text())
            })
            .collect();
        let contexts: Vec<String> = (records(&stdout, "context").into_iter().map(Json::parse))
            .map(|context| {
                ["package", "policy", "target"]
                    .map(|key| context.get(key).text().to_owned())
                    .join(" ")
            })
            .collect();
        (code, obligations(&stdout), told, contexts)
    };
    policies("", "");
    root("check");
    let (code, ended, told, _) = ci();
    assert_eq!((code, ended), (Some(0), vec!["check passed".to_owned()]));
    let help = "add `targets` to `[policy] required`, or remove the target from `[toolchain] targets`";
    assert_eq!(
        told,
        [format!("SR4038 no required check covers 1 target / `{guest}` / {help}")]
    );
    root("targets");
    let (code, ended, told, _) = ci();
    assert_eq!((code, ended), (Some(1), vec!["targets failed".to_owned()]));
    let failed = format!(
        "SR5003 build failed · 1 crate had errors (util) / in context `util: default on {guest}` / compile it again with \
         `sr check -p util --target {guest}`"
    );
    assert!(told.contains(&failed), "{told:?}");
    policies(&format!("{guest} = \"none\""), &format!("{guest} = []"));
    let (code, ended, told, contexts) = ci();
    assert_eq!((code, ended), (Some(0), vec!["targets passed".to_owned()]), "{told:?}");
    assert_eq!(told, Vec::<String>::new());
    let each = [
        format!("app default {host}"),
        format!("util default {host}"),
        format!("util none {guest}"),
    ];
    assert_eq!(contexts, each);
    policies("wasm32-wasip1 = \"none\"", "\"*\" = []");
    let (code, _, told, _) = ci();
    assert_eq!(code, Some(1), "{told:?}");
    let message = "`[policy.targets]` of package `util` names `wasm32-wasip1`, which is no target of the project";
    assert!(told[0].starts_with(&format!("SR1003 {message}")), "{told:?}");
}

/// Contract: the check `doc` of `sr ci` builds the page of each member with the lints of the project and the features of
/// its page on docs.rs. Its error names the table that selects those features.
/// Catches a broken link that passes CI, also one that only the public page shows.
/// Oracle: rustdoc warns of a link to no item, and the root `[lints]` denies each warning.
#[test]
fn sr_ci_checks_the_page_of_each_member() {
    let scratch = Scratch::new("ci-doc");
    scratch.root(
        &["util", "app"],
        "\n[policy]\nrequired = [\"doc\"]\n\n[lints]\nwarnings = \"deny\"\n",
    );
    let util =
        "[package]\nname = \"util\"\n\n[features]\npage = []\n\n[package.metadata.docs.rs]\nall-features = true\n";
    scratch.write("util/subrosa.toml", util);
    for (link, code, ended) in [("greet", 0, "doc passed"), ("missing", 1, "doc failed")] {
        let library = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n";
        let paged = format!("/// As [`{link}`].\n#[cfg(feature = \"page\")]\npub fn paged() {{}}\n");
        scratch.write("util/src/lib.rs", &format!("{library}{paged}"));
        let (found, stdout) = scratch.sr_in("store", &["ci", "--format", "json"]);
        assert_eq!(
            (found, obligations(&stdout)),
            (Some(code), vec![ended.to_owned()]),
            "{stdout}"
        );
        let notes: Vec<String> = (diagnostics_of(&stdout).iter())
            .filter(|one| one.get("code").text() == "SR5003")
            .flat_map(|one| {
                one.get("notes")
                    .texts()
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
        let named = notes
            .iter()
            .any(|note| note.starts_with("`[package.metadata.docs.rs]` gives the features"));
        assert_eq!(named, code == 1, "{notes:?}");
    }
}

/// A missing RustSec snapshot, minimum compiler, or fuzz crate cannot pass CI.
/// The format check reports the same diff as `sr fmt --check`, and each missing check names its cause.
#[test]
fn sr_ci_fails_on_a_missing_check_and_on_format_drift() {
    let scratch = required("ci-fail", r#"["supply-chain", "fmt", "msrv", "fuzz"]"#);
    let path = scratch.0.join("subrosa.toml");
    let root = fs::read_to_string(path).unwrap();
    let checksum = "0".repeat(64);
    scratch.write(
        "subrosa.toml",
        &format!(
            "{root}\n[policy.supply-chain]\nsnapshot = {{ source = \"missing.tar.gz\", sha256 = \"{checksum}\" }}\n"
        ),
    );
    scratch.write("util/src/lib.rs", "pub fn greet()->&'static str{\"hi\"}\n");
    let fmt = scratch.sr(&["fmt", "--check"]);
    let ci = scratch.sr(&["ci"]);
    assert_eq!((ci.status.code(), fmt.status.code()), (Some(1), Some(1)));
    assert!(!fmt.stdout.is_empty());
    assert_eq!(
        ci.stdout, fmt.stdout,
        "the diff of `sr ci` is the diff of `sr fmt --check`"
    );
    let stderr = String::from_utf8(ci.stderr).unwrap();
    assert!(stderr.contains("SR5018"), "{stderr}");
    let json = scratch.sr(&["ci", "--format", "json"]);
    let stdout = String::from_utf8(json.stdout).unwrap();
    assert_eq!(
        obligations(&stdout),
        ["fuzz missing", "msrv missing", "fmt failed", "supply-chain missing"]
    );
    let codes: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .map(|diagnostic| diagnostic.get("code").text().to_owned())
        .collect();
    assert_eq!(codes, ["SR5018", "SR6019", "SR5030"]);
    let last = Json::parse(records(&stdout, "diagnostic")[2]);
    let reason = format!("`supply-chain` is missing: the supply-chain check needs RustSec snapshot sha256:{checksum}");
    assert_eq!(
        last.get("notes").texts(),
        [
            "`fuzz` is missing: no member has a fuzz crate",
            "`msrv` is missing: no member states `rust-version`, so no minimum compiler is known",
            "`fmt` failed",
            &reason,
        ]
    );
    assert_eq!(
        last.get("help").texts(),
        ["fix each failed check, or remove a check that subrosa cannot run from `[policy] required`"]
    );
}

/// A required advisory check must stop execution and reuse before a denied package reaches a build or an editor, whose
/// project file runs each build script.
/// Missing function evidence must stay unverified. A build shard must refuse util 0.9.0 even if another shard owns the check.
#[test]
fn supply_chain_stops_work_before_execution_and_reuse() {
    let scratch = Scratch::new("supply-admission");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname='util'\nversion='0.9.0'\nlicense='MIT'\n",
    );
    scratch.write(
        "util/build.rs",
        "fn main() { println!(\"cargo:rustc-env=BUILT=yes\"); }\n",
    );
    fs::write(
        scratch.0.join("affected.gz"),
        include_bytes!("../fixtures/advisory/affected.tar.gz"),
    )
    .unwrap();
    fs::write(
        scratch.0.join("fixed.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    let policy = |checks: &str, file: &str, hash: &str| {
        scratch.root(&["util"], &format!(
            "[policy]\nrequired=[{checks}]\n[policy.supply-chain]\nsnapshot={{source='{file}.gz',sha256='{hash}'}}\n"
        ));
    };
    let refuse = |store: &str, args: &[&str]| {
        let (code, stdout) = scratch.sr_in(store, &[args, &["--format", "json", "--offline"]].concat());
        assert_eq!(code, Some(1), "{stdout}");
        assert!(
            records(&stdout, "diagnostic").iter().any(|line| {
                let error = Json::parse(line);
                error.get("code").text() == "SR6020"
                    && error.get("message").text() == "package `util 0.9.0` violates `RUSTSEC-2026-9999`"
                    && error
                        .get("notes")
                        .texts()
                        .contains(&"function reachability remains unverified. This finding uses the affected version")
            }),
            "{stdout}"
        );
        assert!(records(&stdout, "event").is_empty(), "{stdout}");
        assert!(records(&stdout, "build").is_empty(), "{stdout}");
    };
    let affected = "e9f1a49561884c9027bf77ac9ca7268b844d91dc5e4ed6df36cf07cd795d71ad";
    policy("'supply-chain','check'", "affected", affected);
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    refuse("cold", &["ci", "--locked"]);
    refuse("cold", &["editor", "project", r#"{"path":"util/src/lib.rs"}"#]);
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    // With as many shards as items, each item runs alone. With fewer, the digests of the items decide who shares one.
    let (code, plan) = scratch.sr_in("plan", &["ci", "--plan", "--shards", "9", "--format", "json"]);
    assert_eq!(code, Some(0), "{plan}");
    let items = assignments(&plan);
    let shard = |name| items.iter().find(|(_, _, work)| work == name).unwrap().1;
    let build = shard("check util lib");
    assert_ne!(build, shard("supply-chain"));
    let path = scratch.0.parent().unwrap().join("plan.jsonl");
    fs::write(&path, plan).unwrap();
    refuse(
        "shard",
        &[
            "ci",
            "--partition",
            &format!("{build}/{}", items.len()),
            "--plan-file",
            path.to_str().unwrap(),
        ],
    );
    policy(
        "'check','supply-chain'",
        "fixed",
        "653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f",
    );
    let (code, allowed) = scratch.sr_in("warm", &["ci", "--locked", "--format", "json"]);
    assert_eq!(code, Some(0), "{allowed}");
    assert_eq!(checks(&allowed), [4]);
    policy("'check','supply-chain'", "affected", affected);
    refuse("warm", &["ci", "--locked"]);
    refuse("warm", &["check", "--locked"]);
}

/// A pin overrides a refresh. An expired pin or a missing refresh must stop a previously reusable check. A refresh asks
/// the repository of RustSec. The commits API of GitHub refuses the shared address of a CI host after 60 requests.
#[test]
fn required_snapshot_freshness_precedes_reuse() {
    let scratch = Scratch::new("supply-freshness");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname='util'\nversion='0.9.0'\nlicense='MIT'\n",
    );
    fs::write(
        scratch.0.join("pin.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    let configure = |rule: &str| {
        scratch.root(
            &["util"],
            &format!("[policy]\nrequired=['supply-chain']\n[policy.supply-chain]\n{rule}\n"),
        )
    };
    let pin = |date| {
        configure(&format!(
            "snapshot={{source='pin.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f',expires={date}}}"
        ))
    };
    pin("2999-01-01");
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    let run = |args: &[&str]| scratch.sr_in("freshness", &[args, &["--offline", "--format", "json"]].concat());
    let (code, first) = run(&["audit", "--refresh"]);
    assert_eq!(code, Some(0), "{first}");
    assert_eq!(
        Json::parse(records(&first, "supply-chain")[0]).get("snapshot").text(),
        "653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f"
    );
    fs::remove_file(scratch.0.join("pin.gz")).unwrap();
    let args = ["check", "--locked"];
    let (code, built) = run(&args);
    assert_eq!(code, Some(0), "{built}");
    assert_eq!(checks(&built), [1]);
    let refused = |why| {
        let (code, out) = run(&args);
        assert_eq!(code, Some(1), "{out}");
        let error = Json::parse(records(&out, "diagnostic")[0]);
        assert_eq!(error.get("code").text(), "SR6019");
        assert_eq!(error.get("message").text(), why);
        assert!(
            records(&out, "event").is_empty() && records(&out, "build").is_empty(),
            "{out}"
        );
    };
    pin("2000-01-01");
    refused("the RustSec pin for `pin.gz` has expired");
    configure("max-snapshot-age=86400");
    refused("the store has no RustSec refresh");
    let (proxy, requests) = origin::origin(|_| (403, vec![], vec![]));
    let refresh = scratch
        .command(&["audit", "--refresh"])
        .env("HTTPS_PROXY", proxy)
        .output()
        .unwrap();
    assert_eq!(refresh.status.code(), Some(1));
    assert_eq!(origin::taken(&requests), ["CONNECT github.com:443 403"]);
}

/// A change to the verified snapshot or exception must change the verdict of the same locked package.
/// The two archives place the fixed release on opposite sides of the linked version 0.9.0.
/// The audit must identify which scope protects later builds.
#[test]
fn supply_chain_rechecks_the_archive_and_the_expiry() {
    const A: &str = "e9f1a49561884c9027bf77ac9ca7268b844d91dc5e4ed6df36cf07cd795d71ad";
    const B: &str = "653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f";
    let scratch = Scratch::new("supply-chain-change");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\nversion = \"0.9.0\"\nlicense = \"MIT OR ISC\"\n",
    );
    fs::write(
        scratch.0.join("a.gz"),
        include_bytes!("../fixtures/advisory/affected.tar.gz"),
    )
    .unwrap();
    fs::write(
        scratch.0.join("b.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    let check = |file: &str, hash: &str, extra: &str| {
        scratch.root(
            &["util"],
            &format!(
                "[policy]\nrequired=[\"supply-chain\"]\n[policy.supply-chain]\nsnapshot={{source=\"{file}\",sha256=\"{hash}\"}}\n{extra}"
            ),
        );
        let output = scratch.sr(&["ci", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let diagnostics = records(&stdout, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .map(|r| (r.get("code").text().to_owned(), r.get("message").text().to_owned()))
            .collect::<Vec<_>>();
        (output.status.code(), obligations(&stdout), diagnostics)
    };
    let (code, rows, reasons) = check("a.gz", A, "");
    assert_eq!(code, Some(1));
    assert_eq!(rows, ["supply-chain failed"]);
    assert_eq!(
        reasons[0],
        (
            "SR6020".into(),
            "package `util 0.9.0` violates `RUSTSEC-2026-9999`".into()
        )
    );
    let waiver = |date: &str| {
        format!(
            "exceptions=[{{package=\"util\",rule=\"RUSTSEC-2026-9999\",reason=\"scheduled vendor update\",expires={date}}}]"
        )
    };
    let pass = (Some(0), vec!["supply-chain passed".to_owned()], Vec::new());
    assert_eq!(check("a.gz", A, &waiver("2999-01-01")), pass);
    let audit = scratch.sr(&["audit", "--offline"]);
    assert_eq!(audit.status.code(), Some(0));
    assert!(
        String::from_utf8(audit.stderr)
            .unwrap()
            .contains("selected plans · required before builds")
    );
    let (code, _, reasons) = check("a.gz", A, &waiver("2000-01-01"));
    assert_eq!(code, Some(1));
    assert_eq!(reasons[0].0, "SR6020");
    // The cached publication date is 2026-01-01. Importing a one-day waiver today cannot renew it.
    assert_eq!(check("a.gz", A, &waiver("'P1000Y'")), pass);
    let (code, _, expired) = check("a.gz", A, &waiver("'P1D'"));
    assert_eq!(code, Some(1));
    assert!(
        expired
            .iter()
            .any(|(_, message)| message == "package `util` violates `expired-exception`"),
        "{expired:?}"
    );
    assert_eq!(check("b.gz", B, ""), pass);
    let (code, rows, reasons) = check("a.gz", &"0".repeat(64), "");
    assert_eq!(code, Some(1));
    assert_eq!(rows, ["supply-chain missing"]);
    assert_eq!(reasons[0].0, "SR6019");
}

fn locked_archive(name: &str, index: &str) -> Scratch {
    let scratch = Scratch::new(name);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname='util'\nversion='1.0.0'\nlicense='MIT'\n",
    );
    scratch.write("registry/config.json", r#"{"dl":"{crate}-{version}.crate"}"#);
    scratch.write("registry/cf/g-/cfg-if", index);
    fs::write(
        scratch.0.join("registry/cfg-if-1.0.4.crate"),
        super::sources::CFG_IF_ARCHIVE,
    )
    .unwrap();
    scratch.write(
        "Cargo.lock",
        concat!(
            "version=4\n[[package]]\nname='cfg-if'\nversion='1.0.4'\n",
            "source='registry+https://github.com/rust-lang/crates.io-index'\n",
            "checksum='9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801'\n",
        ),
    );
    fs::write(
        scratch.0.join("snapshot.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    scratch
}

/// A Cargo audit excludes the extra minimum Rust solution. Enforcement or removal of Cargo.lock must include it.
#[test]
fn full_lock_keeps_native_solutions_out_of_the_cargo_comparison() {
    let index = super::sources::CFG_IF.replace("\"yanked\":false", "\"yanked\":true");
    let scratch = locked_archive("supply-msrv", &index);
    scratch.write("Cargo.lock", "version=4\n[[package]]\nname='util'\nversion='1.0.0'\n");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname='util'\nversion='1.0.0'\nlicense='MIT'\nrust-version='1.80'\n",
    );
    scratch.write(
        "subrosa.lock",
        "version = \"1.0\"\n\n[options]\nduplicates = \"deny-public\"\nmin-publish-age = \"1 week\"\n\n\
         [member.util]\ndir = \"util\"\nrust-version = \"1.80.0\"\n\n[solution.\"msrv 1.80.0\"]\n\n\
         [solution.\"msrv 1.80.0\".\"cfg-if 1\"]\nversion = \"1.0.4\"\n\
         sha256 = \"9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801\"\n\n\
         [bindings.\"msrv 1.80.0\"]\nutil = []\n",
    );
    let audit = |policy: &str, code, evidence: &str| {
        scratch.root(
            &["util"],
            &format!(
                "{policy}\n[policy.supply-chain]\nscope='full-lock'\ncargo-policy={{}}\n\
             snapshot={{source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}}\n"
            ),
        );
        let index = format!("index={}", scratch.0.join("registry").display());
        let out = scratch.sr(&["audit", "--set", &index]);
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(code), "{stderr}");
        assert!(stderr.contains(evidence), "{stderr}");
    };
    let refusal = "package `cfg-if 1.0.4` violates `yanked`";
    audit("", 0, "1 package · full lock · audit only");
    audit("[policy]\nrequired=['supply-chain']", 1, refusal);
    fs::remove_file(scratch.0.join("Cargo.lock")).unwrap();
    audit("", 1, refusal);
}

/// Admission must keep the saved state on an unchanged check. New evidence for an unlinked package
/// must still prevent reuse of the compiled member.
#[test]
fn full_lock_reuses_facts_but_checks_current_yanks() {
    let scratch = locked_archive("supply-repeat", super::sources::CFG_IF);
    scratch.root(&["util"], concat!(
        "[policy]\nrequired=['supply-chain']\n[policy.supply-chain]\nscope='full-lock'\n",
        "snapshot={source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n",
    ));
    let index = format!("index={}", scratch.0.join("registry").display());
    let check = || scratch.sr(&["check", "--set", &index, "--format", "json"]);
    assert_eq!(check().status.code(), Some(0));
    age(&scratch.0);
    assert_eq!(check().status.code(), Some(0));
    let state = entries(&entries(&scratch.0.join("store/state"))[0])
        .into_iter()
        .find(|p| p.extension().is_none() && p.file_name().unwrap().to_string_lossy().starts_with("state-"))
        .unwrap();
    let saved = fs::read(&state).unwrap();
    let warm = check();
    assert_eq!(warm.status.code(), Some(0));
    assert!(
        String::from_utf8(warm.stdout)
            .unwrap()
            .contains(r#""compiled":0,"reused":1"#)
    );
    assert!(
        fs::read(state).unwrap() == saved,
        "unchanged policy evidence rewrote the state"
    );
    let yanked = super::sources::CFG_IF.replace(r#""yanked":false"#, r#""yanked":true"#);
    scratch.write("registry/cf/g-/cfg-if", &yanked);
    let refused = check();
    let text = String::from_utf8(refused.stdout).unwrap();
    assert_eq!(refused.status.code(), Some(1), "{text}");
    assert!(text.contains("package `cfg-if 1.0.4` violates `yanked`"), "{text}");
    assert!(records(&text, "build").is_empty(), "{text}");
}

/// An edit can name a dependency that the lock does not hold yet. The audit must not pass over it.
#[test]
fn an_audit_refuses_a_lock_without_a_new_dependency() {
    let scratch = locked_archive("supply-old-lock", super::sources::CFG_IF);
    scratch.root(&["util"], concat!(
        "[policy.supply-chain]\nscope='full-lock'\n",
        "snapshot={source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n",
    ));
    let index = format!("index={}", scratch.0.join("registry").display());
    assert_eq!(scratch.sr(&["lock", "--set", &index]).status.code(), Some(0));
    let manifest = fs::read_to_string(scratch.0.join("util/subrosa.toml")).unwrap();
    scratch.write("util/subrosa.toml", &format!("{manifest}[deps]\ncfg-if='1'\n"));
    let out = scratch.sr(&["audit", "--set", &index]);
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR6008]: `subrosa.lock` needs a change, and `--locked` forbids it"),
        "{stderr}"
    );
}

/// A project tool has a solution of its own in the lock. The full-lock audit checks its packages too, and its versions
/// duplicate none of the project.
#[test]
fn full_lock_checks_the_packages_of_a_project_tool() {
    let scratch = locked_archive("supply-tool", super::sources::CFG_IF);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname='util'\nversion='1.0.0'\nlicense='MIT'\n[deps]\ncfg-if='1'\n",
    );
    scratch.write(
        "report/Cargo.toml",
        "[package]\nname='report'\nversion='1.0.0'\nlicense='MIT'\n[dependencies]\ncfg-if={path='../old'}\n",
    );
    scratch.write(
        "old/Cargo.toml",
        "[package]\nname='cfg-if'\nversion='0.1.0'\nlicense='GPL-3.0-only'\n",
    );
    scratch.write("report/src/main.rs", "fn main() {}");
    scratch.write("old/src/lib.rs", "");
    scratch.root(&["util"], concat!(
        "[tools]\nreport={path='report'}\n[policy.supply-chain]\nscope='full-lock'\nduplicates='deny'\n",
        "licenses=['MIT','Apache-2.0']\n",
        "snapshot={source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n",
    ));
    let index = format!("index={}", scratch.0.join("registry").display());
    assert_eq!(scratch.sr(&["lock", "--set", &index]).status.code(), Some(0));
    let out = scratch.sr(&["audit", "--set", &index, "--format", "json"]);
    let text = String::from_utf8(out.stdout).unwrap();
    let found: Vec<_> = (records(&text, "diagnostic").into_iter())
        .map(|record| Json::parse(record).get("message").text().to_owned())
        .collect();
    assert_eq!(found, ["package `cfg-if 0.1.0` violates `license`"], "{text}");
}

/// Full-lock CI reports a banned, yanked registry version that no build selects. A plan-only check stays clean.
/// A local edit or a refresh replaces the yank decision. A warm audit sends no request even without an ETag.
/// Moving the only affected record into an independent workspace must keep the refusal without cargo-fuzz metadata.
/// Another checkout can lose the decoded history. It must keep the withdrawal while the source evidence matches.
#[test]
fn full_lock_checks_an_unlinked_registry_version() {
    let index = super::sources::CFG_IF.replace("\"yanked\":false", "\"yanked\":true");
    let scratch = locked_archive("supply-full-lock", &index);
    scratch.write(
        "harness/subrosa.toml",
        "[package]\nname='fuzz-harness'\nversion='0.1.0'\nlicense='MIT'\n",
    );
    scratch.write("harness/src/lib.rs", "");
    let check = |scope| {
        scratch.root(
            &["util", "harness"],
            &format!(
                "[domains.fuzz]\nroot='harness'\nmembers=['harness']\n[policy]\nrequired=['supply-chain']\n[policy.supply-chain]\nscope='{scope}'\nsnapshot={{source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}}\ndeny=[{{package='cfg-if',reason='disallowed by the team'}}]\n"
            ),
        );
        let index = format!("index={}", scratch.0.join("registry").display());
        let out = scratch.sr(&["ci", "--set", &index, "--format", "json"]);
        let text = String::from_utf8(out.stdout).unwrap();
        let diagnostics = records(&text, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .filter(|r| r.get("code").text() == "SR6020")
            .map(|r| r.get("message").text().to_owned())
            .collect::<Vec<_>>();
        (out.status.code(), diagnostics)
    };
    assert_eq!(check("plans"), (Some(0), Vec::new()));
    assert_eq!(
        check("full-lock"),
        (
            Some(1),
            vec![
                "package `cfg-if 1.0.4` violates `denied-package`".into(),
                "package `cfg-if 1.0.4` violates `yanked`".into()
            ]
        )
    );
    // Only the registry bytes change. A cached decision must follow the new evidence.
    scratch.write("registry/cf/g-/cfg-if", super::sources::CFG_IF);
    assert_eq!(
        check("full-lock"),
        (Some(1), vec!["package `cfg-if 1.0.4` violates `denied-package`".into()])
    );
    fs::rename(scratch.0.join("Cargo.lock"), scratch.0.join("harness/Cargo.lock")).unwrap();
    scratch.write("Cargo.lock", "version=4\n[[package]]\nname='util'\nversion='1.0.0'\n");
    assert_eq!(
        check("full-lock"),
        (Some(1), vec!["package `cfg-if 1.0.4` violates `denied-package`".into()])
    );
    // The inventory of the independent workspace must also retain this unlinked package and name its lock.
    let captured = scratch.sr(&["query", "inventory", "cyclonedx", "--lock", "subrosa.fuzz.lock"]);
    let inventory = String::from_utf8(captured.stdout).unwrap();
    assert_eq!(
        captured.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&captured.stderr)
    );
    assert!(
        inventory.contains("pkg:cargo/cfg-if@1.0.4") && inventory.contains("harness/Cargo.lock"),
        "{inventory}"
    );
    let registry = scratch.0.join("registry");
    let (url, log) =
        super::origin::origin(
            move |asked| match fs::read(registry.join(asked.path.trim_start_matches('/'))) {
                Ok(bytes) => (200, Vec::new(), bytes),
                Err(_) => (404, Vec::new(), Vec::new()),
            },
        );
    let setting = format!("index={url}");
    let audit = |refresh| {
        let mut args = vec!["audit", "--set", &setting, "--format", "json"];
        if refresh {
            args.push("--refresh");
        }
        let output = scratch.sr(&args);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stdout}");
        assert!(stdout.contains("violates `denied-package`"), "{stdout}");
        stdout
    };
    let requests = || {
        let mut paths = super::origin::taken(&log);
        paths.sort();
        paths
    };
    assert!(!audit(false).contains("violates `yanked`"));
    assert_eq!(requests(), ["/cf/g-/cfg-if 200", "/config.json 200"]);
    scratch.write("registry/cf/g-/cfg-if", &index);
    assert!(!audit(false).contains("violates `yanked`"));
    assert_eq!(requests(), Vec::<String>::new());
    assert!(audit(true).contains("violates `yanked`"));
    assert_eq!(requests(), ["/cf/g-/cfg-if 200", "/config.json 200"]);
    assert!(audit(false).contains("violates `yanked`"));
    assert_eq!(requests(), Vec::<String>::new());

    let other = locked_archive("supply-second", &index);
    other.root(&["util"], concat!(
        "[policy.supply-chain]\nscope='full-lock'\n",
        "snapshot={source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n",
    ));
    other.lock();
    let store = scratch.0.join("store");
    let offline = || {
        let args = ["audit", "--offline", "--set", &setting, "--format", "json"];
        let (code, text) = other.sr_in(store.to_str().unwrap(), &args);
        assert_eq!(code, Some(1), "{text}");
        text
    };
    fs::remove_dir_all(store.join("index-v1")).unwrap();
    let lock = fs::read_to_string(other.0.join("Cargo.lock")).unwrap();
    other.write("Cargo.lock", &lock.replace("1.0.4", "1.0.3"));
    let text = offline();
    assert!(text.contains("SR7007") && text.contains("cfg-if"), "{text}");
    other.write("Cargo.lock", &lock);
    let text = offline();
    assert!(text.contains("package `cfg-if 1.0.4` violates `yanked`"), "{text}");
    assert!(!text.contains("violates `denied-package`"), "{text}");
    fs::remove_dir_all(store.join("fetches-v1")).unwrap();
    let text = offline();
    assert!(text.contains("SR7007") && text.contains("cfg-if"), "{text}");
    assert_eq!(requests(), Vec::<String>::new());
}

/// A build dependency can add an executable after the first audit. Recheck the files before a warm approval.
/// Only the manifests name the edge between the two members.
#[test]
fn a_build_scan_follows_dependencies_and_rechecks_changed_files() {
    let scratch = Scratch::new("build-scan");
    scratch.write(
        "tool/subrosa.toml",
        "[package]\nname='tool'\nversion='1.0.0'\nlicense='MIT'\n[build-deps]\nhelper=true\n",
    );
    scratch.write(
        "tool/build.rs",
        "compile_error!(\"the audit executed a build script\");\n",
    );
    scratch.write("tool/src/lib.rs", "");
    scratch.write(
        "helper/subrosa.toml",
        "[package]\nname='helper'\nversion='1.0.0'\nlicense='MIT'\n",
    );
    scratch.write("helper/src/lib.rs", "#![no_std]\n// Rust inner attribute\n");
    scratch.write("helper/sample.py", "print(1)\n");
    fs::write(
        scratch.0.join("fixed.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    scratch.root(
        &["tool", "helper"],
        concat!(
            "[policy.supply-chain]\nscope='full-lock'\n",
            "snapshot={source='fixed.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n",
            "cargo-policy={ 'deny.toml'=\"[bans.build]\\ninclude-workspace=true\\ninclude-dependencies=true\\n",
            "include-archives=true\\ninterpreted='warn'\\nenable-builtin-globs=true\\n",
            "bypass=[{crate='helper',allow-globs=['sample.*']}]\\n\" }\n",
        ),
    );
    scratch.lock();
    let audit = || scratch.sr_in("audit", &["audit", "--offline", "--deny-exit-code", "--format", "json"]);
    let (code, out) = audit();
    assert_eq!(code, Some(0), "{out}");
    assert!(records(&out, "diagnostic").is_empty(), "{out}");
    scratch.write("helper/archive", "!<arch>\n12345678");
    scratch.write("helper/run", "#!/usr/bin/env sh\nexit 1\n");
    let (code, out) = audit();
    assert_eq!(code, Some(2), "{out}");
    let found: Vec<_> = records(&out, "diagnostic")
        .into_iter()
        .map(|line| {
            let row = Json::parse(line);
            (
                row.get("severity").text().to_owned(),
                row.get("message").text().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (
                "warning".to_owned(),
                "package `helper 1.0.0` violates `detected-executable-script`".to_owned()
            ),
            (
                "error".to_owned(),
                "package `helper 1.0.0` violates `detected-executable`".to_owned()
            ),
        ],
        "{out}"
    );
}

/// Cargo Deny reports both checksum failures under one rule. Only the file mismatch fails the audit.
#[test]
fn a_changed_script_cancels_the_bypass_and_checks_the_file() {
    let scratch = Scratch::new("build-checksums");
    scratch.write(
        "tool/subrosa.toml",
        "[package]\nname='tool'\nversion='1.0.0'\nlicense='MIT'\n",
    );
    scratch.write("tool/src/lib.rs", "");
    scratch.write("tool/build.rs", "fn main() {}\n");
    scratch.write("tool/generator", "changed");
    fs::write(
        scratch.0.join("fixed.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    let original = "0".repeat(64);
    scratch.root(
        &["tool"],
        &format!(
            r#"[policy.supply-chain]
scope='full-lock'
snapshot={{source='fixed.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}}
cargo-policy={{ 'deny.toml'="[bans.build]\ninclude-workspace=true\nbypass=[{{crate='tool',build-script='{original}',allow=[{{path='generator',checksum='{original}'}}]}}]\n" }}
"#
        ),
    );
    scratch.lock();
    let (code, out) = scratch.sr_in("audit", &["audit", "--offline", "--deny-exit-code", "--format", "json"]);
    assert_eq!(code, Some(2), "{out}");
    let findings: Vec<_> = records(&out, "diagnostic")
        .into_iter()
        .map(|line| {
            let row = Json::parse(line);
            assert_eq!(
                row.get("message").text(),
                "package `tool 1.0.0` violates `checksum-mismatch`"
            );
            row.get("severity").text().to_owned()
        })
        .collect();
    assert_eq!(findings, ["warning", "error"]);
}

/// Manual checks must identify the full lock without implying build enforcement.
/// Cargo-deny combines all failed checks. Existing automation must see 2 | 4 | 8 and the default exit must stay 1.
#[test]
fn audit_preserves_cargo_deny_exit_bits_on_request() {
    let scratch = Scratch::new("deny-exit");
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname='app'\nversion='1.0.0'\nlicense='ISC'\n",
    );
    scratch.write("app/src/lib.rs", "");
    fs::write(
        scratch.0.join("fixed.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    scratch.root(
        &["app"],
        concat!(
            "[policy.supply-chain]\nscope='full-lock'\nlicenses=['MIT']\n",
            "exceptions=[{package='app',rule='license:ISC',reason='review',expires=2020-01-01}]\n",
            "allow=[{ package='another' }]\ngit=['https://example.org/unused']\nunused-allowed-source='deny'\n",
            "snapshot={source='fixed.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n",
        ),
    );
    scratch.lock();
    for (args, expected) in [(&["audit"][..], 1), (&["audit", "--deny-exit-code"][..], 14)] {
        let output = scratch.sr(args);
        assert_eq!(output.status.code(), Some(expected));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("full lock · audit only"), "{stderr}");
        for rule in ["license", "expired-exception", "not-allowed", "unused-allowed-source"] {
            assert!(stderr.contains(&format!("violates `{rule}`")), "{stderr}");
        }
    }
}

/// A target-specific subtree cannot exempt another source of the same version on a target that never links it.
#[test]
fn full_lock_scopes_duplicate_exemptions_to_the_configured_targets() {
    let scratch = Scratch::new("supply-target-exemption");
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname='app'\nversion='1.0.0'\nlicense='MIT'\n[deps]\nremote={package='cfg-if',version='1',registry='crates-io',when='cfg(windows)'}\n",
    );
    scratch.write("util/subrosa.toml", "[package]\nname='cfg-if'\nversion='1.0.4'\n");
    scratch.write("registry/config.json", r#"{"dl":"{crate}-{version}.crate"}"#);
    scratch.write("registry/cf/g-/cfg-if", super::sources::CFG_IF);
    fs::write(
        scratch.0.join("registry/cfg-if-1.0.4.crate"),
        super::sources::CFG_IF_ARCHIVE,
    )
    .unwrap();
    fs::write(
        scratch.0.join("snapshot.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    scratch.write("Cargo.lock", concat!("version=4\n[[package]]\nname='app'\nversion='1.0.0'\n",
        "dependencies=['cfg-if 1.0.4 (registry+https://github.com/rust-lang/crates.io-index)']\n",
        "[[package]]\nname='cfg-if'\nversion='1.0.4'\n",
        "[[package]]\nname='cfg-if'\nversion='1.0.4'\nsource='registry+https://github.com/rust-lang/crates.io-index'\n",
        "checksum='9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801'\n"));
    let check = |target, skip_forwarded| {
        scratch.root(
            &["app", "util"],
            &format!(
                "[policy]\nrequired=['supply-chain']\n[policy.supply-chain]\nscope='full-lock'\nduplicates='deny'\nskip-forwarded-duplicates={skip_forwarded}\ntargets=['{target}']\nskip-duplicates=[{{package='app',depth=2}}]\nsnapshot={{source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}}\n"
            ),
        );
        let index = format!("index={}", scratch.0.join("registry").display());
        let result = scratch.sr(&["ci", "--set", &index, "--format", "json"]);
        let stdout = String::from_utf8(result.stdout).unwrap();
        let mut rows: Vec<_> = records(&stdout, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .filter(|r| r.get("code").text() == "SR6020")
            .map(|r| (r.get("severity").text().to_owned(), r.get("message").text().to_owned()))
            .collect();
        rows.sort();
        rows
    };
    let diagnostic = |level: &str, rule| (level.to_owned(), format!("package `cfg-if 1.0.4` violates `{rule}`"));
    let license = vec![
        diagnostic("error", "license"),
        diagnostic("warning", "no-license-field"),
        diagnostic("warning", "unlicensed"),
    ];
    assert_eq!(check("x86_64-pc-windows-msvc", false), license);
    assert_eq!(check("x86_64-unknown-linux-gnu", true), license);
    let mut linux = vec![diagnostic("error", "duplicates")];
    linux.extend(license);
    assert_eq!(check("x86_64-unknown-linux-gnu", false), linux);
    let lock = fs::read_to_string(scratch.0.join("Cargo.lock")).unwrap();
    let local_edge = "dependencies=['cfg-if 1.0.4', 'cfg-if 1.0.4 (registry+";
    scratch.write(
        "Cargo.lock",
        &lock.replace("dependencies=['cfg-if 1.0.4 (registry+", local_edge),
    );
    assert_eq!(check("x86_64-unknown-linux-gnu", true), linux);
}

/// Cargo.lock omits Git member directories, and so does the native lock that an import writes from it. A warm audit must
/// check the member even when the Git root is virtual.
#[test]
fn a_locked_git_member_keeps_its_license_check_offline() {
    let scratch = Scratch::new("audit-git-member");
    scratch.write("up/Cargo.toml", "[workspace]\nmembers=['nested']\n");
    scratch.write(
        "up/nested/Cargo.toml",
        "[package]\nname='nested'\nversion='1.0.0'\nlicense='ISC'\n",
    );
    scratch.write("up/nested/src/lib.rs", "");
    let up = scratch.0.join("up");
    git::run(&up, &["init", "-q"]);
    git::run(&up, &["add", "-A"]);
    git::run(&up, &["commit", "-qm", "fixture"]);
    let revision = git::run(&up, &["rev-parse", "HEAD"]);
    let url = git::file_url(&up);
    scratch.write(
        "util/subrosa.toml",
        &format!(
            "[package]\nname='util'\nversion='1.0.0'\nlicense='MIT'\n[deps]\nnested={{git='{url}',branch='HEAD'}}\n"
        ),
    );
    scratch.write(
        "Cargo.lock",
        &format!(
            "version=4\n[[package]]\nname='util'\nversion='1.0.0'\ndependencies=['nested']\n[[package]]\nname='nested'\nversion='1.0.0'\nsource='git+{url}#{revision}'\n"
        ),
    );
    fs::write(
        scratch.0.join("fixed.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    let audit = |licenses: &str, args: &[&str]| {
        scratch.root(
            &["util"],
            &format!(
                "[policy.supply-chain]\nscope='full-lock'\ngit=['{url}']\nlicenses={licenses}\nsnapshot={{source='fixed.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}}\n"
            ),
        );
        scratch.sr_in("audit", args)
    };
    assert_eq!(audit("['MIT','ISC']", &["lock"]).0, Some(0));
    let lock = fs::read_to_string(scratch.0.join("subrosa.lock")).unwrap();
    let imported = lock.replace("dir = \"nested\"\n", "");
    assert_ne!(imported, lock);
    scratch.write("subrosa.lock", &imported);
    let (code, out) = audit("['MIT','ISC']", &["audit", "--format", "json"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(records(&out, "diagnostic").is_empty(), "{out}");
    let (code, out) = audit(
        "['MIT']",
        &["audit", "--offline", "--deny-exit-code", "--format", "json"],
    );
    assert_eq!(code, Some(4), "{out}");
    let messages: Vec<_> = records(&out, "diagnostic")
        .into_iter()
        .map(|line| Json::parse(line).get("message").text().to_owned())
        .collect();
    assert_eq!(messages, ["package `nested 1.0.0` violates `license`"]);
}

/// Identical Git trees keep both origins in the linked policy check. An allowed mirror cannot approve the other origin.
#[test]
fn a_shared_git_tree_keeps_each_linked_origin() {
    let scratch = Scratch::new("policy-identical-origins");
    scratch.write(
        "first/Cargo.toml",
        "[package]\nname='upstream'\nversion='1.0.0'\nlicense='MIT'\nedition='2021'\n",
    );
    scratch.write("first/src/lib.rs", "pub fn value() {}\n");
    let first = scratch.0.join("first");
    git::run(&first, &["init", "-q", "-b", "main"]);
    git::run(&first, &["add", "."]);
    git::run(&first, &["commit", "-qm", "fixture"]);
    git::run(&scratch.0, &["clone", "-q", "first", "second"]);
    let (first, second) = (git::file_url(&first), git::file_url(&scratch.0.join("second")));
    scratch.write(
        "consumer/subrosa.toml",
        &format!(
            "[package]\nname='consumer'\nversion='1.0.0'\nlicense='MIT'\n[deps]\nleft={{package='upstream',git='{first}',branch='main'}}\nright={{package='upstream',git='{second}',branch='main'}}\n"
        ),
    );
    scratch.write(
        "consumer/src/lib.rs",
        "pub fn both() { left::value(); right::value(); }\n",
    );
    fs::write(
        scratch.0.join("fixed.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    scratch.root(
        &["consumer"],
        &format!(
            "[policy]\nduplicates='warn'\nrequired=['supply-chain']\n[policy.supply-chain]\ngit=['{first}','https://github.com/example/unused']\nrequired-git-spec='tag'\nunused-allowed-source='deny'\ngit-organizations=['github.com/unused']\nunused-allowed-org='deny'\nsnapshot={{source='fixed.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}}\n"
        ),
    );
    let output = scratch.sr(&["ci", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    let diagnostics = records(&stdout, "diagnostic");
    assert!(
        diagnostics
            .iter()
            .any(|r| r.contains("SR6020") && r.contains("violates `source`") && r.contains(&second)),
        "{stdout}"
    );
    for message in [
        "package `upstream 1.0.0` violates `required-git-spec`",
        "package `https://github.com/example/unused` violates `unused-allowed-source`",
        "package `github.com/unused` violates `unused-allowed-org`",
    ] {
        assert!(
            diagnostics
                .iter()
                .any(|r| Json::parse(r).get("message").text() == message),
            "{stdout}"
        );
    }
}

/// The level, then the file below the real root of `scratch` with `/` for each separator, the line, and the column of
/// each GitHub annotation of `stderr` that names a file, sorted, once each. A file that is no absolute path below the
/// root says so.
fn annotations(scratch: &Scratch, stderr: &str) -> Vec<String> {
    let real = fs::canonicalize(&scratch.0).unwrap().display().to_string();
    let real = real.strip_prefix(r"\\?\").unwrap_or(&real).to_owned();
    let mut located: Vec<String> = (stderr.lines())
        .filter_map(|line| {
            let (head, _) = line.strip_prefix("::")?.split_once("::")?;
            let (level, properties) = head.split_once(' ')?;
            let property = |key: &str| {
                properties
                    .split(',')
                    .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
            };
            let file = property("file")?
                .replace("%3A", ":")
                .replace("%2C", ",")
                .replace("%25", "%");
            let below = (file.strip_prefix(real.as_str()))
                .map(|rest| rest.trim_start_matches(['/', '\\']).replace('\\', "/"))
                .unwrap_or_else(|| format!("{file} is no absolute file below the root"));
            Some(format!("{level} {below}:{}:{}", property("line")?, property("col")?))
        })
        .collect();
    located.sort();
    located.dedup();
    located
}

/// The log that the runner of GitHub writes for the output `output` (`ActionCommandManager` and `AddIssue` of
/// actions/runner): an annotation gives `##[<level>]` and its message with each escape read back, and each other line
/// stays as it is. A line from `::stop-commands::<token>` to `::<token>::` runs no command.
fn logged(output: &str) -> String {
    let (mut stopped, mut log) = (None, String::new());
    for line in output.lines() {
        let trimmed = line.trim();
        let annotated = match stopped {
            Some(token) => {
                if trimmed.strip_prefix("::").and_then(|rest| rest.strip_suffix("::")) == Some(token) {
                    stopped = None;
                }
                None
            }
            None => match trimmed.strip_prefix("::stop-commands::") {
                Some(token) => {
                    stopped = Some(token);
                    None
                }
                None => trimmed.strip_prefix("::").and_then(|command| {
                    let (head, message) = command.split_once("::")?;
                    let level = head.split(' ').next()?;
                    let message = (message.replace("%0D", "\r").replace("%0A", "\n")).replace("%25", "%");
                    Some(format!("##[{level}]{message}"))
                }),
            },
        };
        log.push_str(annotated.as_deref().unwrap_or(line));
        log.push('\n');
    }
    log
}

/// The workflow commands that the runner of GitHub runs for the log `log`, in order (`ActionCommandManager` of
/// actions/runner): each line that starts with `::` after its leading white space, except the lines from
/// `::stop-commands::<token>` to `::<token>::`.
fn commands(log: &str) -> Vec<&str> {
    let (mut stopped, mut ran) = (None, Vec::new());
    for line in log.lines().map(str::trim) {
        match stopped {
            Some(token) => {
                if line.strip_prefix("::").and_then(|rest| rest.strip_suffix("::")) == Some(token) {
                    stopped = None;
                }
            }
            None => match line.strip_prefix("::stop-commands::") {
                Some(token) => stopped = Some(token),
                None if line.starts_with("::") => ran.push(line),
                None => {}
            },
        }
    }
    ran
}

/// Contract: in GitHub Actions, the output of a test run that subrosa prints is
/// between `::stop-commands::<token>` and `::<token>::`, so a line of it that starts with `::` runs no workflow
/// command, and the log still holds it. The annotation of the failed test runs at the line where it panicked, then
/// that of the count. Catches test output that adds an annotation or masks a value of the log, and a stop that hides
/// the annotation of subrosa. Oracle: the runner of GitHub runs no command until the line `::<token>::` (actions/runner,
/// `ActionCommandManager`), and the test prints an error, a mask, and an indented warning, then panics at line 10,
/// column 5 of `util/src/lib.rs`.
#[test]
fn test_output_in_github_actions_runs_no_workflow_command() {
    let scratch = Scratch::new("github-stop");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"util\", \"app\"", "\"util\""));
    let lib = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n#[test]\nfn speaks() {\n    \
               println!(\"::error::injected\");\n    eprintln!(\"::add-mask::secret\");\n    \
               println!(\"  ::warning file=a,line=1::indented\");\n    panic!(\"failed\");\n}\n";
    scratch.write("util/src/lib.rs", lib);
    let output = scratch
        .command(&["test"])
        .env("GITHUB_ACTIONS", "true")
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    for printed in [
        "::error::injected",
        "::add-mask::secret",
        "  ::warning file=a,line=1::indented",
    ] {
        assert!(stderr.lines().any(|line| line == printed), "{stderr}");
    }
    let ran = commands(&stderr);
    assert_eq!(ran.len(), 3, "{stderr}");
    assert_eq!(ran[..2], ["::group::Test output", "::endgroup::"], "{stderr}");
    assert_eq!(
        annotations(&scratch, &stderr),
        ["error util/src/lib.rs:10:5"],
        "{stderr}"
    );
    assert!(
        ran[2].contains("::error[SR5077]: `speaks` of the library of `util` failed: exit 101%0A"),
        "{stderr}"
    );
}

/// Contract: a build that renders its diagnostics after its end, as `sr check
/// --all-contexts` and `sr package` do, names in each annotation the same file below the root as a build that streams
/// them. Catches an annotation with the relative file of rustc, which GitHub reads below the repository, not below the
/// root of the project. Oracle: the fixture, read by hand: `idle` is at line 5, column 4 of `app/src/lib.rs`.
#[test]
fn each_build_names_one_file_below_the_root_in_its_annotations() {
    let scratch = Scratch::new("github-roots");
    publishable(&scratch, "\"app\"");
    let lib = "pub fn table() -> &'static str {\n    include!(concat!(env!(\"OUT_DIR\"), \"/table.rs\"))\n}\n\nfn idle() {}\n";
    scratch.write("app/src/lib.rs", lib);
    for args in [
        &["check"][..],
        &["check", "--all-contexts"],
        &["package", "-p", "app", "--no-verify"],
    ] {
        let output = scratch.command(args).env("GITHUB_ACTIONS", "true").output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?} {stderr}");
        assert_eq!(
            annotations(&scratch, &stderr),
            ["warning app/src/lib.rs:5:4"],
            "{args:?} {stderr}"
        );
    }
}

/// A slow check can report progress before its result. Require one result per check in order.
/// A progress line for any other check, an extra result or any other output fails the comparison.
fn github_results<'a, const N: usize>(stderr: &'a str, checks: [&str; N]) -> [&'a str; N] {
    let mut lines = stderr.lines();
    let results = checks.map(|check| {
        let running = format!("{check:<12} running ");
        let result = lines.find(|line| !line.starts_with(&running)).unwrap_or_default();
        assert!(result.starts_with(&format!("{check:<12} passed ")), "{stderr}");
        result
    });
    assert_eq!(lines.next(), None, "{stderr}");
    results
}

/// A slow check in GitHub Actions reports completed actions while it runs. Its result ends the plain log.
/// Reuse the script compile so the five-second checkpoint does not depend on compiler speed.
/// The script waits six seconds after an input change. Both crates wait for the script.
#[test]
fn own_machine_a_slow_ci_check_prints_a_plain_checkpoint() {
    let scratch = required("ci-checkpoint", r#"["check"]"#);
    scratch.write(
        "util/build.rs",
        r#"fn main() {
    println!("cargo::rerun-if-changed=slow");
    if std::path::Path::new("slow").exists() {
        std::thread::sleep(std::time::Duration::from_secs(6));
    }
}"#,
    );
    assert_eq!(scratch.sr(&["check", "-p", "util"]).status.code(), Some(0));
    scratch.write("util/slow", "");
    let output = scratch.command(&["ci"]).env("GITHUB_ACTIONS", "true").output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    let rows: Vec<_> = stderr.lines().collect();
    assert_eq!(rows.len(), 3, "{stderr}");
    assert!(
        rows[0].starts_with("check        running ") && rows[0].ends_with("1 of 6 actions completed"),
        "{stderr}"
    );
    assert!(rows[1].starts_with("check        passed "), "{stderr}");
    assert!(
        rows[2].starts_with("ci           passed ") && rows[2].ends_with("1 check"),
        "{stderr}"
    );
    assert!(!stderr.contains('\x1b'), "{stderr}");
}

/// In GitHub Actions, `sr ci` prints one result per required check and one final result, even after progress lines.
/// A failing run shows each failure once in the log, once as an annotation at its location, and once as a row of
/// the step summary. A failed test gives the command that runs it again, and a failed compile the command that compiles
/// the check again. Catches a diagnostic that the log shows twice, as text and as its command, or in the build of the
/// check and in the build of the test, a failed test with no location, a failure with a second row, a line of the
/// release, and a failure with no local command. Oracle: the fixture, read by hand: `"no"` is at line 2, column 18 of
/// `app/src/main.rs`, and the `assert_eq!` of `tests::speaks` at line 9, column 9 of `util/src/lib.rs`. The runner
/// writes the message of each annotation into the log ([`logged`]).
#[test]
fn sr_ci_in_github_actions_shows_each_failure_once() {
    let scratch = Scratch::new("github-once");
    let summary = scratch.0.parent().unwrap().join("github-once-summary.md");
    let github = || {
        fs::remove_file(&summary).unwrap_or_default();
        let output = (scratch.command(&["ci"]).env("GITHUB_ACTIONS", "true"))
            .env("GITHUB_STEP_SUMMARY", &summary)
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        (
            output.status.code(),
            stderr,
            fs::read_to_string(&summary).unwrap_or_default(),
        )
    };
    let (code, stderr, _) = github();
    assert_eq!(code, Some(0), "{stderr}");
    let lines = github_results(&stderr, ["check", "test", "ci"]);
    assert!(lines[2].ends_with("2 checks"), "{stderr}");

    let lib = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    \
               fn speaks() {\n        assert_eq!(super::greet(), \"hey\");\n    }\n}\n";
    scratch.write("util/src/lib.rs", lib);
    let main = "fn main() {\n    let n: u32 = \"no\";\n    println!(\"{} {n}\", util::greet());\n}\n";
    scratch.write("app/src/main.rs", main);
    let (code, stderr, section) = github();
    assert_eq!(code, Some(1), "{stderr}");
    let log = logged(&stderr);
    let output = log.split_once("##[group]Test output\n").unwrap().1;
    let (output, after) = output.split_once("##[endgroup]\n").unwrap();
    assert!(output.contains("assertion `left == right` failed"), "{log}");
    assert!(after.contains("##[error]error[SR5077]"), "{log}");
    for heading in [
        "##[error]error[E0308]: mismatched types\n",
        "##[error]error[SR5077]: `tests::speaks` of the library of `util` failed: exit 101\n",
    ] {
        assert_eq!(log.matches(heading).count(), 1, "{log}");
    }
    assert_eq!(
        annotations(&scratch, &stderr),
        ["error app/src/main.rs:2:18", "error util/src/lib.rs:9:9"],
        "{stderr}"
    );
    // The command that runs the test again names its seed when the run traced it.
    let again = log
        .split_once("= help: run it again with `sr test -p util test:tests::speaks")
        .map(|(_, rest)| rest);
    let seed = again.and_then(|rest| rest.split_once('`')).map(|(seed, _)| seed);
    let seeded = seed.and_then(|seed| seed.strip_prefix(" --seed "));
    assert!(
        seed == Some("") || seeded.is_some_and(|seed| seed.len() == 16 && seed.chars().all(|c| c.is_ascii_hexdigit())),
        "{log}"
    );
    let kinds = "--kind lib --kind bin --kind test --kind bench --kind example --kind cdylib --kind staticlib";
    for command in [&format!("sr check --workspace {kinds}"), "sr test --workspace --no-run"] {
        let help = format!("= help: compile it again with `{command}`\n");
        assert_eq!(log.matches(&help).count(), 1, "{log}");
    }
    // Each row of an error with its location, each cell with no escape of Markdown, and `/` for each separator.
    let rows: Vec<String> = (section.lines().filter(|line| line.starts_with("| error | ")))
        .map(|line| line.replace("\\\\", "/").replace('\\', ""))
        .collect();
    let row = |start: &str| rows.iter().filter(|row| row.starts_with(start)).count();
    let located = [
        "| error | app/src/main.rs:2:18 | error[E0308]",
        "| error | util/src/lib.rs:9:9 | error[SR5077]",
    ];
    assert_eq!(located.map(row), [1, 1], "{section}");
}

/// Contract: plain, JSON, and GitHub output of one `sr ci` give the same
/// outcome and the same source span of each diagnostic of rustc. The run holds an error, a warning that a reused result
/// replays, a check that reuses each result, and a missing check. GitHub output writes each diagnostic as its annotation,
/// whose message the log shows, and one section of the step summary: each check and its status, each build with its
/// reused work, and each diagnostic. The summary of `--since` gives the decision for each unit and its reason, as the
/// `selection` records do. JSON output in GitHub Actions writes no annotation and no summary. Catches a renderer that
/// reads a second source, a span off by a line or a column, a relative file in an annotation, a reused warning with no
/// annotation, a note of rustc as an annotation, a missing check that passes or leaves the summary, and GitHub output in
/// JSON. Oracle: the fixture, read by hand: `idle` is at line 5, column 4 of `util/src/lib.rs`, and `"no"` at line 8,
/// column 20, which only the feature `typed` compiles. The check of `util`, `app` and the unit tests of both reuses four
/// results, no member states `rust-version`, and an edit of `util` selects `util` for its change and `app` for its
/// dependency.
#[test]
fn sr_ci_gives_one_outcome_and_one_span_in_each_renderer() {
    let scratch = required("ci-output", r#"["check", "features", "msrv"]"#);
    let util = "[package]\nname = \"util\"\n\n[features]\ntyped = []\n\n[policy]\nfeatures = [\"typed\"]\n";
    scratch.write("util/subrosa.toml", util);
    let lib = "pub fn greet() -> &'static str {\n    \"hi\"\n}\n\nfn idle() {}\n\n\
               #[cfg(feature = \"typed\")]\nconst COUNT: u32 = \"no\";\n";
    scratch.write("util/src/lib.rs", lib);
    let summary = scratch.0.parent().unwrap().join("ci-output-summary.md");
    fs::remove_file(&summary).unwrap_or_default();
    // The first run keeps each result that succeeds, so each run below reuses the same results.
    assert_eq!(scratch.sr(&["ci"]).status.code(), Some(1));
    let github = |args: &[&str]| {
        let mut command = scratch.command(args);
        command
            .env("GITHUB_ACTIONS", "true")
            .env("GITHUB_STEP_SUMMARY", &summary);
        let output = command.output().unwrap();
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        (output.status.code(), text(output.stdout), text(output.stderr))
    };
    let real = fs::canonicalize(&scratch.0).unwrap().display().to_string();
    let real = real.strip_prefix(r"\\?\").unwrap_or(&real).to_owned();
    // An absolute file below the real root, as a relative file with `/` for each separator.
    let below = |file: &str| {
        Some(
            file.strip_prefix(real.as_str())?
                .trim_start_matches(['/', '\\'])
                .replace('\\', "/"),
        )
    };
    let sorted = |mut spans: Vec<String>| {
        spans.sort();
        spans.dedup();
        spans
    };
    let wanted = ["error util/src/lib.rs:8:20", "warning util/src/lib.rs:5:4"];

    let (code, json, stderr) = github(&["ci", "--format", "json"]);
    assert_eq!((code, summary.exists()), (Some(1), false), "{json}");
    let commands = json.lines().chain(stderr.lines()).filter(|line| line.starts_with("::"));
    assert_eq!(commands.count(), 0, "{json}{stderr}");
    assert_eq!(obligations(&json), ["check passed", "features failed", "msrv missing"]);
    let spans = (records(&json, "diagnostic").into_iter().map(Json::parse)).filter_map(|record| {
        let message = record.get("message");
        let primary = |span: &&Json| matches!(span.get("is_primary"), Json::Bool(true));
        let span = message.get("spans").items().iter().find(primary)?;
        let number = |key| match span.get(key) {
            Json::Number(number) => *number,
            _ => 0,
        };
        let file = below(span.get("file_name").text())?;
        let (line, column) = (number("line_start"), number("column_start"));
        Some(format!("{} {file}:{line}:{column}", message.get("level").text()))
    });
    assert_eq!(sorted(spans.collect()), wanted, "{json}");

    let plain = scratch.sr(&["ci"]);
    let stderr = String::from_utf8(plain.stderr).unwrap();
    assert_eq!(plain.status.code(), Some(1));
    assert!(
        stderr
            .lines()
            .any(|line| line.starts_with("ci           failed ") && line.ends_with("1 passed, 1 failed, 1 missing")),
        "{stderr}"
    );
    assert!(
        stderr
            .lines()
            .any(|line| line.starts_with("check        passed ") && line.ends_with("4 units reused")),
        "{stderr}"
    );
    // Where human output or the log of GitHub says that a diagnostic of rustc is: the `-->` line below its heading.
    let located = |stderr: &str| -> Vec<String> {
        let lines: Vec<&str> = stderr.lines().collect();
        (lines.windows(2))
            .filter_map(|pair| {
                let at = pair[1].trim_start().strip_prefix("--> ")?;
                let heading = (pair[0].split_once(']')).filter(|(tag, _)| tag.starts_with("##["));
                let level = heading
                    .map_or(pair[0], |(_, heading)| heading)
                    .split(['[', ':'])
                    .next()?;
                Some(format!("{level} {}", at.replace('\\', "/")))
            })
            .collect()
    };
    assert_eq!(sorted(located(&stderr)), wanted, "{stderr}");

    let (code, stdout, stderr) = github(&["ci"]);
    assert_eq!((code, stdout.as_str()), (Some(1), ""), "{stderr}");
    assert!(
        stderr
            .lines()
            .any(|line| line.starts_with("ci           failed ") && line.ends_with("1 passed, 1 failed, 1 missing")),
        "{stderr}"
    );
    assert_eq!(sorted(located(&logged(&stderr))), wanted, "{stderr}");
    let commands: Vec<&str> = stderr.lines().filter(|line| line.starts_with("::")).collect();
    assert_eq!(annotations(&scratch, &stderr), wanted, "{stderr}");
    for code in ["SR5003", "SR5030"] {
        let failed = format!("::error::error[{code}]");
        assert!(commands.iter().any(|command| command.starts_with(&failed)), "{stderr}");
    }
    assert!(
        !commands.iter().any(|command| command.contains("rustc --explain")),
        "{stderr}"
    );
    // The cells of each row of the summary, each without its Markdown escapes.
    let table = |section: &str| -> Vec<Vec<String>> {
        let unescaped = |cell: &str| {
            let mut chars = cell.chars();
            let mut out = String::new();
            while let Some(c) = chars.next() {
                out.extend(if c == '\\' { chars.next() } else { Some(c) });
            }
            out
        };
        (section.lines())
            .filter_map(|line| {
                Some(
                    line.strip_prefix("| ")?
                        .strip_suffix(" |")?
                        .split(" | ")
                        .map(unescaped)
                        .collect(),
                )
            })
            .collect()
    };
    let section = fs::read_to_string(&summary).unwrap();
    assert!(section.starts_with("### sr ci · failed\n"), "{section}");
    let rows = table(&section);
    let row = |cells: &[&str]| cells.iter().map(|cell| (*cell).to_owned()).collect::<Vec<String>>();
    let missing = "missing: no member states `rust-version`, so no minimum compiler is known";
    for wanted in [["check", "passed"], ["features", "failed"], ["msrv", missing]] {
        assert!(rows.contains(&row(&wanted)), "{section}");
    }
    let builds: Vec<Vec<String>> = (records(&json, "build").into_iter().map(Json::parse))
        .map(|build| {
            let number = |key| match build.get(key) {
                Json::Number(number) => number.to_string(),
                _ => String::new(),
            };
            vec![
                build.get("profile").text().to_owned(),
                number("compiled"),
                number("reused"),
            ]
        })
        .collect();
    assert_eq!(builds[0], row(&["dev", "0", "4"]), "{json}");
    for build in &builds {
        assert!(rows.iter().any(|row| row.starts_with(build)), "{build:?} {section}");
    }
    let diagnostics = (rows.iter())
        .filter(|row| matches!(row[0].as_str(), "error" | "warning") && !row[1].is_empty())
        .map(|row| format!("{} {}", row[0], row[1].replace('\\', "/")));
    assert_eq!(sorted(diagnostics.collect()), wanted, "{section}");

    git::run(&scratch.0, &["init", "-q"]);
    scratch.write(".gitignore", "/store/\n/target/\n");
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    // The selection reads the recorded build of its own request.
    assert_eq!(scratch.sr(&["check"]).status.code(), Some(0));
    scratch.write("util/src/lib.rs", &lib.replace("\"hi\"", "\"hey\""));
    fs::remove_file(&summary).unwrap();
    let since = scratch.sr(&["check", "--since", "HEAD", "--format", "json"]);
    let since = String::from_utf8(since.stdout).unwrap();
    let (code, _, stderr) = github(&["check", "--since", "HEAD"]);
    assert_eq!(code, Some(0), "{stderr}");
    let section = fs::read_to_string(&summary).unwrap();
    let choices: Vec<Vec<String>> = (records(&since, "selection").into_iter().map(Json::parse))
        .map(|choice| {
            let unit = format!(
                "{}/{} {}",
                choice.get("package").text(),
                choice.get("crate").text(),
                choice.get("kind").text()
            );
            let selected = if matches!(choice.get("selected"), Json::Bool(true)) {
                "yes"
            } else {
                "no"
            };
            let reason = match choice.get("cause") {
                Json::Text(cause) => format!("{}: {cause}", choice.get("reason").text()),
                _ => choice.get("reason").text().to_owned(),
            };
            vec![unit, selected.to_owned(), reason]
        })
        .collect();
    assert_eq!(choices.len(), 2, "{since}");
    assert!(
        choices.contains(&row(&["util/util lib", "yes", "changed: util/src/lib.rs"])),
        "{since}"
    );
    let units = table(&section);
    for choice in &choices {
        assert!(units.contains(choice), "{choice:?} {section}");
    }
    let escaped = "| util\\/util lib | yes | changed\\: util\\/src\\/lib\\.rs |";
    assert!(section.lines().any(|line| line == escaped), "{section}");
}

/// Writes the Cargo workspace of `files` into `ws/` of `scratch`, with the pinned toolchain in `rust-toolchain.toml`,
/// and imports it. Returns the run of `sr <args>` in `ws/`, through the command of [`Scratch::sr`].
pub(super) fn imported<'s>(scratch: &'s Scratch, files: &[(&str, &str)]) -> impl Fn(&[&str]) -> Output + 's {
    let toolchain = format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel());
    scratch.write("ws/rust-toolchain.toml", &toolchain);
    for (path, text) in files {
        scratch.write(&format!("ws/{path}"), text);
    }
    let run = |args: &[&str]| {
        let output = scratch
            .command(args)
            .current_dir(scratch.0.join("ws"))
            .output()
            .unwrap();
        eprintln!(
            "subrosa {}: {}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    };
    assert_eq!(run(&["import"]).status.code(), Some(0));
    run
}

/// The code and the message of each diagnostic of the JSON Lines `stdout`, in order.
pub(super) fn coded(stdout: &[u8]) -> Vec<String> {
    let stdout = String::from_utf8_lossy(stdout);
    (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .map(|record| format!("{} {}", record.get("code").text(), record.get("message").text()))
        .collect()
}

/// Contract: a build for CI is no edit loop, so it takes no incremental slot. `sr check` gives each of the two members
/// a slot, also while `CI` is `false`. While `CI` is `true`, `sr check` gives none, and `sr ci` gives none. Catches a
/// CI build that writes incremental state. Oracle: the rule and the two members of the fixture, by hand.
#[test]
fn a_build_for_ci_takes_no_incremental_slot() {
    let scratch = Scratch::new("ci-once");
    let beside = |store: &str| scratch.0.parent().unwrap().join(store);
    // Each slot is a directory of its workspace in `incr-v1`. Its lock and its links have an extension.
    let slots = |store: &str| -> usize {
        let workspaces = fs::read_dir(beside(store).join("incr-v1"))
            .into_iter()
            .flatten()
            .flatten();
        (workspaces.flat_map(|workspace| fs::read_dir(workspace.path()).into_iter().flatten().flatten()))
            .filter(|entry| entry.path().extension().is_none() && entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .count()
    };
    let run = |store: &str, ci: Option<&str>, args: &[&str]| {
        let set = format!("store={}", beside(store).display());
        let mut command = scratch.command(&[&["--set", &set][..], args].concat());
        if let Some(ci) = ci {
            command.env("CI", ci);
        }
        command.output().unwrap().status.code()
    };
    assert_eq!((run("edit", None, &["check"]), slots("edit")), (Some(0), 2));
    assert_eq!((run("unset", Some("false"), &["check"]), slots("unset")), (Some(0), 2));
    assert_eq!((run("host", Some("true"), &["check"]), slots("host")), (Some(0), 0));
    assert_eq!((run("ci", Some("true"), &["ci"]), slots("ci")), (Some(0), 0));
}

/// Cargo omits the directories of path dependencies from its lock. An audit must inspect a package outside
/// the workspace through its declared path or patch, even when the dependency uses an alias.
/// A lock can name older versions than the manifests, as that of a fuzz crate often does. Cargo then takes the manifests.
/// An impossible condition cannot override a development-only license exclusion.
/// A negated custom flag must still select the Windows support package.
#[test]
fn full_lock_follows_external_cargo_paths() {
    let scratch = Scratch::new("audit-path");
    let policy = concat!(
        "[policy.supply-chain]\nscope='full-lock'\n",
        "snapshot={source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n",
        "unknown-registries='allow'\n",
    );
    scratch.root(&["util"], policy);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname='util'\nversion='1.0.0'\nlicense='MIT'\n[deps]\nother={package='external',path='../../external'}\n",
    );
    scratch.write(
        "../external/Cargo.toml",
        "[package]\nname='external'\nversion='1.2.3'\nlicense='MIT'\n",
    );
    scratch.write("../external/src/lib.rs", "");
    fs::write(
        scratch.0.join("snapshot.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    scratch.lock();
    // The resolver takes no denied crate, so the team denies this one after the lock.
    let denied = format!("{policy}deny=[{{package='external',reason='replace this crate'}}]\n");
    scratch.root(&["util"], &denied);
    for (util, external) in [("0.9.0", "1.2.2"), ("1.0.0", "1.2.3")] {
        let lock = format!(
            "version=4\n[[package]]\nname='util'\nversion='{util}'\ndependencies=['external']\n\
             [[package]]\nname='external'\nversion='{external}'\n"
        );
        scratch.write("Cargo.lock", &lock);
        let (code, stdout) = scratch.sr_in("audit", &["audit", "--offline", "--format", "json"]);
        assert_eq!(code, Some(1), "{stdout}");
        let messages: Vec<_> = records(&stdout, "diagnostic")
            .into_iter()
            .map(|line| Json::parse(line).get("message").text().to_owned())
            .collect();
        assert_eq!(
            messages,
            [
                "package `external 1.2.3` violates `denied-package`",
                "package `external 1.2.3` violates `source`",
            ],
            "{stdout}"
        );
    }
    // An exact path can admit the parent package. The allowlist and license still apply to its actual version.
    let policy = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    let policy = policy.split("deny=[").next().unwrap();
    scratch.write(
        "../external/Cargo.toml",
        "[package]\nname='external'\nversion='1.2.3'\nlicense='ISC'\n",
    );
    let check = |path: &str, version: &str, patch: &str, expected: &[&str]| {
        scratch.write("subrosa.toml", &format!("{policy}{patch}"));
        scratch.lock();
        scratch.write(
            "subrosa.toml",
            &format!(
                "{policy}external-paths=['{path}']\nallow-workspace=true\nallow=[{{package='external',version='{version}'}}]\nexceptions=[{{package='external',version='{version}',rule='license:ISC',reason='reviewed',expires=2999-01-01}}]\n{patch}"
            ),
        );
        let (code, stdout) = scratch.sr_in("audit", &["audit", "--offline", "--format", "json"]);
        assert_eq!(code, Some(i32::from(!expected.is_empty())), "{stdout}");
        let messages: Vec<_> = records(&stdout, "diagnostic")
            .into_iter()
            .map(|line| Json::parse(line).get("message").text().to_owned())
            .collect();
        assert_eq!(messages, expected, "{stdout}");
    };
    check("..", "=1.2.3", "", &["package `external 1.2.3` violates `source`"]);
    let denied_version = [
        "package `external 1.2.3` violates `license`",
        "package `external 1.2.3` violates `not-allowed`",
    ];
    check("../external", "=1.2.2", "", &denied_version);
    check("../external", "=1.2.3", "", &[]);

    // A license exclusion applies only to paths of its class. The source check still reaches the dependency.
    let member = fs::read_to_string(scratch.0.join("util/subrosa.toml")).unwrap();
    for (table, filter, denied) in [
        ("[test-deps]", "dev", false),
        (
            "[deps]\nnever={package='external',path='../../external',when='cfg(any())'}\n[test-deps]",
            "dev",
            false,
        ),
        ("[build-deps]", "build", false),
        ("[deps]", "dev", true),
        ("[build-deps]", "dev", true),
    ] {
        scratch.write("util/subrosa.toml", &member.replace("[deps]", table));
        scratch.write("subrosa.toml", &format!("{policy}license-exclude-{filter}=true\n"));
        scratch.lock();
        let (code, out) = scratch.sr_in("audit", &["audit", "--offline", "--deny-exit-code", "--format", "json"]);
        assert_eq!(code, Some(if denied { 12 } else { 8 }), "{table} {filter}: {out}");
        assert!(out.contains("package `external 1.2.3` violates `source`"), "{out}");
        assert_eq!(
            out.contains("package `external 1.2.3` violates `license`"),
            denied,
            "{out}"
        );
    }
    // The windows-targets package uses a negated custom flag to select the import libraries.
    let target = "x86_64-pc-windows-msvc";
    scratch.write(
        "subrosa.toml",
        &format!("{policy}targets=['{target}']\ntarget-features={{'{target}'=[]}}\n"),
    );
    for (flag, exit) in [("windows_raw_dylib", 0), ("not(windows_raw_dylib)", 12)] {
        let condition = format!(",when='cfg(all(windows,{flag}))'}}\n[cfg]\nwindows_raw_dylib=[]");
        scratch.write("util/subrosa.toml", &member.replace('}', &condition));
        scratch.lock();
        let (code, out) = scratch.sr_in("audit", &["audit", "--offline", "--deny-exit-code", "--format", "json"]);
        assert_eq!(code, Some(exit), "{flag}: {out}");
    }
    scratch.write(
        "util/subrosa.toml",
        &member.replace("path='../../external'", "version='1'"),
    );
    check(
        "../external",
        "=1.2.2",
        "[patch]\nexternal={path='../external'}\n",
        &denied_version,
    );
}

/// An explicitly selected feature can enable code that the default plan omits. A denied feature must stop
/// the build before the script runs, even when the default plan passes.
#[test]
fn supply_chain_checks_the_requested_features() {
    let scratch = Scratch::new("audit-features");
    scratch.root(&["util"], concat!(
        "[policy]\nrequired=['supply-chain']\n[policy.supply-chain]\n",
        "snapshot={source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n",
        "features=[{package='util',deny=['extra']}]\n",
    ));
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname='util'\nversion='1.0.0'\nlicense='MIT'\n[features]\nextra=[]\n",
    );
    scratch.write("util/build.rs", "compile_error!(\"the denied feature ran a build\");\n");
    fs::write(
        scratch.0.join("snapshot.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    let (code, stdout) = scratch.sr_in(
        "features",
        &["check", "--features", "extra", "--offline", "--format", "json"],
    );
    assert_eq!(code, Some(1), "{stdout}");
    let messages: Vec<_> = records(&stdout, "diagnostic")
        .into_iter()
        .map(|line| Json::parse(line).get("message").text().to_owned())
        .collect();
    assert_eq!(messages, ["package `util 1.0.0` violates `features`"], "{stdout}");
    assert!(records(&stdout, "event").is_empty(), "{stdout}");
}

/// The workspace graph can enable a feature that the ordinary build omits. Only a matching package version may allow its default.
#[test]
fn supply_chain_keeps_graph_features_and_versioned_defaults() {
    let scratch = Scratch::new("audit-graph");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname='util'\nversion='1.0.0'\nlicense='MIT'\n[features]\ndefault=[]\nextra=[]\n",
    );
    fs::write(
        scratch.0.join("snapshot.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    let check = |version: &str, expected: &[&str]| {
        scratch.root(&["util"], &format!(
            "[policy.supply-chain]\nsnapshot={{source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}}\n\
             graph-features=['extra']\nworkspace-default-features='deny'\n\
             features=[{{package='util',version='{version}',allow=['default'],deny=['extra']}}]\n"
        ));
        assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
        let (code, out) = scratch.sr_in("policy", &["audit", "--offline", "--format", "json"]);
        let messages: Vec<_> = records(&out, "diagnostic")
            .into_iter()
            .map(|line| Json::parse(line).get("message").text().to_owned())
            .collect();
        assert_eq!(code, Some(1), "{out}");
        assert_eq!(messages, expected, "{out}");
    };
    check("=1.0.0", &["package `util 1.0.0` violates `features`"]);
    check(
        "=1.0.1",
        &["package `util 1.0.0` violates `workspace-default-features`"],
    );
}

/// A signed set must block a new denial before reuse. An incomplete publication, a key removal or a replay
/// must never turn the same locked package green. Two applicable databases must produce one finding.
#[test]
fn signed_advisories_protect_a_warm_build_and_preserve_the_last_complete_set() {
    const A: &str = "e9f1a49561884c9027bf77ac9ca7268b844d91dc5e4ed6df36cf07cd795d71ad";
    const B: &str = "653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f";
    const KEY: &str = "ci+015195bf+AYqI4910CfGV/VLbLTy6XXLKZwm/HZQSG/N0iAG0D29c";
    let scratch = Scratch::new("signed-advisories");
    let dir = scratch.0.parent().unwrap().join("advisories");
    fs::create_dir(&dir).unwrap();
    for (hash, bytes) in [
        (A, &include_bytes!("../fixtures/advisory/affected.tar.gz")[..]),
        (B, &include_bytes!("../fixtures/advisory/fixed.tar.gz")[..]),
    ] {
        fs::write(dir.join(format!("{hash}.tar.gz")), bytes).unwrap();
    }
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname='util'\nversion='0.9.0'\nlicense='MIT'\n",
    );
    scratch.root(&["util"],&format!(
        "[policy]\nrequired=['supply-chain']\n[policy.supply-chain]\nadvisory-sources=['https://team.example/one','https://team.example/two']\nsnapshot={{source='fixed.gz',sha256='{B}'}}\n"
    ));
    fs::write(
        scratch.0.join("fixed.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    let trust = format!("advisory-trust={KEY} 1 https://team.example/one https://team.example/two");
    let location = format!("advisory-dir={}", dir.display());
    let command = |args: &[&str]| {
        let mut command = scratch.command(&["--offline", "--format", "json", "--set", &trust, "--set", &location]);
        command.args(args);
        command
    };
    let publish = |number, first: &str, second: &str, status| {
        let revision = "a".repeat(40);
        scratch.write(
            "proposal",
            &format!(
                "subrosa-advisories-v1 ci {number} 1 32503680000\nhttps://team.example/one {revision} {first}\nhttps://team.example/two {revision} {second}\n"
            ),
        );
        let result = command(&["audit", "--publish-advisories", "proposal"])
            .env("SUBROSA_ADVISORY_SIGNING_KEY", "01".repeat(32))
            .output()
            .unwrap();
        let text = String::from_utf8(result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(status), "{text}");
        if status == 0 {
            assert_eq!(text.trim(), r#"{"type":"advisories-published","sources":2}"#);
        } else {
            assert!(
                text.contains("https://team.example/two") && text.contains("SR6019"),
                "{text}"
            );
        }
    };
    let verifier = command(&["audit", "--advisory-verifier", "ci"])
        .env("SUBROSA_ADVISORY_SIGNING_KEY", "01".repeat(32))
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(verifier.stdout).unwrap().trim(),
        format!(r#"{{"type":"advisory-verifier","verifier":"{KEY}"}}"#)
    );
    let note = dir.join("advisories.note");
    publish(1, B, B, 0);
    let initial = fs::read(&note).unwrap();
    let run = |args: &[&str], status| {
        let result = command(args).output().unwrap();
        let text = String::from_utf8(result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(status), "{text}");
        text
    };
    run(&["build"], 0);
    let lock = fs::read(scratch.0.join("subrosa.lock")).unwrap();
    let warm = run(&["build", "--locked"], 0);
    assert!(warm.contains("\"compiled\":0,\"reused\":1"), "{warm}");
    let revoked = run(&["build", "--locked", "--set", "advisory-trust="], 1);
    assert!(
        revoked.contains("SR6019") && records(&revoked, "event").is_empty(),
        "{revoked}"
    );
    publish(2, A, &"0".repeat(64), 1);
    assert_eq!(fs::read(&note).unwrap(), initial);
    publish(2, A, A, 0);
    let blocked = run(&["build", "--locked"], 1);
    assert!(records(&blocked, "event").is_empty(), "{blocked}");
    let diagnostics = records(&blocked, "diagnostic");
    assert_eq!(diagnostics.len(), 1, "{blocked}");
    let error = Json::parse(diagnostics[0]);
    assert_eq!(
        error.get("message").text(),
        "package `util 0.9.0` violates `RUSTSEC-2026-9999`"
    );
    assert!(
        blocked.contains("https://team.example/one") && blocked.contains("https://team.example/two"),
        "{blocked}"
    );
    let audit = run(&["audit"], 1);
    assert!(audit.contains("\"signed_advisories\":\"ci 2 sha256:"), "{audit}");
    assert!(audit.contains("\"acquisition_us\":0,\"parse_us\":0"), "{audit}");
    fs::write(note, initial).unwrap();
    let replay = run(&["build", "--locked"], 1);
    assert!(
        replay.contains("rolls back") && records(&replay, "event").is_empty(),
        "{replay}"
    );
    assert_eq!(fs::read(scratch.0.join("subrosa.lock")).unwrap(), lock);
}

/// A cached package cannot keep authority after a key change or accept a signature for another archive.
#[test]
fn signed_reviews_recheck_warm_archive_identity_and_trust() {
    const HASH: &str = "9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801";
    const KEY: &str = "ci+015195bf+AYqI4910CfGV/VLbLTy6XXLKZwm/HZQSG/N0iAG0D29c";
    let scratch = locked_archive("signed-reviews", super::sources::CFG_IF);
    scratch.root(&["util"], concat!(
        "[policy]\nrequired=['supply-chain']\n[policy.supply-chain]\nscope='full-lock'\nrequire-reviews=['deploy']\n",
        "snapshot={source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n"
    ));
    scratch.lock();
    let dir = scratch.0.parent().unwrap().join("reviews");
    fs::create_dir(&dir).unwrap();
    let path = dir.join(format!("{HASH}.note"));
    let signed = |args: &[&str], byte: &str| {
        let result = scratch
            .command(args)
            .env("SUBROSA_REVIEW_SIGNING_KEY", byte.repeat(32))
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        String::from_utf8(result.stdout).unwrap()
    };
    let sign = |hash, criteria| {
        scratch.write(
            "review",
            &format!(
                "subrosa-audit-v1 ci 1 32503680000\nY3JhdGVzLWlv cfg-if MS4wLjQ= {hash} {criteria} {}\n",
                "04".repeat(32)
            ),
        );
        signed(&["audit", "--sign-review", "review"], "01")
    };
    let check = |key, status| {
        let result = scratch.sr(&[
            "audit",
            "--format",
            "json",
            "--set",
            &format!("index={}", scratch.0.join("registry").display()),
            "--set",
            &format!("review-dir={}", dir.display()),
            "--set",
            &format!("review-trust=deploy {key}"),
        ]);
        let text = String::from_utf8(result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(status), "{text}");
        text
    };
    let note = sign(HASH, "deploy");
    fs::write(&path, &note).unwrap();
    let passed = check(KEY, 0);
    assert!(
        passed.contains(&format!(r#""signed_reviews":[{{"archive":"{HASH}","note":"#)),
        "{passed}"
    );
    assert!(passed.contains(&format!(r#""evidence":"{}""#, "04".repeat(32))));
    let other = signed(&["audit", "--review-verifier", "ci"], "02");
    assert!(check(other.trim(), 1).contains("the review signature does not match the auditor"));
    fs::write(&path, sign(HASH, "run")).unwrap();
    assert!(check(KEY, 1).contains("the signed review lacks `deploy`"));
    let other_hash = "01".repeat(32);
    fs::write(&path, sign(&other_hash, "deploy")).unwrap();
    assert!(check(KEY, 1).contains("the signed review does not cover this archive"));
    fs::remove_file(&path).unwrap();
    assert!(check(KEY, 1).contains("violates `signed-review`"));
}

/// A locked import can cover the start of a delta. Weakening the delta or deleting that import must invalidate a warm audit.
#[test]
fn cargo_vet_requires_an_unbroken_chain_for_each_criterion() {
    let scratch = locked_archive("vet-criteria", super::sources::CFG_IF);
    scratch.root(&["util"], concat!(
        "[policy]\nrequired=['supply-chain']\n[policy.supply-chain]\nscope='full-lock'\ncargo-vet=true\n",
        "snapshot={source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n"
    ));
    scratch.lock();
    let config = "[imports.team]\nurl='https://team.example/audits.toml'\n";
    let base = "[[audits.team.audits.cfg-if]]\nversion='1.0.3'\ncriteria='safe-to-deploy'\n";
    let delta = "[[audits.cfg-if]]\ndelta='1.0.3 -> 1.0.4'\ncriteria='safe-to-deploy'\n";
    let check = |config: &str, audits: &str, lock: &str, status, expected: &str| {
        scratch.write("supply-chain/config.toml", config);
        scratch.write("supply-chain/audits.toml", audits);
        scratch.write("supply-chain/imports.lock", lock);
        let result = scratch.sr(&[
            "audit",
            "--format",
            "json",
            "--set",
            &format!("index={}", scratch.0.join("registry").display()),
        ]);
        let output = String::from_utf8(result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(status), "{output}");
        assert!(output.contains(expected), "{output}");
    };
    check(config, delta, base, 0, r#""packages":2"#);
    check(
        &format!("{config}exclude=['cfg-if']\n"),
        delta,
        base,
        1,
        "Cargo Vet import `team` still includes excluded package `cfg-if`",
    );
    check(
        config,
        &delta.replace("deploy", "run"),
        base,
        1,
        "missing Cargo Vet coverage for `cfg-if 1.0.4` under safe-to-deploy",
    );
    check(config, delta, "", 1, "missing locked Cargo Vet import `team`");
    check(
        config,
        &format!("{delta}[[audits.cfg-if]]\nviolation='=1.0.3'\ncriteria='safe-to-run'\n"),
        base,
        1,
        "a Cargo Vet violation conflicts",
    );
    check(
        "[[exemptions.cfg-if]]\nversion='1.0.3'\ncriteria='safe-to-deploy'\n",
        delta,
        "",
        0,
        "uses a Cargo Vet exemption",
    );
}

/// An archive member has its own license. Changed bytes, missing inputs and revoked trust invalidate the release.
/// A Linux receipt must bind the signed GNU or musl target and the CPU of the executable.
#[test]
fn the_link_receipt_covers_the_actual_native_member() {
    const KEY: &str = "ci+015195bf+AYqI4910CfGV/VLbLTy6XXLKZwm/HZQSG/N0iAG0D29c";
    const ROW: &str = concat!(
        "bf830db8719b127eb45135a527750e857f4e8eb20756ce7e815b3fc2ba9daaca native ",
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad Yw== app MS4wLjA= ",
        "0101010101010101010101010101010101010101010101010101010101010101 SVND\n"
    );
    let scratch = Scratch::new("native-link");
    fs::write(
        scratch.0.join("snapshot.gz"),
        include_bytes!("../fixtures/advisory/fixed.tar.gz"),
    )
    .unwrap();
    scratch.root(&["util","app"],concat!(
        "[policy.supply-chain]\nlicenses=['MIT']\n",
        "exceptions=[{package='app',rule='license:ISC',reason='Rust wrapper',expires=2999-01-01}]\n",
        "snapshot={source='snapshot.gz',sha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'}\n"
    ));
    let binary = scratch.0.join("app.bin");
    let mut bytes = [0u8; 105];
    bytes[..8].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe, 12, 0, 0, 1]);
    bytes[12] = 2;
    bytes[16] = 1;
    bytes[20] = 72;
    bytes[32] = 0x19;
    bytes[36] = 72;
    bytes[40..46].copy_from_slice(b"__TEXT");
    bytes[64] = 105;
    bytes[80] = 105;
    fs::write(&binary, bytes).unwrap();
    let archive = "!<arch>\ninput.o/        0           0     0     100644  3         `\nabc\n";
    scratch.write("libcode.a", archive);
    scratch.write(
        "release.map",
        concat!(
            "# Path: app.bin\n# Arch: arm64\n# Object files:\n[  0] linker synthesized\n[  1] libcode.a(input.o)\n",
            "# Sections:\n# Address Size Segment Section\n0x1000 0x01 __TEXT __text\n",
            "# Symbols:\n# Address Size File Name\n0x1000 0x01 [  1] _main\n"
        ),
    );
    scratch.write("release.inventory", ROW);
    let run = |operation: &str, key: &str, target: &str, status| {
        let trust = format!("link-trust={key} {target} {}", "02".repeat(32));
        let mut command = scratch.command(&[
            "audit",
            "--offline",
            "--format",
            "json",
            "--binary",
            "app.bin",
            operation,
            "release",
            "--set",
            &trust,
        ]);
        if operation == "--sign-link" {
            command.env("SUBROSA_LINK_SIGNING_KEY", "01".repeat(32));
        }
        let result = command.output().unwrap();
        let text = String::from_utf8(result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(status), "{text} {:?}", result.stderr);
        text
    };
    let sign = |status| run("--sign-link", KEY, "aarch64-apple-darwin", status);
    let check = || run("--link-receipt", KEY, "aarch64-apple-darwin", 1);
    assert!(sign(0).contains(r#""inputs":1"#));
    let path = scratch.0.join("release");
    let note = fs::read(&path).unwrap();
    let result = check();
    assert!(
        result.contains("violates `license`") && result.contains("native input"),
        "{result}"
    );
    assert!(run("--link-receipt", KEY, "x86_64-apple-darwin", 1).contains("differs from machine policy"));
    assert!(run("--link-receipt", "", "aarch64-apple-darwin", 1).contains("SR6024"));
    scratch.write("libcode.a", &archive.replace("abc", "abd"));
    assert!(sign(1).contains("changed archive member"));
    scratch.write("release.inventory", &ROW.replacen("bf83", "ff83", 1));
    assert!(sign(1).contains("identify each link map input"));
    scratch.write("release.inventory", &ROW.replace("SVND", "-"));
    assert!(sign(1).contains("lacks a known object"));
    assert_eq!(fs::read(path).unwrap(), note);
    scratch.write("release.inventory", ROW);
    bytes[104] = 1;
    fs::write(&binary, bytes).unwrap();
    assert!(check().contains("differs from the receipt"));
    fs::write(binary, &include_bytes!("../../fuzz/corpus/log/seed-header-elf")[1..]).unwrap();
    scratch.write("main.o", "abc");
    scratch.write(
        "release.map",
        concat!(
            "             VMA              LMA     Size Align Out     In      Symbol\n",
            "          201120           201120       1b    16 .text\n",
            "          201120           201120        b    16         main.o:(.text)\n",
        ),
    );
    let input = "3fa2d5b281c23c4825b801191708e15861f989511c0ffe983c4fcc0c5edc4415";
    let (_, fields) = ROW.split_once(' ').unwrap();
    scratch.write("release.inventory", &format!("{input} {fields}"));
    let gnu = "x86_64-unknown-linux-gnu";
    let musl = "x86_64-unknown-linux-musl";
    assert!(run("--sign-link", KEY, gnu, 0).contains(r#""inputs":1"#));
    assert!(run("--sign-link", KEY, musl, 0).contains(r#""inputs":1"#));
    assert!(run("--link-receipt", KEY, musl, 1).contains("violates `license`"));
    assert!(run("--link-receipt", KEY, gnu, 1).contains("differs from machine policy"));
    assert!(run("--sign-link", KEY, "aarch64-unknown-linux-musl", 1).contains("architecture differs"));
}

/// A waived advisory warrants an update only when a parent permits an available, non-yanked fix.
#[test]
fn an_ignored_advisory_needs_an_installable_patch() {
    let version = super::sources::CFG_IF;
    let fixed = version.replace("1.0.4", "1.0.5");
    let scratch = locked_archive("patchable", &format!("{version}{fixed}"));
    fs::write(
        scratch.0.join("snapshot.gz"),
        include_bytes!("../fixtures/advisory/patched.tar.gz"),
    )
    .unwrap();
    scratch.root(&["util"],concat!(
        "[policy.supply-chain]\nscope='full-lock'\npatched='deny'\n",
        "snapshot={source='snapshot.gz',sha256='6cd6a746a296d59077a7220753a8b20383b87bc26c95bc500890f4e62ec68722'}\n",
        "exceptions=[{package='cfg-if',rule='RUSTSEC-2026-9998',reason='pending review',expires=2999-01-01}]\n"
    ));
    let check = |req: &str, code| {
        scratch.write(
            "util/subrosa.toml",
            &format!("[package]\nname='util'\nversion='1.0.0'\nlicense='MIT'\n[deps]\ncfg-if='{req}'\n"),
        );
        let index = format!("index={}", scratch.0.join("registry").display());
        assert_eq!(scratch.sr(&["lock", "--set", &index]).status.code(), Some(0));
        let result = scratch.sr(&["audit", "--deny-exit-code", "--format", "json", "--set", &index]);
        let text = String::from_utf8(result.stdout).unwrap();
        assert_eq!(result.status.code(), Some(code), "{text}");
        text
    };
    assert!(!check("=1.0.4", 0).contains("violates `patched`"));
    let advice = check("^1.0.4", 1);
    assert!(
        advice.contains("update `cfg-if` to 1.0.5") && advice.contains("RUSTSEC-2026-9998"),
        "{advice}"
    );
    let yanked = fixed.replace("\"yanked\":false", "\"yanked\":true");
    scratch.write("registry/cf/g-/cfg-if", &format!("{version}{yanked}"));
    assert!(!check("^1.0.4", 0).contains("violates `patched`"));
}

/// Cargo Audit can deny a target-specific warning. A warm check must follow filters and yank settings independently.
#[test]
fn cargo_audit_levels_and_filters_apply_to_the_same_lock() {
    let index = super::sources::CFG_IF.replace("\"yanked\":false", "\"yanked\":true");
    let scratch = locked_archive("cargo-audit-settings", &index);
    fs::write(
        scratch.0.join("snapshot.gz"),
        include_bytes!("../fixtures/advisory/target.tar.gz"),
    )
    .unwrap();
    let check = |settings, status| {
        scratch.root(
            &["util"],
            &format!(
                r#"
[policy.supply-chain]
scope = "full-lock"
audit-full-lock = true
registry-advisories-only = true
snapshot = {{source="snapshot.gz",sha256="dbdbc84bd8cfaf89052347f90bc0559ffb9eef531c6c105e9104c0b688be9159"}}
cargo-policy = {{".cargo/audit.toml"="{settings}"}}
"#
            ),
        );
        scratch.lock();
        let out = scratch.sr(&[
            "audit",
            "--format",
            "json",
            "--set",
            &format!("index={}", scratch.0.join("registry").display()),
        ]);
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(status), "{text}");
        records(&text, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .map(|r| format!("{} {}", r.get("severity").text(), r.get("message").text()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        check(r"[target]\nos='windows'", 0),
        ["warning package `cfg-if 1.0.4` violates `yanked`"]
    );
    assert_eq!(
        check(r"[yanked]\nenabled=false\n[target]\narch='x86_64'", 0),
        ["warning package `cfg-if 1.0.4` violates `RUSTSEC-2026-9997`"]
    );
    assert_eq!(
        check(
            r"[yanked]\nenabled=false\n[output]\nquiet=false\ndeny=['unmaintained']",
            1
        ),
        ["error package `cfg-if 1.0.4` violates `RUSTSEC-2026-9997`"]
    );
}
