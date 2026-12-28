use super::{Target, convert, duration, selectors};
use crate::project::CrateKind;

/// The Cargo targets of a workspace of two packages. `other` has a library, a test, and a binary that Cargo names
/// `other`, and the native crates of its library and its binary have one name.
fn targets() -> Vec<Target> {
    let target = |package: &str, kind, cargo: &str, native: &str| Target {
        package: package.to_owned(),
        kind,
        cargo: cargo.to_owned(),
        native: native.to_owned(),
    };
    vec![
        target("my-pkg", CrateKind::Lib, "my_pkg", "my-pkg"),
        target("my-pkg", CrateKind::Test, "it-one", "it-one"),
        target("my-pkg", CrateKind::Bin, "tool", "tool"),
        target("other", CrateKind::Lib, "other", "other"),
        target("other", CrateKind::Test, "other", "other-test"),
        target("other", CrateKind::Bin, "other", "other"),
    ]
}

/// Contract: a filterset of Nextest converts to the selectors of `sr test`, one
/// for each conjunction of its disjunctive normal form, which take the tests that it takes. `not` and `-` reach each
/// leaf by the laws of De Morgan. A selector that another one holds goes, so a filter that leaves out one crate of one
/// package gives one selector. A conjunction with two leaves of one key, a set with no selector, a pattern that a
/// selector cannot hold, a `binary()` that takes no target, a `!crate:` term that takes more than one crate, and more
/// than 64 selectors or patterns do not convert. Neither does an anchor beside a `|` outside each group, where `|` binds
/// less tightly than `^` and `$`. Catches a filter that converts to selectors that take other tests, one that converts
/// where the selectors cannot say it, and a glob whose patterns the conversion builds with no bound. Oracle:
/// nextest-filtering 0.23.0 (`parsing.rs`, the default matcher of each set: `test` contains, `kind` equal, the others
/// glob), the regular expressions of the crate `regex`, and `RustBinaryId::from_parts` of nextest-metadata 0.15.0 (a
/// library has the ID of its package, a test `<package>::<name>`, a binary `<package>::bin/<name>`), by hand.
#[test]
fn a_filter_converts_to_the_selectors_that_take_its_tests() {
    let targets = targets();
    let lib = "package:my-pkg crate:my-pkg kind:lib";
    let taken: &[(&str, &[&str])] = &[
        ("test(=a::b)", &["test:a::b"]),
        ("test(name)", &["test:*name*"]),
        ("test(~name)", &["test:*name*"]),
        ("test(#a*b)", &["test:a*b"]),
        ("package(my-pkg)", &["package:my-pkg"]),
        ("package(=other)", &["package:other"]),
        ("package({a,b}-core)", &["package:a-core package:b-core"]),
        ("kind(test)", &["kind:test"]),
        ("all()", &["test:*"]),
        ("none()", &[]),
        ("binary(=my_pkg)", &[lib]),
        ("binary_id(my-pkg)", &[lib]),
        ("binary_id(my-pkg::it-one)", &["package:my-pkg crate:it-one kind:test"]),
        ("binary_id(my-pkg::bin/tool)", &["package:my-pkg crate:tool kind:bin"]),
        (
            "binary(other)",
            &[
                "package:other crate:other kind:lib",
                "package:other crate:other-test kind:test",
                "package:other crate:other kind:bin",
            ],
        ),
        ("test(a) | test(b)", &["test:*a*", "test:*b*"]),
        ("test(a) + test(b)", &["test:*a*", "test:*b*"]),
        ("test(a) or test(b)", &["test:*a*", "test:*b*"]),
        ("package(x) & test(=y)", &["package:x test:y"]),
        ("package(x) and test(=y)", &["package:x test:y"]),
        ("not (package(x) | test(=y))", &["!package:x !test:y"]),
        ("!(package(x) & test(=y))", &["!package:x", "!test:y"]),
        ("test(a) - test(=b)", &["test:*a* !test:b"]),
        (
            "binary(=my_pkg) & (test(=a) | test(=b))",
            &[&format!("{lib} test:a"), &format!("{lib} test:b")],
        ),
        (
            "test(/^auth::(sign|verify)_.*s$/)",
            &["test:auth::sign_*s test:auth::verify_*s"],
        ),
        ("test(/a\\.b/)", &["test:*a.b*"]),
        ("test(/a|b/)", &["test:*a* test:*b*"]),
        ("not binary(=tool)", &["!crate:tool"]),
        ("not (package(=my-pkg) & binary(=tool))", &["!crate:tool"]),
        ("not (binary(=tool) & package(=my-pkg))", &["!crate:tool"]),
        (
            "not (package(=other) & binary(=tool))",
            &["!package:other", "!crate:tool"],
        ),
        (
            "not binary_id(my-pkg::it-one) & kind(test)",
            &["kind:test !crate:it-one"],
        ),
        ("all() - none()", &["test:*"]),
    ];
    for (filter, expected) in taken {
        assert_eq!(
            selectors(filter, &targets).as_deref(),
            Ok(&expected
                .iter()
                .map(|selector| (*selector).to_owned())
                .collect::<Vec<_>>()[..]),
            "{filter}"
        );
    }
    let product = "(package(a) | package(b) | package(c) | package(d) | package(e) | package(f) | package(g) | \
                   package(h) | package(i)) & (test(=a) | test(=b) | test(=c) | test(=d) | test(=e) | test(=f) | \
                   test(=g) | test(=h))";
    // 2^40 patterns, which no host holds.
    let branches = "{a,b}".repeat(40);
    let (glob, many) = (
        format!("test(#{branches})"),
        format!("holds the glob `{branches}`, which has no pattern"),
    );
    let refused: &[(&str, &str)] = &[
        ("test(a) & test(b)", "holds two leaves of one key in one conjunction"),
        (
            "binary(=tool) & package(x)",
            "holds two leaves of one key in one conjunction",
        ),
        ("deps(x)", "holds `deps()`, which has no selector"),
        ("platform(host)", "holds `platform()`, which has no selector"),
        (
            "test(/a+/)",
            "holds the regular expression `a+`, whose `+` has no pattern",
        ),
        ("test(#a?b)", "holds the glob `a?b`, which has no pattern"),
        (&glob, &many),
        (
            "test(/^integration|e2e/)",
            "holds the regular expression `^integration|e2e`, whose `|` beside `^` or `$` has no pattern",
        ),
        (
            "test(/a|b$/)",
            "holds the regular expression `a|b$`, whose `|` beside `^` or `$` has no pattern",
        ),
        ("test(=a b)", "names `a b`, which no pattern takes alone"),
        (
            "binary(=nothing)",
            "takes no Cargo target of the workspace with `binary()`",
        ),
        (
            "not binary(=other)",
            "gives `!crate:other`, which takes more than one crate of the workspace",
        ),
        (
            "not binary_id(other::bin/other)",
            "gives `!crate:other`, which takes more than one crate of the workspace",
        ),
        (product, "gives more than 64 selectors"),
        (
            "test(a) && test(b)",
            "`test(a) && test(b)` does not read: `&&` and `AND` are no operators: write `&` or `and`",
        ),
        ("test(a", "`test(a` does not read: `test(` does not close"),
    ];
    for (filter, why) in refused {
        assert_eq!(selectors(filter, &targets), Err((*why).to_owned()), "{filter}");
    }
}

