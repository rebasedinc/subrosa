use super::{Condition, ErrorKind, Predicate};

fn option(name: &str, value: Option<&str>) -> Predicate {
    Predicate::Option(name.to_owned(), value.map(str::to_owned))
}

/// Contract: conditions parse with the grammar of Cargo (`cargo-platform`). Spaces separate tokens.
/// Lists can be empty or have trailing commas. `true` and `false` remain literals in raw form. `r#` turns operator
/// names into ordinary names. Strings have no escapes. Text that is not `cfg(…)` is a target name. Catches parser
/// disagreement with Cargo, which can select crates.io dependencies under different conditions. Oracle: the cases of
/// `cargo-platform` (`tests/test_cfg.rs`) and its lexer, applied by hand.
#[test]
fn conditions_parse_as_cargo_parses_them() {
    let cfg = |text: &str| match Condition::parse(text) {
        Ok(Condition::Cfg(predicate)) => predicate,
        other => panic!("{text}: {other:?}"),
    };
    assert_eq!(cfg("cfg(foo)"), option("foo", None));
    assert_eq!(cfg("cfg(_bar)"), option("_bar", None));
    assert_eq!(cfg("cfg( foo )"), option("foo", None));
    assert_eq!(cfg("cfg(foo = \"bar\")"), option("foo", Some("bar")));
    assert_eq!(cfg("cfg(foo=\"\")"), option("foo", Some("")));
    assert_eq!(cfg("cfg( foo = \"bar\" )"), option("foo", Some("bar")));
    assert_eq!(cfg("cfg(foo = \"3 bar ( ) \")"), option("foo", Some("3 bar ( ) ")));
    assert_eq!(cfg("cfg(r#foo)"), option("foo", None));
    assert_eq!(cfg("cfg(r#all)"), option("all", None));
    assert_eq!(cfg("cfg(true)"), Predicate::Literal(true));
    assert_eq!(cfg("cfg(r#false)"), Predicate::Literal(false));
    assert_eq!(cfg("cfg(true = \"x\")"), option("true", Some("x")));
    assert_eq!(cfg("cfg(all())"), Predicate::All(Vec::new()));
    assert_eq!(cfg("cfg(any(a,))"), Predicate::Any(vec![option("a", None)]));
    assert_eq!(
        cfg("cfg(not(all(a, any(b = \"x\", c), )))"),
        Predicate::Not(Box::new(Predicate::All(vec![
            option("a", None),
            Predicate::Any(vec![option("b", Some("x")), option("c", None)])
        ])))
    );
    assert_eq!(
        Condition::parse("x86_64-pc-windows-gnu"),
        Ok(Condition::Target("x86_64-pc-windows-gnu".to_owned()))
    );
    assert_eq!(
        Condition::parse("thumbv7em.none"),
        Ok(Condition::Target("thumbv7em.none".to_owned()))
    );
    assert_eq!(Condition::parse(""), Ok(Condition::Target(String::new())));
    let failures = [
        ("cfg()", ErrorKind::End("a predicate"), 4..4),
        ("cfg(foo bar)", ErrorKind::Rest, 8..11),
        ("cfg(foo =)", ErrorKind::End("a string"), 9..9),
        (
            "cfg(foo = bar)",
            ErrorKind::Token {
                expected: "a string",
                found: "a name",
            },
            10..13,
        ),
        ("cfg(foo = \"bar)", ErrorKind::Unterminated, 10..14),
        ("cfg(\tfoo)", ErrorKind::Char('\t'), 4..5),
        ("cfg(1foo)", ErrorKind::Char('1'), 4..5),
        ("cfg(r#1)", ErrorKind::Char('1'), 6..7),
        ("cfg(r#)", ErrorKind::End("a name"), 6..6),
        ("cfg(all)", ErrorKind::End("`(`"), 7..7),
        (
            "cfg(all(,))",
            ErrorKind::Token {
                expected: "a name",
                found: "`,`",
            },
            8..9,
        ),
        (
            "cfg(all(a b))",
            ErrorKind::Token {
                expected: "`)`",
                found: "a name",
            },
            10..11,
        ),
        (
            "cfg(not())",
            ErrorKind::Token {
                expected: "a name",
                found: "`)`",
            },
            8..9,
        ),
        (
            "cfg(not(a, b))",
            ErrorKind::Token {
                expected: "`)`",
                found: "`,`",
            },
            9..10,
        ),
        ("cfg(foo, bar)", ErrorKind::Rest, 7..12),
        ("cfg(foo(a))", ErrorKind::Rest, 7..10),
        ("cfg(r# foo)", ErrorKind::Char(' '), 6..7),
        ("cfg(r #foo)", ErrorKind::Char('#'), 6..7),
        ("cfg(r#\"foo\")", ErrorKind::Char('"'), 6..7),
        ("cfg(foo = r#\"\")", ErrorKind::Char('"'), 12..13),
        ("any(cfg(unix), cfg(windows))", ErrorKind::TargetChar('('), 3..4),
        ("!foo", ErrorKind::TargetChar('!'), 0..1),
        ("cfg(foo", ErrorKind::TargetChar('('), 3..4),
        ("unix)", ErrorKind::TargetChar(')'), 4..5),
        ("x86 64", ErrorKind::TargetChar(' '), 3..4),
    ];
    for (text, kind, span) in failures {
        let error = Condition::parse(text).expect_err(text);
        assert_eq!((error.span(), error.kind), (span, kind), "{text}");
    }
}