/// Contract: a duration reads as humantime 2.4.0 reads it, the reader of Nextest:
/// spans of a number and a unit, with an optional fraction, with or without white space between them. A span with no
/// unit, or with a unit that humantime does not know, does not read. Catches a duration whose seconds differ from those
/// of Nextest, so a timeout of `[test]` that stops a test at another time. Oracle: the tests of humantime 2.4.0
/// (`src/duration.rs`): a month is 2,630,016 s and a year 31,557,600 s, by hand.
#[test]
fn a_duration_reads_as_humantime_reads_it() {
    const S: u128 = 1_000_000_000;
    for (text, nanos) in [
        ("30s", 30 * S),
        ("1m 30s", 90 * S),
        ("1m30s", 90 * S),
        ("500ms", S / 2),
        ("1.5s", 3 * S / 2),
        ("2h", 7_200 * S),
        ("1month", 2_630_016 * S),
        ("1y", 31_557_600 * S),
        ("1 0s", 10 * S),
    ] {
        assert_eq!(duration(text), Ok(nanos), "{text}");
    }
    for text in ["", "30", "30 parsecs", "1.s", "-1s"] {
        assert!(duration(text).is_err(), "{text}");
    }
}

/// Contract: each key of the profile converts by the
/// tables of the import report. A count of `retries` with `flaky-result = "fail"`, of the profile or of the entry,
/// gives 0, because a test that fails once fails the run. A duration that is not whole seconds rounds up, with its
/// line. An override `slow-timeout` with no `terminate-after`, or with `on-timeout = "pass"`, replaces the whole
/// `slow-timeout` in Nextest, and a group cannot keep the `timeout` of a later group or of `[test]` from its tests. A
/// filter that takes no test sets nothing. A test group that writes no group, and a group of `threads` with other
/// groups of `threads` or `cores`, do not keep the meaning. A key of `junit` gives the report of a profile with a path
/// below `store.dir`. The `default-filter` of the profile `default` gives `select`, and words on a command line replace
/// that key. So the command of another profile holds words only for another filter, also for one that takes each test.
/// Each default of Nextest that differs from `sr test` and that the file leaves unset gives one
/// line. A word of a command that the shell expands is in quotes. A file that Nextest refuses writes nothing. Catches a
/// key that converts with another meaning and no line, a group that the manifest refuses, a test that Nextest leaves out
/// and that runs, and a command that runs other tests than its profile. Oracle: nextest-runner
/// 0.127.0 (`SlowTimeout`, whose `terminate-after` is `None` by default, `RetryPolicy`, the first override that sets a
/// key, and `default-config.toml`) and the run unit rules (test groups, the thread bound, commands), by hand.
#[test]
fn a_profile_converts_to_the_keys_and_lines_of_test() {
    let quoted = |word: &str| match cfg!(windows) {
        true => format!("\"{word}\""),
        false => format!("'{word}'"),
    };
    let (fail_fast, slow) = (
        "nextest stops at the first failure: run `sr test --fail-fast`",
        "nextest warns of each test that runs for 60 s: set `slow = 60` in `[test]`",
    );
    let unset = [
        format!("SR3009 `profile.default`: {fail_fast}"),
        format!("SR3009 `profile.default`: {slow}"),
        format!("SR3009 `profile.default`: {fail_fast} {slow}"),
    ];
    let later = "the test takes the `timeout` of a later group or of `[test]`";
    let flaky = "a test that fails once fails the run, as under Nextest, and the report names no flaky test";
    let threads = |count: u32| {
        format!(
            "SR3003 `profile.default.test-threads`: a group of `threads` counts no case of an earlier group, and counts \
             a case of `threads-required` once: run `sr test -- --test-threads={count}`"
        )
    };
    let every = quoted("test:*");
    let junit = [
        "SR3008 `store.dir`: subrosa keeps its results in its store".to_owned(),
        "SR3009 `profile.default.junit.path`: run `sr test --junit out/nextest/default/j.xml`".to_owned(),
        unset[2].clone(),
        "SR3003 `profile.ci`: `sr test` has no flag for its `junit.report-skipped`".to_owned(),
        format!(
            "SR3009 `profile.every`: the profile `every` of nextest is `sr test --fail-fast --junit \
             out/nextest/every/j.xml {every}`"
        ),
        "SR3009 `profile.leaky`: the profile `leaky` of nextest is `sr test --fail-fast --junit out/nextest/leaky/j.xml`"
            .to_owned(),
    ];
    let cases: [(&str, &str, Vec<String>); 9] = [
        (
            "[profile.default]\nfail-fast = false\nslow-timeout = { period = \"30s\", terminate-after = 2 }\n\n\
             [[profile.default.overrides]]\nfilter = 'test(=a)'\nslow-timeout = \"60s\"\n",
            "\n[test]\ntimeout = 60\nslow = 30\n\n[test.groups.override-1]\ntests = [\"test:a\"]\nslow = 60\n",
            vec![format!(
                "SR3003 `profile.default.overrides.1.slow-timeout`: {later}, and nextest never stops it"
            )],
        ),
        (
            "[profile.default]\nfail-fast = false\nslow-timeout = \"30s\"\n\n\
             [[profile.default.overrides]]\nfilter = 'test(/soak_/)'\nslow-timeout = \"120s\"\n\n\
             [[profile.default.overrides]]\nfilter = 'test(=b)'\n\
             slow-timeout = { period = \"60s\", terminate-after = 10, on-timeout = \"pass\" }\n\n\
             [[profile.default.overrides]]\nfilter = 'all()'\nslow-timeout = { period = \"60s\", terminate-after = 5 }\n\n\
             [[profile.default.overrides]]\nfilter = 'test(=c)'\n\
             slow-timeout = { period = \"60s\", terminate-after = 2, on-timeout = \"pass\" }\n",
            "\n[test]\nslow = 30\n\n[test.groups.override-1]\ntests = [\"test:*soak_*\"]\nslow = 120\n\n\
             [test.groups.override-2]\ntests = [\"test:b\"]\nslow = 60\n\n\
             [test.groups.override-3]\ntests = [\"test:*\"]\ntimeout = 300\nslow = 60\n\n\
             [test.groups.override-4]\ntests = [\"test:c\"]\nslow = 60\n",
            vec![
                format!("SR3003 `profile.default.overrides.1.slow-timeout`: {later}, and nextest never stops it"),
                format!(
                    "SR3003 `profile.default.overrides.2.slow-timeout.on-timeout`: {later}, and nextest passes each \
                     test that it stops"
                ),
                "SR3003 `profile.default.overrides.4.slow-timeout.on-timeout`: the test runs to its end".to_owned(),
            ],
        ),
        (
            "[profile.default]\nretries = 2\nflaky-result = \"fail\"\nslow-timeout = \"1500ms\"\n",
            "\n[test]\nslow = 2\n",
            vec![
                format!("SR3003 `profile.default.retries`: {flaky}"),
                "SR3003 `profile.default.slow-timeout`: subrosa counts whole seconds, so `1500ms` is 2 s".to_owned(),
                unset[0].clone(),
            ],
        ),
        (
            "[profile.default]\nretries = { backoff = \"fixed\", count = 3, delay = \"1s\" }\n\
             fail-fast = { max-fail = 3 }\ntest-threads = 4\n",
            "\n[test]\nretries = 3\n\n[test.groups.test-threads]\ntests = [\"test:*\"]\nthreads = 4\n",
            vec![
                "SR3003 `profile.default.retries.backoff`: subrosa runs a failed test again at once".to_owned(),
                "SR3003 `profile.default.retries.delay`: subrosa runs a failed test again at once".to_owned(),
                "SR3003 `profile.default.fail-fast`: `--fail-fast` stops after the first failure".to_owned(),
                unset[1].clone(),
            ],
        ),
        (
            "[test-groups]\nserial = { max-threads = 1 }\n\n\
             [profile.default]\nfail-fast = false\nslow-timeout = \"60s\"\nthreads-required = 1\n\n\
             [[profile.default.overrides]]\nfilter = 'none()'\nretries = 2\ntest-group = \"serial\"\n\n\
             [[profile.default.overrides]]\nfilter = 'test(=a) - all()'\nthreads-required = 2\n\n\
             [[profile.default.overrides]]\nfilter = 'test(=fast)'\ntest-group = \"@global\"\n\n\
             [[profile.default.overrides]]\nfilter = 'all()'\ntest-group = \"serial\"\nretries = 3\n\
             flaky-result = \"fail\"\n",
            "\n[test]\nslow = 60\n\n[test.groups.serial]\ntests = [\"test:*\"]\nthreads = 1\n\n\
             [test.groups.override-4]\ntests = [\"test:*\"]\nretries = 0\n",
            vec![
                format!("SR3003 `profile.default.overrides.4.retries`: {flaky}"),
                "SR3003 `profile.default.overrides.4.test-group`: a test that an earlier entry puts in another test \
                 group takes this group, and nextest gives it the group of the earlier entry"
                    .to_owned(),
            ],
        ),
        (
            "[test-groups]\nserial = { max-threads = 1 }\n\n\
             [profile.default]\nfail-fast = false\nslow-timeout = \"60s\"\ntest-threads = 2\n\n\
             [[profile.default.overrides]]\nfilter = 'test(/db_/)'\ntest-group = \"serial\"\n",
            "\n[test]\nslow = 60\n\n[test.groups.serial]\ntests = [\"test:*db_*\"]\nthreads = 1\n",
            vec![threads(2)],
        ),
        (
            "[profile.default]\nfail-fast = false\nslow-timeout = \"60s\"\ntest-threads = 4\n\n\
             [[profile.default.overrides]]\nfilter = 'test(=big)'\nthreads-required = 4\n",
            "\n[test]\nslow = 60\n\n[test.groups.override-1]\ntests = [\"test:big\"]\ncores = 4\n",
            vec![threads(4)],
        ),
        (
            "[store]\ndir = \"out/nextest\"\n\n[profile.default]\ndefault-filter = \"not test(slow)\"\n\n\
             [profile.default.junit]\npath = \"j.xml\"\n\n\
             [profile.ci.junit]\npath = \"junit.xml\"\nreport-skipped = \"none\"\n\n\
             [profile.every]\ndefault-filter = \"all()\"\n\n\
             [profile.leaky]\nleak-timeout = \"1s\"\n",
            "\n[test]\nselect = [\"!test:*slow*\"]\n",
            junit.to_vec(),
        ),
        (
            "[profile.default]\nretries = -1\n",
            "",
            vec![
                "SR3003 each key: nextest refuses the file, so the import writes none of it: `retries` must be a count \
                 of 0 or more, found -1"
                    .to_owned(),
            ],
        ),
    ];
    for (file, text, lines) in cases {
        let (converted, said) = convert(file.as_bytes(), &[]);
        let said: Vec<String> = (said.iter())
            .map(|line| {
                format!(
                    "{} {}: {}",
                    line.diagnostic.code,
                    line.key,
                    line.diagnostic.notes.join(" ")
                )
            })
            .collect();
        assert_eq!((converted.as_str(), said), (text, lines), "{file}");
    }
}