/// Contract: displayed conditions parse back unchanged. Nesting stops at `MAX_DEPTH` to prevent stack
/// exhaustion. Catches a display that loses the `r#` of an operator name, an unbounded recursion, and a depth count
/// that also counts the earlier predicates. Oracle: the grammar, and the depth bound written in the design.
#[test]
fn conditions_display_as_they_parse_and_nest_a_bounded_depth() {
    for text in [
        "cfg(all(unix, target_arch = \"x86_64\", not(r#any), r#not = \"x\", any()))",
        "cfg(true)",
        "aarch64-apple-darwin",
        "cfg(any(all(any(target_os = \"android\", target_os = \"linux\"), any(target_arch = \"aarch64\", \
         target_arch = \"arm\", target_arch = \"powerpc64\", target_arch = \"x86\", target_arch = \"x86_64\")), \
         all(target_os = \"freebsd\", target_arch = \"x86_64\")))",
    ] {
        let condition = Condition::parse(text).unwrap();
        assert_eq!(condition.to_string(), text);
    }
    let nested = |depth: usize| format!("cfg(any(a, {}b{}))", "not(".repeat(depth - 2), ")".repeat(depth - 2));
    let deepest = nested(super::MAX_DEPTH);
    assert_eq!(Condition::parse(&deepest).unwrap().to_string(), deepest);
    let error = Condition::parse(&nested(super::MAX_DEPTH + 1)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Depth);
}

/// Contract: a condition counts its owned string, list, and box bytes, which graph admission charges. Catches a part
/// left out of the count, or counted with the wrong size. Oracle: capacities of the fixture counted by hand, none from
/// the growth policy of a vector.
#[test]
fn a_condition_counts_the_bytes_that_it_owns() {
    let mut list = Vec::with_capacity(3);
    list.push(Predicate::Not(Box::new(option("ab", Some("c")))));
    let size = size_of::<Predicate>();
    assert_eq!(Condition::Cfg(Predicate::All(list)).allocated(), 3 * size + size + 3);
}

/// Contract: known cfg names from the pinned toolchain classify as platform or build names. Packages
/// cannot declare them as custom cfgs. Catches a toolchain advance that adds a name subrosa does not classify. Oracle:
/// `rustc --print check-cfg` of the pinned nightly.
#[test]
fn each_well_known_name_of_the_pinned_toolchain_has_a_class() {
    let output = std::process::Command::new("rustc")
        .args(["-Zunstable-options", "--print", "check-cfg", "--check-cfg", "cfg()"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let text = String::from_utf8(output.stdout).unwrap();
    let names: Vec<&str> = (text.lines())
        .map(|line| {
            line.strip_prefix("cfg(")
                .and_then(|rest| rest.split([',', ')']).next())
                .unwrap()
        })
        .collect();
    assert!(
        names.contains(&"target_os") && names.contains(&"debug_assertions"),
        "{names:?}"
    );
    let custom: Vec<&str> = names
        .into_iter()
        .filter(|&name| super::class(name) == super::Class::Custom)
        .collect();
    assert_eq!(custom, Vec::<&str>::new());
}

/// Contract: build names use flag-free `rustc --print cfg` output shared across
/// targets. Target-dependent `panic` and `relocation_model` have no default. Catches defaults absent from rustc
/// output, printed names treated as absent, and target-dependent names given one shared value. Oracle: `rustc --print
/// cfg` of the pinned nightly for the host and for `wasm32-unknown-unknown`, and its `--print check-cfg` for each
/// build name.
#[test]
fn each_build_default_is_what_rustc_prints_on_each_target() {
    let rustc = |args: &[&str]| {
        let output = std::process::Command::new("rustc").args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    let facts = |target: &[&str]| -> Vec<(String, Option<String>)> {
        let text = rustc(&[&["--print", "cfg"][..], target].concat());
        (text.lines())
            .map(|line| match line.split_once('=') {
                Some((name, value)) => (name.to_owned(), Some(value.trim_matches('"').to_owned())),
                None => (line.to_owned(), None),
            })
            .collect()
    };
    let targets = [facts(&[]), facts(&["--target", "wasm32-unknown-unknown"])];
    let checks = rustc(&["-Zunstable-options", "--print", "check-cfg", "--check-cfg", "cfg()"]);
    let builds: Vec<&str> = (checks.lines())
        .filter_map(|line| line.strip_prefix("cfg(")?.split([',', ')']).next())
        .filter(|&name| super::class(name) == super::Class::Build)
        .collect();
    assert!(builds.contains(&"miri") && builds.contains(&"panic"), "{builds:?}");
    for name in builds {
        let printed = |facts: &Vec<(String, Option<String>)>| -> Vec<Option<String>> {
            (facts.iter())
                .filter(|(fact, _)| fact == name)
                .map(|(_, value)| value.clone())
                .collect()
        };
        let [host, wasm] = targets.each_ref().map(printed);
        match super::build_default(name, None) {
            None => assert_ne!(host, wasm, "`{name}` has no default, so it differs by target"),
            Some(_) => {
                assert_eq!(host, wasm, "`{name}` is the same on each target");
                for value in host.iter().map(Option::as_deref).chain([None, Some("other")]) {
                    let holds = host.iter().any(|known| known.as_deref() == value);
                    assert_eq!(super::build_default(name, value), Some(holds), "`{name}` = {value:?}");
                }
            }
        }
    }
}
